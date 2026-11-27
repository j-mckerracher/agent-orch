//! Durable audit rows for adapter tool calls (DPES-743). A call writes one `tool.call_started`
//! and one `tool.call_finished` row on its session. Payloads hold the provider's tool id, the
//! tool name, a bounded command summary, the success flag and the daemon's wall-clock duration.
//! Output, file contents and environment never reach them.

use serde_json::{json, Value};

use crate::sqlite_events::append_durable_event;
use crate::{SqliteStore, StoreError};

const TOOL_CALL_STARTED: &str = "tool.call_started";
const TOOL_CALL_FINISHED: &str = "tool.call_finished";

impl SqliteStore {
    /// Journals the start of a tool call. A start already journaled for the same tool id in the
    /// same session writes nothing, so a replayed stream cannot journal the call twice.
    pub fn record_tool_call_started(
        &self,
        task_id: &str,
        session_id: &str,
        tool_id: &str,
        name: &str,
        summary: &str,
    ) -> Result<(), StoreError> {
        let payload = json!({"tool_id": tool_id, "tool_name": name, "command_summary": summary});
        self.append_tool_call_once(task_id, session_id, tool_id, TOOL_CALL_STARTED, payload)
    }

    /// Journals the end of a tool call. `duration_ms` is absent when this run never saw the start.
    pub fn record_tool_call_finished(
        &self,
        task_id: &str,
        session_id: &str,
        tool_id: &str,
        success: bool,
        duration_ms: Option<u64>,
    ) -> Result<(), StoreError> {
        let mut payload = json!({"tool_id": tool_id, "success": success});
        if let Some(duration_ms) = duration_ms {
            payload["duration_ms"] = json!(duration_ms);
        }
        self.append_tool_call_once(task_id, session_id, tool_id, TOOL_CALL_FINISHED, payload)
    }

    fn append_tool_call_once(
        &self,
        task_id: &str,
        session_id: &str,
        tool_id: &str,
        kind: &'static str,
        payload: Value,
    ) -> Result<(), StoreError> {
        let (task_id, session_id, tool_id) = (
            task_id.to_owned(),
            session_id.to_owned(),
            tool_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let recorded: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM durable_events WHERE task_id = ? \
                 AND session_id = ? AND kind = ? AND json_extract(payload, '$.tool_id') = ?)",
            )
            .bind(&task_id)
            .bind(&session_id)
            .bind(kind)
            .bind(&tool_id)
            .fetch_one(&mut *transaction)
            .await?;
            if !recorded {
                append_durable_event(
                    &mut transaction,
                    &task_id,
                    Some(session_id.as_str()),
                    kind,
                    &payload,
                )
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }
}
