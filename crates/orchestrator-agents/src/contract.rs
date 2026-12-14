//! Capability-aware adapter contract (plan section 5.4) and the canonical
//! agent event vocabulary (plan section 5.5).
//!
//! The adapter owns provider-specific protocol translation; the runtime
//! supervisor owns process handles and reconciles process exits. Nothing in
//! this module interprets a session or process exit as task success — that
//! is the engine's decision.

use async_trait::async_trait;
use orchestrator_runtime::process_tree::RunMarker;
use orchestrator_runtime::{GitGuard, SupervisorError};
use std::path::PathBuf;
use thiserror::Error;
use uuid::Uuid;

/// Convenience result alias.
pub type Result<T, E = AgentError> = std::result::Result<T, E>;

/// The agent provider family an adapter speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentKind {
    Codex,
    ClaudeCode,
    Pi,
    GithubCopilot,
    Omp,
}

/// A launch request. The caller owns the argument array; the adapter
/// launches it verbatim through the supervisor and never interpolates
/// request text into a shell.
#[derive(Debug, Clone)]
pub struct AgentLaunchRequest {
    /// Executable path, or a bare name resolved against PATH.
    pub program: PathBuf,
    /// Argument array.
    pub args: Vec<String>,
    /// Explicit working directory for the child.
    pub working_dir: PathBuf,
    /// The Git guard the child runs under. See `orchestrator_runtime::LaunchRequest::git_guard`.
    pub git_guard: GitGuard,
}

/// Actual feature support of a detected adapter. Unsupported capabilities
/// are reported as `false`, never represented as successful no-ops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCapabilities {
    /// Events are streamed as they are produced (NDJSON on stdout).
    pub streaming: bool,
    /// The agent accepts interactive input after launch.
    pub interactive_input: bool,
    /// The agent emits machine-readable structured output.
    pub structured_output: bool,
    /// The running process can be canceled with process-tree cleanup.
    pub cancellation: bool,
    /// A session can be resumed after a crash or restart.
    pub session_resumption: bool,
    /// The agent can request human approval mid-session.
    pub approvals: bool,
    /// The model can be selected at launch.
    pub model_selection: bool,
}

/// Canonical agent events (plan section 5.5). Provider output is translated
/// into this vocabulary; provider-specific detail stays in the raw stream,
/// which callers may keep for debugging.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    SessionStarted {
        session_id: Uuid,
    },
    MessageDelta {
        text: String,
    },
    /// Reasoning text the provider exposes. Never part of the reply.
    ThinkingDelta {
        text: String,
    },
    /// A tool call began. `summary` is the provider's raw one-line description of the input
    /// (a file path, a command). Adapters send it unredacted and uncut; the daemon redacts and
    /// bounds it before anything is stored or shown.
    ToolStarted {
        tool_id: String,
        name: String,
        summary: String,
    },
    /// A tool call ended. `summary` is the raw short result text, empty when the provider gives none.
    ToolFinished {
        tool_id: String,
        success: bool,
        summary: String,
    },
    ApprovalRequested {
        approval_id: Uuid,
        description: String,
    },
    /// The agent proposed a plan that requires caller approval via `respond_approval`.
    /// `plan` is the full plan text and is never empty (adapters emit nothing for an empty plan).
    PlanProposed {
        approval_id: Uuid,
        plan: String,
    },
    TurnFinished {
        outcome: TurnOutcome,
    },
    SessionExited {
        exit_code: Option<i32>,
    },
    ProtocolError {
        message: String,
    },
    ProviderCertificateError,
    /// One raw stderr line. Diagnostic only: never a turn outcome, and not
    /// agent liveness or usage.
    StderrLine {
        text: StderrText,
    },
}

/// One line of an agent's raw stderr, kept for the output tail. It may hold
/// secrets, so Debug never prints the text.
#[derive(Clone, PartialEq, Eq)]
pub struct StderrText(pub String);

impl std::fmt::Debug for StderrText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StderrText(<redacted {} bytes>)", self.0.len())
    }
}

/// The caller's answer to an `ApprovalRequested` or `PlanProposed` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approve,
    /// `reason` is passed to the agent as the denial message.
    Deny {
        reason: String,
    },
}

/// Outcome of a completed turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnOutcome {
    Success,
    Failure,
    Interrupted,
}

/// Level of mid-turn control supported by a live `InteractiveAgentHandle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TurnControlSupport {
    NativeSteer,
    NativeInterrupt,
    #[default]
    CancelAndResume,
}

