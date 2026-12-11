//! OMP RPC v2 adapter and handle (`AgentAdapter`, `AgentHandle`, `InteractiveAgentHandle`).
//!
//! Launches `omp --mode rpc` (headless workers) or `omp --mode rpc-ui`
//! (interactive chat), handles the `ready` -> `negotiate_protocol` v2 ->
//! `get_state` handshake, reassembles chunked frames, auto-cancels non-confirm
//! dialogs (and all dialogs in plain `rpc` mode), maps `confirm` dialogs in
//! `rpc-ui` mode to `ApprovalRequested` / `PlanProposed`, and ends turns on
//! `agent_end` (`isTerminal != false`) or `prompt_result` (`agentInvoked: false`).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use orchestrator_runtime::{ChildSupervisor, LaunchRequest, StdinWriter, SupervisionEvent};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::contract::{
    AgentAdapter, AgentCapabilities, AgentError, AgentEvent, AgentExit, AgentHandle, AgentKind,
    AgentLaunchRequest, ApprovalDecision, ImageInput, InteractiveAgentHandle, Result, StderrText,
    SteerDisposition, SteerOutcome, TurnControlSupport, TurnOutcome,
};
use crate::omp::locate::{check_parsed_version, locate_omp};
use crate::omp::transport::{
    encode_base64, extension_ui_cancel_response, extension_ui_confirm_response,
    negotiate_v2_command, parse_extension_ui_request, parse_host_tool_call, parse_ready,
    parse_response, ChunkReassembler, ExtensionUiRequest, HostToolCall, OmpRpcResponse, ReadyFrame,
};
use crate::omp::usage::{omp_message_end_usage, omp_session_stats_usage};
use crate::omp::{OmpMode, REQUIRED_PROTOCOL_VERSION};
use crate::routing::RoutableAdapter;
use crate::tool_summary::{input_summary, result_summary};
use crate::usage::UsageReport;
use orchestrator_runtime::process_tree::RunMarker;

const STARTUP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Parent environment variables forwarded to OMP beyond the baseline allowlist.
const PROVIDER_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT",
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "OMP_HOME",
    "OMP_CONFIG_DIR",
    "OMP_NO_UPDATE_CHECK",
];

/// Typed outcome of probing `omp --version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OmpVersionCheck {
    Supported(String),
    BelowMinimum(String),
    Transient(String),
    NotFound(String),
}

/// Adapter for OMP's JSONL RPC v2 mode (`--mode rpc` and `--mode rpc-ui`).
#[derive(Debug, Clone)]
pub struct OmpAdapter {
    program: PathBuf,
    mode: OmpMode,
}

