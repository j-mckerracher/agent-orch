use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::path::{self, Path};

use orchestrator_private_fs::{create_private_file, is_owner_only};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions, Connection, SqliteConnection};

use crate::audit_chain::verify_chain;
use crate::sqlite_cloud_work::verify_work_chain;
use crate::{SqliteStore, StoreError};

// Copy records without the live schema's foreign keys, triggers or operational tables.
const COPY_AUDIT: &str = "
    CREATE TABLE archive.durable_events AS SELECT * FROM main.durable_events;
    CREATE UNIQUE INDEX archive.durable_events_by_sequence ON durable_events (sequence);
    CREATE TABLE archive.audit_chain_anchor AS SELECT * FROM main.audit_chain_anchor;
    CREATE TABLE archive.cloud_work_audit AS SELECT * FROM main.cloud_work_audit;
    CREATE UNIQUE INDEX archive.cloud_work_audit_by_sequence ON cloud_work_audit (sequence);
    CREATE TABLE archive.cloud_work_audit_head AS SELECT * FROM main.cloud_work_audit_head;
    CREATE TABLE archive.events AS SELECT * FROM main.events;
    CREATE TABLE archive.approval_events AS SELECT * FROM main.approval_events;
    CREATE TABLE archive.approval_bindings AS
        SELECT id AS approval_id, task_id, action FROM main.approvals;
    CREATE TABLE archive.delivery_step_events AS SELECT * FROM main.delivery_step_events;
    CREATE TABLE archive.handoff_receipts AS SELECT * FROM main.handoff_receipts;
    CREATE TABLE archive.process_audit AS SELECT * FROM main.process_audit;
    CREATE TABLE archive.conversation_audit AS SELECT * FROM main.conversation_audit;
    CREATE TABLE archive.skill_audit AS SELECT * FROM main.skill_audit;
    CREATE TABLE archive.action_proposal_events AS SELECT * FROM main.action_proposal_events;
    CREATE TABLE archive.standing_grant_events AS SELECT * FROM main.standing_grant_events;
    CREATE TABLE archive.standing_grants AS SELECT * FROM main.standing_grants;
    CREATE TABLE archive.decision_log AS SELECT * FROM main.decision_log;
    CREATE TABLE archive.decision_answers AS SELECT * FROM main.decision_answers;
    CREATE TABLE archive.decision_holds AS
        SELECT * FROM main.decision_holds WHERE id IN (SELECT hold_id FROM main.decision_answers);
    CREATE TABLE archive.workflow_lesson_audit_batches AS
        SELECT id, state, created_at_ms, applied_at_ms, results_json FROM main.workflow_lesson_audit_batches;
    CREATE TABLE archive.siem_export_state AS SELECT * FROM main.siem_export_state;
    CREATE TABLE archive.siem_spool AS SELECT * FROM main.siem_spool;
    CREATE TABLE archive.siem_quarantine AS SELECT * FROM main.siem_quarantine;
";

