//! Claude Code print-mode adapter using the verified `stream-json` protocol.
//!
//! The caller owns the argument array. Use `ClaudeCodeAdapter::args_for_prompt`
//! to build the fixed, restricted invocation. `spawn` passes it verbatim to the
//! runtime supervisor, so callers must not append flags that weaken its policy.
//! The adapter parses stdout into protocol events. Stderr arrives as `StderrLine`
//! events and never fails the protocol. Process exit codes remain transport facts
//! rather than task results. Permission
//! prompts are disabled, and only `Read`, `Edit`, and `Write` are exposed by
//! the helper. `--restricted` confines file tools to the caller's working
//! directory. Each handle owns one parser, and mutable handle calls consume
//! lines sequentially without shared parser state.
//!
//! Detection checks only that the executable exists. Capabilities describe
//! this fixed invocation, not runtime model or plugin discovery.
//! A nonzero process exit fails even after a successful `result` event.
//!
//! Updated: 2026-11-08T11:22:44Z.

use async_trait::async_trait;
use orchestrator_runtime::{ChildSupervisor, LaunchRequest, SupervisionEvent, SupervisorError};
use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use thiserror::Error;
use uuid::Uuid;

use crate::contract::{
    AgentAdapter, AgentCapabilities, AgentError, AgentEvent, AgentExit, AgentHandle, AgentKind,
    AgentLaunchRequest, Result, StderrText, TurnOutcome,
};
use crate::routing::RoutableAdapter;
use crate::tool_summary::{input_summary, result_summary};
use crate::usage::{claude_context_window, claude_prompt_tokens, claude_result_usage, UsageReport};
use orchestrator_runtime::process_tree::RunMarker;

const ALLOWED_TOOLS: &str = "Read,Edit,Write";

/// Parent variables Claude Code needs beyond the baseline allowlist.
const PROVIDER_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CONFIG_DIR",
];

/// Claude Code's one-shot adapter for `claude -p --output-format stream-json`.
#[derive(Debug, Clone, Default)]
pub struct ClaudeCodeAdapter {
    /// Executable to launch. `None` means `claude`, resolved against PATH.
    program: Option<PathBuf>,
}

/// One one-shot Claude turn. `args` is the argv for [`ClaudeCodeAdapter::spawn_turn`].
/// `stdin`, when set, is the one user frame the turn writes before it closes stdin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeTurn {
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

impl ClaudeCodeAdapter {
    /// Launch `claude`, resolved against PATH.
    pub fn new() -> Self {
        Self { program: None }
    }

    /// Use an explicit executable path.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = Some(program.into());
        self
    }

    /// Build the verified print-mode arguments for one prompt.
    ///
    /// The returned vector keeps the prompt as one argument and never invokes
    /// a shell. `dontAsk` permits only pre-approved tools. Both allowlists
    /// contain only `Read`, `Edit`, and `Write`; `--restricted` confines file
    /// tools to the eventual working directory and rejects permission bypass.
    /// Callers own this vector and must preserve these restrictions.
    pub fn args_for_prompt(prompt: &str) -> Vec<String> {
        vec![
            "-p".into(),
            prompt.into(),
            "--verbose".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--include-partial-messages".into(),
            "--permission-mode".into(),
            "dontAsk".into(),
            "--permission-prompts".into(),
            "none".into(),
            "--restricted".into(),
            "--strict-mcp-config".into(),
            "--tools".into(),
            ALLOWED_TOOLS.into(),
            "--allowedTools".into(),
            ALLOWED_TOOLS.into(),
        ]
    }

    fn program(&self) -> PathBuf {
        self.program
            .clone()
            .unwrap_or_else(|| PathBuf::from("claude"))
    }

    pub fn locate(&self) -> Option<PathBuf> {
        crate::locate::locate_program(&self.program())
    }

    /// Launches a turn from [`ClaudeCodeAdapter::conversation_turn`]. With `stdin`, that line is
    /// the only input: it is written, then stdin closes, so the CLI runs the turn and exits.
    /// Without it, this is [`AgentAdapter::spawn`].
    pub async fn spawn_turn(
        &self,
        request: AgentLaunchRequest,
        stdin: Option<&str>,
    ) -> Result<Box<dyn AgentHandle>> {
        let launch = LaunchRequest {
            git_guard: request.git_guard,
            program: request.program,
            args: request.args,
            working_dir: request.working_dir,
            env_names: PROVIDER_ENV.iter().map(|name| (*name).to_owned()).collect(),
        };
        let supervisor = match stdin {
            None => ChildSupervisor::launch(&launch)?,
            Some(line) => {
                let (supervisor, mut writer) = ChildSupervisor::launch_with_stdin(&launch)?;
                writer.write_line(line).await?;
                writer.close();
                supervisor
            }
        };
        Ok(Box::new(ClaudeCodeHandle {
            supervisor,
            parser: StreamParser::new(),
            cancelled: false,
            code: None,
            exited: false,
        }))
    }
}

