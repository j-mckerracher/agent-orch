//! GitHub Copilot ACP interactive adapter.
//!
//! Runs `copilot --acp` as one long-lived process speaking NDJSON JSON-RPC 2.0
//! over stdio (Agent Client Protocol, protocolVersion 1). The handle owns the
//! child's sole stdin writer and correlates responses by request id. Permission
//! requests surface as approvals. Process exits remain transport facts; they
//! never establish task success.
//!
//! Wire frames were recorded from Copilot CLI 1.0.114 (DPES-1182 spike).
//! Updated: 2026-11-21.

use async_trait::async_trait;
use orchestrator_runtime::{
    ChildSupervisor, LaunchRequest, StdinWriter, SupervisionEvent, SupervisorError,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use uuid::Uuid;

use crate::contract::{
    AgentCapabilities, AgentError, AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest,
    ApprovalDecision, ImageInput, InteractiveAgentHandle, Result, SteerOutcome, TurnControlSupport,
    TurnOutcome,
};
use crate::copilot_parser::sanitize;
use crate::omp::transport::encode_base64;
use crate::usage::{
    acp_cost_report, copilot_prompt_usage, copilot_usage_update_cost,
    copilot_usage_update_occupancy, AcpCostLedger, AcpCostSample, ContextOccupancy, ReportedCost,
    UsageReport,
};
use orchestrator_runtime::process_tree::RunMarker;

/// How long `cancel` reads on for the process exit, which carries the turn's last spend.
const EXIT_READ_WAIT: Duration = Duration::from_secs(10);

/// Starts Copilot in ACP mode. Stateless; each spawn owns its own child.
#[derive(Debug, Default, Clone, Copy)]
pub struct CopilotAcpAdapter;

impl CopilotAcpAdapter {
    /// Capabilities of `copilot --acp`.
    ///
    /// Inherent rather than `RoutableAdapter`: `AgentAdapter::spawn` cannot carry
    /// a model or a resume id, so routing wiring waits for that.
    pub fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            streaming: true,          // next_event decodes session/update notifications.
            interactive_input: true,  // send_turn writes session/prompt on the live session.
            structured_output: true,  // every frame is a JSON-RPC 2.0 object with typed fields.
            cancellation: true,       // cancel closes stdin and kills the process tree.
            session_resumption: true, // resume sends session/load when loadSession is advertised.
            approvals: true,          // session/request_permission surfaces as ApprovalRequested.
            model_selection: true,    // spawn_interactive pins the model before any prompt.
        }
    }

    /// Start `copilot --acp`, initialize, open or load a session, and pin `model`.
    ///
    /// The request argument array gets `--acp` added when absent. The prompt never
    /// travels in argv.
    pub async fn spawn_interactive(
        &self,
        request: AgentLaunchRequest,
        model: &str,
        resume: Option<String>,
    ) -> Result<CopilotAcpHandle> {
        self.spawn_interactive_with_permissions(request, model, resume, false)
            .await
    }

    /// [`Self::spawn_interactive`], optionally enabling Copilot's Assisted permission mode
    /// (`allow_all` = `auto`) over ACP after pinning `model`.
    pub async fn spawn_interactive_with_permissions(
        &self,
        mut request: AgentLaunchRequest,
        model: &str,
        resume: Option<String>,
        assisted: bool,
    ) -> Result<CopilotAcpHandle> {
        if !request.args.iter().any(|argument| argument == "--acp") {
            request.args.insert(0, "--acp".to_owned());
        }
        let cwd = request.working_dir.to_string_lossy().into_owned();
        let launch = LaunchRequest {
            git_guard: request.git_guard,
            program: request.program,
            args: request.args,
            working_dir: request.working_dir,
            // The shared baseline only: Copilot takes no provider variable.
            env_names: Vec::new(),
        };
        let (supervisor, stdin) = ChildSupervisor::launch_with_stdin(&launch)?;
        let mut handle = CopilotAcpHandle::new(supervisor, stdin);

        let init = handle
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {
                        "fs": {"readTextFile": false, "writeTextFile": false},
                        "terminal": false,
                    },
                    "clientInfo": {"name": "orchestrator-agents", "version": "0.0.0"},
                }),
            )
            .await?;
        let (session_id, result) = match resume {
            Some(session_id) => {
                let load_session = init
                    .pointer("/agentCapabilities/loadSession")
                    .and_then(Value::as_bool)
                    == Some(true);
                if !load_session {
                    return Err(AgentError::Unavailable(
                        "Copilot ACP did not advertise loadSession".to_owned(),
                    ));
                }
                let params = json!({"sessionId": session_id, "cwd": cwd, "mcpServers": []});
                let result = handle.request("session/load", params).await?;
                (session_id, result)
            }
            None => {
                let result = handle
                    .request("session/new", json!({"cwd": cwd, "mcpServers": []}))
                    .await?;
                let session_id = result["sessionId"]
                    .as_str()
                    .ok_or_else(|| {
                        AgentError::Protocol("session/new result has no sessionId".to_owned())
                    })?
                    .to_owned();
                (session_id, result)
            }
        };
        let uuid = Uuid::parse_str(&session_id).map_err(|error| {
            AgentError::Protocol(format!("Copilot session id is not a UUID: {error}"))
        })?;

        handle.session_id = session_id.clone();
        handle.accepts_images = init
            .pointer("/agentCapabilities/promptCapabilities/image")
            .and_then(Value::as_bool)
            == Some(true);
        handle.mode_ids = result
            .pointer("/modes/availableModes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|mode| mode["id"].as_str().map(str::to_owned))
            .collect();
        handle
            .request(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": "model", "value": model}),
            )
            .await?;
        if assisted {
            handle
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": "allow_all", "value": "auto"}),
                )
                .await?;
        }
        // Queued events from the handshake (for example history replay on load) follow.
        handle
            .events
            .push_front(AgentEvent::SessionStarted { session_id: uuid });
        Ok(handle)
    }
}