/// Result of attempting to steer a running turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerOutcome {
    Native,
    Unsupported,
}

/// Terminal agent outcome. `Completed` means the protocol reached a
/// completed turn; it says nothing about task success, which is decided by
/// the engine from verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentExit {
    /// The protocol observed a completed turn; the process then exited.
    Completed {
        code: Option<i32>,
        last_message: Option<String>,
    },
    /// The process exited without a completed turn, or the protocol was
    /// violated (`reason` carries the first violation, if any).
    Failed {
        code: Option<i32>,
        reason: Option<String>,
    },
    /// Cancellation was requested before the process exited.
    Cancelled {
        code: Option<i32>,
        last_message: Option<String>,
    },
}

/// A recognized phrase in a provider's failure reason. Only the fixed phrase is safe to log,
/// not the provider's text, which may quote the prompt.
pub fn provider_limit_marker(reason: &str) -> Option<&'static str> {
    const LIMITS: [&str; 10] = [
        "spend cap",
        "spend limit",
        "usage limit",
        "rate limit",
        "quota",
        "insufficient_quota",
        "http 429",
        "status 429",
        "error 429",
        "billing",
    ];
    let lower = reason.to_ascii_lowercase();
    LIMITS.into_iter().find(|limit| lower.contains(limit))
}

/// What Pi did with one steering message, as Pi reported it (DPES-1095).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteerDisposition {
    /// An input handler consumed the message.
    Handled,
    /// Pi queued the message for a later model call.
    Queued,
}

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("agent binary not found: {0}")]
    NotFound(String),
    #[error("failed to launch agent: {0}")]
    Launch(#[from] SupervisorError),
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The agent is installed but cannot run here: a host gate or a version
    /// pin refused it. No process was started.
    #[error("agent unavailable: {0}")]
    Unavailable(String),
    /// The agent runs but takes no operator input (DPES-1095).
    #[error("agent does not accept steering input")]
    SteerUnsupported,
    /// The agent refused an operator steer, so the message was not delivered (DPES-1095).
    #[error("agent refused steering: {0}")]
    SteerRefused(String),
    /// The turn carries images and the session's agent did not advertise image prompts. Nothing was
    /// written, so the session stays usable for text (DPES-1250).
    #[error("agent does not accept images: {0}")]
    ImagesUnsupported(String),
}

#[async_trait]
pub trait AgentAdapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    async fn detect(&self) -> Result<AgentCapabilities>;
    async fn spawn(&self, request: AgentLaunchRequest) -> Result<Box<dyn AgentHandle>>;
}

#[async_trait]
pub trait AgentHandle: Send {
    /// The child's PID (the process-tree root).
    fn pid(&self) -> u32;
    /// The marker the child and its descendants carry, so a stop can end the
    /// whole tree. `None` for a handle with no OS process behind it.
    fn run_marker(&self) -> Option<RunMarker>;
    /// Checks whether the child has exited without consuming its events.
    fn try_exited(&self) -> std::io::Result<bool>;
    /// The next canonical event, or `None` once the process has exited and
    /// the stream is exhausted (after the `SessionExited` event).
    async fn next_event(&mut self) -> Result<Option<AgentEvent>>;
    /// Drain provider-reported usage observed so far. Call after each event,
    /// including `SessionExited`. Adapters whose provider reports nothing keep
    /// this default; an empty result means unknown, never zero usage.
    fn take_usage(&mut self) -> Vec<crate::usage::UsageReport> {
        Vec::new()
    }
    /// The context window, in tokens, of the model the provider last reported. Adapters whose
    /// provider reports none keep this default; `None` means unknown.
    fn context_window(&self) -> Option<u64> {
        None
    }
    /// Kill the child and its descendants. Idempotent.
    async fn cancel(&mut self) -> Result<()>;
    /// Consume the stream until the process has exited and return the
    /// terminal outcome.
    async fn wait(&mut self) -> Result<AgentExit>;
    /// Whether this handle takes operator steering input. Only Pi does; every other
    /// harness keeps this default, so a steer to it is refused, never faked.
    fn accepts_steer(&self) -> bool {
        false
    }
    /// Delivers one operator message to a running agent. Called only when
    /// [`AgentHandle::accepts_steer`] is true.
    async fn steer(&mut self, message: &str) -> Result<SteerDisposition> {
        let _ = message;
        Err(AgentError::SteerUnsupported)
    }