impl RoutableAdapter for ClaudeCodeAdapter {
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            streaming: true, // ClaudeCodeHandle::next_event parses live stream-json (claude_code_adapter.rs:164-179).
            interactive_input: false, // Print-mode stdin is null (docs/evidence/m4-02-claude-code-cli-verification.md:54).
            structured_output: true, // StreamParser::feed parses JSON lines (claude_code_adapter.rs:283-302).
            cancellation: true, // ClaudeCodeHandle::cancel calls ChildSupervisor::cancel (claude_code_adapter.rs:183-187).
            session_resumption: false, // Resume flags are unused by this adapter (docs/evidence/m4-02-claude-code-cli-verification.md:85).
            approvals: false, // Prompts are disabled and approval handling was not verified (docs/evidence/m4-02-claude-code-cli-verification.md:43-45).
            model_selection: true, // `args_for_prompt_with_selection` passes a catalog-validated alias as `--model` (catalog.rs documents the aliases).
        }
    }
}

#[async_trait]
impl AgentAdapter for ClaudeCodeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::ClaudeCode
    }

    async fn detect(&self) -> Result<AgentCapabilities> {
        if self.locate().is_none() {
            return Err(AgentError::NotFound(
                self.program().to_string_lossy().into_owned(),
            ));
        }
        Ok(self.capabilities())
    }

    async fn spawn(&self, request: AgentLaunchRequest) -> Result<Box<dyn AgentHandle>> {
        self.spawn_turn(request, None).await
    }
}

struct ClaudeCodeHandle {
    supervisor: ChildSupervisor,
    parser: StreamParser,
    cancelled: bool,
    code: Option<i32>,
    exited: bool,
}

#[async_trait]
impl AgentHandle for ClaudeCodeHandle {
    fn pid(&self) -> u32 {
        self.supervisor.pid()
    }
    fn run_marker(&self) -> Option<RunMarker> {
        Some(self.supervisor.run_marker())
    }

    fn try_exited(&self) -> std::io::Result<bool> {
        self.supervisor.try_exited()
    }

    fn take_usage(&mut self) -> Vec<UsageReport> {
        self.parser.take_usage()
    }

    async fn next_event(&mut self) -> Result<Option<AgentEvent>> {
        loop {
            if let Some(event) = self.parser.take_pending() {
                return Ok(Some(event));
            }
            match self.supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    if let Some(result) = self.parser.feed(&line) {
                        return Ok(Some(map_protocol_result(result)));
                    }
                }
                Some(SupervisionEvent::StderrLine(line)) => {
                    return Ok(Some(AgentEvent::StderrLine {
                        text: StderrText(line),
                    }));
                }
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.code = code;
                    self.exited = true;
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
                None => return Ok(None),
            }
        }
    }

    async fn cancel(&mut self) -> Result<()> {
        // A natural exit already observed is terminal; do not relabel it.
        if self.cancelled || self.exited {
            return Ok(());
        }
        self.cancelled = true;
        self.supervisor.cancel().await;
        Ok(())
    }

    async fn wait(&mut self) -> Result<AgentExit> {
        if self.exited {
            return Ok(self.outcome());
        }
        while let Some(event) = self.next_event().await? {
            if matches!(event, AgentEvent::SessionExited { .. }) {
                return Ok(self.outcome());
            }
        }
        Err(SupervisorError::NoExit.into())
    }
}

impl ClaudeCodeHandle {
    fn outcome(&self) -> AgentExit {
        terminal_outcome(
            self.cancelled,
            self.code,
            self.parser.violation().map(ToString::to_string),
            self.parser.turn_finished(),
            self.parser.turn_failure().map(str::to_owned),
            self.parser.last_message().map(str::to_owned),
        )
    }
}

