//! Codex `app-server` interactive adapter (DPES-1183).
//!
//! One long-lived `codex app-server --listen stdio://` process speaks
//! newline-delimited JSON-RPC. The caller starts or resumes a thread, sends
//! turns, receives plan proposals, and answers command and file-change
//! approvals. Plan mode is gated behind the `experimentalApi` capability
//! that the handshake requests.
//!
//! Spec decisions taken here, pending owner confirmation (DPES-1183 Q11, Q13,
//! Q14, Q15, Q16): see the doc comment on each item.

use crate::contract::{
    AgentCapabilities, AgentError, AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest,
    ApprovalDecision, ImageInput, InteractiveAgentHandle, Result, SteerOutcome, TurnControlSupport,
    TurnOutcome,
};
use crate::omp::transport::encode_base64;
use async_trait::async_trait;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_runtime::process_tree::RunMarker;
use orchestrator_runtime::{
    ChildSupervisor, LaunchRequest, StdinWriter, SupervisionEvent, SupervisorError,
};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use uuid::Uuid;

/// Parent variables Codex needs beyond the baseline allowlist. Mirrors
/// `codex_adapter::PROVIDER_ENV`, which is private to that module.
const PROVIDER_ENV: &[&str] = &[
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT",
    "CODEX_HOME",
];

/// The sandbox and approval policy one session runs under. The thread takes the approval policy,
/// reviewer and sandbox at start. Each turn sends `sandbox_policy`, which Codex applies to that
/// turn and the ones after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CodexSessionProfile {
    approval_policy: &'static str,
    /// Where approval requests are reviewed. `None` keeps them with the user.
    approvals_reviewer: Option<&'static str>,
    sandbox: &'static str,
    sandbox_type: &'static str,
    network_access: bool,
}

impl CodexSessionProfile {
    /// Read-only, with approvals kept with the user. Every session ran under this before profiles.
    pub const RESTRICTED: Self = Self {
        approval_policy: "on-request",
        approvals_reviewer: None,
        sandbox: "read-only",
        sandbox_type: "readOnly",
        network_access: false,
    };
    /// Writes in the workspace with network access, and sends approval requests to automatic
    /// review, as `codex exec --approve-for-me` does.
    pub const AUTO: Self = Self {
        approval_policy: "on-request",
        approvals_reviewer: Some("auto_review"),
        sandbox: "workspace-write",
        sandbox_type: "workspaceWrite",
        network_access: true,
    };

    /// The profile for a permission level. Full and Extended have no session profile.
    pub fn for_level(level: PermissionLevel) -> Option<Self> {
        match level {
            PermissionLevel::Restricted => Some(Self::RESTRICTED),
            PermissionLevel::Auto => Some(Self::AUTO),
            PermissionLevel::Full | PermissionLevel::Extended => None,
        }
    }

    /// The turn's `sandboxPolicy`. `writableRoots` is left at its default.
    fn sandbox_policy(&self) -> Value {
        json!({"networkAccess": self.network_access, "type": self.sandbox_type})
    }
}

/// The `thread/start` params for one profile. `approvalsReviewer` is sent only when set.
fn thread_start_params(profile: CodexSessionProfile, cwd: &str, model: &str) -> Value {
    let mut params = json!({
        "approvalPolicy": profile.approval_policy,
        "cwd": cwd,
        "model": model,
        "sandbox": profile.sandbox,
    });
    if let Some(reviewer) = profile.approvals_reviewer {
        params["approvalsReviewer"] = json!(reviewer);
    }
    params
}

/// Launches `codex app-server` for interactive, plan-capable sessions.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexAppServerAdapter;

impl CodexAppServerAdapter {
    pub fn new() -> Self {
        Self
    }

    /// Capabilities of an app-server session.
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

    /// Start `codex app-server`, complete the handshake, then start or resume a thread.
    ///
    /// `request.program` is the executable. `request.args` is ignored because
    /// the protocol fixes argv to `app-server --listen stdio://`. The first
    /// event is `SessionStarted`.
    pub async fn spawn_interactive(
        &self,
        request: AgentLaunchRequest,
        model: &str,
        resume: Option<String>,
    ) -> Result<CodexAppServerHandle> {
        self.spawn_interactive_with_profile(request, model, resume, CodexSessionProfile::RESTRICTED)
            .await
    }