/// A supervisor event the drain did not judge. The request loop and the pump read these in order.
enum Held {
    Line(String),
    Exit(Option<i32>),
}

/// Whether a stdout line is a JSON-RPC response: it has an id and no method.
fn is_response(line: &str) -> bool {
    serde_json::from_str::<Value>(line)
        .is_ok_and(|message| message.get("method").is_none() && message.get("id").is_some())
}

/// A live `copilot --acp` session. Owns the child's sole stdin writer.
pub struct CopilotAcpHandle {
    supervisor: ChildSupervisor,
    stdin: StdinWriter,
    next_id: i64,
    session_id: String,
    mode_ids: Vec<String>,
    /// Whether `initialize` advertised `agentCapabilities.promptCapabilities.image`. Without it the
    /// session is sent no image block.
    accepts_images: bool,
    /// Request id of the in-flight `session/prompt`, if a turn is running.
    prompt_id: Option<i64>,
    /// Issued approval id to the JSON-RPC id of the server's permission request.
    pending_permissions: HashMap<Uuid, i64>,
    events: VecDeque<AgentEvent>,
    /// Usage of each `session/prompt` answered since the last drain.
    usage: Vec<UsageReport>,
    /// Latest valid context occupancy for the current turn, from `usage_update`.
    context_occupancy: Option<ContextOccupancy>,
    /// Cumulative spend ledger for `usage_update` notifications in this session.
    cost_ledger: AcpCostLedger,
    /// Spend from `usage_update` during the in-flight prompt, not yet on its receipt.
    turn_cost_nanos: u64,
    /// Whether the cost baseline was continuous, and bounded by a sample taken between prompts,
    /// when the in-flight prompt started.
    turn_spend_complete: bool,
    /// The ledger epoch when the in-flight prompt started. A change means spend was not continuous.
    turn_epoch: u64,
    /// Supervisor events the drain held back, in order, for the request loop or the pump.
    held: VecDeque<Held>,
    /// Turns started on this session, and the turn count when a known cost sample last arrived
    /// between prompts. Only such a sample bounds the spend of the turn before it.
    turns: u64,
    boundary_turn: u64,
    /// First protocol violation. A violated session fails at exit, even after a completed turn.
    violation: Option<String>,
    turn_outcome: Option<TurnOutcome>,
    /// The error text of the last failed prompt. A failed turn's exit reason carries it.
    turn_failure: Option<String>,
    /// Last non-empty sanitized stderr line, retained across reads for early-exit diagnostics.
    last_stderr: Option<String>,
    cancelled: bool,
    exited: bool,
    code: Option<i32>,
}

