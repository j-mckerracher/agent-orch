//! Metadata-only task timeline projected from the durable journal (DPES-749).
//!
//! Auditors reconstruct one task's execution step by step without re-running anything and
//! without exporting prompts, command text, or tool output. Only allowlisted metadata keys
//! appear in [`TimelineEntry::detail`], and only as scalars. A string must be an identifier
//! (see `is_identifier`): the journal keeps `tool_name` as text, redacted only for credentials,
//! so prose must not reach the timeline through it. `reason` survives only as a closed code for
//! its kind (see `closed_reason_codes`). Unknown event kinds are preserved with an empty `detail`
//! map rather than refused.

use orchestrator_core::execution_guard;
use orchestrator_core::force_stop::UnconfirmedReason;
use serde_json::{Map, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;

use crate::{SqliteStore, StoreError};

/// Largest page of journal rows read per query. Matches `MAX_EVENT_PAGE` in `sqlite_events.rs`.
const MAX_PAGE_SIZE: usize = 1024;

/// Longest tool name a detail value may hold. The daemon bounds tool names to this length
/// (`NAME_CHARS` in `activity.rs`).
const MAX_NAME_CHARS: usize = 64;

/// Longest id a detail value may hold. An approval id is `review-approval-` and 64 hex digits, 80
/// characters. A verification run id is `{attempt_id}-verification-{ms}`, and an attempt id starts
/// with its task id, so a 128-character task id (the MCP limit) gives 165 characters.
const MAX_ID_CHARS: usize = 256;

/// Allowlisted metadata keys copied from `durable_events.payload` for known event kinds.
/// Every key here is also in `audit_sanitize::KEPT_KEYS`. `command_summary` is intentionally
/// excluded because it carries command text. `reason` is filtered by [`keeps_value`].
const DETAIL_PAYLOAD_KEYS: &[&str] = &[
    "state",
    "attempt_id",
    "approval_id",
    "action_kind",
    "outcome",
    "reason",
    "tool_name",
    "success",
    "duration_ms",
];

/// Closed refusal codes that DPES-742 writes on `approval.refused`. Keep in sync with that writer.
const REFUSAL_CODES: &[&str] = &[
    "unauthorized_actor",
    "unauthorized_policy_change",
    "agent_cannot_decide",
    "illegal_transition",
];

/// Reads one page of a task's journal rows, each joined to the delivery step it names through
/// `payload.step_id`. It repeats the join in `task_events_after` because every page must run on
/// the same connection inside one read transaction, and `task_events_after` takes its own.
const PAGE_SQL: &str = "SELECT e.sequence, e.session_id, e.kind, e.payload, e.created_at, \
    d.approval_id, d.verification_run_id, d.candidate_sha \
    FROM durable_events e \
    LEFT JOIN delivery_steps d ON d.task_id = e.task_id AND d.id = json_extract(e.payload, '$.step_id') \
    WHERE e.task_id = ? AND e.sequence > ? ORDER BY e.sequence LIMIT ?";

/// One metadata-only entry in a task's ordered timeline.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TimelineEntry {
    pub sequence: i64,
    /// Journal write time in whole seconds, not the event instant. Order by `sequence`.
    pub at: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub detail: Map<String, Value>,
}

/// Projects the full metadata-only timeline for `task_id` in ascending `sequence` order.
pub fn task_timeline(store: &SqliteStore, task_id: &str) -> Result<Vec<TimelineEntry>, StoreError> {
    task_timeline_with_page_size(store, task_id, MAX_PAGE_SIZE)
}

/// Projects the full metadata-only timeline for `task_id`, reading `page_size` journal rows per
/// query. Every page reads inside one transaction, so a rotation that deletes journal rows cannot
/// leave a gap in the middle of the result.
pub fn task_timeline_with_page_size(
    store: &SqliteStore,
    task_id: &str,
    page_size: usize,
) -> Result<Vec<TimelineEntry>, StoreError> {
    if page_size == 0 || page_size > MAX_PAGE_SIZE {
        return Err(StoreError::InvalidEventLimit);
    }
    let limit = i64::try_from(page_size).map_err(|_| StoreError::InvalidEventLimit)?;
    let task_id = task_id.to_owned();
    store.call(move |pool| async move {
        let mut transaction = pool.begin().await?;
        let mut entries = Vec::new();
        let mut after_sequence = 0_i64;
        loop {
            let rows = sqlx::query(PAGE_SQL)
                .bind(&task_id)
                .bind(after_sequence)
                .bind(limit)
                .fetch_all(&mut *transaction)
                .await?;
            for row in &rows {
                let entry = project_row(row)?;
                after_sequence = entry.sequence;
                entries.push(entry);
            }
            if rows.len() < page_size {
                break;
            }
        }
        transaction.commit().await?;
        Ok(entries)
    })
}