fn map_protocol_result(result: std::result::Result<AgentEvent, ProtocolViolation>) -> AgentEvent {
    match result {
        Ok(event) => event,
        Err(violation) => AgentEvent::ProtocolError {
            message: violation.to_string(),
        },
    }
}

/// A malformed Claude Code event or a known event with a missing required field.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProtocolViolation {
    #[error("malformed JSON: {0}")]
    MalformedJson(String),
    #[error("missing or invalid required field `{0}`")]
    BadField(&'static str),
}

/// Incremental translator for the verified Claude Code `stream-json` lines.
///
/// Unknown event types are ignored. Malformed JSON and incomplete known event
/// shapes produce one violation. The parser never treats process EOF as a
/// completed turn.
#[derive(Debug, Clone, Default)]
pub struct StreamParser {
    last_message: Option<String>,
    turn_finished: bool,
    turn_failure: Option<String>,
    violation: Option<ProtocolViolation>,
    usage: Vec<UsageReport>,
    /// Context window the latest `result` named, if it named one.
    context_window: Option<u64>,
    /// API calls the turn has made so far; the terminal `result` reports and resets them.
    turn_calls: TurnCalls,
    /// Events from a line that carried more than one tool block.
    pending: VecDeque<AgentEvent>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
}

/// The model Claude Code names on the notices it writes itself. No API call produced them.
const SYNTHETIC_MODEL: &str = "<synthetic>";

/// API calls one turn has made, counted from its top-level assistant messages.
#[derive(Debug, Clone, Default)]
struct TurnCalls {
    /// Id of the latest counted message. The CLI repeats one id across partial events.
    last_message_id: Option<String>,
    count: u64,
    first_prompt_tokens: Option<u64>,
    peak_prompt_tokens: Option<u64>,
}

impl TurnCalls {
    fn record(&mut self, message_id: &str, prompt_tokens: Option<u64>) {
        if self.last_message_id.as_deref() == Some(message_id) {
            return;
        }
        self.last_message_id = Some(message_id.to_owned());
        if self.count == 0 {
            self.first_prompt_tokens = prompt_tokens;
            self.peak_prompt_tokens = prompt_tokens;
        } else {
            self.peak_prompt_tokens = self
                .peak_prompt_tokens
                .zip(prompt_tokens)
                .map(|(peak, prompt)| peak.max(prompt));
        }
        self.count += 1;
    }

    /// Sets the call fields on a turn's report. A turn with no call leaves them unknown.
    fn apply_to(&self, report: &mut UsageReport) {
        if self.count > 0 {
            report.api_calls = Some(self.count);
            report.first_prompt_tokens = self.first_prompt_tokens;
            report.peak_prompt_tokens = self.peak_prompt_tokens;
        }
    }
}

impl StreamParser {
    /// Create a parser for one supervised Claude Code process.
    pub fn new() -> Self {
        Self::default()
    }

    /// Drain usage reported by terminal `result` events fed so far.
    pub fn take_usage(&mut self) -> Vec<UsageReport> {
        std::mem::take(&mut self.usage)
    }

    /// The context window the latest `result` named, if it named one.
    pub fn context_window(&self) -> Option<u64> {
        self.context_window
    }

    /// Clears protocol state after a violation so the next line parses. Usage, the context
    /// window and the turn's calls survive: the session goes on, and the caller has not
    /// drained them yet.
    pub(crate) fn recover(&mut self) {
        *self = Self {
            usage: std::mem::take(&mut self.usage),
            context_window: self.context_window,
            turn_calls: std::mem::take(&mut self.turn_calls),
            ..Self::default()
        };
    }

    /// True after a successful terminal `result` event.
    pub fn turn_finished(&self) -> bool {
        self.turn_finished
    }

    /// Provider-reported failure text from an error or non-success `result`.
    pub fn turn_failure(&self) -> Option<&str> {
        self.turn_failure.as_deref()
    }

    /// The latest complete message observed in deltas or the result event.
    pub fn last_message(&self) -> Option<&str> {
        self.last_message.as_deref()
    }

    /// The first protocol violation, if one occurred.
    pub fn violation(&self) -> Option<&ProtocolViolation> {
        self.violation.as_ref()
    }

    /// The event a previous `feed` held back; drain it before the next line.
    pub fn take_pending(&mut self) -> Option<AgentEvent> {
        self.pending.pop_front()
    }