    /// The events the agent reported while a steer waited for its answer, oldest first. A handle that
    /// buffers them hands them over here, so the caller can show them before it records the steer.
    fn take_buffered_events(&mut self) -> Vec<AgentEvent> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_raw_stderr_text() {
        let event = AgentEvent::StderrLine {
            text: StderrText("top-secret-line".to_owned()),
        };
        let debug = format!("{event:?}");
        assert!(!debug.contains("top-secret-line"));
        assert!(debug.contains("<redacted 15 bytes>"));
    }

    #[test]
    fn image_debug_never_prints_the_bytes() {
        let image = ImageInput {
            mime_type: "image/png".to_owned(),
            data: b"secret".to_vec(),
        };
        assert_eq!(
            format!("{image:?}"),
            r#"ImageInput { mime_type: "image/png", data: <redacted 6 bytes> }"#
        );
    }
}

/// One image sent with a turn. `data` holds the decoded bytes; adapters base64-encode them when
/// they write a frame.
#[derive(Clone, PartialEq, Eq)]
pub struct ImageInput {
    pub mime_type: String,
    pub data: Vec<u8>,
}

impl std::fmt::Debug for ImageInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageInput")
            .field("mime_type", &self.mime_type)
            .field(
                "data",
                &format_args!("<redacted {} bytes>", self.data.len()),
            )
            .finish()
    }
}

#[async_trait]
pub trait InteractiveAgentHandle: AgentHandle {
    /// Send one follow-up user prompt, with its images, on the live session.
    /// Returns `Err(AgentError::Protocol(_))` if the child already exited or a turn is still running.
    /// A protocol that cannot carry images returns `Err(AgentError::Protocol(_))` before it writes
    /// anything. Images are never dropped.
    async fn send_turn(&mut self, prompt: &str, images: &[ImageInput]) -> Result<()>;

    /// Answer the event whose id is `approval_id`.
    /// Returns `Err(AgentError::Protocol(_))` if the id was never issued or was already answered.
    /// An id is answerable exactly once.
    async fn respond_approval(
        &mut self,
        approval_id: Uuid,
        decision: ApprovalDecision,
    ) -> Result<()>;

    /// What level of mid-turn control this live handle supports.
    fn turn_control(&self) -> TurnControlSupport {
        TurnControlSupport::CancelAndResume
    }

    /// Interrupt the currently running turn without killing the session process.
    /// Returns `Err(AgentError::Protocol(_))` if exited or no turn is running.
    async fn interrupt_turn(&mut self) -> Result<()>;

    /// Steer the currently running turn with `prompt`.
    /// Returns `Ok(SteerOutcome::Native)` if injected into the live turn, or
    /// `Ok(SteerOutcome::Unsupported)` if the caller should fall back to interrupt + new turn.
    async fn steer_turn(&mut self, prompt: &str) -> Result<SteerOutcome>;
}

/// Whether a tool an agent started fetches web or external MCP content. Its content is untrusted
/// input (it can carry third-party instructions), so a turn that used one loses autonomous
/// actions. Matches web/fetch/url tools as well as external MCP calls (`mcp__<server>__<tool>`
/// from Claude/Copilot, `<server>.<tool>` from Codex) while excluding the internal `mcao` server.
pub fn is_web_tool(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name == "url" || name.contains("web") || name.contains("fetch") {
        return true;
    }
    if let Some(rest) = name.strip_prefix("mcp__") {
        return !rest.starts_with("mcao__");
    }
    if let Some((server, tool)) = name.split_once('.') {
        return !server.is_empty() && !tool.is_empty() && server != "mcao";
    }
    false
}

#[cfg(test)]
mod web_tool_tests {
    use super::is_web_tool;

    #[test]
    fn a_fetch_or_search_tool_by_any_agent_name_is_a_web_tool() {
        for name in [
            "WebFetch",
            "WebSearch",
            "web_search",
            "web_fetch",
            "fetch",
            "url",
            "URL",
            "mcp__atlassian__get_issue",
            "jira.get_issue",
        ] {
            assert!(is_web_tool(name), "{name}");
        }
    }

    #[test]
    fn a_local_or_shell_tool_is_not_a_web_tool() {
        for name in [
            "Read",
            "Edit",
            "Write",
            "Bash",
            "Grep",
            "Glob",
            "shell",
            "curl",
            "TodoWrite",
            "mcp__mcao__task_detail",
            "mcao.task_detail",
            "",
        ] {
            assert!(!is_web_tool(name), "{name}");
        }
    }
}
