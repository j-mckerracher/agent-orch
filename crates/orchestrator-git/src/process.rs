//! Bounded runs of child processes, shared by the `gh` and `treehouse` seams.
//!
//! The child is killed and reaped at the deadline. Each output stream is read
//! to the end on its own thread, keeping a fixed number of bytes, so a chatty
//! child never blocks on a full pipe.

use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Stderr kept from a child; anything more is read and discarded.
const MAX_STDERR_BYTES: usize = 16 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(20);
/// How long a stream may take to finish once the child has exited.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

/// Why a bounded run produced no [`Output`]. Fixed text only: the child's own
/// output never reaches an error.
#[derive(Debug)]
pub enum RunError {
    /// The program did not start, for example because it is not installed.
    Spawn(io::Error),
    /// The child was still running at the deadline. It was killed and reaped.
    Timeout,
    /// Waiting on the child or reading its output failed. The code names the step.
    Failed(&'static str),
}

/// Runs `command` to completion within `timeout`, keeping at most `max_stdout`
/// bytes of stdout. Stdin is null; stderr is kept up to a fixed cap.
pub fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    max_stdout: usize,
) -> Result<Output, RunError> {
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(command, 0x0800_0000);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(RunError::Spawn)?;
    let stdout = drain(child.stdout.take(), max_stdout);
    let stderr = drain(child.stderr.take(), MAX_STDERR_BYTES);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(RunError::Timeout);
            }
            Ok(None) => thread::sleep(POLL_INTERVAL),
            Err(_) => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(RunError::Failed("wait"));
            }
        }
    };
    let stdout = stdout
        .recv_timeout(DRAIN_GRACE)
        .map_err(|_| RunError::Failed("output"))?;
    let stderr = stderr
        .recv_timeout(DRAIN_GRACE)
        .map_err(|_| RunError::Failed("output"))?;
    if stdout.overflow {
        return Err(RunError::Failed("output_too_large"));
    }
    Ok(Output {
        status,
        stdout: stdout.bytes,
        stderr: stderr.bytes,
    })
}

/// Kills a bounded child and the children it started. Unix kills the child's process group; Windows runs `taskkill /T`,
/// since a child such as `gcloud.cmd` runs its worker below `cmd.exe`.
#[cfg(unix)]
fn kill_tree(child: &mut Child) {
    if let Ok(pid) = libc::pid_t::try_from(child.id()) {
        // SAFETY: a negative pid signals the process group `process_group(0)` made for this child.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.kill();
}

#[cfg(windows)]
fn kill_tree(child: &mut Child) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = Command::new("taskkill")
        .args(["/T", "/F", "/PID"])
        .arg(child.id().to_string())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(not(any(unix, windows)))]
fn kill_tree(child: &mut Child) {
    let _ = child.kill();
}

struct Drained {
    bytes: Vec<u8>,
    overflow: bool,
}

/// Reads `stream` to the end on its own thread, keeping at most `cap` bytes and discarding the
/// rest, so a chatty child never blocks on a full pipe.
fn drain<R: Read + Send + 'static>(stream: Option<R>, cap: usize) -> mpsc::Receiver<Drained> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut overflow = false;
        if let Some(mut stream) = stream {
            let mut buffer = [0u8; 8192];
            loop {
                match stream.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(read) => {
                        let room = cap.saturating_sub(bytes.len());
                        overflow |= read > room;
                        bytes.extend_from_slice(&buffer[..read.min(room)]);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        }
        let _ = sender.send(Drained { bytes, overflow });
    });
    receiver
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn bounded_child_runs_without_a_console_window() {
        let mut command = Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Add-Type -Name Native -Namespace Test -MemberDefinition '[DllImport(\"kernel32.dll\")] public static extern System.IntPtr GetConsoleWindow();'; [Test.Native]::GetConsoleWindow().ToInt64()",
        ]);
        let output = run_bounded(&mut command, Duration::from_secs(45), 1024).unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "0");
    }
}

#[cfg(all(test, unix))]
mod group_tests {
    use super::*;

    #[test]
    fn a_timed_out_run_takes_its_children_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg("sleep 30 & echo $! > \"$1\"; wait")
            .arg("sh")
            .arg(&pid_file);
        let result = run_bounded(&mut command, Duration::from_millis(500), 1024);
        assert!(matches!(result, Err(RunError::Timeout)), "{result:?}");
        let pid: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // The child led its own group, so the `sleep` went with it. A zombie waiting to be reaped still
        // answers the probe, so the check waits for it to disappear.
        let deadline = Instant::now() + Duration::from_secs(5);
        while unsafe { libc::kill(pid, 0) } == 0 && Instant::now() < deadline {
            thread::sleep(POLL_INTERVAL);
        }
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "grandchild {pid} still running"
        );
    }
}
