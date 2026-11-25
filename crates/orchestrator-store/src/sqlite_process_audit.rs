//! Journal rows for facts with no task or session (DPES-739): daemon and watcher health, and the
//! tool calls of conversation turns. `durable_events` requires a task, so these rows live in
//! `process_audit`. The table is append-only, each payload passes the audit allowlist, and no row
//! is projected to the SIEM, which requires a session.

use serde_json::{json, Value};

use crate::audit_sanitize::durable_payload;
use crate::{SqliteStore, StoreError};

const DAEMON_HEALTH: &str = "daemon.health";
const WATCHER_HEALTH: &str = "watcher.health";
const TOOL_CALL_FINISHED: &str = "tool.call_finished";

/// Every kind this module writes. The coverage test asserts that each one is emitted.
pub const PROCESS_KINDS: [&str; 3] = [DAEMON_HEALTH, WATCHER_HEALTH, TOOL_CALL_FINISHED];

/// The recovery gate: `Open` once scheduling may resume, `Blocked` while it refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonHealth {
    Open,
    Blocked,
}

/// The PR watcher: `Polling`, or `RateLimited` while paused after a rate-limit answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatcherHealth {
    Polling,
    RateLimited,
}

/// Why a health row was written: the state changed, or it held for a heartbeat interval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthCause {
    Changed,
    Heartbeat,
}

impl DaemonHealth {
    fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Blocked => "blocked",
        }
    }
}

impl WatcherHealth {
    fn as_str(self) -> &'static str {
        match self {
            Self::Polling => "polling",
            Self::RateLimited => "rate_limited",
        }
    }
}

impl HealthCause {
    fn as_str(self) -> &'static str {
        match self {
            Self::Changed => "changed",
            Self::Heartbeat => "heartbeat",
        }
    }
}

/// One stored row: its kind and its sanitized payload as JSON text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessAuditRow {
    pub kind: String,
    pub payload: String,
}

impl SqliteStore {
    /// Journals a recovery-gate state. The blocker's reason stays out: it names the workspace path
    /// of each blocker, and the redacted diagnostics line already carries it.
    pub fn record_daemon_health(
        &self,
        state: DaemonHealth,
        cause: HealthCause,
    ) -> Result<(), StoreError> {
        self.append_process_audit(DAEMON_HEALTH, health_payload(state.as_str(), cause))
    }

    /// Journals a PR-watcher state.
    pub fn record_watcher_health(
        &self,
        state: WatcherHealth,
        cause: HealthCause,
    ) -> Result<(), StoreError> {
        self.append_process_audit(WATCHER_HEALTH, health_payload(state.as_str(), cause))
    }

    /// Journals one conversation tool call by name, outcome and duration. Arguments and output
    /// never reach the journal.
    pub fn record_tool_call_outcome(
        &self,
        tool_name: &str,
        success: bool,
        duration_ms: u64,
    ) -> Result<(), StoreError> {
        self.append_process_audit(
            TOOL_CALL_FINISHED,
            json!({"tool_name": tool_name, "success": success, "duration_ms": duration_ms}),
        )
    }

    /// Every process-level row, oldest first.
    pub fn process_audit_rows(&self) -> Result<Vec<ProcessAuditRow>, StoreError> {
        self.call(|pool| async move {
            let rows: Vec<(String, String)> =
                sqlx::query_as("SELECT kind, payload FROM process_audit ORDER BY sequence")
                    .fetch_all(&pool)
                    .await?;
            Ok(rows
                .into_iter()
                .map(|(kind, payload)| ProcessAuditRow { kind, payload })
                .collect())
        })
    }

    fn append_process_audit(&self, kind: &'static str, payload: Value) -> Result<(), StoreError> {
        let payload = durable_payload(&payload).to_string();
        self.call(move |pool| async move {
            sqlx::query("INSERT INTO process_audit (kind, payload) VALUES (?, ?)")
                .bind(kind)
                .bind(payload)
                .execute(&pool)
                .await?;
            Ok(())
        })
    }
}

/// The payload of a health row. The allowlist keeps `state`, and keeps `reason` with its text
/// redacted. It drops `cause`, which would be stored as its length, so the key is `reason`.
fn health_payload(state: &'static str, cause: HealthCause) -> Value {
    json!({"state": state, "reason": cause.as_str()})
}
