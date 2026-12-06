//! Journal rows for facts with no task or session (DPES-739): daemon and watcher health, the tool
//! calls of conversation turns, posture settings, holds on proposals, and standing grants.
//! `durable_events` requires a task, so these rows live in `process_audit`. The table is
//! append-only, each payload passes the audit allowlist, and no row is projected to the SIEM,
//! which requires a session.

use serde_json::{json, Value};
use sqlx::SqliteConnection;

use crate::audit_identity::LOCAL_USER;
use crate::audit_sanitize::durable_payload;
use crate::{SqliteStore, StoreError};

const DAEMON_HEALTH: &str = "daemon.health";
const WATCHER_HEALTH: &str = "watcher.health";
const TOOL_CALL_FINISHED: &str = "tool.call_finished";
pub(crate) const SETTINGS_CHANGED: &str = "settings.changed";
pub(crate) const DECISION_HOLD_SET: &str = "decision_hold.set";
pub(crate) const DECISION_HOLD_RELEASED: &str = "decision_hold.released";
pub(crate) const STANDING_GRANT_CREATED: &str = "standing_grant.created";
pub(crate) const STANDING_GRANT_REVOKED: &str = "standing_grant.revoked";
pub(crate) const STANDING_GRANT_DELETED: &str = "standing_grant.deleted";

/// Every kind this module writes. The coverage test asserts that each one is emitted.
pub const PROCESS_KINDS: [&str; 3] = [DAEMON_HEALTH, WATCHER_HEALTH, TOOL_CALL_FINISHED];

/// The recovery gate: `Open` once scheduling may resume, `Blocked` while it refuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonHealth {
    Open,
    Blocked,
}

/// The PR watcher: `Polling`, `RateLimited` while paused after a rate-limit answer, or `Stopped`
/// when the daemon shuts it down cleanly. A crash writes no stop row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatcherHealth {
    Polling,
    RateLimited,
    Stopped,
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
            Self::Stopped => "stopped",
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

/// Writes one no-task journal row inside the caller's transaction, so it commits or rolls back
/// with the change it records. The payload passes the audit allowlist like every other row.
pub(crate) async fn append_process_audit_in(
    connection: &mut SqliteConnection,
    kind: &'static str,
    payload: &Value,
) -> Result<(), StoreError> {
    sqlx::query("INSERT INTO process_audit (kind, payload) VALUES (?, ?)")
        .bind(kind)
        .bind(durable_payload(payload).to_string())
        .execute(connection)
        .await?;
    Ok(())
}

/// Adds the actor a person's own action names. Settings, holds and grants change only through the
/// home's one local account (`settings.set`, `monitoring.set`, `holds.*`, `grants.*`, and
/// `decision.hold`, which is user-word only), so the store names that account as approval rows
/// do. A write made for another actor must pass that actor in.
pub(crate) fn user_row(fields: Value) -> Value {
    let mut row = fields;
    row["by"] = json!(LOCAL_USER);
    row["actor_kind"] = json!("user");
    row
}

/// The payload of a health row. The allowlist keeps `state`, and keeps `reason` with its text
/// redacted. It drops `cause`, which would be stored as its length, so the key is `reason`.
fn health_payload(state: &'static str, cause: HealthCause) -> Value {
    json!({"state": state, "reason": cause.as_str()})
}
