//! Append-only SQLite persistence for independent verification evidence.
//!
//! The JSON payload retains every check outcome, command trust decision, and
//! captured command result. Start and finish times remain queryable columns.
//! Duplicate run identifiers fail at the primary key; this module never
//! replaces a prior result. It stores evidence only and opens no referenced
//! worktree or log paths.
//!
//! [`SqliteStore::settle_verification`] records a run, settles the candidate
//! attempt, and queues any local review in one transaction. A result that
//! arrives after the task leaves `Verifying` is discarded.
//!
//! Updated: 2026-11-07T23:46:24-07:00.

use orchestrator_core::approval::{Actor, ApprovalAction, ApprovalActionKind, ParameterDigest};
use orchestrator_core::assignment_profile::TaskAssignment;
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::records::VerificationRun;
use orchestrator_core::task::{AttemptState, SessionState, TaskEvent, TaskState, TransitionError};
use orchestrator_core::verification_selection::status_admits_delivery;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, Transaction};

use crate::sqlite_approvals::request_approval_in;
use crate::sqlite_events::append_durable_event;
use crate::sqlite_ops::{
    apply_task_event_in, bump_task_version, current_task_state, decode, encode, validate_task_id,
};
use crate::{SqliteStore, StoreError};

/// Outcome of [`SqliteStore::settle_verification`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settlement {
    /// The run was recorded, the attempt was settled, and the task left
    /// `Verifying` with this outcome.
    Settled { passed: bool },
    /// The run executed no command. The attempt and task succeeded, audited as
    /// `VerificationNotRun`, so no check passed.
    NotRun,
    /// The task or attempt was no longer `Verifying` and `CandidateReady`, for
    /// example because it was cancelled while the check ran. Nothing was written.
    Superseded,
}

async fn request_local_review(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &VerificationRun,
    attempt_id: &str,
    details: &str,
) -> Result<(), StoreError> {
    let binding = sqlx::query(
        "SELECT p.root_path, w.id, w.base_commit, t.assignment_json FROM tasks t \
         JOIN projects p ON p.id = t.project_id \
         JOIN attempts a ON a.task_id = t.id AND a.id = ? \
         JOIN workspaces w ON w.task_id = t.id \
         WHERE t.id = ? AND json_extract(t.contract_json, '$.delivery') = 'LocalReview' \
           AND json_extract(t.contract_json, '$.kind') = 'Implement' \
           AND COALESCE(t.placement, json_extract(t.contract_json, '$.execution_target')) = 'local' \
         ORDER BY (w.id LIKE '%-' || a.attempt_number) DESC, w.rowid DESC LIMIT 1",
    )
    .bind(attempt_id)
    .bind(&run.task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some(binding) = binding else {
        return Ok(());
    };
    let base: String = binding.try_get("base_commit")?;
    if run.commit.is_empty() || run.commit == base {
        return Ok(());
    }

    let assignment = binding
        .try_get::<Option<String>, _>("assignment_json")?
        .as_deref()
        .map(decode::<TaskAssignment>)
        .transpose()?;
    let deliverable = status_admits_delivery(
        &run.status,
        &run.task_id,
        assignment.as_ref(),
        &decode(details)?,
    );
    let destination: String = binding.try_get("root_path")?;
    let workspace_id: String = binding.try_get("id")?;
    let rebound = sqlx::query(
        "UPDATE approval_parameters AS p SET parameters = json_set(p.parameters, '$.workspace_id', ?) \
         FROM (SELECT id, action, status FROM approvals \
               WHERE task_id = ? AND json_extract(action, '$.kind.kind') = 'LocalReviewMerge' \
               ORDER BY rowid DESC LIMIT 1) AS latest \
         WHERE p.approval_id = latest.id AND latest.status != 'superseded' \
           AND json_extract(latest.action, '$.candidate_commit') = ? \
           AND json_extract(p.parameters, '$.destination') = ? \
           AND json_extract(p.parameters, '$.base_sha') = ?",
    )
    .bind(&workspace_id)
    .bind(&run.task_id)
    .bind(&run.commit)
    .bind(&destination)
    .bind(&base)
    .execute(&mut **transaction)
    .await?;
    if rebound.rows_affected() > 0 {
        return Ok(());
    }

    let target = deliverable
        .then(|| format!("refs/heads/orchestrator/review/{}-{}", run.task_id, run.commit));
    let mut parameters = json!({
        "action": "local_review",
        "destination": destination,
        "base_sha": base,
        "target_ref": target,
    });
    let digest = Sha256::digest(encode(&parameters)?.as_bytes());
    parameters["workspace_id"] = json!(workspace_id);
    let id = format!("local-review-{:x}", Sha256::digest(run.id.as_bytes()));
    let invalid_approval = |error: orchestrator_core::approval::ApprovalError| StoreError::Corrupt {
        task_id: run.task_id.clone(),
        detail: error.to_string(),
    };
    let approval = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256(digest.into()),
        &run.commit,
        &run.task_id,
    )
    .map_err(invalid_approval)?;
    request_approval_in(
        transaction,
        id,
        approval,
        Actor::Agent("local-review".to_owned()),
        Some(encode(&parameters)?),
    )
    .await
    .map_err(invalid_approval)?;
    Ok(())
}