impl Default for OmpAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl OmpAdapter {
    pub fn new() -> Self {
        let program = locate_omp()
            .map(|r| r.program)
            .unwrap_or_else(|| PathBuf::from("omp"));
        Self {
            program,
            mode: OmpMode::Rpc,
        }
    }

    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            mode: OmpMode::Rpc,
        }
    }

    pub fn with_mode(mut self, mode: OmpMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    pub fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            streaming: true,
            interactive_input: true,
            structured_output: true,
            cancellation: true,
            session_resumption: true,
            approvals: true,
            model_selection: true,
        }
    }

    /// Spawn a live OMP RPC handle with explicit mode (`Rpc` or `RpcUi`).
    pub async fn spawn_omp(&self, request: AgentLaunchRequest, mode: OmpMode) -> Result<OmpHandle> {
        self.spawn_omp_with_env(request, mode, &[]).await
    }

    /// [`Self::spawn_omp`] with `env` set on the child only. A turn passes its MCP secret this way,
    /// because OMP expands `${NAME}` in its MCP config from its own environment.
    pub async fn spawn_omp_with_env(
        &self,
        mut request: AgentLaunchRequest,
        mode: OmpMode,
        env: &[(String, String)],
    ) -> Result<OmpHandle> {
        ensure_omp_mode(&mut request.args, mode)?;
        let launch = LaunchRequest {
            git_guard: request.git_guard,
            program: request.program,
            args: request.args,
            working_dir: request.working_dir,
            env_names: PROVIDER_ENV.iter().map(|n| (*n).to_owned()).collect(),
        };
        let (supervisor, stdin) = ChildSupervisor::launch_with_stdin_and_env(&launch, env)?;
        let mut handle = OmpHandle::new(supervisor, stdin, mode);
        if mode == OmpMode::RpcUi {
            handle.perform_handshake().await?;
        }
        Ok(handle)
    }

    /// Spawn an interactive `--mode rpc-ui` OMP session that completes handshake
    /// and emits `SessionStarted` as its first event.
    pub async fn spawn_interactive(&self, request: AgentLaunchRequest) -> Result<OmpHandle> {
        self.spawn_omp(request, OmpMode::RpcUi).await
    }

    /// [`Self::spawn_interactive`] with `env` set on the child only.
    pub async fn spawn_interactive_with_env(
        &self,
        request: AgentLaunchRequest,
        env: &[(String, String)],
    ) -> Result<OmpHandle> {
        self.spawn_omp_with_env(request, OmpMode::RpcUi, env).await
    }

    /// Probe `omp --version`, distinguishing a parsed old version from transient or
    /// unparseable-output failures so callers can cache only deterministic rejections.
    pub async fn probe_version(&self, working_dir: &Path) -> OmpVersionCheck {
        let mut cmd = tokio::process::Command::new(&self.program);
        cmd.arg("--version")
            .current_dir(working_dir)
            .env("OMP_NO_UPDATE_CHECK", "1")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);
        let output = match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => {
                return OmpVersionCheck::NotFound(format!("{}: {e}", self.program.display()));
            }
            Err(_) => {
                return OmpVersionCheck::Transient("timed out reading omp --version".to_owned());
            }
        };
        if !output.status.success() {
            return OmpVersionCheck::Transient(format!(
                "omp --version exited with {}",
                output.status
            ));
        }
        let version = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        match check_parsed_version(&version) {
            Some(true) => OmpVersionCheck::Supported(version),
            Some(false) => OmpVersionCheck::BelowMinimum(format!(
                "omp version {version} is below minimum 19.3.0"
            )),
            None => OmpVersionCheck::Transient(format!(
                "omp version {version} is below minimum 19.3.0"
            )),
        }
    }

    /// Verify `omp --version >= 19.3.0`.
    pub async fn check_version(&self, working_dir: &Path) -> Result<String> {
        match self.probe_version(working_dir).await {
            OmpVersionCheck::Supported(version) => Ok(version),
            OmpVersionCheck::NotFound(reason) => Err(AgentError::NotFound(reason)),
            OmpVersionCheck::BelowMinimum(reason) | OmpVersionCheck::Transient(reason) => {
                Err(AgentError::Unavailable(reason))
            }
        }
    }
}

impl RoutableAdapter for OmpAdapter {
    fn capabilities(&self) -> AgentCapabilities {
        OmpAdapter::capabilities(self)
    }
}

#[async_trait]
impl AgentAdapter for OmpAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Omp
    }

    async fn detect(&self) -> Result<AgentCapabilities> {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        self.check_version(&cwd).await?;
        Ok(self.capabilities())
    }

    async fn spawn(&self, request: AgentLaunchRequest) -> Result<Box<dyn AgentHandle>> {
        let handle = self.spawn_omp(request, self.mode).await?;
        Ok(Box::new(handle))
    }
}

/// An OAuth login's first step: the page to open, or OMP's answer when no page is needed.
#[derive(Debug, Clone, PartialEq)]
pub enum LoginProgress {
    Open {
        url: String,
        instructions: Option<String>,
    },
    Done(OmpRpcResponse),
}

/// Live OMP RPC v2 child handle.
pub struct OmpHandle {
    supervisor: ChildSupervisor,
    stdin: StdinWriter,
    mode: OmpMode,
    reassembler: ChunkReassembler,
    queued_events: VecDeque<AgentEvent>,
    queued_host_tools: VecDeque<HostToolCall>,
    /// URLs from `open_url` requests; kept only once `start_login` has run on this handle.
    open_urls: VecDeque<(String, Option<String>)>,
    login_started: bool,
    pending_approvals: HashMap<Uuid, String>,
    usage: Vec<UsageReport>,
    last_message: String,
    model_id: Option<String>,
    session_id: Option<Uuid>,
    next_request_id: u64,
    turn_open: bool,
    had_turn: bool,
    turn_outcome: Option<TurnOutcome>,
    protocol_error: Option<String>,
    cancelled: bool,
    exited: bool,
    exit_emitted: bool,
    exit_code: Option<i32>,
    negotiated_v2: bool,
}