impl SqliteStore {
    /// Checks the durable reset blockers without modifying the store or contacting a service.
    ///
    /// Run under the exclusive data-directory lock, after stopping other writers. If SIEM delivery
    /// is pending, restart the existing profile with export enabled and let the receiver acknowledge
    /// its backlog. An allocated SIEM chain still prevents reset after acknowledgement. To recover
    /// verification processes, start the existing profile normally before retrying.
    ///
    /// A failed Cloud launch can be discarded only when it could not have started a run. Reconcile
    /// the reported request or run before discarding local history.
    ///
    /// Standalone Cloud Work approvals and admission receipts are archived, but cannot prove
    /// current remote status. Check those runs in Cloud before resetting; reset does not stop them.
    pub fn check_factory_reset(&self) -> Result<(), StoreError> {
        self.call(|pool| async move {
            let mut transaction = pool.begin().await?;
            check_siem_projection(&mut transaction).await?;
            let (next_seq, acked_seq): (i64, i64) =
                sqlx::query_as("SELECT next_seq, acked_seq FROM siem_export_state WHERE id = 1")
                    .fetch_one(&mut *transaction)
                    .await?;
            if acked_seq < next_seq - 1 {
                return Err(StoreError::SiemSpool(
                    "the receiver has not acknowledged all spooled records; enable SIEM export and let it drain"
                        .to_owned(),
                ));
            }
            // The editable config cannot prove which home owns the allocated sequence.
            if next_seq != 0 {
                return Err(StoreError::SiemSpool(
                    "reset would let an existing SIEM export chain restart at sequence zero; keep this profile even if the spool has drained"
                        .to_owned(),
                ));
            }
            let verification_recovery_pending: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM verification_run_markers)")
                    .fetch_one(&mut *transaction)
                    .await?;
            if verification_recovery_pending {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "verification recovery is pending; open the existing profile for normal startup to reconcile verification processes, then quit before retrying reset",
                )
                .into());
            }
            check_managed_cloud_runs(&mut transaction).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Writes a standalone, audit-only SQLite archive without modifying the live store.
    ///
    /// The caller holds the exclusive data-directory lock, stops other writers, and supplies an
    /// unused destination in its reserved owner-only directory. Both hash chains must verify
    /// before the archive is published. An armed SIEM spool must have projected all journal rows.
    /// The archive does not transfer pending deliveries or manage standalone Cloud Work runs.
    /// Call [`Self::check_factory_reset`] before discarding the live profile. Open the result
    /// read-only with SQLite, not as a live `SqliteStore`.
    pub fn archive_for_factory_reset(&self, archive_path: &Path) -> Result<(), StoreError> {
        let archive_path = archive_path.to_owned();
        self.call(move |pool| async move {
            let parent = archive_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .ok_or_else(|| {
                    io::Error::new(ErrorKind::InvalidInput, "archive needs a private directory")
                })?;
            if !fs::symlink_metadata(parent)?.is_dir() || !is_owner_only(parent)? {
                return Err(io::Error::new(
                    ErrorKind::PermissionDenied,
                    "archive directory is not private",
                )
                .into());
            }
            let staging = tempfile::tempdir_in(parent)?;
            let staged = path::absolute(staging.path().join("audit.sqlite"))?;
            let filename = staged.to_str().ok_or_else(|| {
                io::Error::new(ErrorKind::InvalidInput, "SQLite archive path must be UTF-8")
            })?;
            create_private_file(&staged)?;

            let mut source = pool.acquire().await?;
            let copied = copy_snapshot(&mut source, filename).await;
            let closed = source.close().await;
            copied?;
            closed?;

            let mut archived = SqliteConnectOptions::new()
                .filename(&staged)
                .read_only(true)
                .connect()
                .await?;
            let verified = async {
                verify_chain(&mut archived).await?;
                verify_work_chain(&mut archived).await
            }
            .await;
            let closed = archived.close().await;
            verified?;
            closed?;

            OpenOptions::new().write(true).open(&staged)?.sync_all()?;
            fs::hard_link(staged, archive_path)?;
            Ok(())
        })
    }
}

async fn copy_snapshot(connection: &mut SqliteConnection, filename: &str) -> Result<(), StoreError> {
    sqlx::query("ATTACH DATABASE ? AS archive")
        .bind(filename)
        .execute(&mut *connection)
        .await?;
    sqlx::query("PRAGMA archive.journal_mode = DELETE")
        .execute(&mut *connection)
        .await?;
    let mut transaction = connection.begin_with("BEGIN IMMEDIATE").await?;
    check_siem_projection(&mut transaction).await?;
    sqlx::raw_sql(COPY_AUDIT).execute(&mut *transaction).await?;
    transaction.commit().await?;
    Ok(())
}

