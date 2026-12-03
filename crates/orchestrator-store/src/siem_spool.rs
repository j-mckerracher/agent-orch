//! Per-home SIEM spool: projects session-scoped journal rows into `mcao.siem.event/v1` records,
//! gives each record the next contiguous `seq`, chains it to the previous record's canonical
//! bytes, and holds it until the receiver acknowledges it.
//!
//! Projection fails closed. When a row is refused, the rows before it in the page are committed,
//! the refusal is returned, and nothing at or after that row is spooled, so no record is skipped
//! or reordered. Every later run stops at the same row until it can be projected: a poison row, or
//! a journal row whose task row is missing (`load_contract`), stalls the rows after it. The exporter
//! still delivers the spooled rows before it. There is no quarantine or skip policy. Journal rows
//! outside the released activity scope are walked past without a record.

use orchestrator_core::contract::TaskContract;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::Row;

use crate::audit_batch::canonical_activity;
use crate::audit_envelope::{
    is_activity_row, project_session_activity, ActorType, TrustedContext, WriterFields,
};
use crate::sqlite_events::{journal_rows_after, JournalRow};
use crate::{SqliteStore, StoreError};

/// Journal rows walked per transaction, so a backlog never holds the write lock for long.
const PROJECT_PAGE: i64 = 500;
/// Actor for lifecycle transitions the daemon performs without a user.
const DAEMON_ACTOR_ID: &str = "mcao-daemon";
/// The one journal kind a user performs, attributed to the resolved identity.
const MANUAL_RELEASE_KIND: &str = "cancellation.owner_manually_released";
/// Size of the writability probe's inline payload: fits in a leaf cell (forcing a leaf split when
/// the leaf page is nearly full) without spilling immediately to a single overflow page.
const PROBE_INLINE_BYTES: i64 = 1024;
/// Size of a large writability probe's payload: forces an overflow page allocation as well.
const PROBE_OVERFLOW_BYTES: i64 = 4096;
/// What `siem_disarm` found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SiemDisarm {
    /// The spool was armed before the call. `false` means nothing was changed.
    pub was_armed: bool,
    /// Journal rows past the projection cursor. Always `0` when `was_armed` is `true`, because an
    /// armed spool with unprojected rows is never disarmed.
    pub unexported_rows: u64,
}

/// A projected record awaiting acknowledgement, exactly as it will be exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpooledEvent {
    /// Spool-allocated, contiguous per home, starting at zero.
    pub(crate) seq: i64,
    pub(crate) event_id: String,
    /// Canonical JSON of the projected event. These are the bytes that are chained and signed.
    pub(crate) event_json: Vec<u8>,
}

#[derive(Debug, Clone)]
struct SpoolState {
    projected_through: i64,
    next_seq: i64,
    chain_head: Option<String>,
}

impl SqliteStore {
    /// Projects every journal row after the spool cursor, in journal order, and returns how many
    /// records were appended. A refused row is an error: rows before it stay spooled, and nothing
    /// at or after it is.
    pub(crate) fn siem_project_pending(
        &self,
        context: &TrustedContext,
    ) -> Result<usize, StoreError> {
        let mut appended = 0;
        loop {
            let context = context.clone();
            let (walked, page_appended) =
                self.call(move |pool| async move { project_page(&pool, &context).await })?;
            appended += page_appended;
            if walked == 0 {
                return Ok(appended);
            }
        }
    }