impl OmpHandle {
    fn new(supervisor: ChildSupervisor, stdin: StdinWriter, mode: OmpMode) -> Self {
        Self {
            supervisor,
            stdin,
            mode,
            reassembler: ChunkReassembler::new(),
            queued_events: VecDeque::new(),
            queued_host_tools: VecDeque::new(),
            open_urls: VecDeque::new(),
            login_started: false,
            pending_approvals: HashMap::new(),
            usage: Vec::new(),
            last_message: String::new(),
            model_id: None,
            session_id: None,
            next_request_id: 1,
            turn_open: false,
            had_turn: false,
            turn_outcome: None,
            protocol_error: None,
            cancelled: false,
            exited: false,
            exit_emitted: false,
            exit_code: None,
            negotiated_v2: false,
        }
    }

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_request_id);
        self.next_request_id += 1;
        id
    }

    /// Perform `ready` -> `negotiate_protocol(2)` -> `get_state` handshake.
    pub async fn perform_handshake(&mut self) -> Result<()> {
        let ready = tokio::time::timeout(STARTUP_HANDSHAKE_TIMEOUT, self.wait_for_ready())
            .await
            .map_err(|_| {
                AgentError::Protocol("timed out waiting for OMP ready frame".to_owned())
            })??;
        if !ready.supports_v2() {
            return Err(AgentError::Unavailable(format!(
                "OMP does not support RPC protocol v{REQUIRED_PROTOCOL_VERSION} (supported: {:?})",
                ready.supported_protocol_versions
            )));
        }

        let neg_id = self.alloc_id("neg");
        self.stdin
            .write_line(&negotiate_v2_command(&neg_id))
            .await?;
        let neg_resp =
            tokio::time::timeout(STARTUP_HANDSHAKE_TIMEOUT, self.wait_for_response(&neg_id))
                .await
                .map_err(|_| {
                    AgentError::Protocol(
                        "timed out waiting for negotiate_protocol response".to_owned(),
                    )
                })??;
        if !neg_resp.success {
            return Err(AgentError::Protocol(format!(
                "negotiate_protocol v2 failed: {}",
                neg_resp.error.unwrap_or_else(|| "unknown error".to_owned())
            )));
        }
        self.negotiated_v2 = true;

        let state_id = self.alloc_id("state");
        let state_cmd = json!({ "id": state_id, "type": "get_state" }).to_string();
        self.stdin.write_line(&state_cmd).await?;
        let state_resp =
            tokio::time::timeout(STARTUP_HANDSHAKE_TIMEOUT, self.wait_for_response(&state_id))
                .await
                .map_err(|_| {
                    AgentError::Protocol("timed out waiting for get_state response".to_owned())
                })??;
        if let Some(data) = state_resp.data.as_ref() {
            self.apply_state_data(data);
        }
        Ok(())
    }

    fn apply_state_data(&mut self, data: &Value) {
        if let Some(model) = data.get("model").and_then(Value::as_str) {
            if !model.is_empty() {
                self.model_id = Some(model.to_owned());
            }
        }
        if let Some(raw_id) = data.get("sessionId").and_then(Value::as_str) {
            let uuid = Uuid::parse_str(raw_id).unwrap_or_else(|_| Uuid::new_v4());
            if self.session_id.is_none() {
                self.session_id = Some(uuid);
                self.queued_events
                    .push_front(AgentEvent::SessionStarted { session_id: uuid });
            }
        }
    }

    async fn wait_for_ready(&mut self) -> Result<ReadyFrame> {
        loop {
            match self.supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&line) {
                        if let Some(ready) = parse_ready(&obj) {
                            return Ok(ready);
                        }
                    }
                    self.handle_stdout_line(&line).await?;
                }
                Some(SupervisionEvent::StderrLine(text)) => {
                    self.queued_events.push_back(AgentEvent::StderrLine {
                        text: StderrText(text),
                    });
                }
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.exited = true;
                    self.exit_code = code;
                    return Err(AgentError::Protocol(
                        "OMP exited before emitting ready frame".to_owned(),
                    ));
                }
                None => {
                    self.exited = true;
                    return Err(AgentError::Protocol(
                        "OMP stream ended before emitting ready frame".to_owned(),
                    ));
                }
            }
        }
    }

    /// Send an arbitrary RPC command and wait for its correlated response.
    pub async fn send_command(&mut self, mut payload: Value) -> Result<OmpRpcResponse> {
        let id = self.alloc_id("cmd");
        if let Some(obj) = payload.as_object_mut() {
            obj.insert("id".to_owned(), Value::String(id.clone()));
        }
        let line = payload.to_string();
        if line.len() > super::FRAME_BYTES {
            return Err(AgentError::Protocol(format!(
                "the command takes {} bytes, more than OMP's {}-byte frame",
                line.len(),
                super::FRAME_BYTES
            )));
        }
        self.stdin.write_line(&line).await?;
        self.wait_for_response(&id).await
    }

    /// Starts an OAuth login for `provider_id` and returns at its first step: the page to open,
    /// or OMP's answer when it needs no page. Pass the id to `wait_for_response` for the rest.
    pub async fn start_login(&mut self, provider_id: &str) -> Result<(String, LoginProgress)> {
        self.login_started = true;
        let id = self.alloc_id("cmd");
        let command = json!({ "id": id, "type": "login", "providerId": provider_id });
        self.stdin.write_line(&command.to_string()).await?;
        loop {
            if let Some((url, instructions)) = self.open_urls.pop_front() {
                return Ok((id, LoginProgress::Open { url, instructions }));
            }
            if let Some(response) = self.next_response(&id).await? {
                return Ok((id, LoginProgress::Done(response)));
            }
        }
    }

    /// Request `get_session_stats` and record cumulative usage if present.
    pub async fn fetch_session_stats(&mut self) -> Result<Option<UsageReport>> {
        let resp = self
            .send_command(json!({ "type": "get_session_stats" }))
            .await?;
        if !resp.success {
            return Ok(None);
        }
        let session_str = self
            .session_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let report = resp
            .data
            .as_ref()
            .and_then(|data| omp_session_stats_usage(data, &session_str, self.model_id.as_deref()));
        if let Some(r) = &report {
            self.usage.push(r.clone());
        }
        Ok(report)
    }

    /// Drain any `host_tool_call` frames queued for the daemon to answer.
    pub fn take_host_tool_calls(&mut self) -> Vec<HostToolCall> {
        self.queued_host_tools.drain(..).collect()
    }

    /// Send a `host_tool_result` frame back to OMP.
    pub async fn send_host_tool_result(
        &mut self,
        call_id: &str,
        result: Value,
        is_error: bool,
    ) -> Result<()> {
        let frame = json!({
            "type": "host_tool_result",
            "id": call_id,
            "result": result,
            "isError": is_error,
        });
        self.stdin.write_line(&frame.to_string()).await?;
        Ok(())
    }

    /// Waits for the response to command `expected_id`, handling every other frame on the way.
    pub async fn wait_for_response(&mut self, expected_id: &str) -> Result<OmpRpcResponse> {
        loop {
            if let Some(response) = self.next_response(expected_id).await? {
                return Ok(response);
            }
        }
    }

    /// Reads one child event; returns the response to `expected_id` when this event carried it.
    async fn next_response(&mut self, expected_id: &str) -> Result<Option<OmpRpcResponse>> {
        match self.supervisor.next_event().await {
            Some(SupervisionEvent::StdoutLine(line)) => {
                let response = self.handle_stdout_line(&line).await?;
                Ok(response.filter(|resp| resp.id == expected_id))
            }
            Some(SupervisionEvent::StderrLine(text)) => {
                self.queued_events.push_back(AgentEvent::StderrLine {
                    text: StderrText(text),
                });
                Ok(None)
            }
            Some(SupervisionEvent::Exited { code, .. }) => {
                self.exited = true;
                self.exit_code = code;
                Err(AgentError::Protocol(format!(
                    "OMP exited before answering request {expected_id}"
                )))
            }
            None => {
                self.exited = true;
                Err(AgentError::Protocol(format!(
                    "OMP stream closed before answering request {expected_id}"
                )))
            }
        }
    }

    async fn handle_stdout_line(&mut self, line: &str) -> Result<Option<OmpRpcResponse>> {
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(err) => {
                let ev = self.record_protocol_error(format!("malformed JSON: {err}"));
                self.queued_events.push_back(ev);
                return Ok(None);
            }
        };
        let Some(object) = value.as_object() else {
            let ev = self.record_protocol_error("non-object JSON frame".to_owned());
            self.queued_events.push_back(ev);
            return Ok(None);
        };
        let Some(record_type) = object.get("type").and_then(Value::as_str) else {
            return Ok(None);
        };

        if record_type == "rpc_chunk" {
            match self.reassembler.push(object) {
                Ok(Some(reassembled)) => {
                    return Box::pin(self.handle_stdout_line(&reassembled)).await
                }
                Ok(None) => return Ok(None),
                Err(err) => {
                    let ev = self.record_protocol_error(err);
                    self.queued_events.push_back(ev);
                    return Ok(None);
                }
            }
        }

        if record_type == "ready" {
            if let Some(ready) = parse_ready(object) {
                if !self.negotiated_v2 && ready.supports_v2() {
                    let id = self.alloc_id("neg");
                    let _ = self.stdin.write_line(&negotiate_v2_command(&id)).await;
                    self.negotiated_v2 = true;
                }
            }
            return Ok(None);
        }

        if record_type == "response" {
            return Ok(parse_response(object));
        }

        if record_type == "extension_ui_request" {
            if let Some(req) = parse_extension_ui_request(object) {
                self.handle_extension_ui_request(req).await?;
            }
            return Ok(None);
        }

        if record_type == "host_tool_call" {
            if let Some(call) = parse_host_tool_call(object) {
                self.queued_host_tools.push_back(call);
            }
            return Ok(None);
        }

        if record_type == "message_end" {
            if let Some(report) = omp_message_end_usage(object) {
                self.usage.push(report);
            }
            if self.mode == OmpMode::RpcUi
                && self.turn_open
                && object.get("message").is_some_and(|message| {
                    message["role"].as_str() == Some("assistant")
                        && message["stopReason"].as_str() == Some("error")
                        && message["errorMessage"].as_str().is_some_and(|error| {
                            error.starts_with("TLS certificate verification failed for ")
                        })
                })
            {
                self.queued_events
                    .push_back(AgentEvent::ProviderCertificateError);
            }
            return Ok(None);
        }

        if let Some(event) = self.translate_event(record_type, object) {
            self.queued_events.push_back(event);
        }
        Ok(None)
    }

    async fn handle_extension_ui_request(&mut self, req: ExtensionUiRequest) -> Result<()> {
        if req.method == "open_url" {
            // Only an https page reaches the user, and only a login reads these. OMP's `launchUrl`
            // is its own http://localhost launcher, so the https `url` is the one shown.
            let url = ["url", "launchUrl"]
                .into_iter()
                .filter_map(|key| req.raw.get(key).and_then(Value::as_str))
                .find(|url| url.starts_with("https://"));
            if let Some(url) = url.filter(|_| self.login_started) {
                let instructions = req.raw.get("instructions").and_then(Value::as_str);
                self.open_urls.push_back((url.to_owned(), instructions.map(str::to_owned)));
            }
            return Ok(());
        }
        if !req.is_dialog() {
            return Ok(());
        }
        // A login's "paste the code" prompt stays open: OMP re-asks at once when it is cancelled,
        // and the browser callback finishes the login while it waits.
        if self.login_started {
            return Ok(());
        }
        if self.mode == OmpMode::Rpc || req.method != "confirm" {
            self.stdin
                .write_line(&extension_ui_cancel_response(&req.id))
                .await?;
            return Ok(());
        }
        // In rpc-ui mode, `confirm` becomes ApprovalRequested or PlanProposed.
        if req.is_plan_confirm() {
            let plan = req.message.as_deref().unwrap_or("").trim();
            if plan.is_empty() {
                let ev = self.record_protocol_error("empty plan in confirm request".to_owned());
                self.queued_events.push_back(ev);
                self.stdin
                    .write_line(&extension_ui_cancel_response(&req.id))
                    .await?;
                return Ok(());
            }
            let approval_id = Uuid::new_v4();
            self.pending_approvals.insert(approval_id, req.id);
            self.queued_events.push_back(AgentEvent::PlanProposed {
                approval_id,
                plan: plan.to_owned(),
            });
        } else {
            let approval_id = Uuid::new_v4();
            let description = req
                .message
                .or(req.title)
                .unwrap_or_else(|| "Confirm action".to_owned());
            self.pending_approvals.insert(approval_id, req.id);
            self.queued_events.push_back(AgentEvent::ApprovalRequested {
                approval_id,
                description,
            });
        }
        Ok(())
    }

    fn translate_event(
        &mut self,
        record_type: &str,
        object: &Map<String, Value>,
    ) -> Option<AgentEvent> {
        match record_type {
            "session_started" => {
                let raw_id = object.get("sessionId").and_then(Value::as_str)?;
                let uuid = Uuid::parse_str(raw_id).unwrap_or_else(|_| Uuid::new_v4());
                self.session_id = Some(uuid);
                Some(AgentEvent::SessionStarted { session_id: uuid })
            }
            "message_update" => {
                let update = object.get("assistantMessageEvent")?.as_object()?;
                let text = update.get("delta").and_then(Value::as_str)?;
                match update.get("type")?.as_str()? {
                    "text_delta" => {
                        self.last_message.push_str(text);
                        Some(AgentEvent::MessageDelta {
                            text: text.to_owned(),
                        })
                    }
                    "thinking_delta" => Some(AgentEvent::ThinkingDelta {
                        text: text.to_owned(),
                    }),
                    _ => None,
                }
            }
            "tool_execution_start" => Some(AgentEvent::ToolStarted {
                tool_id: object.get("toolCallId")?.as_str()?.to_owned(),
                name: object.get("toolName")?.as_str()?.to_owned(),
                summary: object.get("args").map(input_summary).unwrap_or_default(),
            }),
            "tool_execution_end" => Some(AgentEvent::ToolFinished {
                tool_id: object.get("toolCallId")?.as_str()?.to_owned(),
                success: !object.get("isError")?.as_bool()?,
                summary: object
                    .get("result")
                    .and_then(|r| r.get("content"))
                    .map(result_summary)
                    .unwrap_or_default(),
            }),
            "agent_end" => {
                // Only terminal agent_end finishes the turn.
                if object.get("isTerminal").and_then(Value::as_bool) == Some(false) {
                    return None;
                }
                let aborted = object
                    .get("aborted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_error = object
                    .get("isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let outcome = if aborted || is_error {
                    TurnOutcome::Failure
                } else {
                    TurnOutcome::Success
                };
                self.turn_open = false;
                self.had_turn = true;
                self.turn_outcome = Some(outcome);
                Some(AgentEvent::TurnFinished { outcome })
            }
            "prompt_result" => {
                if object.get("agentInvoked").and_then(Value::as_bool) == Some(false) {
                    let is_error = object
                        .get("isError")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let outcome = if is_error {
                        TurnOutcome::Failure
                    } else {
                        TurnOutcome::Success
                    };
                    self.turn_open = false;
                    self.had_turn = true;
                    self.turn_outcome = Some(outcome);
                    return Some(AgentEvent::TurnFinished { outcome });
                }
                None
            }
            _ => None,
        }
    }

    fn record_protocol_error(&mut self, message: String) -> AgentEvent {
        if self.protocol_error.is_none() {
            self.protocol_error = Some(message.clone());
        }
        AgentEvent::ProtocolError { message }
    }

    fn terminal_exit(&self) -> AgentExit {
        if self.cancelled {
            return AgentExit::Cancelled {
                code: self.exit_code,
                last_message: (!self.last_message.is_empty()).then(|| self.last_message.clone()),
            };
        }
        if let Some(reason) = &self.protocol_error {
            return AgentExit::Failed {
                code: self.exit_code,
                reason: Some(reason.clone()),
            };
        }
        match (self.turn_outcome, self.exit_code) {
            (Some(TurnOutcome::Success), Some(0) | None) => AgentExit::Completed {
                code: self.exit_code,
                last_message: (!self.last_message.is_empty()).then(|| self.last_message.clone()),
            },
            (Some(TurnOutcome::Failure), code) => AgentExit::Failed {
                code,
                reason: Some("turn ended with failure".to_owned()),
            },
            (Some(TurnOutcome::Interrupted), code) => AgentExit::Failed {
                code,
                reason: Some("turn interrupted".to_owned()),
            },
            (Some(TurnOutcome::Success), Some(code)) => AgentExit::Failed {
                code: Some(code),
                reason: Some(format!("process exited with code {code}")),
            },
            (None, code) => AgentExit::Failed {
                code,
                reason: Some("process exited before completing a turn".to_owned()),
            },
        }
    }
}

