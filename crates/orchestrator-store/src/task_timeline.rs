//! Metadata-only task timeline projected from the durable journal (DPES-749).
//!
//! Auditors reconstruct one task's execution step by step without re-running anything and
//! without exporting prompts, command text, or tool output. Only allowlisted metadata keys
//! appear in [`TimelineEntry::detail`]. Unknown event kinds are preserved with an empty
//! `detail` map rather than refused.

use serde_json::{Map, Value};

use crate::sqlite_events::TaskDurableEvent;
use crate::{SqliteStore, StoreError};

/// Matches `MAX_EVENT_PAGE` in `sqlite_events.rs`.
const DEFAULT_PAGE_SIZE: usize = 1024;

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
    task_timeline_with_page_size(store, task_id, DEFAULT_PAGE_SIZE)
}

/// Projects the full metadata-only timeline for `task_id`, reading `page_size` journal rows per
/// query.
pub fn task_timeline_with_page_size(
    store: &SqliteStore,
    task_id: &str,
    page_size: usize,
) -> Result<Vec<TimelineEntry>, StoreError> {
    let mut entries = Vec::new();
    let mut after_sequence = 0;
    loop {
        let page = store.task_events_after(task_id, after_sequence, page_size)?;
        if page.is_empty() {
            break;
        }
        let page_len = page.len();
        let last_sequence = page
            .last()
            .map(|event| event.sequence)
            .unwrap_or(after_sequence);
        entries.extend(page.into_iter().map(project_event));
        if page_len < page_size {
            break;
        }
        after_sequence = last_sequence;
    }
    Ok(entries)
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

fn project_event(event: TaskDurableEvent) -> TimelineEntry {
    let mut detail = Map::new();
    if is_known_kind(&event.kind) {
        if let Value::Object(fields) = &event.payload {
            for &key in DETAIL_PAYLOAD_KEYS {
                if let Some(value) = fields.get(key) {
                    if !value.is_null() {
                        detail.insert(key.to_owned(), value.clone());
                    }
                }
            }
        }
        if let Some(delivery) = event.delivery {
            if !delivery.approval_id.is_empty() && !detail.contains_key("approval_id") {
                detail.insert(
                    "approval_id".to_owned(),
                    Value::String(delivery.approval_id),
                );
            }
            if !delivery.candidate_sha.is_empty() {
                detail.insert(
                    "candidate_sha".to_owned(),
                    Value::String(delivery.candidate_sha),
                );
            }
            if !delivery.verification_run_id.is_empty() {
                detail.insert(
                    "verification_run_id".to_owned(),
                    Value::String(delivery.verification_run_id),
                );
            }
        }
    }
    TimelineEntry {
        sequence: event.sequence,
        at: event.created_at,
        kind: event.kind,
        session_id: event.session_id,
        detail,
    }
}
