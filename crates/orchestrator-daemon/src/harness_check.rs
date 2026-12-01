//! The harness check (DPES-696): one trivial task runs with one configured harness in a scratch
//! repository and worktree under the temp directory. It passes when the harness completes its turn
//! and the scratch branch's HEAD commit holds `harness-check.txt` containing `ok`. The check never
//! touches a registered project, and its scratch directory is removed before the verdict is recorded.

use std::collections::BTreeMap;
use std::fs;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use orchestrator_agents::permission::TASK_AGENTS;
use orchestrator_agents::AgentExit;
use orchestrator_core::cli_permission::{CliGuardProjection, CliRole};
use orchestrator_core::permission::TASK_DEFAULT_PERMISSION;
use orchestrator_git::SlotDirs;
use orchestrator_ipc::RpcError;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::DaemonApi;
use crate::executor::{
    cli_guard_for_launch, launch_harness_check, lock, serving, ExecutorConfig, StopGate,
};

const CHECK_BRANCH: &str = "harness-check";
const OBJECTIVE: &str = "Create harness-check.txt containing ok, then commit it with the message \
                         'harness check'. Change nothing else.";
const PASSED: &str = "Passed: the harness committed in a scratch repository.";
const CHECK_FILE: &str = "harness-check.txt";
const NO_COMMIT: &str = "the run ended without a new commit";
const WRONG_BRANCH: &str = "the commit is not on the harness-check branch";
const WRONG_FILE: &str = "the commit does not hold harness-check.txt containing ok";
const NOT_COMPLETED: &str = "the run did not complete";
const TIME_LIMIT_REASON: &str = "the run did not finish within the check's time limit";
/// Bounds the wait for a cancelled agent to exit, so a stuck process cannot hold the check open.
const CANCEL_WAIT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Idle,
    Running,
    Passed,
    Failed,
}

/// One harness's check as the daemon reports it. `reason` is daemon-authored text, shown verbatim.
#[derive(Clone, Serialize)]
struct Record {
    agent: &'static str,
    state: State,
    reason: Option<String>,
    checked_at_ms: Option<u64>,
}

impl Record {
    fn idle(agent: &'static str) -> Self {
        Self {
            agent,
            state: State::Idle,
            reason: None,
            checked_at_ms: None,
        }
    }

    fn running(agent: &'static str) -> Self {
        Self {
            agent,
            state: State::Running,
            reason: None,
            checked_at_ms: None,
        }
    }