impl CopilotAcpHandle {
    fn new(supervisor: ChildSupervisor, stdin: StdinWriter) -> Self {
        Self {
            supervisor,
            stdin,
            next_id: 1,
            session_id: String::new(),
            mode_ids: Vec::new(),
            accepts_images: false,
            prompt_id: None,
            pending_permissions: HashMap::new(),
            events: VecDeque::new(),
            usage: Vec::new(),
            context_occupancy: None,
            cost_ledger: AcpCostLedger::new(),
            turn_cost_nanos: 0,
            turn_spend_complete: false,
            turn_epoch: 0,
            held: VecDeque::new(),
            turns: 0,
            boundary_turn: 0,
            violation: None,
            turn_outcome: None,
            turn_failure: None,
            last_stderr: None,
            cancelled: false,
            exited: false,
            code: None,
        }
    }

    /// The ACP session id, which names the session's state under `~/.copilot/session-state`.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Latest valid context occupancy reported for the current turn.
    pub fn context_occupancy(&self) -> Option<ContextOccupancy> {
        self.context_occupancy
    }

    /// Switch to the plan session mode. The runtime enforces plan mode.
    pub async fn set_plan_mode(&mut self) -> Result<()> {
        self.set_mode("#plan").await
    }

    /// Switch back to agent mode, for the execute turn after a plan.
    pub async fn set_agent_mode(&mut self) -> Result<()> {
        self.set_mode("#agent").await
    }

    async fn set_mode(&mut self, suffix: &str) -> Result<()> {
        if self.prompt_id.is_some() {
            return Err(AgentError::Protocol(
                "cannot change mode while a turn is running".to_owned(),
            ));
        }
        let mode_id = self
            .mode_ids
            .iter()
            .find(|id| id.ends_with(suffix))
            .cloned()
            .ok_or_else(|| {
                AgentError::Protocol(format!(
                    "Copilot advertised no session mode ending {suffix}"
                ))
            })?;
        self.request(
            "session/set_mode",
            json!({"sessionId": self.session_id, "modeId": mode_id}),
        )
        .await?;
        Ok(())
    }

    fn next_request_id(&mut self) -> i64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn send(&mut self, frame: Value) -> Result<()> {
        self.stdin.write_line(&frame.to_string()).await?;
        Ok(())
    }

