//! Installs the `pstack@mayo-skills` workflow agent plugin via a locally installed agent CLI
//! (DPES-1126).
//!
//! `agents.pstack_status` is read-only and checks the live plugin installation state.
//! `agents.pstack_install` (user-only) starts an idempotent background install using the first
//! available agent CLI (`claude`, `copilot`, or `codex`) and holds a `stop_gate` read guard until
//! it settles. Reasons are daemon-authored plain text with no local filesystem paths.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use orchestrator_agents::locate_program;
use orchestrator_ipc::RpcError;
use orchestrator_runtime::{ChildSupervisor, LaunchRequest, SupervisionEvent};
use serde::Serialize;
use serde_json::Value;

use super::{require_empty_params, DaemonApi};
use crate::executor::{lock, serving, ExecutorConfig, StopGate};

const MARKETPLACE_NAME: &str = "mayo-skills";
const MARKETPLACE_REPO: &str = "mc-innersource/mayo-skills";
const PLUGIN_SPEC: &str = "pstack@mayo-skills";
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_CAPTURED_BYTES: usize = 64 * 1024;
const INSTALL_ENV_NAMES: &[&str] = &[
    "CODEX_HOME",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_HOST",
    "GH_CONFIG_DIR",
    "SSH_AUTH_SOCK",
];

const INSTALLED_REASON: &str = "Installed pstack@mayo-skills.";
const NO_CLI_REASON: &str = "No supported agent CLI (claude, copilot, or codex) was found. \
    Install an agent CLI, then install pstack@mayo-skills.";
const NOT_FOUND_AFTER_INSTALL: &str = "The install command exited cleanly, but the pstack \
    workflow agent files were not found afterward. Reinstall pstack@mayo-skills manually.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum InstallState {
    Idle,
    Installing,
    Installed,
    Failed,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct StatusRecord {
    pub(crate) installed: bool,
    pub(crate) state: InstallState,
    pub(crate) installer: Option<&'static str>,
    pub(crate) reason: Option<String>,
    pub(crate) updated_at_ms: Option<u64>,
}

#[derive(Clone)]
struct StoredState {
    state: InstallState,
    installer: Option<&'static str>,
    reason: Option<String>,
    updated_at_ms: Option<u64>,
}

impl Default for StoredState {
    fn default() -> Self {
        Self {
            state: InstallState::Idle,
            installer: None,
            reason: None,
            updated_at_ms: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallerKind {
    Claude,
    Copilot,
    Codex,
}

impl InstallerKind {
    fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Copilot => "copilot",
            Self::Codex => "codex",
        }
    }

    fn install_subcommand(self) -> &'static str {
        match self {
            Self::Claude | Self::Copilot => "install",
            Self::Codex => "add",
        }
    }
}

struct ResolvedInstaller {
    kind: InstallerKind,
    program: PathBuf,
}