impl SqliteStore {
    /// Appends verifier-owned JSON evidence and timestamps for one run.
    ///
    /// `details` contains the run's individual checks, trust decisions, and
    /// command outputs. The run identifier is unique and is never upserted.
    pub fn record_verification_result(
        &self,
        run: &VerificationRun,
        started_at_ms: i64,
        finished_at_ms: i64,
        details: &Value,
    ) -> Result<(), StoreError> {
        let run = run.clone();
        let details = serde_json::to_string(details)?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            insert_verification_run_in(
                &mut transaction,
                &run,
                started_at_ms,
                finished_at_ms,
                &details,
            )
            .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Records a verification run and settles its candidate in one `BEGIN IMMEDIATE`
    /// transaction. A run whose `status` is `"passed"` or `"not_run"` succeeds
    /// the attempt; delivery separately checks whether the evidence is admitted.
    /// A `not_run` run is settled as [`Settlement::NotRun`], never as a pass.
    /// Any other status fails the attempt and stores `failure_reason` on it.
    ///
    /// Returns [`Settlement::Superseded`] and writes nothing unless the task is
    /// `Verifying` and the attempt is `CandidateReady`.
    #[allow(clippy::too_many_arguments)]
    pub fn settle_verification(
        &self,
        task_id: &str,
        attempt_id: &str,
        run: &VerificationRun,
        started_at_ms: i64,
        finished_at_ms: i64,
        details: &Value,
        failure_reason: Option<&str>,
    ) -> Result<Settlement, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let attempt_id = attempt_id.to_owned();
        let run = run.clone();
        let details = serde_json::to_string(details)?;
        let failure_reason = failure_reason.map(str::to_owned);
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if current_task_state(&mut transaction, &task_id).await? != TaskState::Verifying {
                return Ok(Settlement::Superseded);
            }
            let attempt_state = sqlx::query_scalar::<_, String>(
                "SELECT state FROM attempts WHERE task_id = ? AND id = ?",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .fetch_optional(&mut *transaction)
            .await?
            .ok_or_else(|| StoreError::NoAttempt {
                attempt_id: attempt_id.clone(),
                task_id: task_id.clone(),
            })?;
            if decode::<AttemptState>(&attempt_state)? != AttemptState::CandidateReady {
                return Ok(Settlement::Superseded);
            }

            // A run that executed no command succeeds the candidate, but no check passed, so it
            // is audited as `VerificationNotRun` and never as a pass.
            let (settled, event, settlement) = match run.status.as_str() {
                "passed" => (
                    AttemptState::Succeeded,
                    TaskEvent::VerificationOutcome { passed: true },
                    Settlement::Settled { passed: true },
                ),
                "not_run" => (
                    AttemptState::Succeeded,
                    TaskEvent::VerificationNotRun,
                    Settlement::NotRun,
                ),
                _ => (
                    AttemptState::Failed,
                    TaskEvent::VerificationOutcome { passed: false },
                    Settlement::Settled { passed: false },
                ),
            };
            insert_verification_run_in(
                &mut transaction,
                &run,
                started_at_ms,
                finished_at_ms,
                &details,
            )
            .await?;
            sqlx::query(
                "UPDATE attempts SET state = ?, failure_reason = ? WHERE task_id = ? AND id = ?",
            )
            .bind(encode(&settled)?)
            .bind(failure_reason.as_deref())
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?;
            if settled == AttemptState::Succeeded {
                request_local_review(&mut transaction, &run, &attempt_id, &details).await?;
            }
            bump_task_version(&mut transaction, &task_id).await?;
            let payload = serde_json::json!({
                "attempt_id": &attempt_id,
                "state": settled,
                "failure_reason_available": failure_reason.is_some(),
            });
            append_durable_event(
                &mut transaction,
                &task_id,
                None,
                "attempt.state_changed",
                &payload,
            )
            .await?;
            apply_task_event_in(&mut transaction, &task_id, event).await?;
            transaction.commit().await?;
            Ok(settlement)
        })
    }

    /// Cancels a task whose candidate is awaiting verification. One `BEGIN IMMEDIATE`
    /// transaction requires the task to be `Verifying` with no live agent session,
    /// moves its non-terminal attempts to `Cancelled`, and applies `CancelRequested`.
    ///
    /// Any other task state fails with `IllegalTransition`. A live session fails
    /// with `CancellationConflict`.
    pub fn cancel_verifying_task(&self, task_id: &str) -> Result<(), StoreError> {
        self.cancel_without_agent(task_id, TaskState::Verifying)
    }

    /// Cancels a task whose worker is waiting (DPES-1108 phase 4), the same way as
    /// [`Self::cancel_verifying_task`]: no process runs, so no owner confirms. The waiting
    /// attempt ends `Cancelled`. An open question it raised stays open: only the user closes it.
    pub fn cancel_waiting_task(&self, task_id: &str) -> Result<(), StoreError> {
        self.cancel_without_agent(task_id, TaskState::Waiting)
    }

    fn cancel_without_agent(&self, task_id: &str, expected: TaskState) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let state = current_task_state(&mut transaction, &task_id).await?;
            if state != expected {
                return Err(StoreError::IllegalTransition(TransitionError::Illegal {
                    from: state,
                    event: TaskEvent::CancelRequested,
                }));
            }
            let sessions =
                sqlx::query_scalar::<_, String>("SELECT state FROM sessions WHERE task_id = ?")
                    .bind(&task_id)
                    .fetch_all(&mut *transaction)
                    .await?;
            for session_state in sessions {
                if !decode::<SessionState>(&session_state)?.is_terminal() {
                    return Err(StoreError::CancellationConflict {
                        task_id: task_id.clone(),
                        detail: "an agent session is still live",
                    });
                }
            }
            cancel_non_terminal_attempts(&mut transaction, &task_id).await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::CancelRequested).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Loads all runs and their retained evidence in identifier order.
    ///
    /// The second tuple item is a JSON envelope with `details`,
    /// `started_at_ms`, and `finished_at_ms`. Legacy rows keep null timestamps.
    pub fn verification_results_for_task(
        &self,
        task_id: &str,
    ) -> Result<Vec<(VerificationRun, Value)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT id, task_id, \"commit\", status, log_path, result_json, started_at_ms, finished_at_ms FROM verification_runs WHERE task_id = ? ORDER BY id",
            )
            .bind(task_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    let details: String = row.try_get("result_json")?;
                    let started_at_ms: Option<i64> = row.try_get("started_at_ms")?;
                    let finished_at_ms: Option<i64> = row.try_get("finished_at_ms")?;
                    Ok((
                        VerificationRun {
                            id: row.try_get("id")?,
                            task_id: row.try_get("task_id")?,
                            commit: row.try_get("commit")?,
                            status: row.try_get("status")?,
                            log_path: row.try_get("log_path")?,
                        },
                        serde_json::json!({
                            "details": serde_json::from_str::<Value>(&details)?,
                            "started_at_ms": started_at_ms,
                            "finished_at_ms": finished_at_ms,
                        }),
                    ))
                })
                .collect()
        })
    }
}

