//! Orphaned conversation agents (M7-25 remediation of QA finding F3).
//!
//! A conversation turn runs an agent CLI in its own process group. The turn
//! thread kills that group when the turn ends, and the process supervisor
//! kills it when the daemon exits normally, but nothing runs when the daemon
//! is killed with SIGKILL, so the agent and its descendants outlive it.
//!
//! While a turn runs, its agent's launch identity (the same
//! [`ProcessIdentity`] the task supervisor records: PID, process group and
//! start time) and its run marker are written to one small file in a registry
//! directory. The next daemon reads the registry at startup, after it holds the
//! data-directory lock, so no other daemon can own a listed agent.
//!
//! A record with a run marker ends every process carrying that marker, so
//! descendants that left the agent's group are stopped too, and it does so even
//! after the leader has exited. A record without one (written before markers)
//! ends only a leader whose identity still verifies. A PID alone is never
//! trusted: a reused PID has a different start time and is left alone.
//!
//! A record is left in place, and nothing is signaled, when a legacy identity
//! cannot be proven. Windows needs none of this: the supervisor puts the agent
//! in a Job Object created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, so the
//! kernel ends the tree when the daemon dies.

use std::path::{Path, PathBuf};
use std::time::Duration;

use orchestrator_core::identity::ProcessObservation;
use orchestrator_runtime::process_tree::{kill_tree, RunMarker};
use orchestrator_runtime::reconcile::{capture_process_identity, observe_process, ProcessIdentity};
use serde::{Deserialize, Serialize};

use crate::executor::log_safe;

const RECORD_EXTENSION: &str = "json";
const MAX_RECORD_BYTES: u64 = 1024;
/// SIGTERM grace for a turn's process tree before it is SIGKILLed.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// What a turn's record holds: the agent's launch identity and the run marker
/// its processes carry.
#[derive(Serialize, Deserialize)]
struct RecordBody {
    identity: ProcessIdentity,
    run_marker: Option<String>,
}

/// Records written before run markers were stored hold the bare identity.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredRecord {
    Current(RecordBody),
    Legacy(ProcessIdentity),
}

/// The identity of a running agent, kept on disk until the turn ends. Dropping
/// it removes the file; a daemon killed outright never drops it, which is what
/// lets the next daemon find the agent.
pub(crate) struct AgentRecord {
    path: PathBuf,
}

impl AgentRecord {
    /// `None` when the identity cannot be captured (the process is already
    /// gone, or the platform has nothing to reap) or the file cannot be
    /// written. The turn runs either way; only the safety net is missing.
    pub(crate) fn register(dir: &Path, pid: u32, run_marker: Option<&RunMarker>) -> Option<Self> {
        if !cfg!(unix) {
            return None;
        }
        let identity = capture_process_identity(pid).ok()?;
        std::fs::create_dir_all(dir).ok()?;
        let path = dir.join(format!("{pid}.{RECORD_EXTENSION}"));
        let body = RecordBody {
            identity,
            run_marker: run_marker.map(|marker| marker.as_str().to_owned()),
        };
        std::fs::write(&path, serde_json::to_vec(&body).ok()?).ok()?;
        Some(Self { path })
    }
}

impl Drop for AgentRecord {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Ends the agents a turn left running and clears their records. Returns how
/// many agents were signaled.
pub(crate) fn reap(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some(RECORD_EXTENSION))
        .collect();
    // Each record stops its own agent. Records run side by side, so N agents that
    // ignore SIGTERM cost one grace period, not N.
    std::thread::scope(|scope| {
        let workers: Vec<_> = paths
            .iter()
            .map(|path| scope.spawn(move || reap_record(path)))
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or(0))
            .sum()
    })
}

/// Stops the agent a record names and clears the record once its tree is gone.
/// Returns 1 when an agent was signaled.
fn reap_record(path: &Path) -> usize {
    let (keep, reaped) = match read_record(path) {
        None => (false, 0),
        Some((identity, marker)) => {
            if marker.is_none() && observe_process(identity) == ProcessObservation::Unknown {
                eprintln!(
                    "orchestrator-daemon: conversation agent {} could not be identified; \
                     left running",
                    identity.pid
                );
                (true, 0)
            } else {
                let report = kill_tree(marker.as_ref(), Some(identity), STOP_GRACE);
                (
                    report.unverified || !report.survivors.is_empty(),
                    usize::from(report.signalled > 0),
                )
            }
        }
    };
    if !keep {
        let _ = std::fs::remove_file(path);
    }
    reaped
}

