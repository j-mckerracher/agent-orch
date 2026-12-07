//! Journals each adapter tool call as a `tool.call_started` or `tool.call_finished` row on the
//! task's session (DPES-743). The executor passes every agent event through [`ToolAudit::record`].

use std::collections::HashMap;
use std::fmt::Display;
use std::time::Instant;

use orchestrator_agents::contract::AgentEvent;
use orchestrator_store::SqliteStore;

use crate::activity::{tool_id, ToolStart};

/// Journals the tool calls of one agent run. A finish is timed from its start event, so a finish
/// whose start this run never saw journals without a duration.
#[derive(Default)]
pub(crate) struct ToolAudit {
    started: HashMap<String, Instant>,
}

impl ToolAudit {
    /// Best effort: a failed write is logged and never fails the run.
    pub(crate) fn record(
        &mut self,
        store: &SqliteStore,
        task_id: &str,
        session_id: &str,
        event: &AgentEvent,
    ) {
        match event {
            AgentEvent::ToolStarted {
                tool_id: id,
                name,
                summary,
            } => {
                let Some(tool) = ToolStart::bounded(id, name, summary) else {
                    return;
                };
                self.started.insert(tool.id.clone(), Instant::now());
                if let Err(error) = store.record_tool_call_started(
                    task_id,
                    session_id,
                    &tool.id,
                    &tool.name,
                    &tool.summary,
                ) {
                    report_failure(session_id, error);
                }
            }
            AgentEvent::ToolFinished {
                tool_id: id,
                success,
                ..
            } => {
                let id = tool_id(id);
                if id.is_empty() {
                    return;
                }
                let duration_ms = self.started.remove(&id).map(|started| {
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
                });
                if let Err(error) =
                    store.record_tool_call_finished(task_id, session_id, &id, *success, duration_ms)
                {
                    report_failure(session_id, error);
                }
            }
            _ => {}
        }
    }
}

fn report_failure(session_id: &str, error: impl Display) {
    eprintln!("orchestrator-daemon: cannot record tool audit for session {session_id}: {error}");
}

#[cfg(test)]
mod tests {
    use orchestrator_agents::claude_code_adapter::StreamParser;
    use orchestrator_agents::codex_parser::Parser as CodexParser;
    use orchestrator_agents::copilot_parser::CopilotParser;
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::records::Project;
    use orchestrator_store::{SqliteStore, Store, TaskDurableEvent};
    use serde_json::json;

    use super::*;

    const TASK: &str = "task-1";
    const SESSION: &str = "session-1";
    const SECRET: &str = "ghp_0123456789abcdefghijABCDEFGHIJ";
    const OUTPUT: &str = "OUTPUT_MARKER_do_not_journal";

    fn codex_events(lines: &[String]) -> Vec<AgentEvent> {
        let mut parser = CodexParser::new();
        let mut events = Vec::new();
        for line in lines {
            events.extend(
                parser
                    .feed(line)
                    .map(|event| event.expect("codex line is valid")),
            );
            while let Some(event) = parser.take_pending() {
                events.push(event);
            }
        }
        events
    }

    fn claude_events(lines: &[String]) -> Vec<AgentEvent> {
        let mut parser = StreamParser::new();
        let mut events = Vec::new();
        for line in lines {
            events.extend(
                parser
                    .feed(line)
                    .map(|event| event.expect("claude line is valid")),
            );
            while let Some(event) = parser.take_pending() {
                events.push(event);
            }
        }
        events
    }

    fn copilot_events(lines: &[String]) -> Vec<AgentEvent> {
        let mut parser = CopilotParser::new();
        let mut events = Vec::new();
        for line in lines {
            events.extend(parser.feed(line));
            while let Some(event) = parser.take_pending() {
                events.push(event);
            }
        }
        events
    }