    /// Translate one stdout line. Unknown events and blank lines have no
    /// canonical event. Malformed lines return a protocol violation instead
    /// of panicking.
    pub fn feed(&mut self, line: &str) -> Option<Result<AgentEvent, ProtocolViolation>> {
        if self.violation.is_some() {
            return None;
        }
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let value = match serde_json::from_str::<Value>(line) {
            Ok(value) => value,
            Err(error) => {
                return self.fault(ProtocolViolation::MalformedJson(error.to_string()));
            }
        };
        match self.translate(&value) {
            Ok(Some(event)) => Some(Ok(event)),
            Ok(None) => None,
            Err(violation) => self.fault(violation),
        }
    }

    fn fault(
        &mut self,
        violation: ProtocolViolation,
    ) -> Option<Result<AgentEvent, ProtocolViolation>> {
        self.violation = Some(violation.clone());
        Some(Err(violation))
    }

    fn translate(&mut self, value: &Value) -> Result<Option<AgentEvent>, ProtocolViolation> {
        let object = value
            .as_object()
            .ok_or(ProtocolViolation::BadField("type"))?;
        let event_type = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProtocolViolation::BadField("type"))?;
        match event_type {
            "system" => self.translate_system(object),
            "stream_event" => self.translate_stream_event(object),
            "assistant" => {
                self.count_api_call(object);
                Ok(self.translate_tool_blocks(object, true))
            }
            "user" => Ok(self.translate_tool_blocks(object, false)),
            "result" => self.translate_result(object),
            _ => Ok(None),
        }
    }

    fn translate_system(
        &self,
        object: &serde_json::Map<String, Value>,
    ) -> Result<Option<AgentEvent>, ProtocolViolation> {
        if object.get("subtype").and_then(Value::as_str) != Some("init") {
            return Ok(None);
        }
        let session_id = object
            .get("session_id")
            .and_then(Value::as_str)
            .and_then(|id| Uuid::parse_str(id).ok())
            .ok_or(ProtocolViolation::BadField("session_id"))?;
        Ok(Some(AgentEvent::SessionStarted { session_id }))
    }

    /// Counts a top-level assistant message that carries usage as one API call. A subagent's
    /// message names its parent tool use, and a notice Claude Code wrote itself made no call.
    fn count_api_call(&mut self, object: &serde_json::Map<String, Value>) {
        if object
            .get("parent_tool_use_id")
            .is_some_and(|parent| !parent.is_null())
        {
            return;
        }
        let Some(message) = object.get("message").and_then(Value::as_object) else {
            return;
        };
        if message.get("model").and_then(Value::as_str) == Some(SYNTHETIC_MODEL) {
            return;
        }
        let Some(id) = message.get("id").and_then(Value::as_str) else {
            return;
        };
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            return;
        };
        self.turn_calls.record(id, claude_prompt_tokens(usage));
    }

    /// Tool calls arrive whole, input included, in `assistant` messages (one block per message
    /// with partial messages on, so `input_json_delta` fragments need no assembly), and their
    /// outcomes in `user` messages as `tool_result` blocks. Each id is reported once. A message
    /// without a content array is an unknown shape and is ignored.
    fn translate_tool_blocks(
        &mut self,
        object: &serde_json::Map<String, Value>,
        assistant: bool,
    ) -> Option<AgentEvent> {
        let blocks = object.get("message")?.get("content")?.as_array()?;
        for block in blocks {
            let event = if assistant {
                self.tool_started(block)
            } else {
                self.tool_finished(block)
            };
            self.pending.extend(event);
        }
        self.pending.pop_front()
    }

    fn tool_started(&mut self, block: &Value) -> Option<AgentEvent> {
        if block.get("type")?.as_str()? != "tool_use" {
            return None;
        }
        let tool_id = block.get("id")?.as_str()?;
        let name = block.get("name")?.as_str()?;
        if !self.started_tools.insert(tool_id.to_owned()) {
            return None;
        }
        Some(AgentEvent::ToolStarted {
            tool_id: tool_id.to_owned(),
            name: name.to_owned(),
            summary: block.get("input").map(input_summary).unwrap_or_default(),
        })
    }

    fn tool_finished(&mut self, block: &Value) -> Option<AgentEvent> {
        if block.get("type")?.as_str()? != "tool_result" {
            return None;
        }
        let tool_id = block.get("tool_use_id")?.as_str()?;
        if !self.finished_tools.insert(tool_id.to_owned()) {
            return None;
        }
        Some(AgentEvent::ToolFinished {
            tool_id: tool_id.to_owned(),
            success: block.get("is_error").and_then(Value::as_bool) != Some(true),
            summary: block.get("content").map(result_summary).unwrap_or_default(),
        })
    }

    fn translate_stream_event(
        &mut self,
        object: &serde_json::Map<String, Value>,
    ) -> Result<Option<AgentEvent>, ProtocolViolation> {
        let event = object
            .get("event")
            .and_then(Value::as_object)
            .ok_or(ProtocolViolation::BadField("event"))?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProtocolViolation::BadField("event.type"))?;
        if event_type != "content_block_delta" {
            return Ok(None);
        }
        let delta = event
            .get("delta")
            .and_then(Value::as_object)
            .ok_or(ProtocolViolation::BadField("delta"))?;
        let delta_type = delta
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProtocolViolation::BadField("delta.type"))?;
        if delta_type == "thinking_delta" {
            // Thinking never feeds last_message.
            return Ok(delta
                .get("thinking")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .map(|t| AgentEvent::ThinkingDelta { text: t.to_owned() }));
        }
        if delta_type != "text_delta" {
            return Ok(None);
        }
        let text = delta
            .get("text")
            .and_then(Value::as_str)
            .ok_or(ProtocolViolation::BadField("delta.text"))?;
        self.last_message
            .get_or_insert_with(String::new)
            .push_str(text);
        Ok(Some(AgentEvent::MessageDelta {
            text: text.to_owned(),
        }))
    }

    fn translate_result(
        &mut self,
        object: &serde_json::Map<String, Value>,
    ) -> Result<Option<AgentEvent>, ProtocolViolation> {
        // A result closes the turn: it reports the turn's calls and leaves the next at zero.
        let turn_calls = std::mem::take(&mut self.turn_calls);
        let subtype = object
            .get("subtype")
            .and_then(Value::as_str)
            .ok_or(ProtocolViolation::BadField("subtype"))?;
        let is_error = object
            .get("is_error")
            .and_then(Value::as_bool)
            .ok_or(ProtocolViolation::BadField("is_error"))?;
        if let Some(result) = object.get("result").and_then(Value::as_str) {
            self.last_message = Some(result.to_owned());
        }
        // An error result still spent tokens and money, so usage and the window are kept.
        let record = Value::Object(object.clone());
        if let Some(window) = claude_context_window(&record) {
            self.context_window = Some(window);
        }
        if let Some(mut report) = claude_result_usage(&record) {
            turn_calls.apply_to(&mut report);
            self.usage.push(report);
        }
        // Only a successful result completes the turn; an error result stays
        // unfinished so a clean exit cannot be reported as `Completed`.
        let success = subtype == "success" && !is_error;
        self.turn_finished = success;
        if !success {
            let mut failure = format!("Claude Code result reported a failed turn ({subtype})");
            if let Some(result) = object.get("result").and_then(Value::as_str) {
                failure.push_str(": ");
                failure.push_str(result);
            }
            self.turn_failure = Some(failure);
        }
        Ok(Some(AgentEvent::TurnFinished {
            outcome: if success {
                TurnOutcome::Success
            } else {
                TurnOutcome::Failure
            },
        }))
    }
}