#[cfg(unix)]
impl super::conversation_agent::ConversationConfig {
    /// Checks the validated registry under the data-directory lock without reaping agents.
    pub(crate) fn check_agents_exited(dir: &Path) -> Result<(), String> {
        let scan_error = |error| format!("cannot inspect the conversation agent registry: {error}");
        for entry in std::fs::read_dir(dir).map_err(scan_error)? {
            let path = entry.map_err(scan_error)?.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some(RECORD_EXTENSION) {
                continue;
            }
            let identity = match read_stored_record(&path) {
                Some(StoredRecord::Legacy(identity))
                | Some(StoredRecord::Current(RecordBody {
                    identity,
                    run_marker: None,
                })) => Some(identity),
                // Marked descendants can survive outside their leader's process group.
                Some(StoredRecord::Current(_)) | None => None,
            };
            let valid_pid = |pid| (2..=i32::MAX as u32).contains(&pid);
            if !identity.is_some_and(|identity| {
                valid_pid(identity.pid)
                    && identity.process_group.is_some_and(valid_pid)
                    && observe_process(identity) == ProcessObservation::Exited
            }) {
                return Err(format!(
                    "a conversation agent in {} is still running or not confirmed exited; \
                     start MCAO to reconcile its conversation agents, quit it, then retry",
                    log_safe(&path.display().to_string())
                ));
            }
        }
        Ok(())
    }
}