    /// Send a request and wait for its response. Notifications that arrive first are queued.
    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_request_id();
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await?;
        loop {
            let message = self.read_message(method).await?;
            if message.get("method").is_none() && message.get("id") == Some(&json!(id)) {
                return result_of(message);
            }
            if let Some(event) = self.translate(message) {
                self.events.push_back(event);
            }
        }
    }

    fn record_stderr(&mut self, line: &str) {
        let sanitized = crate::copilot_parser::sanitize(line);
        if !sanitized.is_empty() {
            self.last_stderr = Some(sanitized);
        }
    }

    fn early_exit_error(&self, awaiting: &str) -> AgentError {
        let detail = match &self.last_stderr {
            Some(stderr) => format!(": {stderr}"),
            None => String::new(),
        };
        AgentError::Protocol(format!(
            "copilot --acp exited before answering {awaiting}{detail}"
        ))
    }

    /// Next stdout frame during a request. Malformed JSON here is a protocol error.
    async fn read_message(&mut self, awaiting: &str) -> Result<Value> {
        match self.held.pop_front() {
            Some(Held::Line(line)) => {
                return serde_json::from_str(&line).map_err(|error| {
                    AgentError::Protocol(format!("malformed JSON from copilot --acp: {error}"))
                });
            }
            Some(Held::Exit(code)) => {
                self.record_exit(code);
                self.events
                    .push_back(AgentEvent::SessionExited { exit_code: code });
                return Err(self.early_exit_error(awaiting));
            }
            None => {}
        }
        loop {
            match self.supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    return serde_json::from_str(&line).map_err(|error| {
                        AgentError::Protocol(format!("malformed JSON from copilot --acp: {error}"))
                    });
                }
                Some(SupervisionEvent::StderrLine(line)) => self.record_stderr(&line),
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.record_exit(code);
                    self.events
                        .push_back(AgentEvent::SessionExited { exit_code: code });
                    return Err(self.early_exit_error(awaiting));
                }
                None => return Err(SupervisorError::NoExit.into()),
            }
        }
    }

    /// Turn one inbound frame into a canonical event, if it maps to one.
    fn translate(&mut self, message: Value) -> Option<AgentEvent> {
        match message.get("method").and_then(Value::as_str) {
            Some("session/request_permission") => Some(self.approval_request(&message)),
            Some("session/update") => {
                let update = &message["params"]["update"];
                if update["sessionUpdate"].as_str() == Some("usage_update") {
                    self.handle_usage_update(&message);
                    return None;
                }
                session_update_event(update)
            }
            // ponytail: other server requests are ignored. fs and terminal are advertised false.
            Some(_) => None,
            None => self.prompt_finished(&message),
        }
    }

    fn handle_usage_update(&mut self, message: &Value) {
        let Some(session_id) = message.pointer("/params/sessionId").and_then(Value::as_str) else {
            return;
        };
        if self.session_id.is_empty() || session_id != self.session_id {
            return;
        }
        let Some(update) = message.pointer("/params/update").and_then(Value::as_object) else {
            self.context_occupancy = None;
            return;
        };
        self.context_occupancy = copilot_usage_update_occupancy(update);
        let sample = copilot_usage_update_cost(update);
        // Only a sample taken between prompts bounds the spend of the turn before it.
        if matches!(sample, AcpCostSample::KnownUsdNanos(_)) && self.prompt_id.is_none() {
            self.boundary_turn = self.turns;
        }
        let Some(delta) = self.cost_ledger.record(session_id, sample) else {
            return;
        };
        if self.prompt_id.is_some() {
            // Joins this turn's receipt when its prompt finishes, if the whole turn was observed.
            self.turn_cost_nanos = self.turn_cost_nanos.saturating_add(delta.nanos);
        } else if self.turn_is_whole() {
            // Between prompts there is no receipt to join, so its token counts stay unknown. Spend
            // that spans a silent turn is partial, and spend before any turn is not a turn's.
            self.usage
                .push(acp_cost_report(delta.receipt_key, delta.nanos));
        }
    }

    /// Translates one stdout line. A line that is not JSON is a protocol violation.
    fn translate_line(&mut self, line: &str) -> Option<AgentEvent> {
        match serde_json::from_str::<Value>(line) {
            Ok(message) => self.translate(message),
            Err(error) => Some(self.protocol_violation(format!("malformed JSON: {error}"))),
        }
    }

    /// The process ended while a turn was in flight. That turn will not finish, so its spend
    /// stands alone as a cost-only receipt, if the whole turn was observed.
    fn record_exit(&mut self, code: Option<i32>) {
        self.exited = true;
        self.code = code;
        if let Some(prompt_id) = self.prompt_id.take() {
            if let Some(nanos) = self.whole_turn_spend() {
                self.usage
                    .push(acp_cost_report(format!("prompt:{prompt_id}:cost"), nanos));
            }
        }
    }

    /// Takes the turn's spend, if the whole turn was observed. A partial turn's spend is dropped,
    /// so the summary estimates that turn from its tokens instead of an undercount.
    fn whole_turn_spend(&mut self) -> Option<u64> {
        let spend = std::mem::take(&mut self.turn_cost_nanos);
        (spend > 0 && self.turn_is_whole()).then_some(spend)
    }

    /// Whether the turn in flight, or the last turn, was observed whole: its baseline was
    /// continuous from its start, and no reset happened since.
    fn turn_is_whole(&self) -> bool {
        self.turn_spend_complete && self.cost_ledger.epoch() == self.turn_epoch
    }

    /// Translates the frames the supervisor already buffered, without waiting. Frames read while no
    /// prompt is in flight are judged against that state, not the next turn's. A response read then
    /// is held for the request loop or the pump, which read it in order, and so is all that follows.
    fn drain_buffered(&mut self) {
        while let Some(event) = self.supervisor.try_next_event() {
            let held = !self.held.is_empty();
            match event {
                SupervisionEvent::StdoutLine(line) => {
                    if held || (self.prompt_id.is_none() && is_response(&line)) {
                        self.held.push_back(Held::Line(line));
                    } else if let Some(event) = self.translate_line(&line) {
                        self.events.push_back(event);
                    }
                }
                SupervisionEvent::StderrLine(line) => self.record_stderr(&line),
                SupervisionEvent::Exited { code, .. } => {
                    if held {
                        self.held.push_back(Held::Exit(code));
                    } else {
                        self.record_exit(code);
                        self.events
                            .push_back(AgentEvent::SessionExited { exit_code: code });
                    }
                    return;
                }
            }
        }
    }

    fn approval_request(&mut self, message: &Value) -> AgentEvent {
        let Some(jsonrpc_id) = message.get("id").and_then(Value::as_i64) else {
            return self
                .protocol_violation("session/request_permission without an integer id".to_owned());
        };
        let tool_call = &message["params"]["toolCall"];
        let approval_id = Uuid::new_v4();
        self.pending_permissions.insert(approval_id, jsonrpc_id);
        AgentEvent::ApprovalRequested {
            approval_id,
            description: format!(
                "{}: {}",
                text(&tool_call["kind"]),
                text(&tool_call["title"])
            ),
        }
    }

    fn prompt_finished(&mut self, message: &Value) -> Option<AgentEvent> {
        let prompt_id = self.prompt_id?;
        if message.get("id").and_then(Value::as_i64) != Some(prompt_id) {
            return None;
        }
        self.prompt_id = None;
        let receipt_key = format!("prompt:{prompt_id}");
        // A partial turn's spend is dropped, so its receipt has no cost and is estimated instead.
        let spend = self.whole_turn_spend();
        match copilot_prompt_usage(message, &receipt_key) {
            Some(mut report) => {
                report.cost = spend.map(|nanos| ReportedCost {
                    nanos,
                    currency: "USD".to_owned(),
                });
                self.usage.push(report);
            }
            None => {
                if let Some(nanos) = spend {
                    self.usage.push(acp_cost_report(receipt_key, nanos));
                }
            }
        }
        // A JSON-RPC error has no result, so it fails the turn instead of hanging the caller.
        let outcome = match message
            .pointer("/result/stopReason")
            .and_then(Value::as_str)
        {
            Some("end_turn") => TurnOutcome::Success,
            Some("cancelled") => TurnOutcome::Interrupted,
            _ => TurnOutcome::Failure,
        };
        // A failed prompt's JSON-RPC error message is the turn's failure text.
        self.turn_failure = message
            .pointer("/error/message")
            .and_then(Value::as_str)
            .map(sanitize)
            .filter(|failure| !failure.is_empty());
        self.turn_outcome = Some(outcome);
        Some(AgentEvent::TurnFinished { outcome })
    }

    fn protocol_violation(&mut self, message: String) -> AgentEvent {
        self.violation.get_or_insert_with(|| message.clone());
        AgentEvent::ProtocolError { message }
    }

    fn outcome(&self) -> AgentExit {
        if self.cancelled {
            return AgentExit::Cancelled {
                code: self.code,
                last_message: None,
            };
        }
        match (self.code, self.turn_outcome) {
            (Some(code), _) if code != 0 => AgentExit::Failed {
                code: Some(code),
                reason: Some(format!("copilot --acp exited with code {code}")),
            },
            _ if self.violation.is_some() => AgentExit::Failed {
                code: self.code,
                reason: self
                    .violation
                    .as_ref()
                    .map(|violation| format!("protocol violation: {violation}")),
            },
            (_, Some(TurnOutcome::Failure)) => AgentExit::Failed {
                code: self.code,
                reason: Some(match &self.turn_failure {
                    Some(failure) => format!("Copilot ACP turn ended with a failure: {failure}"),
                    None => "Copilot ACP turn ended with a failure".to_owned(),
                }),
            },
            (_, Some(TurnOutcome::Success)) => AgentExit::Completed {
                code: self.code,
                last_message: None,
            },
            _ => AgentExit::Failed {
                code: self.code,
                reason: Some("copilot --acp exited before a turn finished".to_owned()),
            },
        }
    }
}