#[async_trait]
impl AgentHandle for OmpHandle {
    fn pid(&self) -> u32 {
        self.supervisor.pid()
    }
    fn run_marker(&self) -> Option<RunMarker> {
        Some(self.supervisor.run_marker())
    }

    fn try_exited(&self) -> std::io::Result<bool> {
        if self.exited {
            return Ok(true);
        }
        self.supervisor.try_exited()
    }

    async fn next_event(&mut self) -> Result<Option<AgentEvent>> {
        loop {
            if let Some(ev) = self.queued_events.pop_front() {
                return Ok(Some(ev));
            }
            if self.exit_emitted {
                return Ok(None);
            }
            if self.exited {
                self.exit_emitted = true;
                return Ok(Some(AgentEvent::SessionExited {
                    exit_code: self.exit_code,
                }));
            }
            match self.supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    let _ = self.handle_stdout_line(&line).await?;
                }
                Some(SupervisionEvent::StderrLine(text)) => {
                    return Ok(Some(AgentEvent::StderrLine {
                        text: StderrText(text),
                    }));
                }
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.exited = true;
                    self.exit_code = code;
                    self.exit_emitted = true;
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
                None => {
                    self.exited = true;
                    self.exit_emitted = true;
                    return Ok(Some(AgentEvent::SessionExited {
                        exit_code: self.exit_code,
                    }));
                }
            }
        }
    }

    fn take_usage(&mut self) -> Vec<UsageReport> {
        std::mem::take(&mut self.usage)
    }

    async fn cancel(&mut self) -> Result<()> {
        if self.cancelled || self.exited {
            return Ok(());
        }
        self.cancelled = true;
        self.stdin.close();
        self.supervisor.cancel().await;
        Ok(())
    }

    async fn wait(&mut self) -> Result<AgentExit> {
        if self.exited {
            return Ok(self.terminal_exit());
        }
        self.stdin.close();
        while self.next_event().await?.is_some() {}
        Ok(self.terminal_exit())
    }

    fn accepts_steer(&self) -> bool {
        true
    }

    async fn steer(&mut self, message: &str) -> Result<SteerDisposition> {
        if self.exited {
            return Err(AgentError::SteerRefused("session has exited".to_owned()));
        }
        let resp = self
            .send_command(json!({ "type": "steer", "message": message }))
            .await?;
        if !resp.success {
            return Err(AgentError::SteerRefused(
                resp.error.unwrap_or_else(|| "steer rejected".to_owned()),
            ));
        }
        let disposition = resp
            .data
            .as_ref()
            .and_then(|d| d.get("disposition").and_then(Value::as_str))
            .unwrap_or("queued");
        if disposition == "handled" {
            Ok(SteerDisposition::Handled)
        } else {
            Ok(SteerDisposition::Queued)
        }
    }

    fn take_buffered_events(&mut self) -> Vec<AgentEvent> {
        self.queued_events.drain(..).collect()
    }
}

