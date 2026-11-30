//! Installs the `pstack@mayo-skills` workflow agent plugin via a locally installed agent CLI
//! (DPES-1126).
//!
//! `agents.pstack_status` is read-only and checks the live plugin installation state.
//! `agents.pstack_install` (user-only) starts an idempotent background install using the first
//! available agent CLI (`claude`, `copilot`, or `codex`) and holds a `stop_gate` read guard until
//! it settles. Reasons are daemon-authored plain text with no local filesystem paths.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use orchestrator_agents::locate_program;
use orchestrator_ipc::RpcError;
use serde::Serialize;
use serde_json::Value;

use super::{require_empty_params, DaemonApi};
use crate::executor::{lock, serving, ExecutorConfig, StopGate};

const MARKETPLACE_REPO: &str = "mc-innersource/mayo-skills";
const PLUGIN_SPEC: &str = "pstack@mayo-skills";
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
const POLL_STEP: Duration = Duration::from_millis(50);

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
        (InstallerKind::Claude, config.claude_program.as_deref(), "claude"),
        (
            InstallerKind::Copilot,
            config.copilot_program.as_deref(),
            "copilot",
        ),
        (InstallerKind::Codex, config.codex_program.as_deref(), "codex"),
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
    let deadline = Instant::now() + INSTALL_TIMEOUT;
    let marketplace = run_bounded(
        &resolved.program,
        &["plugin", "marketplace", "add", MARKETPLACE_REPO],
        deadline,
    )?;
    if !marketplace.success && !already_added(&marketplace.output) {
        return Err(format!(
            "{} could not add the {} marketplace. Confirm GitHub access with `gh auth status` and try again.",
            resolved.kind.name(),
            MARKETPLACE_REPO
        ));
    }
    let install = run_bounded(
        &resolved.program,
        &["plugin", resolved.kind.install_subcommand(), PLUGIN_SPEC],
        deadline,
    )?;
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
}

fn already_added(output: &str) -> bool {
    let lower = output.to_ascii_lowercase();
    lower.contains("already") || lower.contains("exists")
}

struct StepOutput {
    success: bool,
    output: String,
}

fn run_bounded(program: &Path, args: &[&str], deadline: Instant) -> Result<StepOutput, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|_| "could not start the agent CLI to install pstack".to_owned())?;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let out = child
                    .wait_with_output()
                    .map_err(|_| "could not read output from the pstack install command".to_owned())?;
                let mut combined = String::from_utf8_lossy(&out.stdout).into_owned();
                if !out.stderr.is_empty() {
                    combined.push('\n');
                    combined.push_str(&String::from_utf8_lossy(&out.stderr));
                }
                return Ok(StepOutput {
                    success: out.status.success(),
                    output: combined,
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "installing pstack@mayo-skills timed out. Run the install commands in a terminal."
                            .to_owned(),
                    );
                }
                std::thread::sleep(POLL_STEP);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the pstack install command stopped unexpectedly".to_owned());
            }
        }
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