    fn contract(task_id: &str) -> TaskContract {
        TaskContract {
            cloud_overflow: None,
            id: task_id.into(),
            project_id: "project-1".into(),
            parent_id: None,
            objective: "audit tool calls".into(),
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

    fn journal_of(events: &[AgentEvent]) -> Vec<TaskDurableEvent> {
        let directory = tempfile::tempdir().expect("temporary SQLite directory");
        let store =
            SqliteStore::new(&directory.path().join("store.sqlite")).expect("open SQLite store");
        store
            .register_project(&Project {
                id: "project-1".into(),
                root_path: "/repo".into(),
                settings: json!({}),
            })
            .expect("register project");
        let task = contract(TASK);
        store
            .create(&task, &crate::base_resolver::test_assignment(&task))
            .expect("create task");
        let mut audit = ToolAudit::default();
        for event in events {
            audit.record(&store, TASK, SESSION, event);
        }
        store
            .task_events_after(TASK, 0, 100)
            .expect("journal rows")
            .into_iter()
            .filter(|row| row.kind.starts_with("tool.call_"))
            .collect()
    }

    fn assert_masked_and_outputless(rows: &[TaskDurableEvent], tool_name: &str, success: bool) {
        let kinds: Vec<&str> = rows.iter().map(|row| row.kind.as_str()).collect();
        assert_eq!(kinds, ["tool.call_started", "tool.call_finished"]);
        assert_eq!(rows[0].payload["tool_name"], tool_name);
        assert_eq!(rows[1].payload["success"], success);
        assert!(
            rows[1].payload.get("duration_ms").is_some(),
            "{}",
            rows[1].payload
        );
        let journal: String = rows.iter().map(|row| row.payload.to_string()).collect();
        assert!(
            !journal.contains(SECRET),
            "credential reached the journal: {journal}"
        );
        assert!(
            !journal.contains(OUTPUT),
            "tool output reached the journal: {journal}"
        );
    }

    #[test]
    fn codex_command_calls_are_journaled_with_masked_command_and_no_output() {
        let command = format!("curl -H 'Authorization: Bearer {SECRET}' example.test");
        let lines = [
            json!({"type": "thread.started", "thread_id": "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f"}).to_string(),
            json!({"type": "turn.started"}).to_string(),
            json!({"type": "item.started", "item": {"id": "item_5", "type": "command_execution", "command": &command, "aggregated_output": "", "exit_code": null, "status": "in_progress"}}).to_string(),
            json!({"type": "item.completed", "item": {"id": "item_5", "type": "command_execution", "command": &command, "aggregated_output": OUTPUT, "exit_code": 6, "status": "failed"}}).to_string(),
        ];
        let rows = journal_of(&codex_events(&lines));
        assert_masked_and_outputless(&rows, "shell", false);
    }

    #[test]
    fn claude_bash_calls_are_journaled_with_masked_command_and_no_output() {
        let command = format!("curl -H 'Authorization: Bearer {SECRET}' example.test");
        let lines = [
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": &command}}]}}).to_string(),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "toolu_1", "is_error": true, "content": OUTPUT}]}}).to_string(),
        ];
        let rows = journal_of(&claude_events(&lines));
        assert_masked_and_outputless(&rows, "Bash", false);
    }

    #[test]
    fn copilot_tool_calls_are_journaled_with_masked_path_and_no_output() {
        let path = format!("/tmp/{SECRET}/Cargo.toml");
        let lines = [
            json!({"type": "tool.execution_start", "data": {"toolCallId": "toolu_1", "toolName": "view", "arguments": {"path": &path}, "turnId": "0"}}).to_string(),
            json!({"type": "tool.execution_complete", "data": {"toolCallId": "toolu_1", "turnId": "0", "success": true, "result": {"content": OUTPUT}}}).to_string(),
        ];
        let rows = journal_of(&copilot_events(&lines));
        assert_masked_and_outputless(&rows, "view", true);
    }

    #[test]
    fn a_finish_whose_start_this_run_never_saw_journals_without_a_duration() {
        let rows = journal_of(&[AgentEvent::ToolFinished {
            tool_id: "toolu_9".into(),
            success: true,
            summary: OUTPUT.into(),
        }]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, "tool.call_finished");
        assert!(rows[0].payload.get("duration_ms").is_none());
        assert!(!rows[0].payload.to_string().contains(OUTPUT));
    }

    #[test]
    fn a_call_without_a_provider_id_is_not_journaled() {
        let rows = journal_of(&[AgentEvent::ToolStarted {
            tool_id: String::new(),
            name: "shell".into(),
            summary: "ls".into(),
        }]);
        assert!(rows.is_empty());
    }
}