fn read_stored_record(path: &Path) -> Option<StoredRecord> {
    let too_large = std::fs::metadata(path).ok()?.len() > MAX_RECORD_BYTES;
    if too_large {
        eprintln!(
            "orchestrator-daemon: ignoring oversized agent record {}",
            log_safe(&path.display().to_string())
        );
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn read_record(path: &Path) -> Option<(ProcessIdentity, Option<RunMarker>)> {
    Some(match read_stored_record(path)? {
        StoredRecord::Current(body) => (
            body.identity,
            body.run_marker.as_deref().and_then(RunMarker::parse),
        ),
        StoredRecord::Legacy(identity) => (identity, None),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use orchestrator_runtime::process_tree::RUN_MARKER_ENV;
    use orchestrator_runtime::supervisor::process_group_alive;
    use std::io::{BufRead, BufReader};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::time::Instant;

    /// A shell that leads its own process group and runs `script`.
    fn leader(script: &str) -> Child {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        command.spawn().expect("spawn leader")
    }

    /// A shell that leads its own group and backgrounds a sleeper. Returns the sleeper's PID once
    /// it has been forked, so the test never registers or reaps before the sleeper exists. The
    /// shell spins on a builtin rather than `wait`, because `wait` returns 0 when the sleeper is
    /// signalled first, and the shell would then exit cleanly before its own signal lands.
    fn leader_with_sleeper() -> (Child, u32) {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", "sleep 60 & echo $! ; while :; do :; done"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command.spawn().expect("spawn leader");
        let mut line = String::new();
        BufReader::new(child.stdout.take().expect("leader stdout"))
            .read_line(&mut line)
            .expect("sleeper pid line");
        let sleeper = line.trim().parse().expect("sleeper pid");
        (child, sleeper)
    }

    /// A shell that leads its own process group, carries `marker`, and runs `script`.
    fn marked_leader(script: &str, marker: &RunMarker) -> Child {
        let mut command = Command::new("/bin/sh");
        command
            .args(["-c", script])
            .env(RUN_MARKER_ENV, marker.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        command.spawn().expect("spawn marked leader")
    }

    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn records(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |entries| entries.count())
    }

    #[test]
    fn a_live_group_with_the_recorded_identity_is_killed_with_its_descendants() {
        let dir = tempfile::tempdir().unwrap();
        let (mut child, _sleeper) = leader_with_sleeper();
        std::mem::forget(AgentRecord::register(dir.path(), child.id(), None).expect("registered"));
        assert_eq!(records(dir.path()), 1);

        assert_eq!(reap(dir.path()), 1);

        let status = child.wait().unwrap();
        assert!(!status.success(), "{status:?}");
        wait_until("the group to disappear", || {
            !process_group_alive(child.id())
        });
        assert_eq!(records(dir.path()), 0);
    }

    #[test]
    fn a_marked_record_ends_its_descendants_after_the_leader_has_exited() {
        let dir = tempfile::tempdir().unwrap();
        let marker = RunMarker::new_unique();
        let mut child = marked_leader("sleep 60 & sleep 0.3", &marker);
        std::mem::forget(
            AgentRecord::register(dir.path(), child.id(), Some(&marker)).expect("registered"),
        );
        child.wait().unwrap();
        assert!(
            process_group_alive(child.id()),
            "the marked descendant keeps the group"
        );

        assert_eq!(reap(dir.path()), 1);

        wait_until("the marked descendant to disappear", || {
            !process_group_alive(child.id())
        });
        assert_eq!(records(dir.path()), 0);
    }

    #[test]
    fn a_record_whose_start_time_differs_is_a_reused_pid_and_is_never_signalled() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = leader("sleep 60");
        let record = AgentRecord::register(dir.path(), child.id(), None).expect("registered");
        let path = record.path.clone();
        std::mem::forget(record);
        let mut body: RecordBody = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        body.identity.start_time_micros = body
            .identity
            .start_time_micros
            .map(|micros| micros + 60_000_000);
        std::fs::write(&path, serde_json::to_vec(&body).unwrap()).unwrap();

        assert_eq!(reap(dir.path()), 0);

        assert!(
            child.try_wait().unwrap().is_none(),
            "the process was killed"
        );
        assert_eq!(records(dir.path()), 0);
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_record_in_the_bare_identity_form_written_before_markers_is_still_reaped() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = leader("sleep 60");
        let identity = capture_process_identity(child.id()).unwrap();
        std::fs::create_dir_all(dir.path()).unwrap();
        std::fs::write(
            dir.path().join(format!("{}.json", child.id())),
            serde_json::to_vec(&identity).unwrap(),
        )
        .unwrap();

        assert_eq!(reap(dir.path()), 1);

        let status = child.wait().unwrap();
        assert!(!status.success(), "{status:?}");
        assert_eq!(records(dir.path()), 0);
    }

    #[test]
    fn a_record_for_a_process_that_is_gone_is_cleared_without_a_signal() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = leader("sleep 60");
        std::mem::forget(AgentRecord::register(dir.path(), child.id(), None).expect("registered"));
        child.kill().unwrap();
        child.wait().unwrap();

        assert_eq!(reap(dir.path()), 0);
        assert_eq!(records(dir.path()), 0);
    }

    #[test]
    fn a_group_whose_leader_is_gone_cannot_be_identified_so_it_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = leader("sleep 60 & sleep 0.3");
        std::mem::forget(AgentRecord::register(dir.path(), child.id(), None).expect("registered"));
        child.wait().unwrap();
        assert!(
            process_group_alive(child.id()),
            "the descendant keeps the group"
        );

        assert_eq!(reap(dir.path()), 0);

        assert!(
            process_group_alive(child.id()),
            "an unidentified group was signaled"
        );
        assert_eq!(
            records(dir.path()),
            1,
            "the record stays for the next start"
        );
        // Test cleanup only: the group is this test's own.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        wait_until("the group to disappear", || {
            !process_group_alive(child.id())
        });
        assert_eq!(reap(dir.path()), 0);
        assert_eq!(records(dir.path()), 0);
    }

    #[test]
    fn unreadable_or_oversized_records_are_removed_and_signal_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("1.json"), b"not json").unwrap();
        std::fs::write(dir.path().join("2.json"), vec![b' '; 4096]).unwrap();
        std::fs::write(dir.path().join("note.txt"), b"unrelated").unwrap();

        assert_eq!(reap(dir.path()), 0);

        assert!(dir.path().join("note.txt").exists());
        assert!(!dir.path().join("1.json").exists());
        assert!(!dir.path().join("2.json").exists());
        assert_eq!(reap(&dir.path().join("missing")), 0);
    }

    #[test]
    fn a_record_is_removed_when_its_turn_ends() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = leader("sleep 60");
        let record = AgentRecord::register(dir.path(), child.id(), None).expect("registered");
        assert_eq!(records(dir.path()), 1);
        drop(record);
        assert_eq!(records(dir.path()), 0);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