#[async_trait]
impl AgentHandle for CopilotAcpHandle {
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
        self.drain_buffered();
        std::mem::take(&mut self.usage)
    }

    async fn next_event(&mut self) -> Result<Option<AgentEvent>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        loop {
            match self.held.pop_front() {
                Some(Held::Line(line)) => {
                    if let Some(event) = self.translate_line(&line) {
                        return Ok(Some(event));
                    }
                    continue;
                }
                Some(Held::Exit(code)) => {
                    self.record_exit(code);
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
                None => {}
            }
            if self.exited {
                return Ok(None);
            }
            match self.supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    if let Some(event) = self.translate_line(&line) {
                        return Ok(Some(event));
                    }
                }
                Some(SupervisionEvent::StderrLine(line)) => self.record_stderr(&line),
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.record_exit(code);
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
                None => return Ok(None),
            }
        }
    }

    async fn cancel(&mut self) -> Result<()> {
        if self.cancelled || self.exited {
            return Ok(());
        }
        self.cancelled = true;
        self.stdin.close();
        self.supervisor.cancel().await;
        // The exit event flushes the turn's spend, so it is read here, before take_usage can run.
        let mut read = Vec::new();
        let _ = tokio::time::timeout(EXIT_READ_WAIT, async {
            while !self.exited {
                match self.next_event().await {
                    Ok(Some(event)) => read.push(event),
                    _ => break,
                }
            }
        })
        .await;
        // The events read here stay ahead of any read later, in the order they arrived.
        for event in read.into_iter().rev() {
            self.events.push_front(event);
        }
        Ok(())
    }

    async fn wait(&mut self) -> Result<AgentExit> {
        if self.exited {
            return Ok(self.outcome());
        }
        self.stdin.close();
        while let Some(event) = self.next_event().await? {
            if matches!(event, AgentEvent::SessionExited { .. }) {
                return Ok(self.outcome());
            }
        }
        Err(SupervisorError::NoExit.into())
    }
}