    /// Unacknowledged records in seq order, at most `limit` of them.
    pub(crate) fn siem_unacked(&self, limit: usize) -> Result<Vec<SpooledEvent>, StoreError> {
        let limit = i64::try_from(limit).map_err(|_| StoreError::InvalidEventLimit)?;
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT seq, event_id, event_json FROM siem_spool \
                 WHERE seq > (SELECT acked_seq FROM siem_export_state WHERE id = 1) \
                 ORDER BY seq LIMIT ?",
            )
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.into_iter().map(decode_spooled).collect()
        })
    }

    /// Records the receiver's acknowledgement through `seq` and deletes the records it covers.
    pub(crate) fn siem_ack_through(&self, seq: i64) -> Result<(), StoreError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let moved = sqlx::query(
                "UPDATE siem_export_state SET acked_seq = ? \
                 WHERE id = 1 AND acked_seq < ? AND ? < next_seq",
            )
            .bind(seq)
            .bind(seq)
            .bind(seq)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if moved != 1 {
                return Err(StoreError::SiemSpool(format!(
                    "acknowledgement through {seq} is outside the spool"
                )));
            }
            sqlx::query("DELETE FROM siem_spool WHERE seq <= ?")
                .bind(seq)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Arms the spool: from now on audit rotation refuses to drop journal rows it has not projected.
    pub(crate) fn siem_arm(&self) -> Result<(), StoreError> {
        self.call(|pool| async move {
            sqlx::query("UPDATE siem_export_state SET armed = 1 WHERE id = 1")
                .execute(&pool)
                .await?;
            Ok(())
        })
    }

    /// Proves the spool can append a record and update `siem_export_state` in one transaction,
    /// then reports whether the exporter has armed it. Uses the real `next_seq` append key and
    /// touches `siem_export_state` before reverting both in the same transaction, so an exhausted
    /// page budget fails here just as `project_page` would. Records, cursors and the armed flag
    /// are unchanged, and nothing is sent.
    pub(crate) fn siem_spool_probe(&self) -> Result<bool, StoreError> {
        self.call(|pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let (projected_through, next_seq, chain_head, armed): (i64, i64, Option<String>, i64) =
                sqlx::query_as(
                    "SELECT projected_through, next_seq, chain_head, armed \
                     FROM siem_export_state WHERE id = 1",
                )
                .fetch_one(&mut *transaction)
                .await?;
            // Exercise the exact append key (`next_seq`) and `siem_export_state` update path,
            // including a realistic chain-head value, then restore both before committing so the
            // WAL and page allocator prove capacity for an actual projection commit.
            let probe_chain =
                "sha256:0000000000000000000000000000000000000000000000000000000000000000";
            // Insert an inline-sized row first (triggering a leaf split if the leaf page is near
            // full, which needs two pages) and a page-sized row to prove overflow capacity too.
            sqlx::query(
                "INSERT INTO siem_spool (seq, event_id, event_json) \
                 VALUES (?, 'writability-probe-inline', zeroblob(?))",
            )
            .bind(next_seq)
            .bind(PROBE_INLINE_BYTES)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT INTO siem_spool (seq, event_id, event_json) \
                 VALUES (?, 'writability-probe-overflow', zeroblob(?))",
            )
            .bind(next_seq.saturating_add(1))
            .bind(PROBE_OVERFLOW_BYTES)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "UPDATE siem_export_state \
                 SET projected_through = ?, next_seq = ?, chain_head = ? \
                 WHERE id = 1",
            )
            .bind(projected_through)
            .bind(next_seq.saturating_add(1))
            .bind(probe_chain)
            .execute(&mut *transaction)
            .await?;
            sqlx::query("DELETE FROM siem_spool WHERE seq IN (?, ?)")
                .bind(next_seq)
                .bind(next_seq.saturating_add(1))
                .execute(&mut *transaction)
                .await?;
            sqlx::query(
                "UPDATE siem_export_state \
                 SET projected_through = ?, next_seq = ?, chain_head = ? \
                 WHERE id = 1",
            )
            .bind(projected_through)
            .bind(next_seq)
            .bind(chain_head.as_deref())
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(armed == 1)
        })
    }

    /// Clears the armed flag so audit rotation may drop journal rows again. Records, cursors and the
    /// chain head stay as they are, so arming again later resumes the same chain.
    ///
    /// Journal rows the spool has not projected would be lost to the SIEM once rotation drops them.
    /// While any exist, an armed spool is left armed and the call is refused. There is no override:
    /// drain the journal by running the exporter first. A spool that is already disarmed is never
    /// written.
    pub fn siem_disarm(&self) -> Result<SiemDisarm, StoreError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let (projected_through, armed): (i64, i64) = sqlx::query_as(
                "SELECT projected_through, armed FROM siem_export_state WHERE id = 1",
            )
            .fetch_one(&mut *transaction)
            .await?;
            let unexported_rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM durable_events WHERE sequence > ?")
                    .bind(projected_through)
                    .fetch_one(&mut *transaction)
                    .await?;
            let was_armed = armed == 1;
            if was_armed && unexported_rows > 0 {
                return Err(StoreError::SiemSpool(format!(
                    "{unexported_rows} journal rows are not yet projected to the SIEM spool; \
                     disarming lets audit rotation drop them, so let the exporter project them first"
                )));
            }
            if was_armed {
                sqlx::query("UPDATE siem_export_state SET armed = 0 WHERE id = 1")
                    .execute(&mut *transaction)
                    .await?;
            }
            transaction.commit().await?;
            Ok(SiemDisarm {
                was_armed,
                unexported_rows: unexported_rows.unsigned_abs(),
            })
        })
    }

    /// Whether the exporter has armed the spool. Reads only: nothing is written, so a waiting pass may call it.
    pub(crate) fn siem_armed(&self) -> Result<bool, StoreError> {
        self.call(|pool| async move {
            let (armed,): (i64,) =
                sqlx::query_as("SELECT armed FROM siem_export_state WHERE id = 1")
                    .fetch_one(&pool)
                    .await?;
            Ok(armed == 1)
        })
    }
}