fn resolve_installer(config: &ExecutorConfig) -> Option<ResolvedInstaller> {
    let candidates: [(InstallerKind, Option<&Path>, &str); 3] = [
        (
            InstallerKind::Claude,
            config.claude_program.as_deref(),
            "claude",
        ),
        (
            InstallerKind::Copilot,
            config.copilot_program.as_deref(),
            "copilot",
        ),
        (
            InstallerKind::Codex,
            config.codex_program.as_deref(),
            "codex",
        ),
    ];
    for (kind, configured, default_name) in candidates {
        let program = configured.unwrap_or_else(|| Path::new(default_name));
        if let Some(found) = locate_program(program) {
            return Some(ResolvedInstaller {
                kind,
                program: found,
            });
        }
    }
    None
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Serializes plugin installs so at most one runs at a time.
#[derive(Default)]
pub(crate) struct PstackInstaller {
    state: Mutex<StoredState>,
}

impl PstackInstaller {
    pub(crate) fn status(&self, config: &ExecutorConfig) -> StatusRecord {
        let installed = (config.locate_workflow_agent)().is_some();
        let stored = lock(&self.state).clone();
        let detected = resolve_installer(config).map(|item| item.kind.name());
        let state = match stored.state {
            InstallState::Installing => InstallState::Installing,
            _ if installed => InstallState::Installed,
            InstallState::Failed => InstallState::Failed,
            InstallState::Idle | InstallState::Installed => InstallState::Idle,
        };
        let reason = match state {
            InstallState::Installed if stored.state == InstallState::Installed => stored.reason,
            InstallState::Failed => stored.reason,
            _ => None,
        };
        StatusRecord {
            installed,
            state,
            installer: stored.installer.or(detected),
            reason,
            updated_at_ms: stored.updated_at_ms,
        }
    }

    /// Starts installing `pstack@mayo-skills` in the background unless it is already installed or
    /// an install is already running.
    pub(crate) fn start(
        self: &Arc<Self>,
        config: ExecutorConfig,
        stop_gate: StopGate,
    ) -> Result<StatusRecord, RpcError> {
        if (config.locate_workflow_agent)().is_some() {
            return Ok(self.status(&config));
        }
        let Some(resolved) = resolve_installer(&config) else {
            let record = StoredState {
                state: InstallState::Failed,
                installer: None,
                reason: Some(NO_CLI_REASON.to_owned()),
                updated_at_ms: Some(now_ms()),
            };
            *lock(&self.state) = record;
            return Ok(self.status(&config));
        };
        let installer_name = resolved.kind.name();
        {
            let mut guard = lock(&self.state);
            if guard.state == InstallState::Installing {
                return Ok(StatusRecord {
                    installed: false,
                    state: InstallState::Installing,
                    installer: guard.installer.or(Some(installer_name)),
                    reason: None,
                    updated_at_ms: guard.updated_at_ms,
                });
            }
            *guard = StoredState {
                state: InstallState::Installing,
                installer: Some(installer_name),
                reason: None,
                updated_at_ms: guard.updated_at_ms,
            };
        }
        let owner = Arc::clone(self);
        let (admitted_tx, admitted_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Some(_serving) = serving(&stop_gate) else {
                *lock(&owner.state) = StoredState::default();
                let _ = admitted_tx.send(false);
                return;
            };
            let _ = admitted_tx.send(true);
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                run_install(&resolved, config.locate_workflow_agent)
            }))
            .unwrap_or_else(|_| Err("the pstack installer stopped unexpectedly".to_owned()));
            let next = match outcome {
                Ok(()) => StoredState {
                    state: InstallState::Installed,
                    installer: Some(installer_name),
                    reason: Some(INSTALLED_REASON.to_owned()),
                    updated_at_ms: Some(now_ms()),
                },
                Err(reason) => StoredState {
                    state: InstallState::Failed,
                    installer: Some(installer_name),
                    reason: Some(reason),
                    updated_at_ms: Some(now_ms()),
                },
            };
            *lock(&owner.state) = next;
        });
        match admitted_rx.recv() {
            Ok(true) => Ok(StatusRecord {
                installed: false,
                state: InstallState::Installing,
                installer: Some(installer_name),
                reason: None,
                updated_at_ms: None,
            }),
            Ok(false) | Err(_) => Err(RpcError::Conflict),
        }
    }
}

fn run_install(
    resolved: &ResolvedInstaller,
    locate: fn() -> Option<orchestrator_agents::workflow_agent::WorkflowAgent>,
) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "could not start a runtime to install pstack".to_owned())?;
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    runtime.block_on(async {
        let marketplace = run_supervised(
            &resolved.program,
            &["plugin", "marketplace", "add", MARKETPLACE_REPO],
            deadline,
        )
        .await?;
        if !marketplace.success {
            if !already_added(&marketplace.output) {
                return Err(format!(
                    "{} could not add the {} marketplace. Confirm GitHub access with `gh auth status` and try again.",
                    resolved.kind.name(),
                    MARKETPLACE_REPO
                ));
            }
            verify_existing_marketplace(resolved, deadline).await?;
        }
        let install = run_supervised(
            &resolved.program,
            &["plugin", resolved.kind.install_subcommand(), PLUGIN_SPEC],
            deadline,
        )
        .await?;
        if !install.success {
            return Err(format!(
                "{} could not install {}. Confirm GitHub access with `gh auth status` or run the install commands in a terminal.",
                resolved.kind.name(),
                PLUGIN_SPEC
            ));
        }
        if locate().is_none() {
            return Err(NOT_FOUND_AFTER_INSTALL.to_owned());
        }
        Ok(())
    })
}