fn is_known_kind(kind: &str) -> bool {
    // Exact kinds only: a prefix match would expose allowlisted fields of unknown kinds.
    matches!(
        kind,
        "task.created"
            | "task.transition"
            | "task.archived"
            | "task.note"
            | "task.report_ready"
            | "task.stalled"
            | "task.force_stop_requested"
            | "task.force_stop_proved"
            | "task.force_stop_unconfirmed"
            | "attempt.created"
            | "attempt.state_changed"
            | "session.created"
            | "session.state_changed"
            // Backfilled by migration 0006 for sessions that predate the journal.
            | "session.snapshot"
            | "session.relaunch_requested"
            // Written when a retry ends an attempt that never spawned, so it has no session.
            | "task.relaunch_requested"
            | "workspace.added"
            | "cancellation.owner_manually_released"
            | "pr.changed"
            | "policy.changed"
            | "review.changes_requested"
            | "tool.call_started"
            | "tool.call_finished"
            | "approval.requested"
            | "approval.approved"
            | "approval.rejected"
            | "approval.superseded"
            // Written by DPES-742 in sqlite_approvals.rs.
            | "approval.refused"
            | "delivery.reported"
            | "delivery.review_ref_created"
            | "delivery.review_ref_already_matches"
            | "delivery.refused"
    )
}

/// Builds one entry from a page row. Known kinds keep allowlisted metadata; unknown kinds keep
/// an empty `detail`.
fn project_row(row: &SqliteRow) -> Result<TimelineEntry, StoreError> {
    let kind: String = row.try_get("kind")?;
    let payload: Value = serde_json::from_str(&row.try_get::<String, _>("payload")?)?;
    let mut detail = Map::new();
    if is_known_kind(&kind) {
        if let Value::Object(fields) = &payload {
            for &key in DETAIL_PAYLOAD_KEYS {
                if let Some(value) = fields.get(key) {
                    if keeps_value(&kind, key, value) {
                        detail.insert(key.to_owned(), value.clone());
                    }
                }
            }
        }
        insert_delivery_lineage(&mut detail, row)?;
    }
    Ok(TimelineEntry {
        sequence: row.try_get("sequence")?,
        at: crate::instant::instant(row, "created_at")?,
        kind,
        session_id: row.try_get("session_id")?,
        detail,
    })
}

/// The closed reason codes that may survive projection, per event kind. Any other `reason` is
/// free text, such as an operator note or a cloud failure message, and is dropped.
fn closed_reason_codes(kind: &str) -> &'static [&'static str] {
    match kind {
        "approval.refused" => REFUSAL_CODES,
        "task.transition" => &[execution_guard::AWAITING_SETTLEMENT],
        "task.force_stop_unconfirmed" => &UnconfirmedReason::CODES,
        _ => &[],
    }
}

/// Whether `text` is an identifier of one to `max_chars` ASCII letters, digits, or `._:-`.
/// Whitespace and any other character never match, so a sentence in a text field such as
/// `tool_name` cannot reach the timeline.
fn is_identifier(text: &str, max_chars: usize) -> bool {
    (1..=max_chars).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// The longest string a detail key may hold. A tool name is short by construction; the other
/// allowlisted strings are ids and labels.
fn string_bound(key: &str) -> usize {
    if key == "tool_name" {
        MAX_NAME_CHARS
    } else {
        MAX_ID_CHARS
    }
}

/// Keeps a payload value in the detail. Scalars only, so a nested object or array cannot carry an
/// excluded key into the detail. A string must be an identifier, and `reason` must also be one of
/// its kind's closed codes.
fn keeps_value(kind: &str, key: &str, value: &Value) -> bool {
    if key == "attempt_id" && kind != "task.relaunch_requested" {
        return false;
    }
    if key == "reason" {
        return value
            .as_str()
            .is_some_and(|code| closed_reason_codes(kind).contains(&code));
    }
    match value {
        Value::String(text) => is_identifier(text, string_bound(key)),
        Value::Number(_) | Value::Bool(_) => true,
        Value::Null | Value::Array(_) | Value::Object(_) => false,
    }
}

/// Adds the approval, candidate, and verification run of the delivery step that a row names, when
/// it names one. Each value must be an identifier, as in [`keeps_value`].
fn insert_delivery_lineage(
    detail: &mut Map<String, Value>,
    row: &SqliteRow,
) -> Result<(), StoreError> {
    let Some(approval_id) = row.try_get::<Option<String>, _>("approval_id")? else {
        return Ok(());
    };
    insert_identifier(detail, "approval_id", approval_id);
    insert_identifier(detail, "candidate_sha", row.try_get("candidate_sha")?);
    insert_identifier(
        detail,
        "verification_run_id",
        row.try_get("verification_run_id")?,
    );
    Ok(())
}

/// Inserts `text` under `key` if it is an identifier and `key` is not set yet.
fn insert_identifier(detail: &mut Map<String, Value>, key: &str, text: String) {
    if is_identifier(&text, string_bound(key)) && !detail.contains_key(key) {
        detail.insert(key.to_owned(), Value::String(text));
    }
}