    fn finished(agent: &'static str, verdict: Result<(), String>) -> Self {
        let (state, reason) = match verdict {
            Ok(()) => (State::Passed, PASSED.to_owned()),
            Err(reason) => (State::Failed, reason),
        };
        Self {
            agent,
            state,
            reason: Some(reason),
            checked_at_ms: Some(now_ms()),
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The checks, one record per harness. A harness runs at most one check at a time.
#[derive(Default)]
pub(crate) struct HarnessChecks {
    records: Mutex<BTreeMap<&'static str, Record>>,
}

impl HarnessChecks {
    fn status(&self, agent: &'static str) -> Record {
        lock(&self.records)
            .get(&agent)
            .cloned()
            .unwrap_or_else(|| Record::idle(agent))
    }

    /// Starts a check on its own thread unless one is running for `agent`, and returns the record as
    /// it stands. The thread is not tied to the request, so a client that disconnects cancels nothing.
    /// The thread holds a read guard on `stop_gate` until its verdict is recorded, so idle shutdown
    /// counts the check as busy; `start` returns only once the thread holds that guard.
    fn start(
        self: &Arc<Self>,
        agent: &'static str,
        config: ExecutorConfig,
        stop_gate: StopGate,
        cli_guard: CliGuardProjection,
    ) -> Result<Record, RpcError> {
        {
            let mut records = lock(&self.records);
            if let Some(current) = records
                .get(&agent)
                .filter(|record| record.state == State::Running)
            {
                return Ok(current.clone());
            }
            records.insert(agent, Record::running(agent));
        }
        let checks = Arc::clone(self);
        let (admitted_tx, admitted_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Some(_serving) = serving(&stop_gate) else {
                lock(&checks.records).remove(&agent);
                let _ = admitted_tx.send(false);
                return;
            };
            let _ = admitted_tx.send(true);
            let verdict = catch_unwind(AssertUnwindSafe(|| run(&config, agent, &cli_guard)))
                .unwrap_or_else(|_| Err("the check stopped unexpectedly".to_owned()));
            lock(&checks.records).insert(agent, Record::finished(agent, verdict));
        });
        match admitted_rx.recv() {
            Ok(true) => Ok(Record::running(agent)),
            Ok(false) | Err(_) => Err(RpcError::Conflict),
        }
    }
}

/// One check's directories, all under its scratch directory. The worktree is a branch of the scratch
/// repository, so the run's Git writes stay in that repository.
pub(crate) struct Scratch {
    pub(crate) worktree: PathBuf,
    pub(crate) status_dir: PathBuf,
    pub(crate) base_commit: String,
    pub(crate) slot: SlotDirs,
}

impl Scratch {
    fn create(root: &Path) -> Result<Self, String> {
        let repo = root.join("repo");
        let worktree = root.join("worktree");
        let status_dir = root.join("status");
        fs::create_dir_all(&repo)
            .and_then(|()| fs::create_dir_all(&status_dir))
            .map_err(setup_error)?;
        git(&repo, &["init", "-q", "--initial-branch=main"])?;
        git(&repo, &["config", "user.name", "agent-orch harness check"])?;
        git(
            &repo,
            &["config", "user.email", "harness-check@example.invalid"],
        )?;
        git(&repo, &["config", "commit.gpgsign", "false"])?;
        fs::write(repo.join("README.md"), "harness check\n").map_err(setup_error)?;
        git(&repo, &["add", "README.md"])?;
        git(&repo, &["commit", "-q", "-m", "harness check base"])?;
        let base_commit = git(&repo, &["rev-parse", "HEAD"])?;
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                CHECK_BRANCH,
                "../worktree",
                "HEAD",
            ],
        )?;
        let slot = orchestrator_git::slot_git_dirs(&worktree, CHECK_BRANCH)
            .map_err(|error| format!("could not read the scratch worktree: {error}"))?;
        Ok(Self {
            worktree,
            status_dir,
            base_commit,
            slot,
        })
    }
}

fn setup_error(error: std::io::Error) -> String {
    format!("could not prepare the scratch repository: {error}")
}

