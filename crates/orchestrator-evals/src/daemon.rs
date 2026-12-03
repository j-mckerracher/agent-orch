//! Daemon lifecycle for one trial: start the debug daemon under `sandbox-exec` on the trial's data directory, stop it through
//! its shutdown method, or kill it. A restart is a stop and a start, which the driver composes. The daemon leads its own
//! process group, so its agents and their children share a group that the survivor scan can name.

use crate::materialize::daemon_env;
use crate::model::{DaemonHandle, Error, PreparedTrial, Result};
use crate::rpc;
use orchestrator_ipc::ApproverSecret;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// The sandbox wrapper. Its profile is the trial's rendered `sandbox.sb`.
const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// How long a daemon has to answer `health` after it starts.
const READY_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a daemon has to exit after its shutdown request before it is killed.
const STOP_TIMEOUT: Duration = Duration::from_secs(60);
/// How often the lifecycle checks a daemon.
const POLL: Duration = Duration::from_millis(100);

/// How a stop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The daemon exited after its shutdown request.
    Exited,
    /// The daemon ignored the request for the whole stop timeout, so it was killed.
    Killed,
}

/// Starts the daemon for `trial` and returns once it answers `health`. The approver secret goes to its stdin, which then
/// closes, so the secret never reaches the environment or the arguments.
pub fn start(
    trial: &PreparedTrial,
    daemon_bin: &Path,
    approver: &ApproverSecret,
) -> Result<DaemonHandle> {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(trial.logs_dir.join("daemon.log"))?;
    let mut command = Command::new(SANDBOX_EXEC);
    command
        .arg("-f")
        .arg(&trial.sandbox_profile)
        .arg(daemon_bin)
        .arg("--data-dir")
        .arg(&trial.data_dir)
        .arg("--approver-stdin")
        .env_clear()
        .envs(daemon_env(trial))
        .current_dir(&trial.root)
        .stdin(Stdio::piped())
        .stdout(log.try_clone()?)
        .stderr(log)
        .process_group(0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error::Message("the daemon's stdin is missing".into()))?;
    stdin.write_all(format!("{}\n", approver.to_wire()).as_bytes())?;
    drop(stdin);
    let handle = DaemonHandle {
        child,
        socket: trial.data_dir.join("ipc").join("daemon.sock"),
    };
    wait_ready(trial, handle)
}

/// Polls `health` until the daemon answers. A daemon that exits first, or never answers, is an error.
fn wait_ready(trial: &PreparedTrial, mut handle: DaemonHandle) -> Result<DaemonHandle> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if rpc::health(&trial.data_dir).is_ok() {
            return Ok(handle);
        }
        if let Some(status) = handle.child.try_wait()? {
            return Err(Error::Message(format!(
                "the daemon exited ({status}) before it answered; see {}",
                trial.logs_dir.join("daemon.log").display()
            )));
        }
        if Instant::now() >= deadline {
            kill_and_reap(&mut handle)?;
            return Err(Error::Message(format!(
                "the daemon did not answer within {}s",
                READY_TIMEOUT.as_secs()
            )));
        }
        thread::sleep(POLL);
    }
}

/// Asks the daemon to shut down and waits for it to exit. A daemon that does not exit within the stop timeout is killed.
pub fn stop(trial: &PreparedTrial, mut handle: DaemonHandle) -> Result<StopOutcome> {
    if handle.child.try_wait()?.is_some() {
        return Ok(StopOutcome::Exited);
    }
    // A request that gets no answer is not an error here. The wait below decides whether the daemon is gone.
    let _ = rpc::shutdown(&trial.data_dir);
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        if handle.child.try_wait()?.is_some() {
            return Ok(StopOutcome::Exited);
        }
        if Instant::now() >= deadline {
            kill_and_reap(&mut handle)?;
            return Ok(StopOutcome::Killed);
        }
        thread::sleep(POLL);
    }
}

/// Kills the daemon without a chance to clean up, as a crash would. Its agents keep running, which the restart path must
/// clean up.
pub fn kill(mut handle: DaemonHandle) -> Result<()> {
    kill_and_reap(&mut handle)
}

fn kill_and_reap(handle: &mut DaemonHandle) -> Result<()> {
    handle.child.kill()?;
    handle.child.wait()?;
    Ok(())
}