async fn check_siem_projection(connection: &mut SqliteConnection) -> Result<(), StoreError> {
    let unprojected: bool = sqlx::query_scalar(
        "SELECT armed = 1 AND EXISTS (\
             SELECT 1 FROM main.durable_events WHERE sequence > projected_through\
         ) FROM main.siem_export_state WHERE id = 1",
    )
    .fetch_one(connection)
    .await?;
    if unprojected {
        return Err(StoreError::SiemSpool(
            "the armed SIEM spool has not projected all journal rows; enable SIEM export and let it drain before resetting"
                .to_owned(),
        ));
    }
    Ok(())
}

async fn check_managed_cloud_runs(connection: &mut SqliteConnection) -> Result<(), StoreError> {
    // Submission marks acceptance unknown before sending. Only a definitive refusal restores
    // the prior flag; the request UUID alone does not imply a send.
    // A bare NotFound can also come from result import, so require the run-bound status reason.
    let row: Option<(String, Option<String>, Option<String>, bool, bool)> = sqlx::query_as(
        r#"SELECT task.id, request.request_uuid, request.run_id,
                  COALESCE(request.outcome_unknown, 0), COALESCE(request.cancel_requested, 0)
           FROM tasks AS task
           LEFT JOIN cloud_requests AS request ON request.task_id = task.id
           WHERE request.outcome_unknown = 1
              OR (request.run_id IS NULL AND (
                  (request.request_uuid IS NOT NULL AND NOT (
                      task.state = '"Failed"' AND request.outcome_unknown = 0
                      AND request.cancel_requested = 0
                  ))
                  OR (task.state = '"Running"'
                      AND COALESCE(task.placement, json_extract(task.contract_json, '$.execution_target')) = 'cloud')
              ))
              OR (request.run_id IS NOT NULL
                  AND task.state NOT IN ('"Verifying"', '"Succeeded"', '"VerificationFailed"', '"Cancelled"')
                  AND NOT (task.state = '"Failed"' AND EXISTS (
                      SELECT 1 FROM attempts AS attempt
                      WHERE attempt.task_id = task.id
                        AND attempt.state = '"Failed"'
                        AND attempt.attempt_number = (
                            SELECT MAX(attempt_number) FROM attempts WHERE task_id = task.id
                        )
                        AND (
                            instr(attempt.failure_reason, 'cloud run ' || request.run_id || ' ended failed: ') = 1
                            OR instr(attempt.failure_reason, 'cloud run ' || request.run_id || ' ended timed_out: ') = 1
                            OR instr(attempt.failure_reason, 'cloud run ' || request.run_id || ' ended cancelled: ') = 1
                            OR attempt.failure_reason = 'cloud run ' || request.run_id || ' status returned NotFound'
                        )
                  )))
           LIMIT 1"#,
    )
    .fetch_optional(connection)
    .await?;
    let Some((task_id, request_id, run_id, outcome_unknown, cancel_requested)) = row else {
        return Ok(());
    };
    let detail = match (request_id, run_id) {
        (Some(request_id), _) if outcome_unknown => {
            format!(
                "Acceptance of managed Cloud request {request_id} for task {task_id} is unknown. Reconcile that request before resetting."
            )
        }
        (_, Some(run_id)) if cancel_requested => {
            format!(
                "Cancellation of managed Cloud run {run_id} for task {task_id} is not confirmed. Reconcile the run before resetting."
            )
        }
        (_, Some(run_id)) => {
            format!(
                "Managed Cloud run {run_id} for task {task_id} may still be active or have an unimported result. Reconcile the run before resetting."
            )
        }
        (request_id, None) => {
            let reference = request_id.as_deref().unwrap_or(&task_id);
            format!(
                "Managed Cloud work {reference} for task {task_id} has no recorded run ID. Reconcile it before resetting."
            )
        }
    };
    Err(io::Error::new(ErrorKind::PermissionDenied, detail).into())
}

#[cfg(test)]
#[path = "factory_reset_archive_tests.rs"]
mod tests;