    /// [`Self::spawn_interactive`] under `profile`'s sandbox and approval policy.
    pub async fn spawn_interactive_with_profile(
        &self,
        request: AgentLaunchRequest,
        model: &str,
        resume: Option<String>,
        profile: CodexSessionProfile,
    ) -> Result<CodexAppServerHandle> {
        let cwd = request.working_dir.to_string_lossy().into_owned();
        let (supervisor, stdin) = ChildSupervisor::launch_with_stdin(&LaunchRequest {
            git_guard: request.git_guard,
            program: request.program,
            args: vec![
                "app-server".to_owned(),
                "--listen".to_owned(),
                "stdio://".to_owned(),
            ],
            working_dir: request.working_dir,
            env_names: PROVIDER_ENV.iter().map(|name| (*name).to_owned()).collect(),
        })?;
        let mut handle = CodexAppServerHandle::new(supervisor, stdin, model.to_owned(), profile);

        handle
            .rpc(
                "initialize",
                json!({
                    "capabilities": {"experimentalApi": true},
                    "clientInfo": {"name": "orchestrator-agents", "version": "0.0.0"},
                }),
            )
            .await?;
        handle.write(json!({"method": "initialized"})).await?;

        let thread = match resume {
            Some(thread_id) => {
                handle
                    .rpc("thread/resume", json!({"cwd": cwd, "threadId": thread_id}))
                    .await?
            }
            // The thread takes the profile's sandbox and approval policy at start.
            None => {
                handle
                    .rpc("thread/start", thread_start_params(profile, &cwd, model))
                    .await?
            }
        };
        let thread_id = thread["thread"]["id"]
            .as_str()
            .ok_or_else(|| AgentError::Protocol("thread response has no thread.id".to_owned()))?;
        handle.thread_id = thread_id.to_owned();
        let first = match Uuid::parse_str(thread_id) {
            Ok(session_id) => AgentEvent::SessionStarted { session_id },
            Err(_) => handle.record_protocol_error(format!("thread id is not a UUID: {thread_id}")),
        };
        handle.events.push_back(first);
        Ok(handle)
    }
}

/// One live `codex app-server` process bound to one thread.
pub struct CodexAppServerHandle {
    supervisor: ChildSupervisor,
    stdin: StdinWriter,
    next_id: u64,
    model: String,
    /// The sandbox and approval policy this thread and its turns run under.
    profile: CodexSessionProfile,
    thread_id: String,
    current_turn_id: Option<String>,
    plan_mode: bool,
    /// Approval ids issued to the caller and not yet answered.
    pending: HashMap<Uuid, PendingAnswer>,
    /// Stdout records read while waiting for a response. They are translated
    /// in `next_event`, so a request that races a response is never lost.
    inbox: VecDeque<Inbound>,
    /// Events that have no wire record (`SessionStarted`).
    events: VecDeque<AgentEvent>,
    turn_outcome: Option<TurnOutcome>,
    protocol_error: Option<String>,
    cancelled: bool,
    exited: bool,
    exit_code: Option<i32>,
}

enum Inbound {
    Line(String),
    Exited(Option<i32>),
}

enum PendingAnswer {
    /// Answered with a JSON-RPC response to this server request id.
    Request(Value),
    /// A proposed plan. Codex sends no request for it, so answering writes nothing
    /// (Q16 default). The next `send_turn` carries the caller's decision.
    Plan,
}

impl CodexAppServerHandle {
    fn new(
        supervisor: ChildSupervisor,
        stdin: StdinWriter,
        model: String,
        profile: CodexSessionProfile,
    ) -> Self {
        Self {
            supervisor,
            stdin,
            next_id: 1,
            model,
            profile,
            thread_id: String::new(),
            current_turn_id: None,
            // The handle starts in the plan phase.
            plan_mode: true,
            pending: HashMap::new(),
            inbox: VecDeque::new(),
            events: VecDeque::new(),
            turn_outcome: None,
            protocol_error: None,
            cancelled: false,
            exited: false,
            exit_code: None,
        }
    }

    /// Choose the collaboration mode for the next `send_turn`. Plan mode is the default.
    pub fn set_plan_mode(&mut self, plan_mode: bool) {
        self.plan_mode = plan_mode;
    }