#[async_trait]
impl InteractiveAgentHandle for CopilotAcpHandle {
    async fn send_turn(&mut self, prompt: &str, images: &[ImageInput]) -> Result<()> {
        // try_exited catches a child that died before its exit event was read.
        if self.exited || self.supervisor.try_exited().unwrap_or(false) {
            return Err(AgentError::Protocol(
                "copilot --acp session already exited".to_owned(),
            ));
        }
        if self.prompt_id.is_some() {
            return Err(AgentError::Protocol("a turn is already running".to_owned()));
        }
        // Buffered frames were written before this prompt, so they belong to no turn.
        self.drain_buffered();
        if !images.is_empty() && !self.accepts_images {
            return Err(AgentError::ImagesUnsupported(
                "Copilot ACP did not advertise image prompts".to_owned(),
            ));
        }
        let id = self.next_request_id();
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": self.session_id,
                "prompt": prompt_blocks(prompt, images),
            },
        });
        self.send(frame).await?;
        self.prompt_id = Some(id);
        self.turns += 1;
        // The baseline must be a sample taken between the previous turn and this one. A sample taken
        // during an older turn does not bound it, so this turn would span that turn's spend.
        let fresh = self.boundary_turn + 1 >= self.turns;
        self.turn_spend_complete = self.cost_ledger.is_continuous(&self.session_id) && fresh;
        self.turn_epoch = self.cost_ledger.epoch();
        self.context_occupancy = None;
        Ok(())
    }

    async fn respond_approval(
        &mut self,
        approval_id: Uuid,
        decision: ApprovalDecision,
    ) -> Result<()> {
        let jsonrpc_id = self
            .pending_permissions
            .remove(&approval_id)
            .ok_or_else(|| {
                AgentError::Protocol(format!("approval id {approval_id} is not pending"))
            })?;
        // ponytail: ACP has no denial-reason field, so Deny { reason } sends reject_once only.
        let option_id = match decision {
            ApprovalDecision::Approve => "allow_once",
            ApprovalDecision::Deny { .. } => "reject_once",
        };
        self.send(json!({
            "jsonrpc": "2.0",
            "id": jsonrpc_id,
            "result": {"outcome": {"outcome": "selected", "optionId": option_id}},
        }))
        .await
    }

    fn turn_control(&self) -> TurnControlSupport {
        TurnControlSupport::NativeInterrupt
    }

    async fn interrupt_turn(&mut self) -> Result<()> {
        if self.exited || self.supervisor.try_exited().unwrap_or(false) {
            return Err(AgentError::Protocol(
                "copilot --acp session already exited".to_owned(),
            ));
        }
        if self.prompt_id.is_none() {
            return Err(AgentError::Protocol("no turn is running".to_owned()));
        }
        let frame = json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": self.session_id},
        });
        self.send(frame).await?;
        Ok(())
    }

    async fn steer_turn(&mut self, _prompt: &str) -> Result<SteerOutcome> {
        if self.exited || self.supervisor.try_exited().unwrap_or(false) {
            return Err(AgentError::Protocol(
                "copilot --acp session already exited".to_owned(),
            ));
        }
        if self.prompt_id.is_none() {
            return Err(AgentError::Protocol("no turn is running".to_owned()));
        }
        Ok(SteerOutcome::Unsupported)
    }
}

