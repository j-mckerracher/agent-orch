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