    /// Send a request and wait for its response. Other records are queued.
    async fn rpc(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.write(json!({"id": id, "method": method, "params": params}))
            .await?;
        loop {
            match self.read_supervisor().await {
                Some(Inbound::Line(line)) => {
                    if let Some(answer) = answer_to(&line, id) {
                        return answer.map_err(|message| {
                            AgentError::Protocol(format!("{method} failed: {message}"))
                        });
                    }
                    self.inbox.push_back(Inbound::Line(line));
                }
                Some(Inbound::Exited(code)) => {
                    self.inbox.push_back(Inbound::Exited(code));
                    return Err(AgentError::Protocol(format!(
                        "app-server exited before answering {method}"
                    )));
                }
                None => {
                    return Err(AgentError::Protocol(format!(
                        "app-server closed its output before answering {method}"
                    )));
                }
            }
        }
    }

    async fn write(&mut self, frame: Value) -> Result<()> {
        self.stdin
            .write_line(&frame.to_string())
            .await
            .map_err(|error| {
                AgentError::Protocol(format!("failed to write to app-server: {error}"))
            })
    }

    /// The next stdout record or exit from the supervisor. Stderr is skipped.
    async fn read_supervisor(&mut self) -> Option<Inbound> {
        loop {
            match self.supervisor.next_event().await? {
                SupervisionEvent::StdoutLine(line) => return Some(Inbound::Line(line)),
                SupervisionEvent::StderrLine(_) => {}
                SupervisionEvent::Exited { code, .. } => return Some(Inbound::Exited(code)),
            }
        }
    }

    fn is_current_turn(&self, turn_id: Option<&str>) -> bool {
        turn_id.is_some() && turn_id == self.current_turn_id.as_deref()
    }

    /// Translate one stdout record into a canonical event. `None` means the record is ignored.
    fn translate(&mut self, line: &str) -> Option<AgentEvent> {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return Some(
                self.record_protocol_error(format!("app-server wrote a non-JSON line: {line}")),
            );
        };
        // A response with no pending request is not an event.
        let method = record.get("method").and_then(Value::as_str)?;
        let params = &record["params"];
        if let Some(rpc_id) = record.get("id") {
            return Some(self.server_request(method, rpc_id.clone(), params));
        }
        match method {
            "item/agentMessage/delta" => match params["delta"].as_str() {
                Some(text) => Some(AgentEvent::MessageDelta {
                    text: text.to_owned(),
                }),
                None => Some(
                    self.record_protocol_error("item/agentMessage/delta has no delta".to_owned()),
                ),
            },
            "item/completed"
                if params["item"]["type"] == "plan"
                    && self.is_current_turn(params["turnId"].as_str()) =>
            {
                let text = params["item"]["text"].as_str().unwrap_or("");
                if text.is_empty() {
                    return Some(
                        self.record_protocol_error("app-server sent an empty plan".to_owned()),
                    );
                }
                let approval_id = Uuid::new_v4();
                self.pending.insert(approval_id, PendingAnswer::Plan);
                Some(AgentEvent::PlanProposed {
                    approval_id,
                    plan: text.to_owned(),
                })
            }
            "turn/completed" if self.is_current_turn(params["turn"]["id"].as_str()) => {
                self.current_turn_id = None;
                let outcome = match params["turn"]["status"].as_str() {
                    Some("completed") => TurnOutcome::Success,
                    Some("interrupted") => TurnOutcome::Interrupted,
                    _ => TurnOutcome::Failure,
                };
                self.turn_outcome = Some(outcome);
                Some(AgentEvent::TurnFinished { outcome })
            }
            "error" => {
                let message = params["error"]["message"]
                    .as_str()
                    .unwrap_or("app-server error")
                    .to_owned();
                Some(self.record_protocol_error(message))
            }
            _ => None,
        }
    }

    /// Only the two approval requests are answered. Any other server request is
    /// reported as a protocol error and never answered (Q15 default), so the
    /// server may stall the turn until cancel.
    fn server_request(&mut self, method: &str, rpc_id: Value, params: &Value) -> AgentEvent {
        let description = match method {
            "item/commandExecution/requestApproval" => command_description(params),
            "item/fileChange/requestApproval" => file_change_description(params),
            _ => {
                return self
                    .record_protocol_error(format!("unsupported app-server request: {method}"))
            }
        };
        let approval_id = Uuid::new_v4();
        self.pending
            .insert(approval_id, PendingAnswer::Request(rpc_id));
        AgentEvent::ApprovalRequested {
            approval_id,
            description,
        }
    }

    fn record_protocol_error(&mut self, message: String) -> AgentEvent {
        if self.protocol_error.is_none() {
            self.protocol_error = Some(message.clone());
        }
        AgentEvent::ProtocolError { message }
    }

    /// Terminal outcome. A turn's own status decides `Completed` or `Failed`.
    /// A protocol error or a nonzero exit fails the run, as in the Pi adapter.
    fn outcome(&self) -> AgentExit {
        let code = self.exit_code;
        if self.cancelled {
            return AgentExit::Cancelled {
                code,
                last_message: None,
            };
        }
        let reason = if let Some(code) = code.filter(|code| *code != 0) {
            format!("app-server exited with code {code}")
        } else if let Some(message) = &self.protocol_error {
            format!("app-server protocol violation: {message}")
        } else if self.turn_outcome == Some(TurnOutcome::Failure) {
            "app-server reported a failed turn".to_owned()
        } else if self.turn_outcome == Some(TurnOutcome::Success) {
            return AgentExit::Completed {
                code,
                last_message: None,
            };
        } else {
            "app-server exited before a turn completed".to_owned()
        };
        AgentExit::Failed {
            code,
            reason: Some(reason),
        }
    }
}