fn result_of(message: Value) -> Result<Value> {
    match message.get("error") {
        Some(error) => Err(AgentError::Protocol(format!(
            "Copilot ACP request failed: {error}"
        ))),
        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
    }
}

fn session_update_event(update: &Value) -> Option<AgentEvent> {
    match update["sessionUpdate"].as_str()? {
        "agent_message_chunk" => Some(AgentEvent::MessageDelta {
            text: text(&update["content"]["text"]),
        }),
        "agent_thought_chunk" => Some(AgentEvent::ThinkingDelta {
            text: text(&update["content"]["text"]),
        }),
        "tool_call" => Some(AgentEvent::ToolStarted {
            tool_id: text(&update["toolCallId"]),
            name: text(&update["kind"]),
            summary: text(&update["title"]),
        }),
        "tool_call_update" => {
            let success = match update["status"].as_str()? {
                "completed" => true,
                "failed" => false,
                _ => return None,
            };
            Some(AgentEvent::ToolFinished {
                tool_id: text(&update["toolCallId"]),
                success,
                summary: first_text(&update["content"]),
            })
        }
        // Unknown updates (plan, usage, commands, config) are ignored by design.
        _ => None,
    }
}

/// The first `content[].content.text` block, or empty when there is none.
fn first_text(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|item| item.pointer("/content/text").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// The `session/prompt` content blocks: the text block, then one base64 image block per image.
/// Without images this is the text block alone, as before. With images, an empty text block is
/// left out.
pub fn prompt_blocks(text: &str, images: &[ImageInput]) -> Value {
    let mut blocks = Vec::new();
    if images.is_empty() || !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    blocks.extend(images.iter().map(|image| {
        json!({"type": "image", "mimeType": image.mime_type, "data": encode_base64(&image.data)})
    }));
    Value::Array(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> ImageInput {
        ImageInput {
            mime_type: "image/png".to_owned(),
            data: b"foo".to_vec(),
        }
    }

    #[test]
    fn prompt_blocks_without_images_is_the_text_block_alone() {
        assert_eq!(
            prompt_blocks("hi", &[]),
            json!([{"type": "text", "text": "hi"}])
        );
    }

    #[test]
    fn prompt_blocks_with_images_puts_each_image_after_the_text() {
        assert_eq!(
            prompt_blocks("look", &[image()]),
            json!([
                {"type": "text", "text": "look"},
                {"type": "image", "mimeType": "image/png", "data": "Zm9v"},
            ])
        );
    }

    #[test]
    fn prompt_blocks_with_images_and_no_text_omits_the_empty_text_block() {
        assert_eq!(
            prompt_blocks("", &[image()]),
            json!([{"type": "image", "mimeType": "image/png", "data": "Zm9v"}])
        );
    }

    /// A usage_update notification for session `sess-1`, with a USD cost.
    #[cfg(unix)]
    fn usage_update_frame(used: u64, amount: f64) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "sess-1",
                "update": {
                    "sessionUpdate": "usage_update",
                    "used": used,
                    "size": 100_000,
                    "cost": {"amount": amount, "currency": "USD"},
                },
            },
        })
    }

    /// A handle over a child that prints nothing, so the test alone supplies its frames.
    #[cfg(unix)]
    async fn silent_handle(session_id: &str) -> CopilotAcpHandle {
        let launch = LaunchRequest {
            git_guard: orchestrator_runtime::GitGuard::None,
            program: "/bin/sleep".into(),
            args: vec!["60".to_owned()],
            working_dir: std::env::current_dir().expect("current directory"),
            env_names: Vec::new(),
        };
        let (supervisor, stdin) = ChildSupervisor::launch_with_stdin(&launch).expect("launch");
        let mut handle = CopilotAcpHandle::new(supervisor, stdin);
        handle.session_id = session_id.to_owned();
        handle
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_frame_read_between_whole_turns_is_spend_of_the_last_turn() {
        let mut handle = silent_handle("sess-1").await;
        // One turn ended whole, set above the frames: no prompt is in flight for them.
        handle.turns = 1;
        handle.turn_spend_complete = true;
        handle.turn_epoch = handle.cost_ledger.epoch();
        assert!(handle.translate(usage_update_frame(12_000, 0.05)).is_none());
        assert!(handle
            .translate(usage_update_frame(48_000, 0.125))
            .is_none());
        let reports = handle.take_usage();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].receipt_key, "acp-cost:sess-1:0:125000000");
        assert_eq!(reports[0].input_tokens, None);
        assert_eq!(
            reports[0].cost,
            Some(ReportedCost {
                nanos: 75_000_000,
                currency: "USD".to_owned(),
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spend_read_before_any_turn_is_not_attributed_to_one() {
        let mut handle = silent_handle("sess-1").await;
        // Setup samples only establish a baseline. No turn has run, so no receipt is written.
        assert!(handle.translate(usage_update_frame(12_000, 0.05)).is_none());
        assert!(handle
            .translate(usage_update_frame(48_000, 0.125))
            .is_none());
        assert!(handle.take_usage().is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_frame_read_after_the_last_prompt_waits_for_the_next_take() {
        let mut handle = silent_handle("sess-1").await;
        // One turn ended whole: its baseline was continuous from its start.
        handle.turns = 1;
        handle.turn_spend_complete = true;
        handle.turn_epoch = handle.cost_ledger.epoch();
        // The last prompt is answered first. The usage frames then arrive with no prompt in flight,
        // as they do before a session retires.
        handle.prompt_id = Some(4);
        handle.translate(json!({"jsonrpc": "2.0", "id": 4, "result": {"stopReason": "end_turn"}}));
        assert!(handle.translate(usage_update_frame(12_000, 0.05)).is_none());
        assert!(handle
            .translate(usage_update_frame(48_000, 0.125))
            .is_none());
        let reports = handle.take_usage();
        assert_eq!(reports.len(), 1, "{reports:?}");
        assert_eq!(reports[0].receipt_key, "acp-cost:sess-1:0:125000000");
        assert!(
            handle.take_usage().is_empty(),
            "a taken report is not taken again"
        );
    }
}