#[async_trait]
impl InteractiveAgentHandle for OmpHandle {
    async fn send_turn(&mut self, prompt: &str, images: &[ImageInput]) -> Result<()> {
        if self.exited {
            return Err(AgentError::Protocol(
                "session has already exited".to_owned(),
            ));
        }
        if self.turn_open {
            return Err(AgentError::Protocol("a turn is already running".to_owned()));
        }
        let id = self.alloc_id("turn");
        let line = prompt_frame(&id, prompt, images).to_string();
        if line.len() > super::FRAME_BYTES {
            return Err(AgentError::Protocol(format!(
                "the prompt and its pictures take {} bytes, more than OMP's {}-byte frame",
                line.len(),
                super::FRAME_BYTES
            )));
        }
        self.stdin.write_line(&line).await?;
        self.turn_open = true;
        Ok(())
    }

    async fn respond_approval(
        &mut self,
        approval_id: Uuid,
        decision: ApprovalDecision,
    ) -> Result<()> {
        let Some(request_id) = self.pending_approvals.remove(&approval_id) else {
            return Err(AgentError::Protocol(format!(
                "unknown or already-answered approval id {approval_id}"
            )));
        };
        let frame = match decision {
            ApprovalDecision::Approve => extension_ui_confirm_response(&request_id, true, None),
            ApprovalDecision::Deny { reason } => {
                extension_ui_confirm_response(&request_id, false, Some(&reason))
            }
        };
        self.stdin.write_line(&frame).await?;
        Ok(())
    }