/// Appends one run row inside the caller's transaction.
async fn insert_verification_run_in(
    transaction: &mut Transaction<'_, Sqlite>,
    run: &VerificationRun,
    started_at_ms: i64,
    finished_at_ms: i64,
    details: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO verification_runs (id, task_id, \"commit\", status, log_path, result_json, started_at_ms, finished_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&run.id)
    .bind(&run.task_id)
    .bind(&run.commit)
    .bind(&run.status)
    .bind(run.log_path.as_deref())
    .bind(details)
    .bind(started_at_ms)
    .bind(finished_at_ms)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// Moves every non-terminal attempt of the task to `Cancelled`, one event each.
async fn cancel_non_terminal_attempts(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<(), StoreError> {
    let rows = sqlx::query("SELECT id, state FROM attempts WHERE task_id = ?")
        .bind(task_id)
        .fetch_all(&mut **transaction)
        .await?;
    for row in rows {
        let attempt_id: String = row.try_get("id")?;
        let current: AttemptState = decode(&row.try_get::<String, _>("state")?)?;
        if current.is_terminal() {
            continue;
        }
        sqlx::query("UPDATE attempts SET state = ? WHERE task_id = ? AND id = ?")
            .bind(encode(&AttemptState::Cancelled)?)
            .bind(task_id)
            .bind(&attempt_id)
            .execute(&mut **transaction)
            .await?;
        bump_task_version(transaction, task_id).await?;
        let payload = serde_json::json!({
            "attempt_id": &attempt_id,
            "state": AttemptState::Cancelled,
        });
        append_durable_event(
            transaction,
            task_id,
            None,
            "attempt.state_changed",
            &payload,
        )
        .await?;
    }
    Ok(())
}
