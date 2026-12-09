//! Provider, model and effort catalog for the daemon-launchable adapters
//! (board item M7-09).
//!
//! Each catalog reports only what the installed CLI itself exposes, read by
//! running its own read-only commands: Codex lists models and per-model
//! reasoning levels (`codex debug models`) and reports login state
//! (`codex login status`); Claude Code documents its `--effort` levels in
//! `--help` and reports login state (`claude auth status`). Claude Code cannot
//! enumerate the models an account can use, so its models are the stable
//! aliases its documentation lists (`CLAUDE_ALIASES`). They are labeled as
//! documented, not verified for the account, and the CLI resolves them when a
//! task runs. A fact the CLI does not expose is reported as `unsupported`, and
//! a fact that could not be read (timeout, unparseable output) is `unknown`;
//! neither is ever treated as "none" or "all". The provider is the adapter
//! family's fixed vendor, not a selectable value: choosing a provider means
//! choosing the agent.
//!
//! Probes run the user's own installed binary with a null stdin, bounded
//! time and bounded output. Only booleans and catalog fields are read from
//! the output; account identifiers in it are never retained.

use orchestrator_core::cli_permission::CliGuardProjection;
use orchestrator_core::mcp_server::McpServerRecord;
use orchestrator_core::permission::PermissionLevel;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::claude_code_adapter::{ClaudeCodeAdapter, ClaudeTurn};
use crate::claude_code_stream_adapter::user_message_frame;
use crate::codex_adapter::CodexAdapter;
use crate::contract::ImageInput;
use crate::copilot_adapter::{
    probe_version as probe_copilot_version, CopilotAdapter, COPILOT_AGENT,
};
use crate::copilot_models::models as copilot_models;
use crate::copilot_sign_in::{
    SignInRecord, SignInState, NOT_CHECKED_DETAIL, NOT_SIGNED_IN_DETAIL, NO_SEAT_DETAIL,
};
use crate::mcp_wiring::{
    claude_mcp_allowed_tools, claude_mcp_config_json, codex_mcp_args, McpWiring,
};
use crate::modes::{self, ModeGroup, ResolvedMode};
use crate::task_session::TaskFlags;
use crate::workflow_agent::{WorkflowAgent, AGENT_ID};

const CODEX_AGENT: &str = "codex";
const CLAUDE_AGENT: &str = "claude-code";
const PI_AGENT: &str = "pi";
const CODEX_PROVIDER: &str = "openai";
const CLAUDE_PROVIDER: &str = "anthropic";
const COPILOT_PROVIDER: &str = "github";
/// Claude's push denials for a worker that does not own its pull request (DPES-1108).
const PUSH_DENIALS: [&str; 2] = ["Bash(git push *)", "Bash(git * push *)"];
/// Merges, denied to every chat at Auto and to every owner at every level.
const MERGE_DENIALS: [&str; 2] = ["Bash(gh pr merge *)", "Bash(gh api *merge*)"];
/// Pushes that rewrite or delete history, denied to an owner at every level. Each form is denied
/// both directly (`git push ...`) and after git global options (`git -C . push ...`).
const FORCE_PUSH_DENIALS: [&str; 10] = [
    "Bash(git push *--force*)",
    "Bash(git * push *--force*)",
    "Bash(git push *-f *)",
    "Bash(git * push *-f *)",
    "Bash(git push *+*)",
    "Bash(git * push *+*)",
    "Bash(git push *--delete*)",
    "Bash(git * push *--delete*)",
    "Bash(git push *--mirror*)",
    "Bash(git * push *--mirror*)",
];
/// Copilot's models come from its `--acp` server (see `copilot_models`). When that read fails,
/// the facet is `unknown` with this text, and a run cannot name a model.
const COPILOT_MODELS_UNREAD: &str = "The Copilot model list could not be read. Retry shortly.";
const COPILOT_MODELS_LISTED: &str = "Listed by the Copilot CLI (`copilot --acp`).";
const COPILOT_EFFORTS_DETAIL: &str = "effort levels are reported per model";
/// Claude Code's stable model aliases, as its model documentation lists them
/// (`--model <alias>`). `fable` is left out: on some plans it bills to usage
/// credits, which a headless run cannot confirm with the user. The account's
/// own default is what no `--model` flag gives, so it is not an alias here.
const CLAUDE_ALIASES: [(&str, &str); 3] = [
    ("opus", "Opus (alias)"),
    ("sonnet", "Sonnet (alias)"),
    ("haiku", "Haiku (alias)"),
];
const CLAUDE_MODELS_DETAIL: &str = "Aliases documented by Claude Code. The CLI cannot list the models your account can use, so availability depends on your account.";

/// The vendor behind an adapter family, or `None` when the family is not
/// tied to one. A static fact of the adapter, not something read from a CLI.
pub fn provider_of(agent: &str) -> Option<&'static str> {
    match agent {
        CODEX_AGENT => Some(CODEX_PROVIDER),
        CLAUDE_AGENT => Some(CLAUDE_PROVIDER),
        COPILOT_AGENT => Some(COPILOT_PROVIDER),
        _ => None,
    }
}
/// `codex debug models` prints the whole catalog on one line (hundreds of
/// KiB), so it cannot go through the line-capped process supervisor.
const MAX_STDOUT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: u64 = 64 * 1024;
const MAX_MODELS: usize = 256;
const MAX_LEVELS: usize = 16;
const MAX_ID_LEN: usize = 128;
const MAX_TOKEN_LEN: usize = 32;
const MAX_DISPLAY_LEN: usize = 80;

/// How much of a catalog fact is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogState {
    /// Read from the installed CLI; `items` is complete.
    Available,
    /// Could not be read (timeout, unreadable output). Not "none".
    Unknown,
    /// The adapter's executable is not installed.
    Unavailable,
    /// The CLI offers no way to read this fact.
    Unsupported,
    /// Credentials are missing, so nothing is offered.
    AuthenticationFailed,
}

/// One selectable model with the reasoning levels it supports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelOption {
    pub id: String,
    pub display_name: String,
    /// The levels this model supports. Empty means the adapter-wide levels
    /// (`AgentCatalog::efforts`) apply.
    pub efforts: Vec<String>,
    /// The model's own default level when the CLI reports one; `None` means
    /// unknown.
    pub default_effort: Option<String>,
}

/// A list-valued catalog fact together with how it was learned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Facet<T> {
    pub state: CatalogState,
    pub detail: String,
    pub items: Vec<T>,
}

impl<T> Facet<T> {
    fn without_items(state: CatalogState, detail: &str) -> Self {
        Self {
            state,
            detail: detail.to_owned(),
            items: Vec::new(),
        }
    }
}

/// What one agent offers for selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCatalog {
    pub agent: String,
    /// The adapter family's vendor, or `None` when the adapter is not tied
    /// to one.
    pub provider: Option<String>,
    pub state: CatalogState,
    pub detail: String,
    /// Selectable models. Empty unless its state is `available`.
    pub models: Facet<ModelOption>,
    /// Adapter-wide effort levels, for adapters whose levels do not depend
    /// on the model. Codex reports levels per model instead.
    pub efforts: Facet<String>,
    /// The native work modes this agent offers, in display order. Static per agent,
    /// so a catalog that is not yet available still lists them.
    #[serde(skip_deserializing)]
    pub modes: Vec<ModeGroup>,
}

/// Why a selection was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionReason {
    AgentUnavailable,
    AuthenticationFailed,
    AgentStateUnknown,
    AgentUnsupported,
    ModelsUnsupported,
    ModelsUnknown,
    UnknownModel,
    EffortRequiresModel,
    EffortUnsupported,
    EffortUnknown,
}

/// A refused selection with a precise, non-sensitive explanation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SelectionError {
    pub reason: SelectionReason,
    pub detail: String,
}

impl std::fmt::Display for SelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

impl std::error::Error for SelectionError {}

impl SelectionReason {
    /// Whether the request itself is wrong (as opposed to the adapter being
    /// in a state where no selection can be checked).
    pub fn is_invalid_request(self) -> bool {
        matches!(
            self,
            Self::UnknownModel
                | Self::EffortRequiresModel
                | Self::EffortUnsupported
                | Self::ModelsUnsupported
        )
    }
}

fn refuse(reason: SelectionReason, detail: String) -> SelectionError {
    SelectionError { reason, detail }
}

impl AgentCatalog {
    fn uniform(agent: &str, provider: Option<&str>, state: CatalogState, detail: &str) -> Self {
        Self {
            agent: agent.to_owned(),
            provider: provider.map(str::to_owned),
            state,
            detail: detail.to_owned(),
            models: Facet::without_items(state, detail),
            efforts: Facet::without_items(state, detail),
            modes: modes::groups(agent),
        }
    }

    /// A catalog that could not be obtained, for example because the read is
    /// still running. Not "none": nothing can be selected from it.
    pub fn unknown(agent: &str, detail: &str) -> Self {
        Self::uniform(agent, provider_of(agent), CatalogState::Unknown, detail)
    }

    /// Whether every part of this catalog is a fact rather than a failed
    /// read. Only a definitive catalog is worth reusing.
    pub fn is_definitive(&self) -> bool {
        [self.state, self.models.state, self.efforts.state]
            .iter()
            .all(|state| *state != CatalogState::Unknown)
    }

    /// An adapter the daemon cannot launch with a selection.
    pub fn unsupported_agent(agent: &str, detail: &str) -> Self {
        Self::uniform(agent, None, CatalogState::Unsupported, detail)
    }

    /// Check a requested selection against this catalog. A model or effort
    /// that the catalog does not list is refused, and so is any selection for
    /// an adapter whose catalog could not be established.
    pub fn validate(
        &self,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<(), SelectionError> {
        let agent = &self.agent;
        match self.state {
            CatalogState::Available => {}
            CatalogState::Unavailable => {
                // Preserve the adapter's own reason for the refusal.
                let detail = if self.detail.is_empty() {
                    format!("agent {agent} is not installed")
                } else {
                    self.detail.clone()
                };
                return Err(refuse(SelectionReason::AgentUnavailable, detail));
            }
            CatalogState::AuthenticationFailed => {
                return Err(refuse(
                    SelectionReason::AuthenticationFailed,
                    format!("agent {agent} has no usable credentials; sign in first"),
                ))
            }
            CatalogState::Unknown => {
                return Err(refuse(
                    SelectionReason::AgentStateUnknown,
                    format!("the state of agent {agent} could not be determined"),
                ))
            }
            CatalogState::Unsupported => {
                return Err(refuse(
                    SelectionReason::AgentUnsupported,
                    format!("agent {agent} does not support model or effort selection"),
                ))
            }
        }
        let chosen = match model {
            None => None,
            Some(model) => match self.models.state {
                CatalogState::Available => {
                    match self.models.items.iter().find(|option| option.id == model) {
                        Some(option) => Some(option),
                        None => {
                            return Err(refuse(
                                SelectionReason::UnknownModel,
                                format!("agent {agent} does not offer model {model:?}"),
                            ))
                        }
                    }
                }
                CatalogState::Unknown => {
                    return Err(refuse(
                        SelectionReason::ModelsUnknown,
                        format!("the models of agent {agent} could not be determined"),
                    ))
                }
                _ => {
                    return Err(refuse(
                        SelectionReason::ModelsUnsupported,
                        format!("agent {agent} exposes no model list; a model cannot be selected"),
                    ))
                }
            },
        };
        let Some(effort) = effort else {
            return Ok(());
        };
        if let Some(option) = chosen {
            // A model without levels of its own uses the adapter-wide list,
            // when the adapter reports one.
            let levels: &[String] = if option.efforts.is_empty() {
                match self.efforts.state {
                    CatalogState::Available => &self.efforts.items,
                    _ => &[],
                }
            } else {
                &option.efforts
            };
            return if levels.iter().any(|level| level == effort) {
                Ok(())
            } else {
                Err(refuse(
                    SelectionReason::EffortUnsupported,
                    format!(
                        "model {:?} of agent {agent} does not support effort {effort:?}; it supports {levels:?}",
                        option.id
                    ),
                ))
            };
        }
        match self.efforts.state {
            CatalogState::Available => {
                if self.efforts.items.iter().any(|level| level == effort) {
                    Ok(())
                } else {
                    Err(refuse(
                        SelectionReason::EffortUnsupported,
                        format!(
                            "agent {agent} does not support effort {effort:?}; it supports {:?}",
                            self.efforts.items
                        ),
                    ))
                }
            }
            CatalogState::Unknown => Err(refuse(
                SelectionReason::EffortUnknown,
                format!("the effort levels of agent {agent} could not be determined"),
            )),
            _ if self.models.state == CatalogState::Available => Err(refuse(
                SelectionReason::EffortRequiresModel,
                format!(
                    "agent {agent} reports effort levels per model and its default model is unknown; select a model with the effort"
                ),
            )),
            _ => Err(refuse(
                SelectionReason::EffortUnsupported,
                format!("agent {agent} does not support effort selection"),
            )),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Captured {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CaptureFailure {
    Launch,
    /// The OS refused to start the program (not found, not executable, ...).
    Spawn(std::io::ErrorKind),
    TimedOut,
    TooLarge,
}

const DIAGNOSTIC_STDERR_CHARS: usize = 160;

/// A bounded, single-line excerpt of a probe's stderr that is safe to log:
/// control characters become spaces and any long token-like run (a possible
/// credential) is masked.
fn stderr_excerpt(stderr: &[u8]) -> String {
    let text: String = String::from_utf8_lossy(stderr)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let masked: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            let tokenish = word.len() >= 24
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '='));
            let pathish = word.contains('/') || word.contains('\\') || word.contains(':');
            if tokenish && !pathish {
                "<redacted>".to_owned()
            } else {
                word.to_owned()
            }
        })
        .collect();
    masked
        .join(" ")
        .chars()
        .take(DIAGNOSTIC_STDERR_CHARS)
        .collect()
}

/// One line saying how a probe ended: which probe, the resolved program,
/// and the failure kind, exit code or stderr excerpt.
pub(crate) fn probe_summary(
    probe: &str,
    program: &Path,
    result: &Result<Captured, CaptureFailure>,
) -> String {
    let outcome = match result {
        Ok(captured) => format!(
            "exit code {}, stderr \"{}\"",
            captured
                .code
                .map_or_else(|| "none".to_owned(), |code| code.to_string()),
            stderr_excerpt(&captured.stderr)
        ),
        Err(CaptureFailure::Spawn(kind)) => format!("could not start ({kind:?})"),
        Err(CaptureFailure::Launch) => "could not be read".to_owned(),
        Err(CaptureFailure::TimedOut) => "timed out".to_owned(),
        Err(CaptureFailure::TooLarge) => "output too large".to_owned(),
    };
    format!("probe `{probe}` via {}: {outcome}", program.display())
}

fn log_probe(agent: &str, probe: &str, program: &Path, result: &Result<Captured, CaptureFailure>) {
    let failed = !matches!(result, Ok(captured) if captured.code == Some(0));
    if failed {
        eprintln!(
            "orchestrator-agents: {agent} catalog {}",
            probe_summary(probe, program, result)
        );
    }
}

/// Everything a probe started, not just the process the daemon spawned.
///
/// Unix: the probe leads its own process group and the whole group is sent
/// `SIGKILL`, so a wrapper script or shim cannot leave a grandchild running
/// (or holding the output pipes open) after the probe ends or times out.
///
/// Windows: only the direct child is killed (`kill_on_drop`); a `.cmd` or npm
/// shim's descendants can outlive a timed-out probe. Closing a kill-on-close
/// Job Object that holds the child would cover them, as the process
/// supervisor in `orchestrator-runtime` does for agent launches, but that
/// needs a suspended spawn and handle plumbing that is out of scope for a
/// read-only probe. Tracked as a Windows follow-up.
pub(crate) struct ProcessGroup {
    #[cfg(unix)]
    leader: Option<u32>,
    armed: AtomicBool,
}

impl ProcessGroup {
    pub(crate) fn of(child: &tokio::process::Child) -> Self {
        #[cfg(not(unix))]
        let _ = child;
        Self {
            #[cfg(unix)]
            leader: child.id(),
            armed: AtomicBool::new(true),
        }
    }