    fn turn_control(&self) -> TurnControlSupport {
        TurnControlSupport::NativeSteer
    }

    async fn interrupt_turn(&mut self) -> Result<()> {
        if self.exited || !self.turn_open {
            return Err(AgentError::Protocol(
                "no active turn to interrupt".to_owned(),
            ));
        }
        let id = self.alloc_id("abort");
        let cmd = json!({ "id": id, "type": "abort" });
        self.stdin.write_line(&cmd.to_string()).await?;
        Ok(())
    }

    async fn steer_turn(&mut self, prompt: &str) -> Result<SteerOutcome> {
        if self.exited || !self.turn_open {
            return Err(AgentError::Protocol("no active turn to steer".to_owned()));
        }
        let id = self.alloc_id("steer");
        let cmd = json!({ "id": id, "type": "steer", "message": prompt });
        self.stdin.write_line(&cmd.to_string()).await?;
        Ok(SteerOutcome::Native)
    }
}

/// The RPC `prompt` frame for one turn. `images` appear only when there are some, so a text-only
/// frame is the same bytes it was before images existed.
pub fn prompt_frame(id: &str, message: &str, images: &[ImageInput]) -> Value {
    let mut frame = json!({"id": id, "type": "prompt", "message": message});
    if !images.is_empty() {
        frame["images"] = prompt_images(images);
    }
    frame
}
/// The `prompt` command for one turn, without a correlation id: `send_command` adds one.
pub fn prompt_command(message: &str, images: &[ImageInput]) -> Value {
    let mut command = json!({"type": "prompt", "message": message});
    if !images.is_empty() {
        command["images"] = prompt_images(images);
    }
    command
}