/// Once export is armed, rotation may drop only journal rows the spool has already projected.
pub(crate) async fn refuse_rotation_past_projection(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    through_sequence: i64,
) -> Result<(), StoreError> {
    let (projected_through, armed): (i64, i64) =
        sqlx::query_as("SELECT projected_through, armed FROM siem_export_state WHERE id = 1")
            .fetch_one(&mut **transaction)
            .await?;
    if armed == 1 && through_sequence > projected_through {
        return Err(StoreError::SiemSpool(format!(
            "rotation through {through_sequence} would drop journal rows the SIEM spool has not projected"
        )));
    }
    Ok(())
}

/// One transaction: projects up to `PROJECT_PAGE` journal rows. Returns rows walked and records
/// appended. When a row is refused, the rows before it in the page are committed and the refusal
/// is returned, so progress is kept and the next run stops at the same row again.
async fn project_page(
    pool: &SqlitePool,
    context: &TrustedContext,
) -> Result<(usize, usize), StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    let mut state = load_state(&mut transaction).await?;
    let rows = journal_rows_after(&mut transaction, state.projected_through, PROJECT_PAGE).await?;
    let mut appended = 0;
    let mut refusal = None;
    let mut walked = 0;
    for journal in &rows {
        if is_activity_row(&journal.event) {
            let (event_id, event_json) =
                match project_row(&mut transaction, context, journal, &state).await {
                    Ok(projected) => projected,
                    Err(error) => {
                        refusal = Some(error);
                        break;
                    }
                };
            sqlx::query("INSERT INTO siem_spool (seq, event_id, event_json) VALUES (?, ?, ?)")
                .bind(state.next_seq)
                .bind(event_id.as_str())
                .bind(event_json.as_slice())
                .execute(&mut *transaction)
                .await?;
            state.chain_head = Some(sha256_ref(&event_json));
            state.next_seq += 1;
            appended += 1;
        }
        state.projected_through = journal.event.sequence;
        walked += 1;
    }
    if walked > 0 {
        store_state(&mut transaction, &state).await?;
    }
    transaction.commit().await?;
    match refusal {
        Some(error) => Err(error),
        None => Ok((walked, appended)),
    }
}

async fn project_row(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    context: &TrustedContext,
    journal: &JournalRow,
    state: &SpoolState,
) -> Result<(String, Vec<u8>), StoreError> {
    let sequence = journal.event.sequence;
    let event_id = journal
        .event_id
        .clone()
        .ok_or_else(|| refused(sequence, "journal row has no event_id"))?;
    let ts = journal
        .observed_at
        .clone()
        .ok_or_else(|| refused(sequence, "journal row has no observed_at"))?;
    let seq =
        u64::try_from(state.next_seq).map_err(|_| refused(sequence, "spool seq is negative"))?;
    let (actor_type, actor_id) = actor_for(&journal.event.kind, context);
    let writer = WriterFields {
        event_id: event_id.clone(),
        seq,
        prev_hash: state.chain_head.clone(),
        ts,
        actor_type,
        actor_id,
    };
    let contract = load_contract(transaction, &journal.event.task_id).await?;
    let activity = project_session_activity(&journal.event, &contract, context, &writer)
        .map_err(|error| refused(sequence, error))?;
    let event_json = canonical_activity(&activity).map_err(|error| refused(sequence, error))?;
    Ok((event_id, event_json))
}