    /// Kill every member. Harmless when the group is already empty.
    pub(crate) fn kill(&self) {
        #[cfg(unix)]
        if let Some(leader) = self.leader.and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: `kill` with a negative pid only signals the group this
            // probe created; it touches no memory.
            let _ = unsafe { libc::kill(-leader, libc::SIGKILL) };
        }
    }

    /// The group has been dealt with; dropping must not signal a pid the
    /// system may have reused.
    pub(crate) fn disarm(&self) {
        self.armed.store(false, Ordering::Release);
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if self.armed.load(Ordering::Acquire) {
            self.kill();
        }
    }
}

/// Run one read-only command to completion within `limit`. Dropping the
/// future (including on timeout) kills the child and its process group.
/// Once the child exits, anything it left behind is killed too, so a
/// background process holding the output pipes cannot stall the read.
async fn capture(
    program: &Path,
    args: &[&str],
    working_dir: &Path,
    limit: Duration,
) -> Result<Captured, CaptureFailure> {
    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .spawn()
        .map_err(|error| CaptureFailure::Spawn(error.kind()))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(CaptureFailure::Launch);
    };
    let run = async {
        let group = ProcessGroup::of(&child);
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut out_reader = stdout.take(MAX_STDOUT_BYTES + 1);
        let mut err_reader = stderr.take(MAX_STDERR_BYTES);
        // Stdout over the cap fails at once. Waiting for stderr to reach end of file first would
        // keep a runaway child, blocked on its full stdout pipe, alive until `limit`.
        let read_stdout = async {
            let read = out_reader.read_to_end(&mut out).await;
            if out.len() as u64 > MAX_STDOUT_BYTES {
                group.kill();
                return Err(CaptureFailure::TooLarge);
            }
            if read.is_err() {
                group.kill();
                return Err(CaptureFailure::Launch);
            }
            Ok(())
        };
        let read_stderr = async {
            if err_reader.read_to_end(&mut err).await.is_err() {
                group.kill();
                return Err(CaptureFailure::Launch);
            }
            Ok(())
        };
        let reads = async { tokio::try_join!(read_stdout, read_stderr).map(|_| ()) };
        let exit = async {
            let status = child.wait().await;
            group.kill();
            group.disarm();
            status
        };
        let (read_result, status) = tokio::join!(reads, exit);
        read_result?;
        let status = status.map_err(|_| CaptureFailure::Launch)?;
        Ok(Captured {
            code: status.code(),
            stdout: out,
            stderr: err,
        })
    };
    tokio::time::timeout(limit, run)
        .await
        .unwrap_or(Err(CaptureFailure::TimedOut))
}

/// A token an adapter command line may carry: no leading dash, no spaces.
fn safe_token(value: &str, max: usize, extra: &[char]) -> bool {
    let mut chars = value.chars();
    value.len() <= max
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || extra.contains(&c))
}

pub(crate) fn safe_model_id(value: &str) -> bool {
    safe_token(value, MAX_ID_LEN, &['.', '_', ':', '/', '@', '+', '-'])
}

pub(crate) fn safe_effort(value: &str) -> bool {
    value.chars().all(|c| !c.is_ascii_uppercase()) && safe_token(value, MAX_TOKEN_LEN, &['-', '_'])
}

pub(crate) fn display_name(raw: Option<&str>, fallback: &str) -> String {
    let cleaned: String = raw
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DISPLAY_LEN)
        .collect();
    if cleaned.trim().is_empty() {
        fallback.to_owned()
    } else {
        cleaned
    }
}

/// Selectable models from `codex debug models` output. Only models the CLI
/// marks `visibility: "list"` are offered. `None` means the output was not
/// the expected catalog.
pub(crate) fn parse_codex_models(stdout: &[u8]) -> Option<Vec<ModelOption>> {
    let root: Value = serde_json::from_slice(stdout).ok()?;
    let entries = root.get("models")?.as_array()?;
    let mut options: Vec<ModelOption> = Vec::new();
    for entry in entries {
        if entry.get("visibility").and_then(Value::as_str) != Some("list") {
            continue;
        }
        let Some(id) = entry.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if !safe_model_id(id) || options.iter().any(|option| option.id == id) {
            continue;
        }
        let mut efforts: Vec<String> = Vec::new();
        for level in entry
            .get("supported_reasoning_levels")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .take(MAX_LEVELS)
        {
            if let Some(name) = level.get("effort").and_then(Value::as_str) {
                if safe_effort(name) && !efforts.iter().any(|existing| existing == name) {
                    efforts.push(name.to_owned());
                }
            }
        }
        let default_effort = entry
            .get("default_reasoning_level")
            .and_then(Value::as_str)
            .filter(|name| efforts.iter().any(|level| level == name))
            .map(str::to_owned);
        options.push(ModelOption {
            id: id.to_owned(),
            display_name: display_name(entry.get("display_name").and_then(Value::as_str), id),
            efforts,
            default_effort,
        });
        if options.len() >= MAX_MODELS {
            break;
        }
    }
    Some(options)
}

/// Effort levels from the `--effort <level>` entry of `claude --help`.
pub(crate) fn parse_claude_efforts(help: &str) -> Option<Vec<String>> {
    let mut entry = String::new();
    // The entry's description may wrap; it ends at the next flag.
    for line in help
        .lines()
        .skip_while(|line| !line.trim_start().starts_with("--effort"))
        .take(4)
    {
        if !entry.is_empty() && line.trim_start().starts_with("--") {
            break;
        }
        entry.push_str(line);
        entry.push(' ');
    }
    let open = entry.find('(')?;
    let close = open + entry[open..].find(')')?;
    let levels: Vec<String> = entry[open + 1..close]
        .split(',')
        .map(|level| level.trim().to_owned())
        .collect();
    if levels.is_empty() || levels.len() > MAX_LEVELS || !levels.iter().all(|l| safe_effort(l)) {
        return None;
    }
    Some(levels)
}