fn terminal_outcome(
    cancelled: bool,
    code: Option<i32>,
    violation: Option<String>,
    turn_finished: bool,
    turn_failure: Option<String>,
    last_message: Option<String>,
) -> AgentExit {
    if cancelled {
        return AgentExit::Cancelled { code, last_message };
    }
    if let Some(exit_code) = code.filter(|code| *code != 0) {
        let mut reason = format!("agent exited with code {exit_code}");
        if let Some(violation) = violation.as_deref() {
            reason.push_str("; protocol violation: ");
            reason.push_str(violation);
        }
        if let Some(message) = last_message.as_deref() {
            reason.push_str("; last message: ");
            reason.push_str(message);
        }
        return AgentExit::Failed {
            code: Some(exit_code),
            reason: Some(reason),
        };
    }
    if let Some(reason) = violation {
        AgentExit::Failed {
            code,
            reason: Some(reason),
        }
    } else if turn_finished {
        AgentExit::Completed { code, last_message }
    } else if turn_failure.is_some() {
        AgentExit::Failed {
            code,
            reason: turn_failure,
        }
    } else {
        AgentExit::Failed { code, reason: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonzero_exit_after_completed_turn_fails_and_keeps_last_message() {
        let exit = terminal_outcome(false, Some(7), None, true, None, Some("done".to_owned()));
        match exit {
            AgentExit::Failed {
                code: Some(7),
                reason: Some(reason),
            } => {
                assert!(reason.contains("code 7"), "reason: {reason}");
                assert!(reason.contains("last message: done"), "reason: {reason}");
            }
            other => panic!("expected a failed exit with code 7, got {other:?}"),
        }
    }

    #[test]
    fn thinking_deltas_surface_without_touching_last_message() {
        let mut parser = StreamParser::new();
        let thinking = |kind: &str, field: &str, value: &str| {
            format!(
                r#"{{"type":"stream_event","event":{{"type":"content_block_delta","index":0,"delta":{{"type":"{kind}","{field}":"{value}"}}}}}}"#
            )
        };
        let event = parser
            .feed(&thinking("thinking_delta", "thinking", "hmm"))
            .expect("event")
            .expect("no violation");
        assert_eq!(event, AgentEvent::ThinkingDelta { text: "hmm".into() });
        assert!(parser
            .feed(&thinking("thinking_delta", "thinking", ""))
            .is_none());
        assert!(parser
            .feed(&thinking("signature_delta", "signature", "sig"))
            .is_none());
        assert_eq!(parser.last_message(), None);
    }

    #[test]
    fn a_model_the_cli_rejects_surfaces_its_own_message_as_the_failure() {
        // The result event the CLI wrote for `--model not-a-real-model-xyz` (probed on 2.1.311):
        // `subtype` is "success", yet `is_error` is true, so the turn fails with the CLI's text.
        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"There's an issue with the selected model (not-a-real-model-xyz). It may not exist or you may not have access to it. Run --model to pick a different model."}"#;
        let mut parser = StreamParser::new();
        let event = parser.feed(line).expect("event").expect("no violation");
        assert!(matches!(
            event,
            AgentEvent::TurnFinished {
                outcome: TurnOutcome::Failure
            }
        ));
        let exit = terminal_outcome(
            false,
            Some(1),
            None,
            parser.turn_finished(),
            parser.turn_failure().map(str::to_owned),
            parser.last_message().map(str::to_owned),
        );
        match exit {
            AgentExit::Failed {
                reason: Some(reason),
                ..
            } => assert!(
                reason.contains("issue with the selected model (not-a-real-model-xyz)"),
                "reason: {reason}"
            ),
            other => panic!("expected a failed exit naming the model, got {other:?}"),
        }
    }

    #[test]
    fn error_result_with_clean_exit_is_not_completed() {
        for line in [
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"boom"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"boom"}"#,
        ] {
            let mut parser = StreamParser::new();
            let event = parser.feed(line).expect("event").expect("no violation");
            assert!(matches!(
                event,
                AgentEvent::TurnFinished {
                    outcome: TurnOutcome::Failure
                }
            ));
            let exit = terminal_outcome(
                false,
                Some(0),
                None,
                parser.turn_finished(),
                parser.turn_failure().map(str::to_owned),
                parser.last_message().map(str::to_owned),
            );
            match exit {
                AgentExit::Failed {
                    code: Some(0),
                    reason: Some(reason),
                } => {
                    assert!(reason.contains("failed turn"), "reason: {reason}");
                    assert!(reason.contains("boom"), "reason: {reason}");
                }
                other => panic!("expected failed turn with reason, got {other:?}"),
            }
        }
    }

    const TURN_RESULT: &str = r#"{"type":"result","subtype":"success","is_error":false,"result":"done","usage":{"input_tokens":3,"output_tokens":1}}"#;

    fn usage_json(input: u64, cache_read: u64, cache_creation: u64) -> String {
        format!(
            r#"{{"input_tokens":{input},"cache_read_input_tokens":{cache_read},"cache_creation_input_tokens":{cache_creation},"output_tokens":1}}"#
        )
    }

    fn assistant_line(parent_tool_use_id: Option<&str>, message_id: &str, usage: &str) -> String {
        let parent = parent_tool_use_id.map_or_else(|| "null".to_owned(), |id| format!("\"{id}\""));
        format!(
            r#"{{"type":"assistant","parent_tool_use_id":{parent},"message":{{"id":"{message_id}","role":"assistant","content":[],"usage":{usage}}}}}"#
        )
    }

    #[test]
    fn a_turn_reports_its_api_calls_and_their_prompt_sizes() {
        let mut parser = StreamParser::new();
        for line in [
            assistant_line(None, "msg_a", &usage_json(1000, 0, 500)),
            assistant_line(None, "msg_a", &usage_json(1000, 0, 500)),
            assistant_line(None, "msg_b", &usage_json(0, 1500, 200)),
            TURN_RESULT.to_owned(),
        ] {
            parser.feed(&line);
        }
        let reports = parser.take_usage();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].api_calls, Some(2));
        assert_eq!(reports[0].first_prompt_tokens, Some(1500));
        assert_eq!(reports[0].peak_prompt_tokens, Some(1700));
    }

    #[test]
    fn a_turn_without_assistant_usage_reports_no_call_detail() {
        let mut parser = StreamParser::new();
        parser.feed(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"msg_a","role":"assistant","content":[]}}"#);
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].api_calls, None);
        assert_eq!(reports[0].first_prompt_tokens, None);
        assert_eq!(reports[0].peak_prompt_tokens, None);
    }

    #[test]
    fn each_turn_reports_only_the_calls_it_made() {
        let mut parser = StreamParser::new();
        parser.feed(&assistant_line(None, "msg_a", &usage_json(900, 0, 0)));
        parser.feed(TURN_RESULT);
        parser.feed(&assistant_line(None, "msg_b", &usage_json(300, 0, 0)));
        parser.feed(&assistant_line(None, "msg_c", &usage_json(200, 0, 0)));
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].api_calls, Some(1));
        assert_eq!(reports[0].peak_prompt_tokens, Some(900));
        assert_eq!(reports[1].api_calls, Some(2));
        assert_eq!(reports[1].first_prompt_tokens, Some(300));
        assert_eq!(reports[1].peak_prompt_tokens, Some(300));
    }

    #[test]
    fn a_subagent_call_is_not_counted_as_a_call_of_the_turn() {
        let mut parser = StreamParser::new();
        parser.feed(&assistant_line(None, "msg_a", &usage_json(1000, 0, 0)));
        parser.feed(&assistant_line(
            Some("toolu_1"),
            "msg_sub",
            &usage_json(9000, 0, 0),
        ));
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports[0].api_calls, Some(1));
        assert_eq!(reports[0].peak_prompt_tokens, Some(1000));
    }

    #[test]
    fn a_call_with_a_missing_cache_count_leaves_the_peak_unknown() {
        let mut parser = StreamParser::new();
        parser.feed(&assistant_line(None, "msg_a", &usage_json(1000, 0, 500)));
        parser.feed(&assistant_line(
            None,
            "msg_b",
            r#"{"input_tokens":1,"output_tokens":1}"#,
        ));
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports[0].api_calls, Some(2));
        assert_eq!(reports[0].first_prompt_tokens, Some(1500));
        assert_eq!(reports[0].peak_prompt_tokens, None);
    }

    const SYNTHETIC_NOTICE: &str = r#"{"type":"assistant","parent_tool_use_id":null,"message":{"id":"msg_notice","model":"<synthetic>","role":"assistant","content":[],"usage":{"input_tokens":0,"cache_read_input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":0}}}"#;

    #[test]
    fn a_synthetic_notice_is_not_an_api_call() {
        let mut parser = StreamParser::new();
        parser.feed(&assistant_line(None, "msg_a", &usage_json(1000, 0, 0)));
        parser.feed(SYNTHETIC_NOTICE);
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports[0].api_calls, Some(1));
        assert_eq!(reports[0].first_prompt_tokens, Some(1000));
        assert_eq!(reports[0].peak_prompt_tokens, Some(1000));
    }

    #[test]
    fn a_turn_with_only_a_synthetic_notice_reports_no_call_detail() {
        let mut parser = StreamParser::new();
        parser.feed(SYNTHETIC_NOTICE);
        parser.feed(TURN_RESULT);
        let reports = parser.take_usage();
        assert_eq!(reports[0].api_calls, None);
        assert_eq!(reports[0].first_prompt_tokens, None);
        assert_eq!(reports[0].peak_prompt_tokens, None);
    }
}
