//! Per-home SIEM spool: projects activity journal rows into released `mcao.siem.event` records,
//! gives each record the next contiguous `seq`, chains it to the previous record's canonical
//! bytes, and holds it until the receiver acknowledges it. Each record carries the signing key ID
//! configured when it was written, so the exporter can refuse to sign it under a different key.
//!
//! Projection fails closed. When a row is refused, the rows before it in the page are committed,
//! the refusal is returned, and nothing at or after that row is spooled, so no record is skipped
//! or reordered. Every later run stops at the same row until it can be projected: a poison row, or
//! a journal row whose task row is missing (`load_contract`), stalls the rows after it. The exporter
//! still delivers the spooled rows before it. Journal rows outside the released activity scope are
//! walked past without a record.
//!
//! Stalling is the default. When the operator opts in, a refused row is quarantined instead: its
//! journal payload and the refusal reason are copied into `siem_quarantine`, the cursor moves past
//! it, and projection goes on. The receiver never sees a quarantined row, and its spool `seq` and
//! chain stay contiguous, so `siem_quarantine` is the only record that the row was skipped. Audit
//! rotation refuses to drop a quarantined row, so the chain keeps covering its source. Only a
//! refusal of the row's own content is quarantined. A failure of the store itself still stops
//! projection at that row, because the same row may project on the next run.

use orchestrator_core::contract::TaskContract;
use sha2::{Digest, Sha256};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::Row;

use crate::audit_batch::canonical_activity;
use crate::audit_envelope::{
    is_activity_row, project_activity, ActorType, ProjectionError, TrustedContext, WriterFields,
};
use crate::audit_identity::LOCAL_USER;
use crate::sqlite_events::{
    journal_rows_after, JournalRow, FORCE_STOP_PROVED, FORCE_STOP_REQUESTED, FORCE_STOP_UNCONFIRMED,
};
use crate::{SqliteStore, StoreError, TaskDurableEvent};

/// Journal rows walked per transaction, so a backlog never holds the write lock for long.
const PROJECT_PAGE: i64 = 500;
/// Actor for lifecycle transitions the daemon performs without a user.
const DAEMON_ACTOR_ID: &str = "mcao-daemon";
/// A journal kind only a user can perform, attributed to the resolved identity.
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

/// Unacknowledged spool rows whose `signing_key_id` was assumed when an exporter adopted them,
/// because they were spooled before key IDs were recorded. The key ID is the one the exporter held
/// at its first start after the upgrade, not a record of what was configured when the rows were
/// written. A rotation that happened before then is invisible here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssumedKeyRows {
    /// Rows still in the spool that carry an assumed key ID.
    pub count: u64,
    /// Lowest and highest spool `seq` among them.
    pub first_seq: i64,
    pub last_seq: i64,
    /// The key ID they were stamped with.
    pub signing_key_id: String,
}

/// Records read per query while a batch is filled. Reading stops at the byte budget, so the last
/// query loads at most this many records past it.
const SPOOL_READ_PAGE: i64 = 8;

/// A projected record awaiting acknowledgement, exactly as it will be exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpooledEvent {
    /// Spool-allocated, contiguous per home, starting at zero.
    pub(crate) seq: i64,
    pub(crate) event_id: String,
    /// Canonical JSON of the projected event. These are the bytes that are chained and signed.
    pub(crate) event_json: Vec<u8>,
    /// The `signing_key_id` configured when the row was written. Only a row spooled before the key
    /// ID was recorded, and not yet adopted by an exporter, has `None`.
    pub(crate) signing_key_id: Option<String>,
}

/// A journal row the exporter set aside because it cannot be projected.
#[derive(Debug, Clone, PartialEq)]
pub struct QuarantinedEvent {
    pub journal_sequence: i64,
    pub task_id: String,
    pub kind: String,
    pub event_id: Option<String>,
    pub reason: String,
    /// The journal payload, kept so the row survives audit rotation.
    pub payload: serde_json::Value,
    /// RFC 3339 UTC, milliseconds.
    pub quarantined_at: String,
}

/// What one projection pass did. `failure` is set when the pass stopped early. Records and
/// quarantined rows before the stop are committed and counted here. Each quarantined row is handed
/// to the caller's callback once its page commits, so the pass never holds more than one page.
#[derive(Debug, Default)]
pub(crate) struct ProjectionReport {
    pub(crate) appended: usize,
    pub(crate) quarantined: usize,
    pub(crate) failure: Option<StoreError>,
}

/// What projection does with a row it refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OnRefusal {
    Stall,
    Quarantine,
}

/// Why one journal row did not project. Only `Refused` is about the row itself. A fault in the
/// shared spool state (`next_seq`, `chain_head`) is `Store`, because quarantining rows cannot fix it.
enum RowFailure {
    /// `reason` is what quarantine records. `stall` is the error returned when quarantine is off.
    Refused {
        reason: String,
        stall: StoreError,
    },
    Store(StoreError),
}

impl RowFailure {
    fn refused(sequence: i64, reason: impl std::fmt::Display) -> Self {
        let reason = reason.to_string();
        Self::Refused {
            stall: refused(sequence, &reason),
            reason,
        }
    }
}

