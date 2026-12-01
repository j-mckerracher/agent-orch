use super::*;
use orchestrator_ipc::{IpcEvent, RpcError, RpcHandler, Server, ServerConfig};
use serde_json::json;
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use tempfile::TempDir;

const FAST_BOUNDS: StopBounds = StopBounds {
    release_wait: Duration::from_millis(20),
    terminate_wait: Duration::from_millis(20),
    poll: Duration::from_millis(1),
};

const DAEMON_PID: u32 = 4242;
const OTHER_PID: u32 = 5555;

#[derive(Clone, Copy)]
enum LockAnswer {
    Free,
    HeldBy(u32),
    Unreadable,
}

struct FakeDaemon {
    shutdown_refused: bool,
    lock: LockAnswer,
    terminate_releases: bool,
    shutdowns: usize,
    lock_checks: usize,
    terminated: Vec<u32>,
}

impl FakeDaemon {
    fn new(lock: LockAnswer) -> Self {
        Self {
            shutdown_refused: false,
            lock,
            terminate_releases: false,
            shutdowns: 0,
            lock_checks: 0,
            terminated: Vec::new(),
        }
    }
}

impl DaemonControl for FakeDaemon {
    fn request_shutdown(&mut self) -> Result<(), IpcError> {
        self.shutdowns += 1;
        if self.shutdown_refused {
            Err(IpcError::Operation)
        } else {
            Ok(())
        }
    }

    fn try_lock(&mut self) -> Result<(), DataDirectoryLockError> {
        self.lock_checks += 1;
        match self.lock {
            LockAnswer::Free => Ok(()),
            LockAnswer::HeldBy(holder_pid) => {
                Err(DataDirectoryLockError::AlreadyHeld { holder_pid })
            }
            LockAnswer::Unreadable => Err(DataDirectoryLockError::HolderUnknown),
        }
    }

    fn is_daemon(&self, pid: u32) -> bool {
        pid == DAEMON_PID
    }

    fn terminate(&mut self, pid: u32) {
        self.terminated.push(pid);
        if self.terminate_releases {
            self.lock = LockAnswer::Free;
        }
    }
}

#[test]
fn busy_work_asks_before_anything_stops() {
    assert_eq!(
        first_step(WorkProbe::Busy {
            running_tasks: Some(2)
        }),
        Step::Ask(Some(2))
    );
}

#[test]
fn an_idle_daemon_is_awaited_and_no_daemon_exits_at_once() {
    assert_eq!(first_step(WorkProbe::Stopping), Step::AwaitDaemon);
    assert_eq!(first_step(WorkProbe::NoDaemon), Step::Exit);
}

#[test]
fn stop_asks_the_daemon_to_stop() {
    assert_eq!(after_choice(QuitChoice::Stop), Step::StopDaemon);
}

#[test]
fn keep_running_exits_without_shutting_the_daemon_down() {
    assert_eq!(after_choice(QuitChoice::KeepRunning), Step::Exit);
}

#[test]
fn cancel_stays_open_and_leaves_the_daemon_alone() {
    assert_eq!(after_choice(QuitChoice::Cancel), Step::Stay);
}

#[test]
fn stop_names_the_running_tasks_it_will_end() {
    assert_eq!(stop_label(Some(1)), "Stop 1 task and quit");
    assert_eq!(stop_label(Some(3)), "Stop 3 tasks and quit");
}

#[test]
fn stop_is_unnamed_when_only_chat_turns_or_an_unknown_count_run() {
    assert_eq!(stop_label(Some(0)), "Stop and quit");
    assert_eq!(stop_label(None), "Stop and quit");
}

#[test]
fn only_local_running_and_verifying_tasks_count_as_running_work() {
    let tasks = json!([
        {"state": "Running", "contract": {"execution_target": "local"}},
        {"state": "Verifying"},
        {"state": "Running", "contract": {"execution_target": "cloud"}},
        {"state": "Waiting"},
        {"state": "Queued"},
        {"state": "Succeeded"}
    ]);
    assert_eq!(count_running_tasks(&tasks), Some(2));
}

#[test]
fn an_answer_that_is_not_a_task_list_has_no_count() {
    assert_eq!(count_running_tasks(&json!({"error": "nope"})), None);
}

#[test]
fn a_daemon_that_releases_its_lock_after_shutdown_is_not_signalled() {
    let mut daemon = FakeDaemon::new(LockAnswer::Free);
    assert_eq!(stop_daemon(&mut daemon, FAST_BOUNDS), StopOutcome::Stopped);
    assert_eq!(
        (daemon.shutdowns, daemon.terminated.clone()),
        (1, Vec::new())
    );
}

#[test]
fn a_daemon_that_keeps_the_lock_is_signalled_and_stops_once_the_lock_frees() {
    let mut daemon = FakeDaemon {
        terminate_releases: true,
        ..FakeDaemon::new(LockAnswer::HeldBy(DAEMON_PID))
    };
    assert_eq!(stop_daemon(&mut daemon, FAST_BOUNDS), StopOutcome::Stopped);
    assert_eq!(daemon.terminated, vec![DAEMON_PID]);
}

#[test]
fn a_daemon_that_keeps_the_lock_after_the_signal_is_still_running() {
    let mut daemon = FakeDaemon::new(LockAnswer::HeldBy(DAEMON_PID));
    assert_eq!(
        stop_daemon(&mut daemon, FAST_BOUNDS),
        StopOutcome::StillRunning
    );
    assert_eq!(daemon.terminated, vec![DAEMON_PID]);
}

