//! Metadata-only task timeline projected from the durable journal (DPES-749).
//!
//! Auditors reconstruct one task's execution step by step without re-running anything and
//! without exporting prompts, command text, or tool output. Only allowlisted metadata keys
//! appear in [`TimelineEntry::detail`], and only as scalar values. `reason` is kept only when it
//! is a closed code, because free text such as a cloud failure message can carry tool output.
//! Unknown event kinds are preserved with an empty `detail` map rather than refused.

use serde_json::{Map, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::Row;

use crate::{SqliteStore, StoreError};

/// Largest page of journal rows read per query. Matches `MAX_EVENT_PAGE` in `sqlite_events.rs`.
const MAX_PAGE_SIZE: usize = 1024;

/// Allowlisted metadata keys copied from `durable_events.payload` for known event kinds.
/// Every key here is also in `audit_sanitize::KEPT_KEYS`. `command_summary` is intentionally
/// excluded because it carries command text.
const DETAIL_PAYLOAD_KEYS: &[&str] = &[
    "state",
    "approval_id",
    "action_kind",
    "outcome",
    "reason",
    "tool_id",
    "tool_name",
    "success",
    "duration_ms",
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
            | "attempt.created"
            | "attempt.state_changed"
            | "session.created"
            | "session.state_changed"
            // Backfilled by migration 0006 for sessions that predate the journal.
            | "session.snapshot"
            | "session.relaunch_requested"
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
                if let Some(value) = fields.get(key).filter(|value| keeps_value(key, value)) {
                    detail.insert(key.to_owned(), value.clone());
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

/// `reason` is a closed code such as `unauthorized_actor`. Free text, such as an operator note or
/// a cloud failure message, is dropped. Every other key keeps scalar values only, so a nested
/// object cannot carry an excluded key such as `command_summary` into the detail.
fn keeps_value(key: &str, value: &Value) -> bool {
    match key {
        "reason" => value.as_str().is_some_and(is_closed_code),
        _ => matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_)),
    }
}

fn is_closed_code(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

/// Adds the approval and candidate of the delivery step that a row names, when it names one.
fn insert_delivery_lineage(
    detail: &mut Map<String, Value>,
    row: &SqliteRow,
) -> Result<(), StoreError> {
    let Some(approval_id) = row.try_get::<Option<String>, _>("approval_id")? else {
        return Ok(());
    };
    if !approval_id.is_empty() && !detail.contains_key("approval_id") {
        detail.insert("approval_id".to_owned(), Value::String(approval_id));
    }
    let candidate_sha: String = row.try_get("candidate_sha")?;
    if !candidate_sha.is_empty() {
        detail.insert("candidate_sha".to_owned(), Value::String(candidate_sha));
    }
    let verification_run_id: String = row.try_get("verification_run_id")?;
    if !verification_run_id.is_empty() {
        detail.insert(
            "verification_run_id".to_owned(),
            Value::String(verification_run_id),
        );
    }
    Ok(())
}