/// The `loggedIn` field of `claude auth status`; every other field (account
/// identifiers included) is ignored.
pub(crate) fn parse_claude_logged_in(stdout: &[u8]) -> Option<bool> {
    serde_json::from_slice::<Value>(stdout)
        .ok()?
        .get("loggedIn")?
        .as_bool()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Login {
    SignedIn,
    SignedOut,
    Unknown,
}

fn codex_login(result: &Result<Captured, CaptureFailure>) -> Login {
    match result {
        Ok(captured) if captured.code == Some(0) => Login::SignedIn,
        Ok(captured) => {
            let text = String::from_utf8_lossy(&captured.stdout).to_lowercase()
                + &String::from_utf8_lossy(&captured.stderr).to_lowercase();
            if text.contains("not logged in") {
                Login::SignedOut
            } else {
                Login::Unknown
            }
        }
        Err(_) => Login::Unknown,
    }
}

fn claude_login(result: &Result<Captured, CaptureFailure>) -> Login {
    match result {
        Ok(captured) => match parse_claude_logged_in(&captured.stdout) {
            Some(true) => Login::SignedIn,
            Some(false) => Login::SignedOut,
            None => Login::Unknown,
        },
        Err(_) => Login::Unknown,
    }
}

/// Catalog states that apply before any list is read: a missing login or an
/// unreadable login state offers nothing.
fn gate(agent: &str, provider: &str, login: Login) -> Option<AgentCatalog> {
    match login {
        Login::SignedIn => None,
        Login::SignedOut => Some(AgentCatalog::uniform(
            agent,
            Some(provider),
            CatalogState::AuthenticationFailed,
            "the CLI reports that no credentials are configured",
        )),
        Login::Unknown => Some(AgentCatalog::uniform(
            agent,
            Some(provider),
            CatalogState::Unknown,
            "the CLI's login state could not be read",
        )),
    }
}

fn codex_catalog(
    login: &Result<Captured, CaptureFailure>,
    models: Result<Captured, CaptureFailure>,
) -> AgentCatalog {
    if let Some(blocked) = gate(CODEX_AGENT, CODEX_PROVIDER, codex_login(login)) {
        return blocked;
    }
    let parsed = match &models {
        Ok(captured) if captured.code == Some(0) => parse_codex_models(&captured.stdout),
        _ => None,
    };
    let models = match parsed {
        Some(items) if !items.is_empty() => Facet {
            state: CatalogState::Available,
            detail: "Listed by `codex debug models`.".to_owned(),
            items,
        },
        Some(_) => Facet::without_items(
            CatalogState::Unknown,
            "the CLI reported no selectable models",
        ),
        None => Facet::without_items(
            CatalogState::Unknown,
            "the CLI's model catalog could not be read",
        ),
    };
    AgentCatalog {
        agent: CODEX_AGENT.to_owned(),
        provider: Some(CODEX_PROVIDER.to_owned()),
        state: CatalogState::Available,
        detail: "installed and signed in".to_owned(),
        models,
        efforts: Facet::without_items(
            CatalogState::Unsupported,
            "effort levels are reported per model",
        ),
        modes: modes::groups(CODEX_AGENT),
    }
}

fn claude_catalog(
    auth: &Result<Captured, CaptureFailure>,
    help: Result<Captured, CaptureFailure>,
) -> AgentCatalog {
    if let Some(blocked) = gate(CLAUDE_AGENT, CLAUDE_PROVIDER, claude_login(auth)) {
        return blocked;
    }
    let levels = match &help {
        Ok(captured) if captured.code == Some(0) => {
            parse_claude_efforts(&String::from_utf8_lossy(&captured.stdout))
        }
        _ => None,
    };
    let efforts = match levels {
        Some(items) => Facet {
            state: CatalogState::Available,
            detail: "documented by `claude --help`".to_owned(),
            items,
        },
        None => Facet::without_items(
            CatalogState::Unknown,
            "the CLI's effort levels could not be read",
        ),
    };
    AgentCatalog {
        agent: CLAUDE_AGENT.to_owned(),
        provider: Some(CLAUDE_PROVIDER.to_owned()),
        state: CatalogState::Available,
        detail: "installed and signed in".to_owned(),
        models: Facet {
            state: CatalogState::Available,
            detail: CLAUDE_MODELS_DETAIL.to_owned(),
            items: CLAUDE_ALIASES
                .iter()
                .map(|(id, display_name)| ModelOption {
                    id: (*id).to_owned(),
                    display_name: (*display_name).to_owned(),
                    efforts: Vec::new(),
                    default_effort: None,
                })
                .collect(),
        },
        efforts,
        modes: modes::groups(CLAUDE_AGENT),
    }
}

impl CodexAdapter {
    /// Read this adapter's catalog from the installed CLI. Each probe is
    /// bounded by `limit`; the probes run together.
    pub async fn catalog(&self, working_dir: &Path, limit: Duration) -> AgentCatalog {
        let Some(program) = self.locate() else {
            return AgentCatalog::uniform(
                CODEX_AGENT,
                Some(CODEX_PROVIDER),
                CatalogState::Unavailable,
                "the codex executable was not found",
            );
        };
        let (login, models) = tokio::join!(
            capture(&program, &["login", "status"], working_dir, limit),
            capture(&program, &["debug", "models"], working_dir, limit),
        );
        log_probe(CODEX_AGENT, "login status", &program, &login);
        log_probe(CODEX_AGENT, "debug models", &program, &models);
        codex_catalog(&login, models)
    }

    /// Makes `codex exec --json` emit reasoning items (read as thinking
    /// events). Sent on every launch, including under `--ignore-user-config`.
    const REASONING_ARGS: [&'static str; 4] = [
        "-c",
        "show_raw_agent_reasoning=true",
        "-c",
        "model_reasoning_summary=\"detailed\"",
    ];

    /// Arguments that select a model and effort for `codex exec`; they go
    /// before the `--` separator. Both values must already be validated
    /// against the catalog.
    pub fn selection_args(model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(model) = model {
            args.push("-m".to_owned());
            args.push(model.to_owned());
        }
        if let Some(effort) = effort {
            args.push("-c".to_owned());
            args.push(format!("model_reasoning_effort=\"{effort}\""));
        }
        args
    }

    /// Arguments for a text-only conversation turn at `level`, or `None` when
    /// this agent has no mapping for it (Extended, in PR A). The prompt is one
    /// argument after `--`; no shell is involved.
    ///
    /// Restricted is a read-only sandbox. Auto sends approval requests to
    /// automatic review, which selects the workspace-write sandbox by itself;
    /// codex-cli 0.171.0 refuses `--sandbox` alongside it. Full pins
    /// `danger-full-access`. Every level keeps `--skip-git-repo-check
    /// --ephemeral`: the turn directory is not a repository, and neither flag
    /// loosens anything.
    pub fn args_for_conversation(
        mode: &ResolvedMode,
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Option<Vec<String>> {
        Self::args_for_conversation_mcp(mode, prompt, model, effort, None, &[], &[])
    }

    /// [`Self::args_for_conversation`] plus, when `mcp` is given, the per-turn read-only MCP
    /// server at every level (DPES-1105 phase 6b), and `images`, the files of the turn's images,
    /// each attached with `-i` ahead of the prompt (DPES-1250).
    pub fn args_for_conversation_mcp(
        mode: &ResolvedMode,
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
        mcp: Option<&McpWiring>,
        external: &[McpServerRecord],
        images: &[String],
    ) -> Option<Vec<String>> {
        let sandbox: &[&str] = match mode.tier {
            PermissionLevel::Restricted => &["--sandbox", "read-only"],
            PermissionLevel::Auto => &[
                "--approve-for-me",
                "-c",
                "sandbox_workspace_write.network_access=true",
            ],
            PermissionLevel::Full => &["--sandbox", "danger-full-access"],
            PermissionLevel::Extended => return None,
        };
        let mut args: Vec<String> = ["exec", "--json"]
            .into_iter()
            .chain(sandbox.iter().copied())
            .chain(["--skip-git-repo-check", "--ephemeral"])
            .chain(mode.flags.iter().copied())
            .map(str::to_owned)
            .collect();
        args.extend(codex_mcp_args(mcp, external));
        // Each image is a file this turn wrote, attached to the initial prompt with `-i` before `--`.
        for image in images {
            args.extend(["-i".to_owned(), image.clone()]);
        }
        args.extend(Self::selection_args(model, effort));
        args.extend(Self::REASONING_ARGS.map(str::to_owned));
        args.extend(["--".to_owned(), prompt.to_owned()]);
        Some(args)
    }

    /// Arguments for a task run at `level` in its worktree, or `None` when Codex
    /// has no mapping for it (Extended: `exec` has no tool allowlist and no web
    /// flag). The objective is one argument after `--`; no shell is involved.
    ///
    /// Restricted writes only inside the workspace sandbox, and an approval
    /// request has no reviewer. Auto adds `--approve-for-me`, so approval
    /// requests go to automatic review, and turns the network on. Both pin the
    /// sandbox and ignore the user's config. Full adds no sandbox or approval
    /// flag, so the user's `~/.codex/config.toml` decides.
    ///
    /// `agent`, when given, sends its instructions as `developer_instructions`
    /// at every level. A `-c` override still applies under `--ignore-user-config`.
    pub fn args_for_task(
        level: PermissionLevel,
        objective: &str,
        model: Option<&str>,
        effort: Option<&str>,
        agent: Option<&WorkflowAgent>,
        external: &[McpServerRecord],
    ) -> Option<Vec<String>> {
        let flags: &[&str] = match level {
            PermissionLevel::Restricted => {
                &["--sandbox", "workspace-write", "--ignore-user-config"]
            }
            // Codex rejects `--sandbox` together with `--approve-for-me`, which already selects workspace-write.
            PermissionLevel::Auto => &[
                "--approve-for-me",
                "--ignore-user-config",
                "-c",
                "sandbox_workspace_write.network_access=true",
            ],
            PermissionLevel::Full => &[],
            PermissionLevel::Extended => return None,
        };
        let mut args: Vec<String> = ["exec", "--json"]
            .into_iter()
            .chain(flags.iter().copied())
            .map(str::to_owned)
            .collect();
        args.extend(codex_mcp_args(None, external));
        if let Some(agent) = agent {
            args.extend(codex_developer_instructions_arg(agent));
        }
        args.extend(Self::selection_args(model, effort));
        args.extend(Self::REASONING_ARGS.map(str::to_owned));
        args.extend(["--".to_owned(), objective.to_owned()]);
        Some(args)
    }

    /// Arguments that continue task session `session_id` with `prompt` at `level`, or `None`
    /// when Codex cannot resume at that level (DPES-1108 phase 4). `codex exec resume` offers
    /// none of `--sandbox`, `--add-dir`, `-C` and `--approve-for-me`, so each one is repeated as
    /// a `-c` override, under `--ignore-user-config` as at launch:
    ///
    /// - Restricted pins `workspace-write` through `-c sandbox_mode`.
    /// - Full adds no sandbox flag, as at launch, so the user's config decides.
    /// - Restricted and Full grant `write_dirs` (the status and git directories) through
    ///   `-c sandbox_workspace_write.writable_roots`. That key replaces the user's own roots, so
    ///   at Full it narrows them to these directories.
    /// - Auto returns `None`. Its `-c` equivalent of `--approve-for-me` (`approvals_reviewer`
    ///   `auto_review`, `approval_policy`, `sandbox_mode`) is shown only by the Codex 0.171.0
    ///   binary and offline rendering, so the daemon fails the task instead of resuming until a
    ///   live `exec resume` run confirms it. Extended has no Codex mapping and also returns `None`.
    ///
    /// Whether `exec resume` applies these over the sandbox the session started with is not
    /// shown by `--help`. The launch's policy is the worst case, and it is no wider than these.
    ///
    /// The process must run in the task's worktree: `exec resume` has no `-C`.
    #[allow(clippy::too_many_arguments)]
    pub fn args_for_resume(
        level: PermissionLevel,
        session_id: &str,
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
        agent: Option<&WorkflowAgent>,
        write_dirs: &[&Path],
        in_place: bool,
        external: &[McpServerRecord],
    ) -> Option<Vec<String>> {
        let mut args: Vec<String> = ["exec", "resume", "--json"].map(str::to_owned).into();
        let flags: &[&str] = match level {
            PermissionLevel::Restricted => &[
                "--ignore-user-config",
                "-c",
                "sandbox_mode=\"workspace-write\"",
            ],
            PermissionLevel::Full => &[],
            PermissionLevel::Auto | PermissionLevel::Extended => return None,
        };
        args.extend(flags.iter().map(|flag| (*flag).to_owned()));
        if !write_dirs.is_empty() {
            let roots: Vec<String> = write_dirs
                .iter()
                .map(|dir| toml_basic_string(&dir.to_string_lossy()))
                .collect();
            args.extend([
                "-c".to_owned(),
                format!(
                    "sandbox_workspace_write.writable_roots=[{}]",
                    roots.join(",")
                ),
            ]);
        }
        if in_place {
            args.push("--skip-git-repo-check".to_owned());
        }
        args.extend(codex_mcp_args(None, external));
        if let Some(agent) = agent {
            args.extend(codex_developer_instructions_arg(agent));
        }
        args.extend(Self::selection_args(model, effort));
        // A resumed turn shows its thinking like the first one (DPES-1106 on main).
        args.extend(Self::REASONING_ARGS.map(str::to_owned));
        args.extend(["--".to_owned(), session_id.to_owned(), prompt.to_owned()]);
        Some(args)
    }
}

/// The `-c developer_instructions=...` pair that gives Codex the workflow
/// agent's instructions. Codex has no named agents, so this is its only route.
pub fn codex_developer_instructions_arg(agent: &WorkflowAgent) -> [String; 2] {
    let instructions = toml_basic_string(&agent.codex_instructions);
    [
        "-c".to_owned(),
        format!("developer_instructions={instructions}"),
    ]
}

/// Codex reads `-c` values as TOML. JSON string escaping covers what a TOML
/// basic string needs, except DEL, which TOML also requires escaped.
pub(crate) fn toml_basic_string(text: &str) -> String {
    Value::String(text.to_owned())
        .to_string()
        .replace('\u{7f}', "\\u007F")
}

/// The merge and force-push denials every owner keeps at every level.
fn merge_and_force_denials() -> Vec<&'static str> {
    MERGE_DENIALS
        .iter()
        .chain(FORCE_PUSH_DENIALS.iter())
        .copied()
        .collect()
}

/// The Bash denials a babysit has at every level: no push, because the daemon publishes its commits, and the
/// owner's merge and force-push denials (DPES-1295).
fn babysit_denials() -> Vec<&'static str> {
    PUSH_DENIALS
        .iter()
        .copied()
        .chain(merge_and_force_denials())
        .collect()
}

/// The Bash denials a task worker has at Auto, beyond remote, credential and config. A worker
/// that does not own its pull request cannot push; one that does may push, and never merges or
/// rewrites pushed history. A babysit has the babysit denials (see [`babysit_denials`]).
fn auto_bash_denials(flags: TaskFlags) -> Vec<&'static str> {
    if flags.babysit {
        babysit_denials()
    } else if flags.owns_pull_request {
        merge_and_force_denials()
    } else {
        PUSH_DENIALS.to_vec()
    }
}

impl ClaudeCodeAdapter {
    /// Read this adapter's catalog from the installed CLI. Each probe is
    /// bounded by `limit`; the probes run together.
    pub async fn catalog(&self, working_dir: &Path, limit: Duration) -> AgentCatalog {
        let Some(program) = self.locate() else {
            return AgentCatalog::uniform(
                CLAUDE_AGENT,
                Some(CLAUDE_PROVIDER),
                CatalogState::Unavailable,
                "the claude executable was not found",
            );
        };
        let (auth, help) = tokio::join!(
            capture(&program, &["auth", "status"], working_dir, limit),
            capture(&program, &["--help"], working_dir, limit),
        );
        log_probe(CLAUDE_AGENT, "auth status", &program, &auth);
        log_probe(CLAUDE_AGENT, "--help", &program, &help);
        claude_catalog(&auth, help)
    }