async fn load_state(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
) -> Result<SpoolState, StoreError> {
    let row = sqlx::query(
        "SELECT projected_through, next_seq, chain_head FROM siem_export_state WHERE id = 1",
    )
    .fetch_one(&mut **transaction)
    .await?;
    Ok(SpoolState {
        projected_through: row.try_get("projected_through")?,
        next_seq: row.try_get("next_seq")?,
        chain_head: row.try_get("chain_head")?,
    })
}

async fn store_state(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    state: &SpoolState,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE siem_export_state SET projected_through = ?, next_seq = ?, chain_head = ? \
         WHERE id = 1",
    )
    .bind(state.projected_through)
    .bind(state.next_seq)
    .bind(state.chain_head.as_deref())
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn load_contract(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &str,
) -> Result<TaskContract, StoreError> {
    let json: String = sqlx::query_scalar("SELECT contract_json FROM tasks WHERE id = ?")
        .bind(task_id)
        .fetch_one(&mut **transaction)
        .await?;
    Ok(serde_json::from_str(&json)?)
}

/// The journal records no actor, so user-driven rows are attributed by kind: a manual release to
/// the resolved user, and every other lifecycle transition to the daemon.
fn actor_for(kind: &str, context: &TrustedContext) -> (ActorType, String) {
    match (kind, context.identity.as_ref()) {
        (MANUAL_RELEASE_KIND, Some(identity)) => (ActorType::User, identity.user_id.clone()),
        _ => (ActorType::System, DAEMON_ACTOR_ID.to_owned()),
    }
}

fn refused(sequence: i64, reason: impl std::fmt::Display) -> StoreError {
    StoreError::SiemSpool(format!(
        "journal row {sequence} cannot be projected: {reason}"
    ))
}

/// `sha256:<64 lowercase hex>` over the stored canonical bytes: the `prev_hash` of the next record.
fn sha256_ref(event_json: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(event_json))
}