/// Runs git in `dir` and returns its trimmed stdout. A failure names the Git verb only: the reason is
/// shown to the user, and git's output can carry paths or agent text.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command
        .output()
        .map_err(|error| format!("could not run git: {error}"))?;
    if !output.status.success() {
        return Err(format!("git {} failed", args[0]));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn commits_since(scratch: &Scratch) -> Result<u64, String> {
    let range = format!("{}..HEAD", scratch.base_commit);
    git(&scratch.worktree, &["rev-list", "--count", range.as_str()])?
        .parse()
        .map_err(|_| "git rev-list did not print a commit count".to_owned())
}

/// One check from start to verdict. The scratch directory is removed when this returns, so the
/// verdict is recorded only once nothing is left behind.
fn run(
    config: &ExecutorConfig,
    agent: &'static str,
    cli_guard: &CliGuardProjection,
) -> Result<(), String> {
    let root = tempfile::Builder::new()
        .prefix("agent-orch-harness-check-")
        .tempdir_in(&config.harness_check_scratch_root)
        .map_err(|error| format!("could not create a scratch directory: {error}"))?;
    // Declared after `root`, so the runtime and any agent task it owns drop before the directory.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("could not start a runtime for the check: {error}"))?;
    let scratch = Scratch::create(root.path())?;
    runtime.block_on(drive(config, agent, &scratch, cli_guard))?;
    verify_commit(&scratch)
}

/// The agent's result is judged from the repository, not from what it reported: the scratch branch
/// must have moved past the base commit and its tip must hold the requested file.
fn verify_commit(scratch: &Scratch) -> Result<(), String> {
    if commits_since(scratch)? == 0 {
        return Err(NO_COMMIT.to_owned());
    }
    if git(&scratch.worktree, &["rev-parse", "--abbrev-ref", "HEAD"])? != CHECK_BRANCH {
        return Err(WRONG_BRANCH.to_owned());
    }
    let tip_file = format!("HEAD:{CHECK_FILE}");
    match git(&scratch.worktree, &["show", tip_file.as_str()]) {
        Ok(content) if content == "ok" => Ok(()),
        _ => Err(WRONG_FILE.to_owned()),
    }
}

/// Runs the one task under one deadline that covers its launch and its run. Past the deadline, a
/// launch is dropped and a run is cancelled with its exit awaited for at most `CANCEL_WAIT`; a
/// process that ignores the cancel can outlive this call.
async fn drive(
    config: &ExecutorConfig,
    agent: &str,
    scratch: &Scratch,
    cli_guard: &CliGuardProjection,
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + config.harness_check_timeout;
    let launch = tokio::time::timeout_at(
        deadline,
        launch_harness_check(config, agent, OBJECTIVE, scratch, cli_guard),
    )
    .await
    .map_err(|_elapsed| TIME_LIMIT_REASON.to_owned())?;
    let mut handle = launch.map_err(|reason| format!("the run did not start: {reason}"))?;
    match tokio::time::timeout_at(deadline, handle.wait()).await {
        Err(_elapsed) => {
            let _ = tokio::time::timeout(CANCEL_WAIT, async {
                let _ = handle.cancel().await;
                handle.wait().await
            })
            .await;
            Err(TIME_LIMIT_REASON.to_owned())
        }
        Ok(Err(_)) => Err(format!("{NOT_COMPLETED}: the agent stream failed")),
        Ok(Ok(AgentExit::Completed { .. })) => Ok(()),
        Ok(Ok(AgentExit::Failed {
            code: Some(code), ..
        })) => Err(format!("{NOT_COMPLETED}: exited with status {code}")),
        Ok(Ok(AgentExit::Failed { code: None, .. })) => {
            Err(format!("{NOT_COMPLETED}: exited without a status"))
        }
        Ok(Ok(AgentExit::Cancelled { .. })) => Err(format!("{NOT_COMPLETED}: it was cancelled")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HarnessCheckParams {
    agent: String,
}

/// The harness the params name. Only agents the daemon launches for tasks can be checked.
fn task_agent(params: Value) -> Result<&'static str, RpcError> {
    let params: HarnessCheckParams =
        serde_json::from_value(params).map_err(|_| RpcError::InvalidParams)?;
    TASK_AGENTS
        .iter()
        .copied()
        .find(|agent| *agent == params.agent)
        .ok_or(RpcError::InvalidParams)
}

impl DaemonApi {
    /// Starts the check for one harness, or returns the run already in flight.
    pub(crate) fn harness_check(&self, params: Value) -> Result<Value, RpcError> {
        let agent = task_agent(params)?;
        let cli_guard =
            cli_guard_for_launch(&self.store, CliRole::Worker, TASK_DEFAULT_PERMISSION, None);
        let record = self.harness_checks.start(
            agent,
            self.config.clone(),
            self.stop_gate.clone(),
            cli_guard,
        )?;
        serde_json::to_value(record).map_err(|_| RpcError::Internal)
    }

    pub(crate) fn harness_check_status(&self, params: Value) -> Result<Value, RpcError> {
        let agent = task_agent(params)?;
        serde_json::to_value(self.harness_checks.status(agent)).map_err(|_| RpcError::Internal)
    }
}

#[cfg(all(test, unix))]
#[path = "harness_check_tests.rs"]
mod tests;