/// Confirms an existing `mayo-skills` marketplace points to `mc-innersource/mayo-skills` before
/// installing from it, so a conflicting registration cannot supply workflow instructions.
async fn verify_existing_marketplace(
    resolved: &ResolvedInstaller,
    deadline: Instant,
) -> Result<(), String> {
    let list = run_supervised(
        &resolved.program,
        &["plugin", "marketplace", "list"],
        deadline,
    )
    .await?;
    if !list.success || !marketplace_list_matches_repo(&list.output) {
        return Err(format!(
            "An existing {} marketplace does not match {}. Remove or fix it, then install {} again.",
            MARKETPLACE_NAME, MARKETPLACE_REPO, PLUGIN_SPEC
        ));
    }
    Ok(())
}

/// Matches a `mayo-skills` entry in `plugin marketplace list` output whose source names
/// `mc-innersource/mayo-skills` (either on the same line as Copilot prints, or on the next line as
/// Claude Code prints).
fn marketplace_list_matches_repo(output: &str) -> bool {
    let expected = MARKETPLACE_REPO.to_ascii_lowercase();
    let lines: Vec<&str> = output.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();
        if !lower.contains(MARKETPLACE_NAME) {
            continue;
        }
        if lower.contains(&expected) {
            return true;
        }
        if let Some(next) = lines.get(idx + 1) {
            if next.to_ascii_lowercase().contains(&expected) {
                return true;
            }
        }
    }
    false
}

fn already_added(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("already") || lower.contains("exists")
}

struct StepOutput {
    success: bool,
    output: String,
}

/// Launches one CLI command under `ChildSupervisor` (process group on Unix, kill-on-close Job
/// Object on Windows), drains stdout/stderr concurrently with bounded storage, and cancels the
/// whole process tree on timeout.
async fn run_supervised(
    program: &Path,
    args: &[&str],
    deadline: Instant,
) -> Result<StepOutput, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(
            "installing pstack@mayo-skills timed out. Run the install commands in a terminal."
                .to_owned(),
        );
    }
    let request = LaunchRequest {
        program: program.to_path_buf(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        working_dir: std::env::temp_dir(),
        env_names: INSTALL_ENV_NAMES
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
        git_guard: orchestrator_runtime::GitGuard::None,
    };
    let mut supervisor = ChildSupervisor::launch(&request)
        .map_err(|_| "could not start the agent CLI to install pstack".to_owned())?;
    let mut captured = String::new();
    let tokio_deadline = tokio::time::Instant::now() + remaining;
    loop {
        match tokio::time::timeout_at(tokio_deadline, supervisor.next_event()).await {
            Ok(Some(SupervisionEvent::StdoutLine(line) | SupervisionEvent::StderrLine(line))) => {
                append_bounded(&mut captured, &line, MAX_CAPTURED_BYTES);
            }
            Ok(Some(SupervisionEvent::Exited { code, cancelled })) => {
                return Ok(StepOutput {
                    success: !cancelled && code == Some(0),
                    output: captured,
                });
            }
            Ok(None) => {
                supervisor.cancel().await;
                return Err("the pstack install command stopped unexpectedly".to_owned());
            }
            Err(_) => {
                supervisor.cancel().await;
                return Err(
                    "installing pstack@mayo-skills timed out. Run the install commands in a terminal."
                        .to_owned(),
                );
            }
        }
    }
}

fn append_bounded(buf: &mut String, line: &str, max_bytes: usize) {
    if buf.len() >= max_bytes {
        return;
    }
    if !buf.is_empty() {
        buf.push('\n');
    }
    let budget = max_bytes.saturating_sub(buf.len());
    if line.len() <= budget {
        buf.push_str(line);
    } else {
        let mut end = budget;
        while end > 0 && !line.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&line[..end]);
    }
}

impl DaemonApi {
    pub(crate) fn pstack_status(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        serde_json::to_value(self.pstack_installer.status(&self.config))
            .map_err(|_| RpcError::Internal)
    }

    pub(crate) fn pstack_install(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let record = self
            .pstack_installer
            .start(self.config.clone(), self.stop_gate.clone())?;
        serde_json::to_value(record).map_err(|_| RpcError::Internal)
    }
}

#[cfg(test)]
#[path = "pstack_install_tests.rs"]
mod tests;