#[test]
fn a_lock_holder_that_is_not_the_daemon_is_never_signalled() {
    let mut daemon = FakeDaemon::new(LockAnswer::HeldBy(OTHER_PID));
    assert_eq!(
        stop_daemon(&mut daemon, FAST_BOUNDS),
        StopOutcome::StillRunning
    );
    assert_eq!(daemon.terminated, Vec::<u32>::new());
}

#[test]
fn a_refused_shutdown_still_waits_for_the_lock_and_then_signals_the_daemon() {
    let mut daemon = FakeDaemon {
        shutdown_refused: true,
        terminate_releases: true,
        ..FakeDaemon::new(LockAnswer::HeldBy(DAEMON_PID))
    };
    assert_eq!(stop_daemon(&mut daemon, FAST_BOUNDS), StopOutcome::Stopped);
    assert_eq!(
        (daemon.shutdowns, daemon.terminated.clone()),
        (1, vec![DAEMON_PID])
    );
    assert!(daemon.lock_checks > 1);
}

#[test]
fn a_lock_error_that_is_not_contention_ends_the_wait_without_signalling() {
    let mut daemon = FakeDaemon::new(LockAnswer::Unreadable);
    assert_eq!(
        stop_daemon(&mut daemon, FAST_BOUNDS),
        StopOutcome::StillRunning
    );
    assert_eq!(
        (daemon.lock_checks, daemon.terminated.clone()),
        (1, Vec::new())
    );
}

#[test]
fn only_a_verified_daemon_other_than_this_process_is_signalled() {
    let own = std::process::id();
    let held = |holder_pid| DataDirectoryLockError::AlreadyHeld { holder_pid };
    assert_eq!(
        holder_to_signal(&held(DAEMON_PID), |_| true),
        Some(DAEMON_PID)
    );
    assert_eq!(holder_to_signal(&held(DAEMON_PID), |_| false), None);
    for holder_pid in [0, 1, own] {
        assert_eq!(holder_to_signal(&held(holder_pid), |_| true), None);
    }
    assert_eq!(
        holder_to_signal(
            &DataDirectoryLockError::LegacyLockHeld {
                holder_pid: DAEMON_PID
            },
            |_| true
        ),
        None
    );
}

#[test]
fn a_missing_daemon_program_recognises_no_process() {
    assert!(!is_daemon_process(
        std::process::id(),
        Path::new("/no/such/orchestrator-daemon")
    ));
}

#[test]
fn a_directory_is_not_the_daemon_executable() {
    assert!(!is_daemon_process(
        std::process::id(),
        &std::env::temp_dir()
    ));
}

#[cfg(any(target_os = "macos", windows))]
#[test]
fn a_process_is_recognised_by_its_own_executable() {
    let exe = std::env::current_exe().unwrap();
    assert!(is_daemon_process(std::process::id(), &exe));
}

struct Stub {
    busy: bool,
    tasks: Value,
}

impl RpcHandler for Stub {
    fn capabilities(&self) -> Vec<Capability> {
        vec![Capability::Health, Capability::Tasks]
    }

    fn dispatch(&self, method: &str, _: Value) -> Result<Value, RpcError> {
        match method {
            "tasks.list" => Ok(self.tasks.clone()),
            _ => Err(RpcError::InvalidParams),
        }
    }

    fn events_after(&self, _: i64, _: usize) -> Result<Vec<IpcEvent>, RpcError> {
        Ok(Vec::new())
    }

    fn keep_alive(&self) -> bool {
        self.busy
    }
}

/// Holds the data-directory lock and serves until it is stopped, as the daemon does.
fn serve(dir: &Path, stub: Stub) -> JoinHandle<()> {
    let served = dir.to_path_buf();
    let (ready, started) = mpsc::channel();
    let handle = thread::spawn(move || {
        let _lock = DataDirectoryLock::acquire(&served).unwrap();
        ready.send(()).unwrap();
        Server::serve_with_handler(
            ServerConfig::new(served, "quit-test").with_stream_timeout(Duration::from_secs(1)),
            Arc::new(stub),
        )
        .unwrap();
    });
    started.recv_timeout(Duration::from_secs(10)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Client::connect_with_timeout(dir, &[Capability::Health], PROBE_TIMEOUT).is_err() {
        assert!(Instant::now() < deadline, "daemon not ready");
        thread::sleep(Duration::from_millis(20));
    }
    handle
}

#[test]
fn a_data_directory_without_a_lock_has_no_daemon() {
    let dir = TempDir::new().unwrap();
    assert_eq!(probe(dir.path()), WorkProbe::NoDaemon);
}

#[test]
fn an_idle_daemon_is_reported_as_stopping() {
    let dir = TempDir::new().unwrap();
    let daemon = serve(
        dir.path(),
        Stub {
            busy: false,
            tasks: json!([]),
        },
    );
    assert_eq!(probe(dir.path()), WorkProbe::Stopping);
    daemon.join().unwrap();
}

#[test]
fn a_busy_daemon_reports_how_many_tasks_run() {
    let dir = TempDir::new().unwrap();
    let tasks = json!([{"state": "Running"}, {"state": "Verifying"}, {"state": "Queued"}]);
    let daemon = serve(dir.path(), Stub { busy: true, tasks });
    assert_eq!(
        probe(dir.path()),
        WorkProbe::Busy {
            running_tasks: Some(2)
        }
    );
    Client::connect_with_timeout(dir.path(), &[Capability::Health], PROBE_TIMEOUT)
        .unwrap()
        .shutdown()
        .unwrap();
    daemon.join().unwrap();
}

#[test]
fn a_lock_holder_that_does_not_answer_is_busy_without_a_count() {
    let dir = TempDir::new().unwrap();
    let _held = DataDirectoryLock::acquire(dir.path()).unwrap();
    assert_eq!(
        probe(dir.path()),
        WorkProbe::Busy {
            running_tasks: None
        }
    );
}
