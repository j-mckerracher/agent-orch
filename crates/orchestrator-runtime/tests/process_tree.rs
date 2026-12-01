#![cfg(unix)]
//! Marked processes are ended after they leave their leader's process group
//! and after the leader has exited. An unmarked process in its own group
//! survives the same pass.

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use orchestrator_runtime::is_process_running;
use orchestrator_runtime::process_tree::{kill_tree, RunMarker, RUN_MARKER_ENV};

const STOP_GRACE: Duration = Duration::from_secs(3);
const DEADLINE: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(20);

fn sleeper(marker: Option<&RunMarker>) -> Command {
    let mut command = Command::new("/bin/sleep");
    command
        .arg("600")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(marker) = marker {
        command.env(RUN_MARKER_ENV, marker.as_str());
    }
    command
}

fn setsid_sleeper(marker: &RunMarker) -> Child {
    let mut command = sleeper(Some(marker));
    // SAFETY: setsid is async-signal-safe and runs in the forked child before
    // exec, so it touches no state shared with the parent.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    command.spawn().expect("spawn detached sleeper")
}

/// Starts a leader that backgrounds a marked sleeper and exits at once, and
/// returns the sleeper's PID.
fn spawn_exiting_leader(marker: &RunMarker) -> u32 {
    let output = Command::new("/bin/sh")
        .args(["-c", "/bin/sleep 600 >/dev/null 2>&1 & echo $!"])
        .env(RUN_MARKER_ENV, marker.as_str())
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .output()
        .expect("run exiting leader");
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .expect("grandchild pid")
}

fn assert_reaped(child: &mut Child) {
    let deadline = Instant::now() + DEADLINE;
    while child.try_wait().expect("poll child").is_none() {
        assert!(
            Instant::now() < deadline,
            "marked child {} survived",
            child.id()
        );
        std::thread::sleep(POLL);
    }
}

fn assert_gone(pid: u32) {
    let deadline = Instant::now() + DEADLINE;
    while is_process_running(pid) {
        assert!(Instant::now() < deadline, "marked process {pid} survived");
        std::thread::sleep(POLL);
    }
}

#[test]
fn kill_tree_ends_marked_processes_after_their_leader_has_exited() {
    let marker = RunMarker::new_unique();
    let grandchild = spawn_exiting_leader(&marker);
    let mut own_group = sleeper(Some(&marker))
        .process_group(0)
        .spawn()
        .expect("spawn marked sleeper");
    let mut own_session = setsid_sleeper(&marker);
    let mut control = sleeper(None)
        .process_group(0)
        .spawn()
        .expect("spawn unmarked control");

    let report = kill_tree(Some(&marker), None, STOP_GRACE);

    assert!(report.survivors.is_empty(), "{report:?}");
    assert_reaped(&mut own_group);
    assert_reaped(&mut own_session);
    assert_gone(grandchild);
    assert!(is_process_running(control.id()));
    control.kill().expect("stop control");
    control.wait().expect("reap control");
}