struct PageOutcome {
    walked: usize,
    appended: usize,
    quarantined: Vec<QuarantinedEvent>,
    failure: Option<StoreError>,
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
        signing_key_id: &str,
    ) -> Result<usize, StoreError> {
        let report = self.project_pending(context, signing_key_id, OnRefusal::Stall, &mut |_| {});
        match report.failure {
            Some(failure) => Err(failure),
            None => Ok(report.appended),
        }
    }

    /// Like `siem_project_pending`, but a row refused for its own content is quarantined and
    /// projection goes on past it, and `on_quarantine` sees each such row after its page commits.
    /// Store failures still stop the pass and are in `failure`.
    pub(crate) fn siem_project_pending_quarantining(
        &self,
        context: &TrustedContext,
        signing_key_id: &str,
        on_quarantine: &mut dyn FnMut(&QuarantinedEvent),
    ) -> ProjectionReport {
        self.project_pending(
            context,
            signing_key_id,
            OnRefusal::Quarantine,
            on_quarantine,
        )
    }

    fn project_pending(
        &self,
        context: &TrustedContext,
        signing_key_id: &str,
        on_refusal: OnRefusal,
        on_quarantine: &mut dyn FnMut(&QuarantinedEvent),
    ) -> ProjectionReport {
        let mut report = ProjectionReport::default();
        loop {
            let context = context.clone();
            let signing_key_id = signing_key_id.to_owned();
            let page = self.call(move |pool| async move {
                project_page(&pool, &context, &signing_key_id, on_refusal).await
            });
            match page {
                Ok(page) => {
                    report.appended += page.appended;
                    report.quarantined += page.quarantined.len();
                    page.quarantined.iter().for_each(&mut *on_quarantine);
                    report.failure = page.failure;
                    if report.failure.is_some() || page.walked == 0 {
                        return report;
                    }
                }
                Err(failure) => {
                    report.failure = Some(failure);
                    return report;
                }
            }
        }
    }

    /// Every quarantined journal row, oldest first.
    pub fn siem_quarantined(&self) -> Result<Vec<QuarantinedEvent>, StoreError> {
        self.call(|pool| async move {
            let rows = sqlx::query(
                "SELECT journal_sequence, task_id, kind, event_id, reason, payload, quarantined_at \
                 FROM siem_quarantine ORDER BY journal_sequence",
            )
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    Ok(QuarantinedEvent {
                        journal_sequence: row.try_get("journal_sequence")?,
                        task_id: row.try_get("task_id")?,
                        kind: row.try_get("kind")?,
                        event_id: row.try_get("event_id")?,
                        reason: row.try_get("reason")?,
                        payload: serde_json::from_str(&row.try_get::<String, _>("payload")?)?,
                        quarantined_at: row.try_get("quarantined_at")?,
                    })
                })
                .collect()
        })
    }

    /// Unacknowledged records in seq order: at most `limit` of them, and at most `max_bytes` of
    /// event JSON in total. The oldest record is returned even when it alone exceeds `max_bytes`,
    /// so the caller can refuse it. Pages are read in order and reading stops at the budget, so a
    /// size-limited batch never loads the records it will not send.
    pub(crate) fn siem_unacked(
        &self,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Vec<SpooledEvent>, StoreError> {
        let limit = i64::try_from(limit).map_err(|_| StoreError::InvalidEventLimit)?;
        self.call(move |pool| async move {
            let mut records = Vec::new();
            let mut bytes = 0_usize;
            let mut remaining = limit;
            let mut after = i64::MIN;
            while remaining > 0 {
                let rows = sqlx::query(
                    "SELECT seq, event_id, event_json, signing_key_id FROM siem_spool \
                     WHERE seq > (SELECT acked_seq FROM siem_export_state WHERE id = 1) \
                     AND seq > ? ORDER BY seq LIMIT ?",
                )
                .bind(after)
                .bind(SPOOL_READ_PAGE.min(remaining))
                .fetch_all(&pool)
                .await?;
                if rows.is_empty() {
                    break;
                }
                for row in rows {
                    let record = decode_spooled(row)?;
                    let size = record.event_json.len();
                    if !records.is_empty() && bytes.saturating_add(size) > max_bytes {
                        return Ok(records);
                    }
                    bytes = bytes.saturating_add(size);
                    after = record.seq;
                    remaining -= 1;
                    records.push(record);
                }
            }
            Ok(records)
        })
    }

    /// Stamps every spool row that has no key ID with `signing_key_id`, marks it as assumed, and
    /// returns how many it stamped. Rows spooled before the key ID was recorded cannot say which
    /// key was configured when they were written, so the exporter adopts them under the key it
    /// starts with, and `siem_assumed_key_rows` keeps that visible. A row that already has a key ID
    /// is never changed.
    pub(crate) fn siem_adopt_unstamped(&self, signing_key_id: &str) -> Result<u64, StoreError> {
        let signing_key_id = signing_key_id.to_owned();
        self.call(move |pool| async move {
            let adopted = sqlx::query(
                "UPDATE siem_spool SET signing_key_id = ?, signing_key_assumed = 1 \
                 WHERE signing_key_id IS NULL",
            )
            .bind(signing_key_id)
            .execute(&pool)
            .await?
            .rows_affected();
            Ok(adopted)
        })
    }

    /// The unacknowledged rows whose key ID was assumed at adoption, or `None` when there are none.
    pub fn siem_assumed_key_rows(&self) -> Result<Option<AssumedKeyRows>, StoreError> {
        self.call(|pool| async move {
            let row = sqlx::query(
                "SELECT COUNT(*) AS count, MIN(seq) AS first_seq, MAX(seq) AS last_seq, \
                 MIN(signing_key_id) AS signing_key_id \
                 FROM siem_spool WHERE signing_key_assumed = 1",
            )
            .fetch_one(&pool)
            .await?;
            let count: i64 = row.try_get("count")?;
            let (Some(first_seq), Some(last_seq), Some(signing_key_id)) = (
                row.try_get::<Option<i64>, _>("first_seq")?,
                row.try_get::<Option<i64>, _>("last_seq")?,
                row.try_get::<Option<String>, _>("signing_key_id")?,
            ) else {
                return Ok(None);
            };
            Ok(Some(AssumedKeyRows {
                count: u64::try_from(count).unwrap_or_default(),
                first_seq,
                last_seq,
                signing_key_id,
            }))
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
/// Rotation never drops a quarantined row: the hash chain over `durable_events` is the only thing
/// that detects an edit to it, and the `siem_quarantine` copy is outside that chain.
pub(crate) async fn refuse_rotation_past_projection(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    through_sequence: i64,
) -> Result<(), StoreError> {
    let quarantined: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(journal_sequence) FROM siem_quarantine WHERE journal_sequence <= ?",
    )
    .bind(through_sequence)
    .fetch_one(&mut **transaction)
    .await?;
    if let Some(sequence) = quarantined {
        return Err(StoreError::SiemSpool(format!(
            "rotation through {through_sequence} would drop quarantined journal row {sequence}"
        )));
    }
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

/// One transaction: projects up to `PROJECT_PAGE` journal rows, unless the spool's newest record
/// carries another key ID (see `spool_tail_has_another_key_id`), in which case it projects none and
/// walks none. When a row is refused and the
/// policy is `Stall`, or the store fails on it, the rows before it in the page are committed and
/// the failure is returned in the outcome, so progress is kept and the next run stops at the same
/// row again. Under `Quarantine`, a row refused for its own content is copied into
/// `siem_quarantine` and the walk continues past it.
async fn project_page(
    pool: &SqlitePool,
    context: &TrustedContext,
    signing_key_id: &str,
    on_refusal: OnRefusal,
) -> Result<PageOutcome, StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    if spool_tail_has_another_key_id(&mut transaction, signing_key_id).await? {
        return Ok(PageOutcome {
            walked: 0,
            appended: 0,
            quarantined: Vec::new(),
            failure: None,
        });
    }
    let mut state = load_state(&mut transaction).await?;
    let rows = journal_rows_after(&mut transaction, state.projected_through, PROJECT_PAGE).await?;
    let mut outcome = PageOutcome {
        walked: 0,
        appended: 0,
        quarantined: Vec::new(),
        failure: None,
    };
    for journal in &rows {
        if is_activity_row(&journal.event) {
            match project_row(&mut transaction, context, journal, &state).await {
                Ok((event_id, event_json)) => {
                    sqlx::query(
                        "INSERT INTO siem_spool (seq, event_id, event_json, signing_key_id) \
                         VALUES (?, ?, ?, ?)",
                    )
                    .bind(state.next_seq)
                    .bind(event_id.as_str())
                    .bind(event_json.as_slice())
                    .bind(signing_key_id)
                    .execute(&mut *transaction)
                    .await?;
                    state.chain_head = Some(sha256_ref(&event_json));
                    state.next_seq += 1;
                    outcome.appended += 1;
                }
                Err(RowFailure::Refused { reason, .. }) if on_refusal == OnRefusal::Quarantine => {
                    outcome
                        .quarantined
                        .push(quarantine_row(&mut transaction, journal, reason).await?);
                }
                Err(RowFailure::Refused { stall, .. }) => {
                    outcome.failure = Some(stall);
                    break;
                }
                Err(RowFailure::Store(error)) => {
                    outcome.failure = Some(error);
                    break;
                }
            }
        }
        state.projected_through = journal.event.sequence;
        outcome.walked += 1;
    }
    if outcome.walked > 0 {
        store_state(&mut transaction, &state).await?;
    }
    transaction.commit().await?;
    Ok(outcome)
}

/// Whether the newest unacknowledged record was written under a key ID other than
/// `signing_key_id`. Projecting behind it would start a second run of the current key ID after a run
/// of another one, so after a rotation back and forth the spool could hold `[old, new, old]`, and
/// each restart would drain one more run and stop at the next. Projection waits instead until the
/// spool is empty or its tail carries the key ID in force, and the journal rows stay unprojected,
/// so the armed spool still stops audit rotation from dropping them.
async fn spool_tail_has_another_key_id(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    signing_key_id: &str,
) -> Result<bool, StoreError> {
    let tail = sqlx::query("SELECT signing_key_id FROM siem_spool ORDER BY seq DESC LIMIT 1")
        .fetch_optional(&mut **transaction)
        .await?;
    let Some(tail) = tail else {
        return Ok(false);
    };
    let tail_key_id: Option<String> = tail.try_get("signing_key_id")?;
    Ok(tail_key_id.as_deref() != Some(signing_key_id))
}

async fn quarantine_row(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    journal: &JournalRow,
    reason: String,
) -> Result<QuarantinedEvent, StoreError> {
    let quarantined = QuarantinedEvent {
        journal_sequence: journal.event.sequence,
        task_id: journal.event.task_id.clone(),
        kind: journal.event.kind.clone(),
        event_id: journal.event_id.clone(),
        reason,
        payload: journal.event.payload.clone(),
        quarantined_at: crate::instant::observed_now(),
    };
    sqlx::query(
        "INSERT INTO siem_quarantine \
         (journal_sequence, task_id, kind, event_id, reason, payload, quarantined_at) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(quarantined.journal_sequence)
    .bind(quarantined.task_id.as_str())
    .bind(quarantined.kind.as_str())
    .bind(quarantined.event_id.as_deref())
    .bind(quarantined.reason.as_str())
    .bind(serde_json::to_string(&quarantined.payload)?)
    .bind(quarantined.quarantined_at.as_str())
    .execute(&mut **transaction)
    .await?;
    Ok(quarantined)
}

async fn project_row(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    context: &TrustedContext,
    journal: &JournalRow,
    state: &SpoolState,
) -> Result<(String, Vec<u8>), RowFailure> {
    let sequence = journal.event.sequence;
    let refuse = |reason: &str| RowFailure::refused(sequence, reason);
    let event_id = journal
        .event_id
        .clone()
        .ok_or_else(|| refuse("journal row has no event_id"))?;
    let ts = journal
        .observed_at
        .clone()
        .ok_or_else(|| refuse("journal row has no observed_at"))?;
    let seq = u64::try_from(state.next_seq).map_err(|_| refuse("spool seq is negative"))?;
    let (actor_type, actor_id) = actor_for(&journal.event, context);
    let writer = WriterFields {
        event_id: event_id.clone(),
        seq,
        prev_hash: state.chain_head.clone(),
        ts,
        actor_type,
        actor_id,
    };
    let contract = load_contract(transaction, &journal.event.task_id).await?;
    let activity =
        project_activity(&journal.event, &contract, context, &writer).map_err(|error| {
            match error {
                // The shared spool state is inconsistent, not this row, so skipping it would not repair it.
                ProjectionError::InvalidPrevHash(_) => RowFailure::Store(refused(sequence, error)),
                other => RowFailure::refused(sequence, other),
            }
        })?;
    let event_json =
        canonical_activity(&activity).map_err(|error| RowFailure::refused(sequence, error))?;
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
) -> Result<TaskContract, RowFailure> {
    let json: Option<String> = sqlx::query_scalar("SELECT contract_json FROM tasks WHERE id = ?")
        .bind(task_id)
        .fetch_optional(&mut **transaction)
        .await
        .map_err(|error| RowFailure::Store(error.into()))?;
    let json = json.ok_or_else(|| RowFailure::Refused {
        reason: "task row is missing".to_owned(),
        stall: sqlx::Error::RowNotFound.into(),
    })?;
    serde_json::from_str(&json).map_err(|error| RowFailure::Refused {
        reason: "stored task contract is unreadable".to_owned(),
        stall: error.into(),
    })
}

/// The actor a journal row names, when the envelope can carry it.
enum JournaledActor {
    /// The daemon's local account, the only user its approval policy admits.
    LocalAccount,
    /// The agent that requested an approval.
    Agent(String),
}

/// Approval kinds a local-account actor decided. The daemon files requests and supersessions under the
/// same local policy, and the journal does not record who initiated them, so they are not attributed to
/// the local account.
const LOCAL_DECISION_KINDS: [&str; 3] =
    ["approval.approved", "approval.rejected", "approval.refused"];

/// Reads the actor an approval row records. A decision or request carries `event.by` as `{kind, id}`.
/// A refusal carries its raw actor id in `by` and that actor's kind in `actor_kind`. A refusal written
/// before the kind was recorded names no actor. An agent whose id is the local account's name is not
/// attributed either, so that name never reaches the envelope.
fn journaled_actor(row: &TaskDurableEvent) -> Option<JournaledActor> {
    if !row.kind.starts_with("approval.") {
        return None;
    }
    let (kind, id) = match row.payload.pointer("/event/by") {
        Some(by) => (by.get("kind")?.as_str()?, by.get("id")?.as_str()?),
        None => (
            row.payload.get("actor_kind")?.as_str()?,
            row.payload.get("by")?.as_str()?,
        ),
    };
    match kind {
        "user" if id == LOCAL_USER && LOCAL_DECISION_KINDS.contains(&row.kind.as_str()) => {
            Some(JournaledActor::LocalAccount)
        }
        "agent" if !id.is_empty() && id != LOCAL_USER => Some(JournaledActor::Agent(id.to_owned())),
        _ => None,
    }
}

/// Local-account decisions and user-only requests carry the home's trusted pseudonym.
/// Daemon activity and agent requests keep their respective actors.
fn actor_for(row: &TaskDurableEvent, context: &TrustedContext) -> (ActorType, String) {
    match (
        row.kind.as_str(),
        journaled_actor(row),
        context.identity.as_ref(),
    ) {
        (
            MANUAL_RELEASE_KIND | FORCE_STOP_REQUESTED | FORCE_STOP_PROVED | FORCE_STOP_UNCONFIRMED,
            _,
            Some(identity),
        )
        | (_, Some(JournaledActor::LocalAccount), Some(identity)) => {
            (ActorType::User, identity.user_id.clone())
        }
        (_, Some(JournaledActor::Agent(agent)), _) => (ActorType::Agent, agent),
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
        signing_key_id: row.try_get("signing_key_id")?,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use orchestrator_core::approval::{
        Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
    };
    use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
    use orchestrator_core::authorization::ActionKind;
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
    use crate::sqlite_events::append_durable_event;
    use crate::sqlite_ops::CancellationOwner;
    use crate::Store;

    const HOME_ID: &str = "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6";
    const USER_ID: &str =
        "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
    const POISON_TASK: &str = "task-poison";
    const KEY_ID: &str = "ed25519-test-1";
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
            cloud_overflow: None,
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

    /// Journals `count` rows of a kind no projection maps, alternating between a task-only row and
    /// a row that names `session`.
    fn journal_unknown_kinds(store: &SqliteStore, task: &str, session: &str, count: usize) {
        use crate::sqlite_events::append_durable_event;

        let (task, session) = (task.to_owned(), session.to_owned());
        store
            .call(move |pool| async move {
                let mut transaction = pool.begin().await?;
                for index in 0..count {
                    let named = (index % 2 == 1).then_some(session.as_str());
                    let kind = if named.is_some() {
                        "future.session_scoped"
                    } else {
                        "future.task_scoped"
                    };
                    append_durable_event(&mut transaction, &task, named, kind, &json!({})).await?;
                }
                transaction.commit().await?;
                Ok(())
            })
            .expect("journal unknown kinds");
    }

    /// Journal kinds outside the released activity scope are walked past: never projected, never
    /// quarantined, never a stall. A run of them longer than one projection page does not hold back
    /// the activity after it (DPES-739).
    #[test]
    fn unknown_journal_kinds_are_walked_past_across_pages_without_stalling_the_spool() {
        use crate::audit_envelope::is_activity_row;

        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        journal_unknown_kinds(&store, "task-a", "session-a", PROJECT_PAGE as usize + 1);
        store
            .record_tool_call_started("task-a", "session-a", "tool-1", "shell", "ls")
            .expect("start tool call");
        let expected = store
            .task_events_after("task-a", 0, 1000)
            .expect("read the journal")
            .iter()
            .filter(|event| is_activity_row(event))
            .count();

        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project past the unknown kinds");

        assert_eq!(
            store
                .siem_unacked(1000, usize::MAX)
                .expect("read the spool")
                .len(),
            expected
        );
        assert!(store
            .siem_quarantined()
            .expect("read quarantine")
            .is_empty());
    }

    /// A hold released on an approval journals a task row the spool walks past, and the activity
    /// around it still projects. The release is a kind the export does not map (DPES-739).
    #[test]
    fn a_released_approval_hold_is_walked_past_and_the_activity_around_it_still_projects() {
        use crate::audit_envelope::is_activity_row;

        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store
            .call(move |pool| async move {
                sqlx::query(
                    "INSERT INTO approvals (id, task_id, action, status, granted_by) \
                     VALUES ('approval-hold-a', 'task-a', '{}', 'requested', NULL)",
                )
                .execute(&pool)
                .await?;
                sqlx::query(
                    "INSERT INTO decision_holds \
                     (id, subject_kind, subject_id, until_date, until_ms, set_by) \
                     VALUES ('hold-a', 'approval', 'task-a', '1970-01-01', 86399999, 'user')",
                )
                .execute(&pool)
                .await?;
                Ok(())
            })
            .expect("insert the hold");
        store
            .release_decision_hold("hold-a")
            .expect("release the hold");
        store
            .record_tool_call_started("task-a", "session-a", "tool-1", "shell", "ls")
            .expect("start tool call");
        let journal = store
            .task_events_after("task-a", 0, 1000)
            .expect("read the journal");
        assert_eq!(
            journal
                .iter()
                .filter(|event| event.kind == "decision_hold.released")
                .count(),
            1
        );
        let expected = journal
            .iter()
            .filter(|event| is_activity_row(event))
            .count();

        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project around the hold");

        assert_eq!(
            store
                .siem_unacked(1000, usize::MAX)
                .expect("read the spool")
                .len(),
            expected
        );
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
            .siem_project_pending(&context(), KEY_ID)
            .expect("project every activity row");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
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
            .siem_project_pending(&context(), KEY_ID)
            .expect("project before the restart");
        let before = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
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
            .siem_project_pending(&context(), KEY_ID)
            .expect("project after the restart");
        let records = reopened
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert!(records.len() > before.len());
        assert!(records
            .iter()
            .any(|record| session_of(record) == "session-b"));
        assert_chain(&records);
    }

    #[test]
    fn each_row_is_stamped_with_the_key_id_in_force_when_it_was_written() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store
            .siem_project_pending(&context(), "ed25519-old")
            .expect("project under the old key");
        let old = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert!(!old.is_empty());
        assert!(old
            .iter()
            .all(|record| record.signing_key_id.as_deref() == Some("ed25519-old")));
        store
            .siem_ack_through(old.last().expect("old records").seq)
            .expect("acknowledge the old records");
        store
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
        store
            .siem_project_pending(&context(), "ed25519-new")
            .expect("project under the new key");

        let new = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert!(!new.is_empty());
        assert!(new
            .iter()
            .all(|record| record.signing_key_id.as_deref() == Some("ed25519-new")));
    }

    #[test]
    fn rows_are_not_spooled_behind_a_record_written_under_another_key_id() {
        for quarantining in [false, true] {
            let dir = TempDir::new().expect("temporary data directory");
            let store = open(&dir.path().join("store.sqlite"));
            seed_project(&store);
            seed_running_session(&store, "task-a", "session-a");
            store
                .siem_project_pending(&context(), "ed25519-old")
                .expect("project under the old key");
            let old = store
                .siem_unacked(1000, usize::MAX)
                .expect("read the spool")
                .len();
            assert!(old > 0);
            store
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

            let held = if quarantining {
                let report =
                    store.siem_project_pending_quarantining(&context(), "ed25519-new", &mut |_| {});
                assert!(report.failure.is_none());
                report.appended
            } else {
                store
                    .siem_project_pending(&context(), "ed25519-new")
                    .expect("waiting is not a refusal")
            };
            assert_eq!(held, 0, "quarantining: {quarantining}");
            assert_eq!(
                store
                    .siem_unacked(1000, usize::MAX)
                    .expect("read the spool")
                    .len(),
                old
            );

            let resumed = if quarantining {
                store
                    .siem_project_pending_quarantining(&context(), "ed25519-old", &mut |_| {})
                    .appended
            } else {
                store
                    .siem_project_pending(&context(), "ed25519-old")
                    .expect("project under the old key again")
            };
            assert!(resumed > 0, "quarantining: {quarantining}");

            let records = store
                .siem_unacked(1000, usize::MAX)
                .expect("read the spool");
            assert!(records
                .iter()
                .all(|record| record.signing_key_id.as_deref() == Some("ed25519-old")));
            let drained = records.last().expect("records remain").seq;
            store.siem_ack_through(drained).expect("acknowledge all");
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
            assert!(
                store
                    .siem_project_pending(&context(), "ed25519-new")
                    .expect("an empty spool takes the new key ID")
                    > 0
            );
        }
    }

    #[test]
    fn adopting_unstamped_rows_stamps_only_the_rows_that_have_no_key_id() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store
            .siem_project_pending(&context(), "ed25519-old")
            .expect("project under the old key");
        let spooled = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool")
            .len();
        assert!(spooled >= 2);
        store
            .call(|pool| async move {
                sqlx::query("UPDATE siem_spool SET signing_key_id = NULL WHERE seq = 0")
                    .execute(&pool)
                    .await?;
                Ok::<(), StoreError>(())
            })
            .expect("clear the first stamp, as a row spooled before the migration has none");

        assert_eq!(
            store.siem_assumed_key_rows().expect("read assumed rows"),
            None,
            "rows stamped when they were written are never assumed"
        );
        assert_eq!(store.siem_adopt_unstamped("ed25519-new").expect("adopt"), 1);
        assert_eq!(
            store.siem_assumed_key_rows().expect("read assumed rows"),
            Some(AssumedKeyRows {
                count: 1,
                first_seq: 0,
                last_seq: 0,
                signing_key_id: "ed25519-new".into(),
            }),
            "the adopted row stays marked as assumed, with its range and key"
        );
        assert_eq!(
            store.siem_adopt_unstamped("ed25519-new").expect("repeat"),
            0
        );

        let stamps: Vec<Option<String>> = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool")
            .into_iter()
            .map(|record| record.signing_key_id)
            .collect();
        assert_eq!(stamps[0].as_deref(), Some("ed25519-new"));
        assert!(stamps[1..]
            .iter()
            .all(|stamp| stamp.as_deref() == Some("ed25519-old")));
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
            store.siem_project_pending(&context(), KEY_ID),
            Err(StoreError::SiemSpool(_))
        ));
        let before_refusal = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert!(!before_refusal.is_empty());
        assert!(before_refusal
            .iter()
            .all(|record| session_of(record) == "session-a"));

        set_stored_agent(&store, POISON_TASK, "codex");
        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("projection resumes at the refused row");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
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
    fn quarantining_projection_sets_a_refused_row_aside_and_keeps_the_chain_contiguous() {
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

        let mut reported = Vec::new();
        let report = store.siem_project_pending_quarantining(&context(), KEY_ID, &mut |row| {
            reported.push(row.clone())
        });

        assert!(report.failure.is_none());
        assert!(!reported.is_empty());
        assert_eq!(report.quarantined, reported.len());
        assert!(reported.iter().all(|row| row.task_id == POISON_TASK));
        assert_eq!(store.siem_quarantined().expect("read quarantine"), reported);
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert_eq!(records.len(), report.appended);
        assert!(records
            .iter()
            .all(|record| session_of(record) != "session-poison"));
        assert!(records
            .iter()
            .any(|record| session_of(record) == "session-c"));
        assert_chain(&records);
        assert_eq!(
            store
                .siem_project_pending_quarantining(&context(), KEY_ID, &mut |_| {})
                .quarantined,
            0,
            "a quarantined row is walked past once and never reprojected"
        );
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

    #[test]
    fn unacked_read_stops_at_the_byte_budget_and_always_returns_the_oldest() {
        const MIB: usize = 1_048_576;
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        store
            .call(|pool| async move {
                for seq in 0..5_i64 {
                    sqlx::query(
                        "INSERT INTO siem_spool (seq, event_id, event_json) \
                         VALUES (?, ?, zeroblob(?))",
                    )
                    .bind(seq)
                    .bind(format!("event-{seq}"))
                    .bind(1_048_576_i64)
                    .execute(&pool)
                    .await?;
                }
                sqlx::query("UPDATE siem_export_state SET next_seq = 5 WHERE id = 1")
                    .execute(&pool)
                    .await?;
                Ok::<(), StoreError>(())
            })
            .expect("seed the spool");
        let seqs = |records: Vec<SpooledEvent>| -> Vec<i64> {
            records.iter().map(|record| record.seq).collect()
        };
        let read = |limit: usize, max_bytes: usize| {
            seqs(
                store
                    .siem_unacked(limit, max_bytes)
                    .expect("read the spool"),
            )
        };
        assert_eq!(read(1000, 3 * MIB), vec![0, 1, 2]);
        assert_eq!(read(1000, 3 * MIB - 1), vec![0, 1]);
        assert_eq!(read(1000, 0), vec![0]);
        assert_eq!(read(2, usize::MAX), vec![0, 1]);
    }

    #[test]
    fn approval_decisions_spool_as_task_scoped_events_under_the_requester_identity() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        let action = ApprovalAction::new(
            ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
            ParameterDigest::from_sha256([7; 32]),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "task-a",
        )
        .expect("valid delivery action");
        let allowlist =
            ApproverAllowlist::new(LOCAL_USER, ["reviewer-1"]).expect("approver allowlist");
        store
            .request_approval(
                "approval-1",
                &action,
                &Actor::Agent("agent-1".into()),
                &allowlist,
            )
            .expect("request approval");
        store
            .approve_approval("approval-1", &Actor::User(LOCAL_USER.into()), &allowlist)
            .expect("approve");
        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project the approval rows");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert_chain(&records);
        let decisions: Vec<Value> = records
            .iter()
            .map(stored_json)
            .filter(|event| {
                event["data"]["event"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("approval."))
            })
            .collect();
        assert_eq!(decisions.len(), 2);
        for decision in &decisions {
            assert_eq!(decision["schema"], "mcao.siem.event/v2");
            assert_eq!(decision["data"]["scope"], "task");
            assert_eq!(decision["data"]["task_id"], "task-a");
            assert!(decision["data"].get("session_id").is_none());
            assert_eq!(decision["data"]["user"]["id"], USER_ID);
            assert!(
                !decision.to_string().contains(LOCAL_USER),
                "the local account's raw name reached the envelope: {decision}"
            );
        }
        let actor_of = |kind: &str| {
            decisions
                .iter()
                .find(|decision| decision["data"]["event"].as_str() == Some(kind))
                .map(|decision| decision["data"]["actor"].clone())
                .expect("decision of this kind is spooled")
        };
        assert_eq!(
            actor_of("approval.requested"),
            json!({"type": "agent", "id": "agent-1"})
        );
        assert_eq!(
            actor_of("approval.approved"),
            json!({"type": "user", "id": USER_ID})
        );
    }

    #[test]
    fn force_stop_events_spool_under_the_trusted_user_identity() {
        use orchestrator_core::force_stop::{ForceStopProof, UnconfirmedReason};

        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        store.append_force_stop_requested("task-a").unwrap();
        store
            .append_force_stop_outcome("task-a", &ForceStopProof::CloudCancelled)
            .unwrap();
        store
            .append_force_stop_outcome(
                "task-a",
                &ForceStopProof::unconfirmed(UnconfirmedReason::OwnerNotLive, None),
            )
            .unwrap();

        store.siem_project_pending(&context(), KEY_ID).unwrap();
        let records = store.siem_unacked(1000, usize::MAX).unwrap();
        assert_chain(&records);
        let events: Vec<_> = records
            .iter()
            .map(stored_json)
            .map(|record| record["data"].clone())
            .filter(|event| {
                event["event"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("task.force_stop_"))
            })
            .collect();
        assert_eq!(events.len(), 3);
        for event in events {
            assert_eq!(event["task_id"], "task-a");
            assert_eq!(event["actor"], json!({"type": "user", "id": USER_ID}));
        }
    }

    fn delivery_approval(kind: ActionKind, digest: u8) -> ApprovalAction {
        ApprovalAction::new(
            ApprovalActionKind::Delivery(kind),
            ParameterDigest::from_sha256([digest; 32]),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "task-a",
        )
        .expect("valid delivery action")
    }

    #[test]
    fn a_refusal_journaled_without_an_actor_kind_is_recorded_by_the_daemon() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        // The shape a refusal had before its actor kind was journaled: the raw id and no kind.
        store
            .call(|pool| async move {
                let mut transaction = pool.begin().await?;
                append_durable_event(
                    &mut transaction,
                    "task-a",
                    None,
                    "approval.refused",
                    &json!({
                        "approval_id": "approval-1",
                        "action_kind": "delivery",
                        "by": LOCAL_USER,
                        "reason": "agent_cannot_decide",
                    }),
                )
                .await?;
                transaction.commit().await?;
                Ok::<(), StoreError>(())
            })
            .expect("journal the refusal");
        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project the refusal");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert_chain(&records);
        let refusal = records
            .iter()
            .map(stored_json)
            .find(|event| event["data"]["event"] == "approval.refused")
            .expect("refusal is spooled");
        assert_eq!(
            refusal["data"]["actor"],
            json!({"type": "system", "id": DAEMON_ACTOR_ID})
        );
        assert!(
            !refusal.to_string().contains(LOCAL_USER),
            "the local account's raw name reached the envelope: {refusal}"
        );
    }

    #[test]
    fn a_refused_agent_named_like_the_local_account_is_not_exported_under_that_name() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        let allowlist =
            ApproverAllowlist::new(LOCAL_USER, ["reviewer-1"]).expect("approver allowlist");
        let colliding_agent = Actor::Agent(LOCAL_USER.into());
        store
            .request_approval(
                "approval-1",
                &delivery_approval(ActionKind::LocalReviewMerge, 7),
                &colliding_agent,
                &allowlist,
            )
            .expect("agent named like local account requests approval");
        store
            .request_approval(
                "approval-2",
                &delivery_approval(ActionKind::LocalReviewMerge, 8),
                &colliding_agent,
                &allowlist,
            )
            .expect("agent named like local account supersedes approval");
        assert!(store
            .approve_approval("approval-2", &colliding_agent, &allowlist)
            .is_err());
        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project the colliding-agent events");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert_chain(&records);
        let daemon = json!({"type": "system", "id": DAEMON_ACTOR_ID});
        let approval_events: Vec<Value> = records
            .iter()
            .map(stored_json)
            .filter(|event| {
                event["data"]["event"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("approval."))
            })
            .collect();
        for kind in ["approval.requested", "approval.superseded", "approval.refused"] {
            let matching: Vec<&Value> = approval_events
                .iter()
                .filter(|event| event["data"]["event"].as_str() == Some(kind))
                .collect();
            assert!(!matching.is_empty(), "expected at least one {kind} event");
            for event in matching {
                assert_eq!(event["data"]["actor"], daemon, "wrong actor for {kind}");
                assert!(
                    !event.to_string().contains(LOCAL_USER),
                    "the local account's raw name reached the envelope: {event}"
                );
            }
        }
    }

    #[test]
    fn requests_and_supersessions_under_the_local_policy_are_recorded_by_the_daemon() {
        let dir = TempDir::new().expect("temporary data directory");
        let store = open(&dir.path().join("store.sqlite"));
        seed_project(&store);
        seed_running_session(&store, "task-a", "session-a");
        let allowlist =
            ApproverAllowlist::new(LOCAL_USER, ["reviewer-1"]).expect("approver allowlist");
        let local_user = Actor::User(LOCAL_USER.into());
        // The daemon files these requests under the local policy in its background passes. The second
        // request is for another action on the same task, so it supersedes the first.
        store
            .request_approval(
                "approval-1",
                &delivery_approval(ActionKind::LocalReviewMerge, 7),
                &local_user,
                &allowlist,
            )
            .expect("request the first approval");
        store
            .request_approval(
                "approval-2",
                &delivery_approval(ActionKind::LocalReviewMerge, 9),
                &local_user,
                &allowlist,
            )
            .expect("request the replacement approval");
        store
            .approve_approval("approval-2", &local_user, &allowlist)
            .expect("local user approves the replacement");
        assert!(store
            .reject_approval("approval-1", &local_user, &allowlist)
            .is_err());
        store
            .request_approval(
                "approval-3",
                &delivery_approval(ActionKind::LocalReviewMerge, 10),
                &local_user,
                &allowlist,
            )
            .expect("request a pending approval to reject");
        store
            .reject_approval("approval-3", &local_user, &allowlist)
            .expect("local user rejects the pending approval");
        store
            .siem_project_pending(&context(), KEY_ID)
            .expect("project the approval rows");
        let records = store
            .siem_unacked(1000, usize::MAX)
            .expect("read the spool");
        assert_chain(&records);
        let decisions: Vec<Value> = records
            .iter()
            .map(stored_json)
            .filter(|event| {
                event["data"]["event"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("approval."))
            })
            .collect();
        let actors_of = |kind: &str| -> Vec<Value> {
            decisions
                .iter()
                .filter(|event| event["data"]["event"].as_str() == Some(kind))
                .map(|event| event["data"]["actor"].clone())
                .collect()
        };
        let daemon = json!({"type": "system", "id": DAEMON_ACTOR_ID});
        let user = json!({"type": "user", "id": USER_ID});
        assert_eq!(
            actors_of("approval.requested"),
            vec![daemon.clone(), daemon.clone(), daemon.clone()]
        );
        assert_eq!(
            actors_of("approval.superseded"),
            vec![daemon.clone(), daemon]
        );
        assert_eq!(actors_of("approval.approved"), vec![user.clone()]);
        assert_eq!(actors_of("approval.rejected"), vec![user.clone()]);
        assert_eq!(actors_of("approval.refused"), vec![user]);
        for decision in &decisions {
            assert_eq!(decision["data"]["user"]["id"], USER_ID);
            assert!(
                !decision.to_string().contains(LOCAL_USER),
                "the local account's raw name reached the envelope: {decision}"
            );
        }
    }
}