    /// Arguments for a task run at `level` in its worktree. Restricted is the
    /// [`Self::args_for_prompt`] vector, unchanged. Extended adds Bash, allowed
    /// only for read-only git commands. Auto lets the classifier judge each Bash
    /// call, and denies `git push`, `git remote`, `git credential` and `git config`.
    /// Full drops every restriction. Tasks
    /// keep no session-persistence flag, because a task is not a chat turn. No
    /// spend cap is passed.
    ///
    /// A worker that owns its pull request (`flags`) swaps the push denials for the
    /// merge and force-push denials, and those hold at Full too; see [`auto_bash_denials`].
    ///
    /// `agent`, when given, loads its plugin dir and runs as its workflow agent
    /// at every level. The flags go before the model and effort flags.
    pub fn args_for_task(
        level: PermissionLevel,
        objective: &str,
        model: Option<&str>,
        effort: Option<&str>,
        agent: Option<&WorkflowAgent>,
        cli_guard: &CliGuardProjection,
        flags: TaskFlags,
        external: &[McpServerRecord],
    ) -> Vec<String> {
        let mut args: Vec<String> = match level {
            PermissionLevel::Restricted => Self::args_for_prompt(objective),
            PermissionLevel::Extended => [
                "-p",
                objective,
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-mode",
                "dontAsk",
                "--permission-prompts",
                "none",
                "--restricted",
                "--strict-mcp-config",
                "--tools",
                "Read,Edit,Write,Bash",
                "--allowedTools",
                "Read,Edit,Write",
                "Bash(git status *)",
                "Bash(git diff *)",
                "Bash(git log *)",
                "Bash(git show *)",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            PermissionLevel::Auto => {
                let mut args: Vec<String> = [
                    "-p",
                    objective,
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--permission-mode",
                    "auto",
                    "--permission-prompts",
                    "none",
                    "--restricted",
                    "--strict-mcp-config",
                    "--tools",
                    "Read,Edit,Write,Bash",
                    "--allowedTools",
                    "Read,Edit,Write",
                    "--disallowedTools",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
                args.extend(auto_bash_denials(flags).into_iter().map(str::to_owned));
                args.extend(
                    [
                        "Bash(git remote *)",
                        "Bash(git credential *)",
                        "Bash(git config *)",
                    ]
                    .map(str::to_owned),
                );
                for cli in &cli_guard.denied_clis {
                    args.push(format!("Bash({cli} *)"));
                }
                if !cli_guard.allowed_clis.is_empty() {
                    args.push("--allowedTools".into());
                    for cli in &cli_guard.allowed_clis {
                        args.push(format!("Bash({cli} *)"));
                    }
                }
                args
            }
            PermissionLevel::Full => {
                let mut args: Vec<String> = [
                    "-p",
                    objective,
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--permission-mode",
                    "bypassPermissions",
                    "--permission-prompts",
                    "none",
                    "--allow-dangerously-skip-permissions",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect();
                let owner_denials = if flags.babysit {
                    babysit_denials()
                } else if flags.owns_pull_request {
                    merge_and_force_denials()
                } else {
                    Vec::new()
                };
                let denials: Vec<String> = owner_denials
                    .into_iter()
                    .map(str::to_owned)
                    .chain(
                        cli_guard
                            .denied_clis
                            .iter()
                            .map(|cli| format!("Bash({cli} *)")),
                    )
                    .collect();
                if !denials.is_empty() {
                    args.push("--disallowedTools".into());
                    args.extend(denials);
                }
                args
            }
        };
        args.extend(Self::mcp_args(None, external));
        if let Some(agent) = agent {
            args.push("--plugin-dir".into());
            args.push(agent.plugin_dir.to_string_lossy().into_owned());
            args.push("--agent".into());
            args.push(AGENT_ID.into());
        }
        if let Some(model) = model {
            args.push("--model".into());
            args.push(model.into());
        }
        if let Some(effort) = effort {
            args.push("--effort".into());
            args.push(effort.into());
        }
        args
    }

    /// [`Self::args_for_prompt`] plus the selected model and effort. The
    /// restricted base invocation is unchanged.
    pub fn args_for_prompt_with_selection(
        prompt: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Vec<String> {
        let mut args = Self::args_for_prompt(prompt);
        if let Some(model) = model {
            args.push("--model".into());
            args.push(model.into());
        }
        if let Some(effort) = effort {
            args.push("--effort".into());
            args.push(effort.into());
        }
        args
    }

    /// Arguments for a text-only conversation turn at `level`, or `None` when
    /// this agent has no mapping for it (Extended, in PR A). The prompt stays
    /// one argument; no shell is involved, and nothing is persisted.
    ///
    /// Restricted disables every tool (`--tools ""`) and refuses permission
    /// prompts. Auto keeps the restricted flags, enables Bash and lets the
    /// classifier judge each call. Full drops the restrictions and skips
    /// permission checks, which the user chose per turn in the picker.
    ///
    /// `instructions`, when given, go to `--append-system-prompt`, so they stay
    /// apart from the prompt and Claude keeps its own system prompt.
    pub fn args_for_conversation(
        mode: &ResolvedMode,
        prompt: &str,
        instructions: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        Self::args_for_conversation_mcp(
            mode,
            prompt,
            instructions,
            model,
            effort,
            None,
            &[],
            cli_guard,
        )
    }

    /// [`Self::args_for_conversation`] plus, when `mcp` is given, the per-turn read-only MCP
    /// server at every level (DPES-1105 phase 6b). `--strict-mcp-config` stays at Restricted and
    /// Auto, so that server is the only one loaded there. `--allowedTools` is the allow list
    /// `dontAsk` needs for its three tools.
    pub fn args_for_conversation_mcp(
        mode: &ResolvedMode,
        prompt: &str,
        instructions: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        mcp: Option<&McpWiring>,
        external: &[McpServerRecord],
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        Self::conversation_turn(
            mode,
            prompt,
            &[],
            instructions,
            model,
            effort,
            mcp,
            external,
            cli_guard,
        )
        .map(|turn| turn.args)
    }

    /// [`Self::args_for_conversation_mcp`] for a turn that may carry `images`. Without images the
    /// turn is that argv with no stdin. With images the prompt leaves argv: `-p` reads stream-json
    /// from stdin. `stdin` is the one user frame, which [`ClaudeCodeAdapter::spawn_turn`] writes.
    #[allow(clippy::too_many_arguments)]
    pub fn conversation_turn(
        mode: &ResolvedMode,
        prompt: &str,
        images: &[ImageInput],
        instructions: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        mcp: Option<&McpWiring>,
        external: &[McpServerRecord],
        cli_guard: &CliGuardProjection,
    ) -> Option<ClaudeTurn> {
        let mut args: Vec<String> = if images.is_empty() {
            vec!["-p".to_owned(), prompt.to_owned()]
        } else {
            ["-p", "--input-format", "stream-json"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        };
        args.extend(
            [
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        args.extend(Self::conversation_level_flags(mode, cli_guard)?);
        args.extend(Self::mcp_args(mcp, external));
        Self::push_instructions_and_selection(&mut args, instructions, model, effort);
        let stdin = if images.is_empty() {
            None
        } else {
            Some(user_message_frame(prompt, images).to_string())
        };
        Some(ClaudeTurn { args, stdin })
    }

    /// The flags that give a Claude run its MCP servers: the config that names them, and the allow
    /// list for their tools, since a run with prompts off denies any tool the list does not name.
    /// Empty when there are no servers.
    pub fn mcp_args(internal: Option<&McpWiring>, external: &[McpServerRecord]) -> Vec<String> {
        let Some(config) = claude_mcp_config_json(internal, external) else {
            return Vec::new();
        };
        let mut args = vec![
            "--mcp-config".to_owned(),
            config,
            "--allowedTools".to_owned(),
        ];
        args.extend(claude_mcp_allowed_tools(internal, external));
        args
    }

    /// Arguments for one long-lived stream-json session at `mode`'s level, or `None` for Full and
    /// Extended, which have no session profile. Prompts arrive on stdin, so there is no `-p`.
    /// The level flags are the ones `args_for_conversation_mcp` sends, so a level means the same
    /// in both.
    pub fn args_for_session(
        mode: &ResolvedMode,
        instructions: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        if matches!(mode.tier, PermissionLevel::Full | PermissionLevel::Extended) {
            return None;
        }
        let mut args: Vec<String> = [
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--setting-sources=",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        args.extend(Self::conversation_level_flags(mode, cli_guard)?);
        Self::push_instructions_and_selection(&mut args, instructions, model, effort);
        Some(args)
    }

    /// The flags a Claude turn or session shares for its level: permission mode, prompt policy,
    /// tool set and session persistence, plus the Auto allow and deny rules. `None` for Extended,
    /// which has no mapping.
    fn conversation_level_flags(
        mode: &ResolvedMode,
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        let permission = mode.permission;
        let level_flags = match mode.tier {
            PermissionLevel::Restricted => vec![
                "--permission-mode",
                permission,
                "--permission-prompts",
                "none",
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--tools",
                "",
            ],
            PermissionLevel::Auto => vec![
                "--permission-mode",
                permission,
                "--permission-prompts",
                "none",
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--tools",
                "Read,Edit,Write,Bash,WebFetch,WebSearch",
            ],
            PermissionLevel::Full => vec![
                "--permission-mode",
                permission,
                "--permission-prompts",
                "none",
                "--allow-dangerously-skip-permissions",
                "--no-session-persistence",
            ],
            PermissionLevel::Extended => return None,
        };
        let mut flags: Vec<String> = level_flags.into_iter().map(str::to_owned).collect();
        flags.extend(mode.flags.iter().map(|flag| (*flag).to_owned()));
        if mode.tier == PermissionLevel::Auto {
            flags.push("--disallowedTools".into());
            flags.push("Bash(git push *)".into());
            flags.push("Bash(git * push *)".into());
            flags.extend(MERGE_DENIALS.map(str::to_owned));
            for cli in &cli_guard.denied_clis {
                flags.push(format!("Bash({cli} *)"));
            }
            if !cli_guard.allowed_clis.is_empty() {
                flags.push("--allowedTools".into());
                for cli in &cli_guard.allowed_clis {
                    flags.push(format!("Bash({cli} *)"));
                }
            }
        }
        Some(flags)
    }

    /// The trailing flags a Claude turn or session shares: the caller's system prompt, then the
    /// selected model and effort.
    fn push_instructions_and_selection(
        args: &mut Vec<String>,
        instructions: Option<&str>,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        if let Some(instructions) = instructions {
            args.push("--append-system-prompt".into());
            args.push(instructions.into());
        }
        if let Some(model) = model {
            args.push("--model".into());
            args.push(model.into());
        }
        if let Some(effort) = effort {
            args.push("--effort".into());
            args.push(effort.into());
        }
    }
}

/// The Copilot catalog from the session's sign-in record. Its CLI version was
/// probed by the caller.
fn copilot_catalog(sign_in: &SignInRecord, models: Facet<ModelOption>) -> AgentCatalog {
    let (state, detail) = match sign_in.state {
        SignInState::NotChecked => (CatalogState::Available, NOT_CHECKED_DETAIL.to_owned()),
        SignInState::Ready => (CatalogState::Available, "ready".to_owned()),
        SignInState::NotSignedIn => (
            CatalogState::AuthenticationFailed,
            NOT_SIGNED_IN_DETAIL.to_owned(),
        ),
        // Unavailable rather than authentication_failed: no sign-in would fix it.
        SignInState::NoSeat => (CatalogState::Unavailable, NO_SEAT_DETAIL.to_owned()),
        // A check is running: the answer is not known yet, so it is not offered as ready.
        SignInState::Checking => (
            CatalogState::Unknown,
            "Checking GitHub Copilot sign-in now. Retry shortly.".to_owned(),
        ),
        SignInState::Error => (
            CatalogState::Unknown,
            sign_in
                .reason
                .clone()
                .unwrap_or_else(|| "the Copilot sign-in state could not be read".to_owned()),
        ),
    };
    AgentCatalog {
        agent: COPILOT_AGENT.to_owned(),
        provider: Some(COPILOT_PROVIDER.to_owned()),
        state,
        detail,
        models,
        efforts: Facet::without_items(CatalogState::Unsupported, COPILOT_EFFORTS_DETAIL),
        modes: modes::groups(COPILOT_AGENT),
    }
}

impl CopilotAdapter {
    /// Read this adapter's catalog. `copilot --version` and the `--acp` model read run, and
    /// neither is a billable call. Sign-in comes from `sign_in`. A signed-out account or one
    /// with no seat is not asked for models.
    pub async fn catalog(&self, limit: Duration, sign_in: &SignInRecord) -> AgentCatalog {
        let Some(program) = self.locate() else {
            return AgentCatalog::uniform(
                COPILOT_AGENT,
                Some(COPILOT_PROVIDER),
                CatalogState::Unavailable,
                "the copilot executable was not found",
            );
        };
        match probe_copilot_version(&program, limit).await {
            Ok(_) => {
                let blocked = matches!(
                    sign_in.state,
                    SignInState::NotSignedIn | SignInState::NoSeat
                );
                let models = if blocked {
                    Facet::without_items(CatalogState::Unknown, COPILOT_MODELS_UNREAD)
                } else {
                    match copilot_models(&program, limit).await {
                        Some(items) => Facet {
                            state: CatalogState::Available,
                            detail: COPILOT_MODELS_LISTED.to_owned(),
                            items,
                        },
                        None => Facet::without_items(CatalogState::Unknown, COPILOT_MODELS_UNREAD),
                    }
                };
                copilot_catalog(sign_in, models)
            }
            Err(error) => {
                eprintln!("orchestrator-agents: {COPILOT_AGENT} catalog version probe: {error}");
                AgentCatalog::uniform(
                    COPILOT_AGENT,
                    Some(COPILOT_PROVIDER),
                    CatalogState::Unknown,
                    "the copilot version could not be read",
                )
            }
        }
    }
}

/// The catalog entry for the Pi adapter: the daemon has no launcher for it,
/// so no selection can take effect.
pub fn pi_catalog() -> AgentCatalog {
    AgentCatalog::unsupported_agent(
        PI_AGENT,
        "the daemon cannot launch pi, so model and effort selection is unsupported",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::mcp_server::{McpKeyValue, McpServerScope, McpTransport};

    #[cfg(windows)]
    #[tokio::test]
    async fn catalog_probe_has_no_console() {
        let result = capture(
            Path::new("powershell.exe"),
            &[
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -Name Native -Namespace Test -MemberDefinition '[DllImport(\"kernel32.dll\")] public static extern System.IntPtr GetConsoleWindow();'; [Test.Native]::GetConsoleWindow().ToInt64()",
            ],
            &std::env::temp_dir(),
            Duration::from_secs(15),
        )
        .await
        .unwrap();
        assert_eq!(result.code, Some(0), "{result:?}");
        assert_eq!(String::from_utf8_lossy(&result.stdout).trim(), "0");
    }

    /// The option a chat turn at `level` runs with for `agent`, legacy-mapped.
    fn chat(agent: &str, level: PermissionLevel) -> ResolvedMode {
        modes::resolve(agent, &modes::ModeRequest::Legacy(level)).unwrap()
    }

    /// A mode with the Extended tier, which no chat option has. Builders return `None`.
    fn extended() -> ResolvedMode {
        ResolvedMode {
            tier: PermissionLevel::Extended,
            profile: String::new(),
            permission: "",
            flags: Vec::new(),
        }
    }

    #[test]
    fn a_probe_summary_names_the_probe_path_and_outcome_and_masks_tokens() {
        let program = Path::new("C:/tools/codex.exe");
        let token = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
        let result = Ok(Captured {
            code: Some(2),
            stdout: Vec::new(),
            stderr: format!("error: unrecognized\nsubcommand 'login' {token}").into_bytes(),
        });
        let line = probe_summary("login status", program, &result);
        assert!(
            line.contains("login status") && line.contains("codex.exe"),
            "{line}"
        );
        assert!(line.contains("exit code 2") && line.contains("unrecognized subcommand"));
        assert!(
            !line.contains(token) && line.contains("<redacted>"),
            "{line}"
        );
        let spawn = probe_summary(
            "debug models",
            program,
            &Err(CaptureFailure::Spawn(std::io::ErrorKind::NotFound)),
        );
        assert!(spawn.contains("NotFound"), "{spawn}");
        let long = Ok(Captured {
            code: Some(1),
            stdout: Vec::new(),
            stderr: "x ".repeat(500).into_bytes(),
        });
        assert!(probe_summary("p", program, &long).len() < 300);
    }

    fn captured(code: i32, stdout: &str) -> Result<Captured, CaptureFailure> {
        Ok(Captured {
            code: Some(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        })
    }

    const CODEX_MODELS: &str = r#"{"models":[
        {"slug":"gpt-6-luna","display_name":"GPT-6 Luna","visibility":"list",
         "default_reasoning_level":"medium",
         "supported_reasoning_levels":[{"effort":"low","description":"x"},{"effort":"medium","description":"y"},{"effort":"max","description":"z"}]},
        {"slug":"gpt-6-sol","display_name":"GPT-6 Sol","visibility":"list",
         "default_reasoning_level":"unlisted",
         "supported_reasoning_levels":[{"effort":"high","description":"x"}]},
        {"slug":"hidden-model","visibility":"hide","supported_reasoning_levels":[]},
        {"slug":"--evil","visibility":"list","supported_reasoning_levels":[]},
        {"slug":"gpt-6-luna","visibility":"list","supported_reasoning_levels":[]}
    ]}"#;

    const CLAUDE_HELP: &str = "Options:\n  --effort <level>                      Effort level for the current session\n                                        (low, medium, high, xhigh, max)\n  --environment <environment_id>        Create a new cloud session\n";

    fn codex() -> AgentCatalog {
        codex_catalog(
            &captured(0, "Logged in using ChatGPT"),
            captured(0, CODEX_MODELS),
        )
    }

    fn claude() -> AgentCatalog {
        claude_catalog(
            &captured(0, r#"{"loggedIn":true,"email":"a@b.c"}"#),
            captured(0, CLAUDE_HELP),
        )
    }

    #[test]
    fn codex_models_keep_only_listed_safe_unique_entries() {
        let catalog = codex();
        assert_eq!(catalog.state, CatalogState::Available);
        assert_eq!(catalog.provider.as_deref(), Some("openai"));
        let ids: Vec<_> = catalog.models.items.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["gpt-6-luna", "gpt-6-sol"]);
        let luna = &catalog.models.items[0];
        assert_eq!(luna.efforts, ["low", "medium", "max"]);
        assert_eq!(luna.default_effort.as_deref(), Some("medium"));
        // A default that the model does not list is reported unknown.
        assert_eq!(catalog.models.items[1].default_effort, None);
        assert_eq!(catalog.efforts.state, CatalogState::Unsupported);
    }

    #[test]
    fn codex_states_never_turn_unreadable_into_empty() {
        let signed_in = captured(0, "Logged in using ChatGPT");
        let garbage = codex_catalog(&signed_in, captured(0, "not json"));
        assert_eq!(garbage.state, CatalogState::Available);
        assert_eq!(garbage.models.state, CatalogState::Unknown);
        assert!(garbage.models.items.is_empty());
        let empty = codex_catalog(&signed_in, captured(0, r#"{"models":[]}"#));
        assert_eq!(empty.models.state, CatalogState::Unknown);
        let failed = codex_catalog(&signed_in, captured(1, CODEX_MODELS));
        assert_eq!(failed.models.state, CatalogState::Unknown);
        let timed_out = codex_catalog(&signed_in, Err(CaptureFailure::TimedOut));
        assert_eq!(timed_out.models.state, CatalogState::Unknown);
    }

    #[test]
    fn codex_without_credentials_offers_nothing() {
        let signed_out = codex_catalog(&captured(1, "Not logged in"), captured(0, CODEX_MODELS));
        assert_eq!(signed_out.state, CatalogState::AuthenticationFailed);
        assert!(signed_out.models.items.is_empty());
        assert_eq!(signed_out.models.state, CatalogState::AuthenticationFailed);
        let unreadable = codex_catalog(&Err(CaptureFailure::TimedOut), captured(0, CODEX_MODELS));
        assert_eq!(unreadable.state, CatalogState::Unknown);
        assert!(unreadable.models.items.is_empty());
        let other_failure = codex_catalog(&captured(2, "boom"), captured(0, CODEX_MODELS));
        assert_eq!(other_failure.state, CatalogState::Unknown);
    }

    #[test]
    fn claude_offers_documented_aliases_with_their_provenance_and_efforts() {
        let catalog = claude();
        assert_eq!(catalog.state, CatalogState::Available);
        assert_eq!(catalog.provider.as_deref(), Some("anthropic"));
        assert_eq!(
            catalog.efforts.items,
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(catalog.models.state, CatalogState::Available);
        let ids: Vec<_> = catalog.models.items.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["opus", "sonnet", "haiku"]);
        assert!(catalog.models.items.iter().all(|m| m.efforts.is_empty()));
        assert!(catalog.models.detail.contains("documented"));
        assert!(catalog
            .models
            .detail
            .contains("availability depends on your account"));
    }

    #[test]
    fn claude_states_follow_login_and_help() {
        let signed_in = captured(0, r#"{"loggedIn":true}"#);
        let no_help = claude_catalog(&signed_in, captured(0, "Usage: claude"));
        assert_eq!(no_help.efforts.state, CatalogState::Unknown);
        let out = claude_catalog(
            &captured(1, r#"{"loggedIn":false}"#),
            captured(0, CLAUDE_HELP),
        );
        assert_eq!(out.state, CatalogState::AuthenticationFailed);
        assert!(out.efforts.items.is_empty());
        let garbled = claude_catalog(&captured(0, "{"), captured(0, CLAUDE_HELP));
        assert_eq!(garbled.state, CatalogState::Unknown);
        assert_eq!(parse_claude_logged_in(br#"{"loggedIn":"yes"}"#), None);
    }

    #[test]
    fn only_a_catalog_with_every_facet_known_is_definitive() {
        let timed_out_models = codex_catalog(&captured(0, "ok"), Err(CaptureFailure::TimedOut));
        assert_eq!(timed_out_models.state, CatalogState::Available);
        assert_eq!(timed_out_models.models.state, CatalogState::Unknown);
        assert!(!timed_out_models.is_definitive());
        let no_help = claude_catalog(&captured(0, r#"{"loggedIn":true}"#), captured(0, "Usage"));
        assert!(!no_help.is_definitive());
        assert!(!AgentCatalog::unknown("codex", "still reading").is_definitive());
        assert_eq!(
            AgentCatalog::unknown("codex", "x").provider.as_deref(),
            Some("openai")
        );
        assert!(claude().is_definitive());
        let signed_out = claude_catalog(&captured(1, r#"{"loggedIn":false}"#), captured(0, ""));
        assert!(signed_out.is_definitive());
        assert!(pi_catalog().is_definitive());
    }

    #[test]
    fn claude_effort_parser_rejects_unsafe_levels() {
        assert_eq!(parse_claude_efforts("  --effort <l>  x (low, -rf)"), None);
        assert_eq!(parse_claude_efforts("  --effort <l>  x (Low)"), None);
        assert_eq!(parse_claude_efforts("  --effort <l>  no parentheses"), None);
        assert_eq!(parse_claude_efforts("nothing here"), None);
    }

    #[test]
    fn validation_matrix_for_codex() {
        let catalog = codex();
        assert_eq!(catalog.validate(None, None), Ok(()));
        assert_eq!(catalog.validate(Some("gpt-6-luna"), None), Ok(()));
        assert_eq!(catalog.validate(Some("gpt-6-luna"), Some("low")), Ok(()));
        let reason = |model, effort| catalog.validate(model, effort).unwrap_err().reason;
        assert_eq!(reason(Some("nope"), None), SelectionReason::UnknownModel);
        assert_eq!(
            reason(Some("hidden-model"), None),
            SelectionReason::UnknownModel
        );
        assert_eq!(
            reason(Some("gpt-6-luna"), Some("high")),
            SelectionReason::EffortUnsupported
        );
        assert_eq!(
            reason(None, Some("low")),
            SelectionReason::EffortRequiresModel
        );
        let error = catalog
            .validate(Some("gpt-6-luna"), Some("high"))
            .unwrap_err();
        assert!(
            error.detail.contains("gpt-6-luna") && error.detail.contains("high"),
            "{error}"
        );
    }

    #[test]
    fn validation_matrix_for_claude() {
        let catalog = claude();
        assert_eq!(catalog.validate(None, Some("max")), Ok(()));
        // An alias has no levels of its own, so the adapter-wide levels apply.
        assert_eq!(catalog.validate(Some("opus"), None), Ok(()));
        assert_eq!(catalog.validate(Some("sonnet"), Some("max")), Ok(()));
        let reason = |model, effort| catalog.validate(model, effort).unwrap_err().reason;
        assert_eq!(
            reason(None, Some("ultra")),
            SelectionReason::EffortUnsupported
        );
        assert_eq!(
            reason(Some("opus"), Some("ultra")),
            SelectionReason::EffortUnsupported
        );
        // Aliases outside the documented list (for example `fable`) are refused.
        assert_eq!(reason(Some("fable"), None), SelectionReason::UnknownModel);
        assert_eq!(
            reason(Some("opus[1m]"), None),
            SelectionReason::UnknownModel
        );
    }

    #[test]
    fn validation_refuses_every_unestablished_state() {
        let reason = |state, detail: &str| {
            AgentCatalog::uniform("codex", None, state, detail)
                .validate(Some("m"), None)
                .unwrap_err()
                .reason
        };
        assert_eq!(
            reason(CatalogState::Unavailable, ""),
            SelectionReason::AgentUnavailable
        );
        assert_eq!(
            reason(CatalogState::AuthenticationFailed, ""),
            SelectionReason::AuthenticationFailed
        );
        assert_eq!(
            reason(CatalogState::Unknown, ""),
            SelectionReason::AgentStateUnknown
        );
        assert_eq!(
            reason(CatalogState::Unsupported, ""),
            SelectionReason::AgentUnsupported
        );
        let pi = pi_catalog();
        assert_eq!(pi.state, CatalogState::Unsupported);
        assert_eq!(
            pi.validate(None, Some("low")).unwrap_err().reason,
            SelectionReason::AgentUnsupported
        );
        // The adapter's own reason reaches the refusal, so a Copilot without a seat is not called "not installed".
        let no_seat = AgentCatalog::uniform(
            COPILOT_AGENT,
            Some(COPILOT_PROVIDER),
            CatalogState::Unavailable,
            NO_SEAT_DETAIL,
        );
        let refusal = no_seat.validate(None, None).unwrap_err();
        assert_eq!(refusal.reason, SelectionReason::AgentUnavailable);
        assert_eq!(refusal.detail, NO_SEAT_DETAIL);
        // Unknown model lists are not an empty list.
        let signed_in = captured(0, "ok");
        let unknown = codex_catalog(&signed_in, captured(0, "{"));
        assert_eq!(
            unknown
                .validate(Some("gpt-6-luna"), None)
                .unwrap_err()
                .reason,
            SelectionReason::ModelsUnknown
        );
    }

    #[test]
    fn codex_resume_repeats_the_level_through_config_and_grants_its_directories() {
        let status = Path::new("/data/tasks/t-1/1");
        let objects = Path::new("/repo/.git/objects");
        let dirs = [status, objects];
        let roots =
            "sandbox_workspace_write.writable_roots=[\"/data/tasks/t-1/1\",\"/repo/.git/objects\"]";
        let restricted = CodexAdapter::args_for_resume(
            PermissionLevel::Restricted,
            "01a1b721-1f91-7393-ae1d-6aace8e4646a",
            "--answer",
            Some("m"),
            None,
            None,
            &dirs,
            true,
            &[],
        )
        .unwrap();
        assert_eq!(
            restricted,
            [
                "exec",
                "resume",
                "--json",
                "--ignore-user-config",
                "-c",
                "sandbox_mode=\"workspace-write\"",
                "-c",
                roots,
                "--skip-git-repo-check",
                "-m",
                "m",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "01a1b721-1f91-7393-ae1d-6aace8e4646a",
                "--answer",
            ]
        );
        // Full adds no sandbox flag, but keeps the status and git grants (the user's roots are
        // replaced by these, as the doc on `args_for_resume` says).
        let full = CodexAdapter::args_for_resume(
            PermissionLevel::Full,
            "id",
            "p",
            None,
            None,
            None,
            &dirs,
            false,
            &[],
        )
        .unwrap();
        assert_eq!(
            full,
            [
                "exec",
                "resume",
                "--json",
                "-c",
                roots,
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "id",
                "p"
            ]
        );
        let no_dirs = CodexAdapter::args_for_resume(
            PermissionLevel::Full,
            "id",
            "p",
            None,
            None,
            None,
            &[],
            false,
            &[],
        )
        .unwrap();
        assert!(!no_dirs.iter().any(|arg| arg.contains("writable_roots")));
        // `exec resume` has no `--approve-for-me`, `--sandbox` or `--add-dir`; the keys stand in.
        for flag in [
            "--sandbox",
            "--add-dir",
            "-C",
            "--approve-for-me",
            "--ephemeral",
        ] {
            assert!(!restricted.iter().any(|arg| arg == flag), "{flag}");
        }
        // Auto stays refused until a live resume confirms the `-c` equivalent of --approve-for-me.
        for level in [PermissionLevel::Auto, PermissionLevel::Extended] {
            assert_eq!(
                CodexAdapter::args_for_resume(
                    level,
                    "id",
                    "p",
                    None,
                    None,
                    None,
                    &dirs,
                    false,
                    &[],
                ),
                None,
                "{level:?}"
            );
        }
    }

    #[test]
    fn selection_args_build_exact_vectors() {
        assert_eq!(
            CodexAdapter::selection_args(Some("gpt-6-luna"), Some("low")),
            ["-m", "gpt-6-luna", "-c", "model_reasoning_effort=\"low\""]
        );
        assert!(CodexAdapter::selection_args(None, None).is_empty());
        let args = ClaudeCodeAdapter::args_for_prompt_with_selection("hi", None, Some("max"));
        assert_eq!(&args[args.len() - 2..], ["--effort", "max"]);
        assert_eq!(
            ClaudeCodeAdapter::args_for_prompt_with_selection("hi", None, None),
            ClaudeCodeAdapter::args_for_prompt("hi")
        );
    }

    #[test]
    fn conversation_args_are_read_only_and_keep_the_prompt_whole() {
        let prompt = "line one\n--dangerously; $(rm -rf /)";
        let codex = CodexAdapter::args_for_conversation(
            &chat("codex", PermissionLevel::Restricted),
            prompt,
            Some("m"),
            Some("low"),
        )
        .unwrap();
        assert_eq!(codex.last().map(String::as_str), Some(prompt));
        assert_eq!(codex[codex.len() - 2], "--");
        for flag in ["--json", "--ephemeral", "--skip-git-repo-check"] {
            assert!(codex.iter().any(|arg| arg == flag), "{flag}");
        }
        let sandbox = codex.iter().position(|arg| arg == "--sandbox").unwrap();
        assert_eq!(codex[sandbox + 1], "read-only");
        assert!(codex.iter().any(|arg| arg == "-m"));

        let claude = ClaudeCodeAdapter::args_for_conversation(
            &chat("claude-code", PermissionLevel::Restricted),
            prompt,
            Some("rules"),
            None,
            Some("max"),
            &CliGuardProjection::default(),
        )
        .unwrap();
        assert_eq!(&claude[..2], ["-p", prompt]);
        let tools = claude.iter().position(|arg| arg == "--tools").unwrap();
        assert_eq!(claude[tools + 1], "");
        assert!(claude.iter().any(|arg| arg == "--no-session-persistence"));
        assert!(!claude.iter().any(|arg| arg == "--allowedTools"));
        let system = claude
            .iter()
            .position(|arg| arg == "--append-system-prompt")
            .unwrap();
        assert_eq!(claude[system + 1], "rules");
        assert_eq!(&claude[claude.len() - 2..], ["--effort", "max"]);
    }

    /// The Codex argv for each level, exactly. Every level keeps
    /// `--skip-git-repo-check` and `--ephemeral`, which loosen nothing.
    #[test]
    fn codex_argv_per_level_is_exact() {
        let argv = |level| {
            CodexAdapter::args_for_conversation(&chat("codex", level), "hi", None, None)
                .unwrap()
                .into_iter()
                .take_while(|arg| arg != "hi")
                .collect::<Vec<_>>()
        };
        assert_eq!(
            argv(PermissionLevel::Restricted),
            [
                "exec",
                "--json",
                "--sandbox",
                "read-only",
                "--skip-git-repo-check",
                "--ephemeral",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--"
            ]
        );
        assert_eq!(
            argv(PermissionLevel::Auto),
            [
                "exec",
                "--json",
                "--approve-for-me",
                "-c",
                "sandbox_workspace_write.network_access=true",
                "--skip-git-repo-check",
                "--ephemeral",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--"
            ]
        );
        assert_eq!(
            argv(PermissionLevel::Full),
            [
                "exec",
                "--json",
                "--sandbox",
                "danger-full-access",
                "--skip-git-repo-check",
                "--ephemeral",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--"
            ]
        );
        assert_eq!(
            CodexAdapter::args_for_conversation(&extended(), "hi", None, None),
            None
        );
    }

    /// The Claude argv for each level. Restricted is unchanged from before
    /// permission levels. Full drops every restriction flag.
    #[test]
    fn claude_argv_per_level_is_exact() {
        let argv = |level| {
            ClaudeCodeAdapter::args_for_conversation(
                &chat("claude-code", level),
                "hi",
                None,
                None,
                None,
                &CliGuardProjection::default(),
            )
            .unwrap()
        };
        assert_eq!(
            argv(PermissionLevel::Restricted)[..],
            [
                "-p",
                "hi",
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-mode",
                "dontAsk",
                "--permission-prompts",
                "none",
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--tools",
                "",
            ]
        );
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            let plain = argv(level);
            assert!(!plain.iter().any(|arg| arg == "--append-system-prompt"));
            let with = ClaudeCodeAdapter::args_for_conversation(
                &chat("claude-code", level),
                "hi",
                Some("rules"),
                Some("m"),
                None,
                &CliGuardProjection::default(),
            )
            .unwrap();
            let at = with.len() - 4;
            assert_eq!(with[..at], plain[..], "{level:?}");
            assert_eq!(
                with[at..],
                ["--append-system-prompt", "rules", "--model", "m"],
                "{level:?}"
            );
        }
        let auto = argv(PermissionLevel::Auto);
        assert_eq!(
            auto[..],
            [
                "-p",
                "hi",
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-mode",
                "auto",
                "--permission-prompts",
                "none",
                "--restricted",
                "--strict-mcp-config",
                "--no-session-persistence",
                "--tools",
                "Read,Edit,Write,Bash,WebFetch,WebSearch",
                "--allowedTools",
                "Read,Edit,Write,WebFetch,WebSearch",
                "--disallowedTools",
                "Bash(git push *)",
                "Bash(git * push *)",
                "Bash(gh pr merge *)",
                "Bash(gh api *merge*)",
            ]
        );
        let full = argv(PermissionLevel::Full);
        assert_eq!(
            full[..],
            [
                "-p",
                "hi",
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-mode",
                "bypassPermissions",
                "--permission-prompts",
                "none",
                "--allow-dangerously-skip-permissions",
                "--no-session-persistence",
            ]
        );
        for flag in [
            "--restricted",
            "--strict-mcp-config",
            "--tools",
            "--allowedTools",
        ] {
            assert!(!full.iter().any(|arg| arg == flag), "{flag}");
        }
        assert_eq!(
            ClaudeCodeAdapter::args_for_conversation(
                &extended(),
                "hi",
                None,
                None,
                None,
                &CliGuardProjection::default(),
            ),
            None
        );
    }

    fn fixture_agent() -> WorkflowAgent {
        WorkflowAgent {
            plugin_dir: "/p".into(),
            codex_instructions: "Be brief.".into(),
        }
    }

    /// The Codex task argv with and without a workflow agent. An agent adds one
    /// `developer_instructions` override before the model flags, at every level.
    #[test]
    fn codex_task_argv_with_and_without_workflow_agent() {
        let agent = fixture_agent();
        let task = |level, agent: Option<&WorkflowAgent>| {
            CodexAdapter::args_for_task(level, "do it", Some("m"), Some("low"), agent, &[]).unwrap()
        };
        assert_eq!(
            task(PermissionLevel::Restricted, None),
            [
                "exec",
                "--json",
                "--sandbox",
                "workspace-write",
                "--ignore-user-config",
                "-m",
                "m",
                "-c",
                "model_reasoning_effort=\"low\"",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "do it",
            ]
        );
        assert_eq!(
            task(PermissionLevel::Restricted, Some(&agent)),
            [
                "exec",
                "--json",
                "--sandbox",
                "workspace-write",
                "--ignore-user-config",
                "-c",
                "developer_instructions=\"Be brief.\"",
                "-m",
                "m",
                "-c",
                "model_reasoning_effort=\"low\"",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "do it",
            ]
        );
        assert_eq!(
            task(PermissionLevel::Full, Some(&agent)),
            [
                "exec",
                "--json",
                "-c",
                "developer_instructions=\"Be brief.\"",
                "-m",
                "m",
                "-c",
                "model_reasoning_effort=\"low\"",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "do it",
            ]
        );
        // Auto turns the network on, and nothing else in this argv changes.
        assert_eq!(
            task(PermissionLevel::Auto, None),
            [
                "exec",
                "--json",
                "--approve-for-me",
                "--ignore-user-config",
                "-c",
                "sandbox_workspace_write.network_access=true",
                "-m",
                "m",
                "-c",
                "model_reasoning_effort=\"low\"",
                "-c",
                "show_raw_agent_reasoning=true",
                "-c",
                "model_reasoning_summary=\"detailed\"",
                "--",
                "do it",
            ]
        );
        assert_eq!(
            CodexAdapter::args_for_task(
                PermissionLevel::Extended,
                "x",
                None,
                None,
                Some(&agent),
                &[],
            ),
            None
        );
    }

    /// Auto's deny list names every path by which a worker could publish or re-point git, while allowing `gh`.
    #[test]
    fn claude_task_auto_denies_push_remote_credential_config_and_gh() {
        let argv = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Auto,
            "do it",
            None,
            None,
            None,
            &CliGuardProjection::default(),
            TaskFlags::default(),
            &[],
        );
        let at = argv
            .iter()
            .position(|arg| arg == "--disallowedTools")
            .unwrap();
        assert_eq!(
            argv[at + 1..],
            [
                "Bash(git push *)",
                "Bash(git * push *)",
                "Bash(git remote *)",
                "Bash(git credential *)",
                "Bash(git config *)",
            ]
        );
    }

    /// An owner pushes its own branch at Auto, so the push denials go. It never merges or
    /// force-pushes, and it is allowed `gh` for its pull request.
    #[test]
    fn an_owner_at_auto_may_push_but_never_merges_or_force_pushes() {
        let owner_gh = CliGuardProjection {
            denied_clis: Vec::new(),
            allowed_clis: vec!["gh".to_owned()],
        };
        let argv = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Auto,
            "do it",
            None,
            None,
            None,
            &owner_gh,
            TaskFlags {
                owns_pull_request: true,
                babysit: false,
            },
            &[],
        );
        let at = argv
            .iter()
            .position(|arg| arg == "--disallowedTools")
            .unwrap();
        assert_eq!(
            argv[at + 1..],
            [
                "Bash(gh pr merge *)",
                "Bash(gh api *merge*)",
                "Bash(git push *--force*)",
                "Bash(git * push *--force*)",
                "Bash(git push *-f *)",
                "Bash(git * push *-f *)",
                "Bash(git push *+*)",
                "Bash(git * push *+*)",
                "Bash(git push *--delete*)",
                "Bash(git * push *--delete*)",
                "Bash(git push *--mirror*)",
                "Bash(git * push *--mirror*)",
                "Bash(git remote *)",
                "Bash(git credential *)",
                "Bash(git config *)",
                "--allowedTools",
                "Bash(gh *)",
            ]
        );
    }

    /// An owner's merge and force-push denials hold at Full, where no other deny applies.
    #[test]
    fn an_owners_merge_and_force_push_denials_hold_at_full() {
        let argv = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Full,
            "do it",
            None,
            None,
            None,
            &CliGuardProjection::default(),
            TaskFlags {
                owns_pull_request: true,
                babysit: false,
            },
            &[],
        );
        let at = argv
            .iter()
            .position(|arg| arg == "--disallowedTools")
            .unwrap();
        assert_eq!(
            argv[at + 1..],
            [
                "Bash(gh pr merge *)",
                "Bash(gh api *merge*)",
                "Bash(git push *--force*)",
                "Bash(git * push *--force*)",
                "Bash(git push *-f *)",
                "Bash(git * push *-f *)",
                "Bash(git push *+*)",
                "Bash(git * push *+*)",
                "Bash(git push *--delete*)",
                "Bash(git * push *--delete*)",
                "Bash(git push *--mirror*)",
                "Bash(git * push *--mirror*)",
            ]
        );
    }

    /// A babysit never pushes, at Auto or Full, and keeps the owner's merge and force-push denials. The daemon
    /// publishes its commits, so no push is left for the agent to make (DPES-1295).
    #[test]
    fn a_babysit_never_pushes_and_never_merges_at_auto_or_full() {
        let babysit = TaskFlags {
            owns_pull_request: false,
            babysit: true,
        };
        for level in [PermissionLevel::Auto, PermissionLevel::Full] {
            let argv = ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                None,
                None,
                None,
                &CliGuardProjection::default(),
                babysit,
                &[],
            );
            let at = argv
                .iter()
                .position(|arg| arg == "--disallowedTools")
                .unwrap();
            for rule in [
                "Bash(git push *)",
                "Bash(git * push *)",
                "Bash(gh pr merge *)",
                "Bash(git push *--force*)",
            ] {
                assert!(argv[at + 1..].iter().any(|arg| arg == rule), "{rule}");
            }
        }
    }

    /// A task that does not own its pull request is argv-identical to before: the push denials at
    /// Auto, and no deny list at Full.
    #[test]
    fn a_task_that_does_not_own_its_pull_request_keeps_its_push_denial_and_no_full_denial() {
        let plain = |level| {
            ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                None,
                None,
                None,
                &CliGuardProjection::default(),
                TaskFlags::default(),
                &[],
            )
        };
        let auto = plain(PermissionLevel::Auto);
        assert!(auto.iter().any(|arg| arg == "Bash(git push *)"));
        assert!(!auto.iter().any(|arg| arg == "Bash(gh pr merge *)"));
        assert!(!plain(PermissionLevel::Full)
            .iter()
            .any(|arg| arg == "--disallowedTools"));
    }

    /// The session argv for each level, exactly. Full and Extended have none, and no level has `-p`.
    #[test]
    fn claude_session_argv_per_level_is_exact() {
        let session = |level| {
            ClaudeCodeAdapter::args_for_session(
                &chat("claude-code", level),
                None,
                None,
                None,
                &CliGuardProjection {
                    denied_clis: vec!["gh".to_owned()],
                    ..Default::default()
                },
            )
        };
        let head = [
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--setting-sources=",
        ];
        assert_eq!(
            session(PermissionLevel::Restricted).unwrap(),
            [
                &head[..],
                &[
                    "--permission-mode",
                    "dontAsk",
                    "--permission-prompts",
                    "none",
                    "--restricted",
                    "--strict-mcp-config",
                    "--no-session-persistence",
                    "--tools",
                    "",
                ],
            ]
            .concat()
        );
        assert_eq!(
            session(PermissionLevel::Auto).unwrap(),
            [
                &head[..],
                &[
                    "--permission-mode",
                    "auto",
                    "--permission-prompts",
                    "none",
                    "--restricted",
                    "--strict-mcp-config",
                    "--no-session-persistence",
                    "--tools",
                    "Read,Edit,Write,Bash,WebFetch,WebSearch",
                    "--allowedTools",
                    "Read,Edit,Write,WebFetch,WebSearch",
                    "--disallowedTools",
                    "Bash(git push *)",
                    "Bash(git * push *)",
                    "Bash(gh pr merge *)",
                    "Bash(gh api *merge*)",
                    "Bash(gh *)",
                ],
            ]
            .concat()
        );
        assert_eq!(session(PermissionLevel::Full), None);
        // Extended has no mode to resolve, so its `None` is checked on a hand-built mode.
        let extended = ResolvedMode {
            tier: PermissionLevel::Extended,
            profile: String::new(),
            permission: "dontAsk",
            flags: Vec::new(),
        };
        assert_eq!(
            ClaudeCodeAdapter::args_for_session(
                &extended,
                None,
                None,
                None,
                &CliGuardProjection::default()
            ),
            None
        );
    }

    /// One-shot and session argv carry the same per-level flags, so a level cannot drift between them.
    #[test]
    fn claude_session_and_one_shot_share_the_level_flags() {
        let denied = CliGuardProjection {
            denied_clis: vec!["gh".to_owned()],
            allowed_clis: vec!["docker".to_owned()],
        };
        for level in [PermissionLevel::Restricted, PermissionLevel::Auto] {
            let mode = chat("claude-code", level);
            let one_shot =
                ClaudeCodeAdapter::args_for_conversation(&mode, "hi", None, None, None, &denied)
                    .unwrap();
            let session =
                ClaudeCodeAdapter::args_for_session(&mode, None, None, None, &denied).unwrap();
            let one_shot_at = one_shot
                .iter()
                .position(|arg| arg == "--permission-mode")
                .unwrap();
            let session_at = session
                .iter()
                .position(|arg| arg == "--permission-mode")
                .unwrap();
            assert_eq!(
                &one_shot[one_shot_at..],
                &session[session_at..],
                "{level:?}"
            );
        }
    }

    #[test]
    fn claude_session_argv_appends_instructions_model_and_effort_last() {
        let argv = ClaudeCodeAdapter::args_for_session(
            &chat("claude-code", PermissionLevel::Restricted),
            Some("rules"),
            Some("m"),
            Some("max"),
            &CliGuardProjection::default(),
        )
        .unwrap();
        assert_eq!(
            &argv[argv.len() - 6..],
            [
                "--append-system-prompt",
                "rules",
                "--model",
                "m",
                "--effort",
                "max"
            ]
        );
        assert!(!argv.iter().any(|arg| arg == "-p"));
    }

    #[test]
    fn claude_denied_clis_apply_at_auto_and_are_ignored_at_full() {
        let guard = CliGuardProjection {
            denied_clis: vec!["gh".to_owned(), "kubectl".to_owned()],
            allowed_clis: vec!["docker".to_owned()],
        };
        let task_auto = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Auto,
            "do it",
            None,
            None,
            None,
            &guard,
            TaskFlags::default(),
            &[],
        );
        assert!(task_auto.iter().any(|a| a == "Bash(git push *)"));
        assert!(task_auto.iter().any(|a| a == "Bash(gh *)"));
        assert!(task_auto.iter().any(|a| a == "Bash(kubectl *)"));

        let task_empty = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Auto,
            "do it",
            None,
            None,
            None,
            &CliGuardProjection::default(),
            TaskFlags::default(),
            &[],
        );
        assert!(task_empty.iter().any(|a| a == "Bash(git push *)"));
        assert!(!task_empty.iter().any(|a| a == "Bash(gh *)"));

        let task_full = ClaudeCodeAdapter::args_for_task(
            PermissionLevel::Full,
            "do it",
            None,
            None,
            None,
            &guard,
            TaskFlags::default(),
            &[],
        );
        assert!(task_full.iter().any(|a| a == "--disallowedTools"));
        assert!(task_full.iter().any(|a| a == "Bash(gh *)"));
        assert!(task_full.iter().any(|a| a == "Bash(kubectl *)"));

        let chat_auto = ClaudeCodeAdapter::args_for_conversation(
            &chat("claude-code", PermissionLevel::Auto),
            "hi",
            None,
            None,
            None,
            &guard,
        )
        .unwrap();
        assert!(chat_auto.iter().any(|a| a == "--disallowedTools"));
        assert!(chat_auto.iter().any(|a| a == "Bash(git push *)"));
        assert!(chat_auto.iter().any(|a| a == "Bash(git * push *)"));
        assert!(chat_auto.iter().any(|a| a == "Bash(gh *)"));
        assert!(chat_auto.iter().any(|a| a == "Bash(kubectl *)"));

        let chat_empty = ClaudeCodeAdapter::args_for_conversation(
            &chat("claude-code", PermissionLevel::Auto),
            "hi",
            None,
            None,
            None,
            &CliGuardProjection::default(),
        )
        .unwrap();
        assert!(chat_empty.iter().any(|a| a == "Bash(git push *)"));
        assert!(!chat_empty.iter().any(|a| a == "Bash(gh *)"));

        let chat_full = ClaudeCodeAdapter::args_for_conversation(
            &chat("claude-code", PermissionLevel::Full),
            "hi",
            None,
            None,
            None,
            &guard,
        )
        .unwrap();
        assert!(!chat_full.iter().any(|a| a == "--disallowedTools"));
        assert!(!chat_full.iter().any(|a| a == "Bash(gh *)"));

        let docker_allowed = |args: &[String]| {
            args.windows(2)
                .any(|pair| pair == ["--allowedTools", "Bash(docker *)"])
        };
        assert!(docker_allowed(&task_auto));
        assert!(docker_allowed(&chat_auto));
        assert!(!docker_allowed(&task_full));
        assert!(!docker_allowed(&chat_full));
    }

    #[test]
    fn toml_basic_string_escapes_what_a_basic_string_requires() {
        assert_eq!(
            toml_basic_string("a\"b\\c\nd\u{7f}"),
            r#""a\"b\\c\nd\u007F""#
        );
    }

    /// The Claude task argv with and without a workflow agent. The agent flags
    /// go before the model flag at every level, and `None` is the argv from
    /// before the agent existed.
    #[test]
    fn claude_task_argv_with_and_without_workflow_agent() {
        let agent = fixture_agent();
        assert_eq!(
            ClaudeCodeAdapter::args_for_task(
                PermissionLevel::Full,
                "do it",
                Some("m"),
                None,
                None,
                &CliGuardProjection::default(),
                TaskFlags::default(),
                &[],
            ),
            [
                "-p",
                "do it",
                "--verbose",
                "--output-format",
                "stream-json",
                "--include-partial-messages",
                "--permission-mode",
                "bypassPermissions",
                "--permission-prompts",
                "none",
                "--allow-dangerously-skip-permissions",
                "--model",
                "m",
            ]
        );
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Extended,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            let plain = ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                Some("m"),
                Some("max"),
                None,
                &CliGuardProjection::default(),
                TaskFlags::default(),
                &[],
            );
            let with = ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                Some("m"),
                Some("max"),
                Some(&agent),
                &CliGuardProjection::default(),
                TaskFlags::default(),
                &[],
            );
            let at = plain.iter().position(|arg| arg == "--model").unwrap();
            let mut want = plain.clone();
            want.splice(
                at..at,
                ["--plugin-dir", "/p", "--agent", AGENT_ID].map(str::to_owned),
            );
            assert_eq!(with, want, "{level:?}");
        }
    }

    #[test]
    fn claude_args_without_mcp_are_unchanged() {
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            assert_eq!(
                ClaudeCodeAdapter::args_for_conversation_mcp(
                    &chat("claude-code", level),
                    "hi",
                    Some("rules"),
                    Some("m"),
                    Some("low"),
                    None,
                    &[],
                    &CliGuardProjection::default(),
                ),
                ClaudeCodeAdapter::args_for_conversation(
                    &chat("claude-code", level),
                    "hi",
                    Some("rules"),
                    Some("m"),
                    Some("low"),
                    &CliGuardProjection::default(),
                ),
                "{level:?}"
            );
        }
    }

    #[test]
    fn conversation_turn_without_images_keeps_the_prompt_in_argv() {
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            let turn = ClaudeCodeAdapter::conversation_turn(
                &chat("claude-code", level),
                "hi",
                &[],
                Some("rules"),
                Some("m"),
                Some("low"),
                None,
                &[],
                &CliGuardProjection::default(),
            )
            .unwrap();
            assert_eq!(
                &turn.args[..6],
                [
                    "-p",
                    "hi",
                    "--verbose",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                ]
            );
            assert_eq!(turn.stdin, None, "{level:?}");
        }
    }

    #[test]
    fn conversation_turn_with_images_moves_the_prompt_to_stdin() {
        let images = [ImageInput {
            mime_type: "image/png".to_owned(),
            data: b"foo".to_vec(),
        }];
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            let build = |images: &[ImageInput]| {
                ClaudeCodeAdapter::conversation_turn(
                    &chat("claude-code", level),
                    "describe",
                    images,
                    Some("rules"),
                    Some("m"),
                    Some("low"),
                    None,
                    &[],
                    &CliGuardProjection::default(),
                )
                .unwrap()
            };
            let text = build(&[]);
            let turn = build(&images);
            // Only the prompt leaves argv; the input format is added. The rest matches text-only.
            let mut expected = vec![
                "-p".to_owned(),
                "--input-format".to_owned(),
                "stream-json".to_owned(),
            ];
            expected.extend_from_slice(&text.args[2..]);
            assert_eq!(turn.args, expected, "{level:?}");
            assert!(!turn.args.iter().any(|arg| arg == "describe"), "{level:?}");
            let frame: Value = serde_json::from_str(turn.stdin.as_deref().unwrap()).unwrap();
            assert_eq!(frame["message"]["content"][0]["text"], "describe");
            assert_eq!(frame["message"]["content"][1]["source"]["data"], "Zm9v");
        }
    }

    #[test]
    fn codex_mcp_args_register_the_server_as_config_overrides() {
        let wiring = McpWiring {
            command: "/bin/daemon".into(),
            args: vec!["--mcp-relay".into(), "--port".into(), "4242".into()],
            env: vec![("MCAO_MCP_SECRET".into(), "abc".into())],
            propose: false,
        };
        assert_eq!(
            codex_mcp_args(Some(&wiring), &[]),
            [
                "-c",
                r#"mcp_servers.mcao.command="/bin/daemon""#,
                "-c",
                r#"mcp_servers.mcao.args=["--mcp-relay", "--port", "4242"]"#,
                "-c",
                r#"mcp_servers.mcao.env={"MCAO_MCP_SECRET" = "abc"}"#,
            ]
        );
    }

    #[test]
    fn codex_conversation_args_carry_the_mcp_overrides_at_every_level_and_none_without_it() {
        let wiring = McpWiring {
            command: "/bin/daemon".into(),
            args: vec!["--mcp-relay".into()],
            env: vec![("MCAO_MCP_SECRET".into(), "abc".into())],
            propose: false,
        };
        for level in [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ] {
            let plain =
                CodexAdapter::args_for_conversation(&chat("codex", level), "hi", None, None)
                    .unwrap();
            let with = CodexAdapter::args_for_conversation_mcp(
                &chat("codex", level),
                "hi",
                None,
                None,
                Some(&wiring),
                &[],
                &[],
            )
            .unwrap();
            assert_eq!(
                CodexAdapter::args_for_conversation_mcp(
                    &chat("codex", level),
                    "hi",
                    None,
                    None,
                    None,
                    &[],
                    &[],
                )
                .unwrap(),
                plain,
                "{level:?}"
            );
            let overrides = codex_mcp_args(Some(&wiring), &[]);
            let start = with
                .iter()
                .position(|arg| arg.starts_with("mcp_servers."))
                .unwrap()
                - 1;
            assert_eq!(
                with[start..start + overrides.len()],
                overrides[..],
                "{level:?}"
            );
            assert_eq!(with.len(), plain.len() + overrides.len(), "{level:?}");
            assert_eq!(with.last().map(String::as_str), Some("hi"), "{level:?}");
        }
    }

    #[test]
    fn claude_args_with_mcp_keep_strict_config_and_the_empty_tool_list() {
        let wiring = McpWiring {
            command: "/bin/daemon".into(),
            args: vec!["--mcp-relay".into()],
            env: vec![("MCAO_MCP_SECRET".into(), "abc".into())],
            propose: false,
        };
        let plain = ClaudeCodeAdapter::args_for_conversation(
            &chat("claude-code", PermissionLevel::Restricted),
            "hi",
            Some("rules"),
            None,
            None,
            &CliGuardProjection::default(),
        )
        .unwrap();
        let with = ClaudeCodeAdapter::args_for_conversation_mcp(
            &chat("claude-code", PermissionLevel::Restricted),
            "hi",
            Some("rules"),
            None,
            None,
            Some(&wiring),
            &[],
            &CliGuardProjection::default(),
        )
        .unwrap();
        for flag in ["--strict-mcp-config", "--tools"] {
            assert!(with.iter().any(|arg| arg == flag), "{flag}");
        }
        let tools = with.iter().position(|arg| arg == "--tools").unwrap();
        assert_eq!(with[tools + 1], "");
        let config = with.iter().position(|arg| arg == "--mcp-config").unwrap();
        assert_eq!(
            with[config + 1],
            claude_mcp_config_json(Some(&wiring), &[]).unwrap()
        );
        let allowed = with.iter().position(|arg| arg == "--allowedTools").unwrap();
        assert_eq!(
            with[allowed + 1..allowed + 14],
            [
                "mcp__mcao__task_detail",
                "mcp__mcao__session_events",
                "mcp__mcao__task_report",
                "mcp__mcao__tasks_list",
                "mcp__mcao__projects_list",
                "mcp__mcao__workstreams_list",
                "mcp__mcao__reports_list",
                "mcp__mcao__pulls_list",
                "mcp__mcao__conversation_messages",
                "mcp__mcao__pending_attention",
                "mcp__mcao__recent_proposals",
                "mcp__mcao__knowledge_list",
                "mcp__mcao__knowledge_get"
            ]
        );
        // Removing the added entries gives today's argv.
        let mut stripped = with.clone();
        stripped.drain(config..allowed + 14);
        assert_eq!(stripped, plain);
        for level in [PermissionLevel::Auto, PermissionLevel::Full] {
            let with = ClaudeCodeAdapter::args_for_conversation_mcp(
                &chat("claude-code", level),
                "hi",
                None,
                None,
                None,
                Some(&wiring),
                &[],
                &CliGuardProjection::default(),
            )
            .unwrap();
            let plain = ClaudeCodeAdapter::args_for_conversation(
                &chat("claude-code", level),
                "hi",
                None,
                None,
                None,
                &CliGuardProjection::default(),
            )
            .unwrap();
            let config = with.iter().position(|arg| arg == "--mcp-config").unwrap();
            assert_eq!(
                with[config + 1],
                claude_mcp_config_json(Some(&wiring), &[]).unwrap(),
                "{level:?}"
            );
            assert_eq!(with[config + 2], "--allowedTools", "{level:?}");
            let mut stripped = with.clone();
            // The flag, its JSON, `--allowedTools` and the thirteen tool names.
            stripped.drain(config..config + 16);
            assert_eq!(stripped, plain, "{level:?}");
        }
    }

    fn external_http(name: &str) -> McpServerRecord {
        McpServerRecord {
            id: format!("id-{name}"),
            name: name.to_owned(),
            transport: McpTransport::Http {
                url: "https://mcp.example.com/v1".to_owned(),
                headers: vec![McpKeyValue {
                    name: "Authorization".to_owned(),
                    value: "Bearer t".to_owned(),
                }],
            },
            scope: McpServerScope::Machine,
            enabled: true,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    #[test]
    fn external_servers_run_in_claude_tasks_at_auto_and_full_only() {
        let servers = [external_http("jira")];
        let guard = CliGuardProjection::default();
        for level in [PermissionLevel::Auto, PermissionLevel::Full] {
            let argv = ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                None,
                None,
                None,
                &guard,
                TaskFlags::default(),
                &servers,
            );
            let plain = ClaudeCodeAdapter::args_for_task(
                level,
                "do it",
                None,
                None,
                None,
                &guard,
                TaskFlags::default(),
                &[],
            );
            let config = argv.iter().position(|arg| arg == "--mcp-config").unwrap();
            assert_eq!(
                argv[config + 1],
                claude_mcp_config_json(None, &servers).unwrap(),
                "{level:?}"
            );
            assert_eq!(
                argv[config + 2..config + 4],
                ["--allowedTools", "mcp__jira__*"],
                "{level:?}"
            );
            let mut stripped = argv.clone();
            stripped.drain(config..config + 4);
            assert_eq!(stripped, plain, "{level:?}");
        }
    }

    #[test]
    fn external_servers_run_in_codex_tasks_and_resumes_as_config_overrides() {
        let servers = [external_http("jira")];
        let overrides = codex_mcp_args(None, &servers);
        let carries = |argv: &[String]| {
            argv.windows(overrides.len())
                .any(|window| window == overrides.as_slice())
        };
        for level in [PermissionLevel::Auto, PermissionLevel::Full] {
            let argv =
                CodexAdapter::args_for_task(level, "do it", None, None, None, &servers).unwrap();
            let plain = CodexAdapter::args_for_task(level, "do it", None, None, None, &[]).unwrap();
            assert!(carries(&argv), "{level:?}");
            assert_eq!(argv.len(), plain.len() + overrides.len(), "{level:?}");
        }
        let resume = CodexAdapter::args_for_resume(
            PermissionLevel::Full,
            "id",
            "p",
            None,
            None,
            None,
            &[],
            false,
            &servers,
        )
        .unwrap();
        assert!(carries(&resume));
    }

    #[test]
    fn catalog_serializes_snake_case_states() {
        let value = serde_json::to_value(codex()).unwrap();
        assert_eq!(value["state"], "available");
        assert_eq!(value["efforts"]["state"], "unsupported");
        let value = serde_json::to_value(pi_catalog()).unwrap();
        assert_eq!(value["provider"], Value::Null);
    }

    #[cfg(unix)]
    mod unix_probes {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        fn script(dir: &tempfile::TempDir, body: &str) -> std::path::PathBuf {
            let path = dir.path().join("fake-cli");
            std::fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        #[tokio::test]
        async fn codex_catalog_reads_a_large_single_line_catalog() {
            let dir = tempfile::tempdir().unwrap();
            let catalog = dir.path().join("models.json");
            let padding = "x".repeat(200_000);
            let models = CODEX_MODELS.replace(
                "\"hide\"",
                &format!("\"hide\",\"base_instructions\":\"{padding}\""),
            );
            std::fs::write(&catalog, models).unwrap();
            let program = script(
                &dir,
                &format!(
                    "case \"$1\" in login) echo 'Logged in'; exit 0;; debug) cat '{}'; exit 0;; esac\nexit 9\n",
                    catalog.display()
                ),
            );
            let result = CodexAdapter::new()
                .with_program(&program)
                .catalog(dir.path(), Duration::from_secs(10))
                .await;
            assert_eq!(result.models.state, CatalogState::Available);
            assert_eq!(result.models.items.len(), 2);
        }

        #[tokio::test]
        async fn probes_are_bounded_and_missing_binaries_are_unavailable() {
            let dir = tempfile::tempdir().unwrap();
            let slow = script(&dir, "sleep 30\n");
            let started = std::time::Instant::now();
            let result = ClaudeCodeAdapter::new()
                .with_program(&slow)
                .catalog(dir.path(), Duration::from_millis(300))
                .await;
            assert!(started.elapsed() < Duration::from_secs(10));
            assert_eq!(result.state, CatalogState::Unknown);
            let missing = CodexAdapter::new()
                .with_program(dir.path().join("absent"))
                .catalog(dir.path(), Duration::from_secs(1))
                .await;
            assert_eq!(missing.state, CatalogState::Unavailable);
        }

        /// Waits for every process whose pid the fake CLI recorded to exit,
        /// stopping any that did not so the test never leaks them.
        fn all_recorded_processes_exit(path: &std::path::Path) -> bool {
            let recorded = std::fs::read_to_string(path)
                .expect("the fake CLI records its background processes");
            let pids: Vec<i32> = recorded
                .lines()
                .map(|pid| pid.trim().parse().unwrap())
                .collect();
            assert!(!pids.is_empty());
            let mut all_exited = true;
            for pid in pids {
                let mut exited = false;
                for _ in 0..100 {
                    // SAFETY: signal 0 only checks that the process exists.
                    if unsafe { libc::kill(pid, 0) } != 0 {
                        exited = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                if !exited {
                    all_exited = false;
                    // SAFETY: stops the leaked fake process this test started.
                    unsafe { libc::kill(pid, libc::SIGKILL) };
                }
            }
            all_exited
        }

        #[tokio::test]
        async fn a_timed_out_probe_leaves_no_descendant_running() {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("background.pids");
            let program = script(
                &dir,
                &format!("sleep 300 &\necho $! >> '{}'\nwait\n", pid_file.display()),
            );
            let result = ClaudeCodeAdapter::new()
                .with_program(&program)
                .catalog(dir.path(), Duration::from_secs(3))
                .await;
            assert_eq!(result.state, CatalogState::Unknown);
            assert!(
                all_recorded_processes_exit(&pid_file),
                "a probe's background process survived the timeout"
            );
        }

        #[tokio::test]
        async fn a_background_process_holding_the_pipe_does_not_stall_a_finished_probe() {
            let dir = tempfile::tempdir().unwrap();
            let pid_file = dir.path().join("background.pids");
            let help = dir.path().join("help.txt");
            std::fs::write(
                &help,
                "Options:\n  --effort <level>  x\n                    (low, high)\n",
            )
            .unwrap();
            let program = script(
                &dir,
                &format!(
                    "case \"$1\" in\n\
                     auth) echo '{{\"loggedIn\":true}}'; exit 0;;\n\
                     --help) sleep 300 &\n echo $! >> '{pid}'\n cat '{help}'; exit 0;;\n\
                     esac\n",
                    pid = pid_file.display(),
                    help = help.display(),
                ),
            );
            let started = std::time::Instant::now();
            let result = ClaudeCodeAdapter::new()
                .with_program(&program)
                .catalog(dir.path(), Duration::from_secs(60))
                .await;
            let elapsed = started.elapsed();
            assert_eq!(result.efforts.state, CatalogState::Available);
            assert_eq!(result.efforts.items, ["low", "high"]);
            assert!(
                all_recorded_processes_exit(&pid_file),
                "a finished probe's background process survived"
            );
            assert!(
                elapsed < Duration::from_secs(30),
                "the read waited for the background process"
            );
        }

        #[tokio::test]
        async fn oversized_output_is_unknown_not_truncated() {
            let dir = tempfile::tempdir().unwrap();
            let program = script(&dir, "case \"$1\" in login) exit 0;; debug) head -c 9000000 /dev/zero | tr '\\0' 'a'; exit 0;; esac\n");
            let started = std::time::Instant::now();
            let result = CodexAdapter::new()
                .with_program(&program)
                .catalog(dir.path(), Duration::from_secs(20))
                .await;
            assert_eq!(result.models.state, CatalogState::Unknown);
            // Over the cap is a fast failure, not a wait for the probe limit.
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "an oversized probe waited {:?}",
                started.elapsed()
            );
        }
    }
}