/// The result of the response to request `id`, or `None` for any other record.
fn answer_to(line: &str, id: u64) -> Option<std::result::Result<Value, String>> {
    let record: Value = serde_json::from_str(line).ok()?;
    if record.get("method").is_some() || record.get("id") != Some(&json!(id)) {
        return None;
    }
    Some(match record.get("error") {
        Some(error) => Err(error["message"]
            .as_str()
            .unwrap_or("unknown error")
            .to_owned()),
        None => Ok(record.get("result").cloned().unwrap_or(Value::Null)),
    })
}

/// Q14 default: the command, with the agent's reason when it gives one.
fn command_description(params: &Value) -> String {
    let command = params["command"].as_str().unwrap_or("command execution");
    match params["reason"].as_str() {
        Some(reason) => format!("{command} ({reason})"),
        None => command.to_owned(),
    }
}

/// Q14 default: the agent's reason, or a generic label.
fn file_change_description(params: &Value) -> String {
    params["reason"]
        .as_str()
        .unwrap_or("file changes")
        .to_owned()
}

#[async_trait]
impl AgentHandle for CodexAppServerHandle {
    fn pid(&self) -> u32 {
        self.supervisor.pid()
    }
    fn run_marker(&self) -> Option<RunMarker> {
        Some(self.supervisor.run_marker())
    }

    fn try_exited(&self) -> std::io::Result<bool> {
        self.supervisor.try_exited()
    }