fn decode_spooled(row: SqliteRow) -> Result<SpooledEvent, StoreError> {
    Ok(SpooledEvent {
        seq: row.try_get("seq")?,
        event_id: row.try_get("event_id")?,
        event_json: row.try_get("event_json")?,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::records::Project;
    use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};
    use serde_json::{json, Value};
    use tempfile::TempDir;

    use super::*;
    use crate::audit_canonical::{canonical_members, decode_object};
    use crate::audit_envelope::{AgentRole, IdentitySource, ResolvedIdentity};
    use crate::sqlite_ops::CancellationOwner;
    use crate::Store;

    const HOME_ID: &str = "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6";
    const USER_ID: &str =
        "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
    const POISON_TASK: &str = "task-poison";
    const ACTIVITY_KINDS: [&str; 6] = [
        "session.created",
        "session.state_changed",
        "session.relaunch_requested",
        "cancellation.owner_manually_released",
        "tool.call_started",
        "tool.call_finished",
    ];

    fn context() -> TrustedContext {
        TrustedContext {
            home_id: HOME_ID.into(),
            identity: Some(ResolvedIdentity {
                user_id: USER_ID.into(),
                source: IdentitySource::GithubLogin,
            }),
            timezone: "UTC".into(),
            role: AgentRole::Firstmate,
        }
    }

    fn open(path: &Path) -> SqliteStore {
        SqliteStore::new(path).expect("open spool store")
    }

    fn task_contract(id: &str) -> TaskContract {
        TaskContract {
            id: id.into(),
            project_id: "project-1".into(),
            parent_id: None,
            objective: "record audit lineage".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::LocalReview,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
            title: None,
        }
    }

    fn seed_project(store: &SqliteStore) {
        store
            .register_project(&Project {
                id: "project-1".into(),
                root_path: "/repo".into(),
                settings: json!({}),
            })
            .expect("register project");
    }

    /// Creates `task` with one running session on attempt `{task}-attempt-1`.
    fn seed_running_session(store: &SqliteStore, task: &str, session: &str) {
        let contract = task_contract(task);
        let assignment = TaskAssignment::provisional(
            AssignmentProfile::Standard,
            &contract,
            "1111111111111111111111111111111111111111",
        )
        .expect("provisional standard assignment");
        let attempt = format!("{task}-attempt-1");
        store.create(&contract, &assignment).expect("create task");
        store
            .transition(task, TaskEvent::Admit)
            .expect("admit task");
        store
            .add_attempt(
                task,
                &Attempt {
                    id: attempt.clone(),
                    task_id: task.into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .expect("add attempt");
        store
            .transition(task, TaskEvent::ExecutionStarted)
            .expect("start execution");
        store
            .update_attempt_state(task, &attempt, AttemptState::Running)
            .expect("run attempt");
        store
            .add_session(
                task,
                &Session {
                    id: session.into(),
                    attempt_id: attempt,
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .expect("add session");
        store
            .update_session_state(task, session, SessionState::Running)
            .expect("run session");
    }

    fn set_stored_agent(store: &SqliteStore, task: &str, agent: &str) {
        let (task, agent) = (task.to_owned(), agent.to_owned());
        store
            .call(move |pool| async move {
                sqlx::query(
                    "UPDATE tasks SET contract_json = json_set(contract_json, '$.agent', ?) WHERE id = ?",
                )
                .bind(agent)
                .bind(task)
                .execute(&pool)
                .await?;
                Ok(())
            })
            .expect("set the stored agent");
    }

    fn stored_json(record: &SpooledEvent) -> Value {
        serde_json::from_slice(&record.event_json).expect("stored record is JSON")
    }

    fn session_of(record: &SpooledEvent) -> String {
        stored_json(record)["data"]["session_id"]
            .as_str()
            .expect("session id")
            .to_owned()
    }

    /// Each record carries its contiguous seq and the sha256 of the stored bytes before it.
    fn assert_chain(records: &[SpooledEvent]) {
        for (index, record) in records.iter().enumerate() {
            let event = stored_json(record);
            assert_eq!(record.seq, i64::try_from(index).expect("index fits in i64"));
            assert_eq!(event["lineage"]["seq"], json!(index));
            let expected = match index.checked_sub(1) {
                None => Value::Null,
                Some(previous) => json!(format!(
                    "sha256:{:x}",
                    Sha256::digest(&records[previous].event_json)
                )),
            };
            assert_eq!(
                event["lineage"]["prev_hash"], expected,
                "record {index} links to the stored bytes before it"
            );
        }
    }

    #[test]
    fn every_stored_kind_round_trips_through_the_canonical_form() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store
            .record_tool_call_started("task-a", "session-a", "tool-1", "shell", "ls")
            .expect("start tool call");
        store
            .record_tool_call_finished("task-a", "session-a", "tool-1", true, Some(5))
            .expect("finish tool call");
        store
            .transition("task-a", TaskEvent::ExecutionFailed)
            .expect("fail execution");
        store
            .transition("task-a", TaskEvent::RetryRequested)
            .expect("retry task");
        seed_running_session(&store, "task-b", "session-b");
        let owner = CancellationOwner::new(
            "task-b".into(),
            "task-b-attempt-1".into(),
            "session-b".into(),
            "0123456789abcdef0123456789abcdef".into(),
        )
        .expect("valid cancellation owner");
        store
            .register_cancellation_owner(&owner)
            .expect("register cancellation owner");
        store
            .update_session_state("task-b", "session-b", SessionState::Aborted)
            .expect("abort session");
        store
            .update_attempt_state("task-b", "task-b-attempt-1", AttemptState::Cancelled)
            .expect("cancel attempt");
        store
            .manually_resolve_cancellation_owner(&owner, true, None, "operator release")
            .expect("manually release cancellation owner");

        store
            .siem_project_pending(&context())
            .expect("project every activity row");
        let records = store.siem_unacked(1000).expect("read the spool");
        for record in &records {
            let members = decode_object(&record.event_json).expect("stored record decodes");
            assert_eq!(
                canonical_members(&members),
                record.event_json,
                "record {} is not in canonical form",
                record.seq
            );
        }
        let mut kinds: Vec<String> = records
            .iter()
            .map(|record| {
                stored_json(record)["data"]["event"]
                    .as_str()
                    .expect("event kind")
                    .to_owned()
            })
            .collect();
        kinds.sort();
        kinds.dedup();
        let mut expected: Vec<String> =
            ACTIVITY_KINDS.iter().map(|kind| kind.to_string()).collect();
        expected.sort();
        assert_eq!(kinds, expected);
    }

    #[test]
    fn chain_links_each_record_to_the_bytes_before_it_across_a_restart() {
        let dir = TempDir::new().expect("temporary data directory");
        let database = dir.path().join("store.sqlite");
        let store = open(&database);
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store
            .siem_project_pending(&context())
            .expect("project before the restart");
        let before = store.siem_unacked(1000).expect("read the spool");
        drop(store);

        let reopened = open(&database);
        reopened
            .add_session(
                "task-a",
                &Session {
                    id: "session-b".into(),
                    attempt_id: "task-a-attempt-1".into(),
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .expect("add second session");
        reopened
            .siem_project_pending(&context())
            .expect("project after the restart");
        let records = reopened.siem_unacked(1000).expect("read the spool");
        assert!(records.len() > before.len());
        assert!(records
            .iter()
            .any(|record| session_of(record) == "session-b"));
        assert_chain(&records);
    }

    #[test]
    fn refused_row_is_not_spooled_and_projection_resumes_on_the_chain_head() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        seed_running_session(&store, POISON_TASK, "session-poison");
        set_stored_agent(&store, POISON_TASK, "");
        store
            .add_session(
                "task-a",
                &Session {
                    id: "session-c".into(),
                    attempt_id: "task-a-attempt-1".into(),
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .expect("add third session");
        assert!(matches!(
            store.siem_project_pending(&context()),
            Err(StoreError::SiemSpool(_))
        ));
        let before_refusal = store.siem_unacked(1000).expect("read the spool");
        assert!(!before_refusal.is_empty());
        assert!(before_refusal
            .iter()
            .all(|record| session_of(record) == "session-a"));

        set_stored_agent(&store, POISON_TASK, "codex");
        store
            .siem_project_pending(&context())
            .expect("projection resumes at the refused row");
        let records = store.siem_unacked(1000).expect("read the spool");
        assert!(records.len() > before_refusal.len());
        assert!(records
            .iter()
            .any(|record| session_of(record) == "session-poison"));
        assert!(records
            .iter()
            .any(|record| session_of(record) == "session-c"));
        assert_chain(&records);
    }

    #[test]
    fn spool_probe_fails_on_populated_spool_with_one_spare_page() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        store.siem_arm().expect("arm spool");
        store
            .call(|pool| async move {
                sqlx::query("PRAGMA secure_delete = ON")
                    .execute(&pool)
                    .await?;
                // A migration that rebuilds a table leaves its old pages on the free list, and the
                // probe may reuse them. Compact first so the page count below is the file's real size.
                sqlx::query("VACUUM").execute(&pool).await?;
                for seq in 0..3_i64 {
                    sqlx::query(
                        "INSERT INTO siem_spool (seq, event_id, event_json) \
                         VALUES (?, ?, zeroblob(1100))",
                    )
                    .bind(seq)
                    .bind(format!("seed-event-{seq}"))
                    .execute(&pool)
                    .await?;
                }
                sqlx::query("UPDATE siem_export_state SET next_seq = 3 WHERE id = 1")
                    .execute(&pool)
                    .await?;
                let (page_count,): (i64,) =
                    sqlx::query_as("PRAGMA page_count").fetch_one(&pool).await?;
                let max_pages = page_count + 1;
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "PRAGMA max_page_count = {max_pages}"
                )))
                .execute(&pool)
                .await?;
                Ok::<(), StoreError>(())
            })
            .expect("seed spool and cap max_page_count");

        assert!(
            store.siem_spool_probe().is_err(),
            "probe must fail when populated spool has only one spare page"
        );
    }
}