/// Byte allowance for the `"id":"cmd-<u64>",` field that `send_command` adds when serializing a command.
pub const COMMAND_ID_OVERHEAD: usize = 32;

fn prompt_images(images: &[ImageInput]) -> Value {
    Value::Array(
        images
            .iter()
            .map(|image| {
                json!({
                    "type": "image",
                    "data": encode_base64(&image.data),
                    "mimeType": image.mime_type,
                })
            })
            .collect(),
    )
}

fn ensure_omp_mode(args: &mut Vec<String>, mode: OmpMode) -> Result<()> {
    let expected = match mode {
        OmpMode::Rpc => "rpc",
        OmpMode::RpcUi => "rpc-ui",
    };
    let options_end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut found = false;
    let mut idx = 0;
    while idx < options_end {
        if args[idx] == "--mode" {
            let value = args
                .get(idx + 1)
                .filter(|_| idx + 1 < options_end)
                .ok_or_else(|| AgentError::Protocol("omp --mode requires a value".to_owned()))?;
            if value != "rpc" && value != "rpc-ui" {
                return Err(AgentError::Protocol(format!(
                    "omp adapter requires --mode rpc or rpc-ui, got {value}"
                )));
            }
            found = true;
            idx += 2;
        } else if let Some(value) = args[idx].strip_prefix("--mode=") {
            if value != "rpc" && value != "rpc-ui" {
                return Err(AgentError::Protocol(format!(
                    "omp adapter requires --mode rpc or rpc-ui, got {value}"
                )));
            }
            found = true;
            idx += 1;
        } else {
            idx += 1;
        }
    }
    if !found {
        args.insert(0, expected.to_owned());
        args.insert(0, "--mode".to_owned());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_frame_without_images_is_the_text_only_frame() {
        assert_eq!(
            prompt_frame("turn-1", "hi", &[]).to_string(),
            r#"{"id":"turn-1","message":"hi","type":"prompt"}"#
        );
    }

    #[test]
    fn prompt_frame_with_images_carries_base64_entries() {
        let images = [ImageInput {
            mime_type: "image/png".to_owned(),
            data: b"foo".to_vec(),
        }];
        assert_eq!(
            prompt_frame("turn-1", "look", &images),
            json!({
                "id": "turn-1",
                "type": "prompt",
                "message": "look",
                "images": [{"type": "image", "data": "Zm9v", "mimeType": "image/png"}],
            })
        );
    }
}