    async fn next_event(&mut self) -> Result<Option<AgentEvent>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        loop {
            let inbound = match self.inbox.pop_front() {
                Some(inbound) => inbound,
                None if self.exited => return Ok(None),
                None => match self.read_supervisor().await {
                    Some(inbound) => inbound,
                    None => return Ok(None),
                },
            };
            match inbound {
                Inbound::Line(line) => {
                    if let Some(event) = self.translate(&line) {
                        return Ok(Some(event));
                    }
                }
                Inbound::Exited(code) => {
                    self.exited = true;
                    self.exit_code = code;
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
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
        Ok(())
    }

    async fn wait(&mut self) -> Result<AgentExit> {
        if !self.exited {
            self.stdin.close();
            while let Some(event) = self.next_event().await? {
                if matches!(event, AgentEvent::SessionExited { .. }) {
                    break;
                }
            }
        }
        if !self.exited {
            return Err(SupervisorError::NoExit.into());
        }
        Ok(self.outcome())
    }
}

/// The `turn/start` input: the text item, then one inline image item per image, in the order sent.
/// The text item is left out only for an image turn with no text, so no empty text is sent.
fn turn_input(prompt: &str, images: &[ImageInput]) -> Vec<Value> {
    let mut input = Vec::with_capacity(images.len() + 1);
    if !prompt.is_empty() || images.is_empty() {
        input.push(json!({"text": prompt, "text_elements": [], "type": "text"}));
    }
    input.extend(images.iter().map(|image| {
        let url = format!(
            "data:{};base64,{}",
            image.mime_type,
            encode_base64(&image.data)
        );
        json!({"type": "image", "url": url})
    }));
    input
}

#[async_trait]
impl InteractiveAgentHandle for CodexAppServerHandle {
    async fn send_turn(&mut self, prompt: &str, images: &[ImageInput]) -> Result<()> {
        if self.exited {
            return Err(AgentError::Protocol("app-server has exited".to_owned()));
        }
        if self.current_turn_id.is_some() {
            return Err(AgentError::Protocol("turn still running".to_owned()));
        }
        // Q13 default: a non-plan turn sends mode "default" explicitly. The mode
        // persists on the thread (spec 5.12), so omitting it would leave a
        // resumed plan thread in plan mode.
        let mode = if self.plan_mode { "plan" } else { "default" };
        let model = self.model.clone();
        let response = self
            .rpc(
                "turn/start",
                json!({
                    "collaborationMode": {"mode": mode, "settings": {"model": model}},
                    "input": turn_input(prompt, images),
                    "model": model,
                    // The profile's sandbox applies to every turn, and the thread keeps it after.
                    "sandboxPolicy": self.profile.sandbox_policy(),
                    "threadId": self.thread_id,
                }),
            )
            .await?;
        let turn_id = response["turn"]["id"]
            .as_str()
            .ok_or_else(|| AgentError::Protocol("turn/start response has no turn.id".to_owned()))?;
        self.current_turn_id = Some(turn_id.to_owned());
        Ok(())
    }

    async fn respond_approval(
        &mut self,
        approval_id: Uuid,
        decision: ApprovalDecision,
    ) -> Result<()> {
        match self.pending.remove(&approval_id) {
            None => Err(AgentError::Protocol(format!(
                "unknown or already answered approval id {approval_id}"
            ))),
            Some(PendingAnswer::Plan) => Ok(()),
            Some(PendingAnswer::Request(rpc_id)) => {
                let decision = match decision {
                    ApprovalDecision::Approve => "accept",
                    // Codex's approval response has no reason field, so `reason` is not sent.
                    ApprovalDecision::Deny { .. } => "decline",
                };
                self.write(json!({"id": rpc_id, "result": {"decision": decision}}))
                    .await
            }
        }
    }

    fn turn_control(&self) -> TurnControlSupport {
        TurnControlSupport::NativeSteer
    }

    async fn interrupt_turn(&mut self) -> Result<()> {
        if self.exited {
            return Err(AgentError::Protocol("app-server has exited".to_owned()));
        }
        let Some(turn_id) = self.current_turn_id.clone() else {
            return Err(AgentError::Protocol("no turn is running".to_owned()));
        };
        self.rpc(
            "turn/interrupt",
            json!({"threadId": self.thread_id, "turnId": turn_id}),
        )
        .await?;
        Ok(())
    }

    async fn steer_turn(&mut self, prompt: &str) -> Result<SteerOutcome> {
        if self.exited {
            return Err(AgentError::Protocol("app-server has exited".to_owned()));
        }
        let Some(turn_id) = self.current_turn_id.clone() else {
            return Err(AgentError::Protocol("no turn is running".to_owned()));
        };
        self.rpc(
            "turn/steer",
            json!({
                "threadId": self.thread_id,
                "expectedTurnId": turn_id,
                "input": [{"type": "text", "text": prompt}],
            }),
        )
        .await?;
        Ok(SteerOutcome::Native)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restricted_profile_is_the_read_only_session_the_adapter_always_used() {
        assert_eq!(
            thread_start_params(CodexSessionProfile::RESTRICTED, "/work", "m"),
            json!({
                "approvalPolicy": "on-request",
                "cwd": "/work",
                "model": "m",
                "sandbox": "read-only",
            })
        );
        assert_eq!(
            CodexSessionProfile::RESTRICTED.sandbox_policy(),
            json!({"networkAccess": false, "type": "readOnly"})
        );
    }

    #[test]
    fn auto_profile_writes_in_the_workspace_and_routes_approvals_to_review() {
        assert_eq!(
            thread_start_params(CodexSessionProfile::AUTO, "/work", "m"),
            json!({
                "approvalPolicy": "on-request",
                "approvalsReviewer": "auto_review",
                "cwd": "/work",
                "model": "m",
                "sandbox": "workspace-write",
            })
        );
        assert_eq!(
            CodexSessionProfile::AUTO.sandbox_policy(),
            json!({"networkAccess": true, "type": "workspaceWrite"})
        );
    }

    #[test]
    fn only_restricted_and_auto_have_a_session_profile() {
        assert_eq!(
            CodexSessionProfile::for_level(PermissionLevel::Restricted),
            Some(CodexSessionProfile::RESTRICTED)
        );
        assert_eq!(
            CodexSessionProfile::for_level(PermissionLevel::Auto),
            Some(CodexSessionProfile::AUTO)
        );
        assert_eq!(CodexSessionProfile::for_level(PermissionLevel::Full), None);
        assert_eq!(
            CodexSessionProfile::for_level(PermissionLevel::Extended),
            None
        );
    }
}
