#![cfg(unix)]

#[path = "support/seed.rs"]
mod seed;
mod support;

use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{TaskEvent, WaitReason};
use orchestrator_ipc::{ApproverSecret, Capability, Client, IpcError, DEFAULT_IO_TIMEOUT};
use orchestrator_store::{SqliteStore, Store};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};
use support::process::clear_admission_env;
use tempfile::TempDir;

const LOG_TAIL_LINES: usize = 60;

struct Daemon {
    child: Option<Child>,
    log: PathBuf,
}

impl Daemon {
    fn start(data_dir: &Path) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
        command
            .arg("--data-dir")
            .arg(data_dir)
            // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
            .env("AGENT_ORCH_LOAD_GATE", "off")
            .env("HOME", data_dir.join("no-home"))
            .env("USERPROFILE", data_dir.join("no-home"))
            .env("AGENT_ORCH_OMP_PROGRAM", data_dir.join("no-such-omp"))
            .stdout(Stdio::piped());
        clear_admission_env(&mut command);
        Self::spawn(&mut command, data_dir)
    }

    /// Starts the daemon as the desktop host does: the approver secret goes to its
    /// stdin, which is then closed.
    fn start_with_approver(data_dir: &Path, approver: &ApproverSecret) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
        command
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--approver-stdin")
            // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
            .env("AGENT_ORCH_LOAD_GATE", "off")
            .env("HOME", data_dir.join("no-home"))
            .env("USERPROFILE", data_dir.join("no-home"))
            .env("AGENT_ORCH_OMP_PROGRAM", data_dir.join("no-such-omp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        clear_admission_env(&mut command);
        let mut daemon = Self::spawn(&mut command, data_dir);
        let mut stdin = daemon.child().stdin.take().unwrap();
        stdin.write_all(approver.to_wire().as_bytes()).unwrap();
        daemon
    }

    /// Spawns `command` with stderr in `daemon.log` under `data_dir`. A file,
    /// not a pipe: an unread pipe fills up and stalls the daemon, and its
    /// lines are lost when the test panics.
    fn spawn(command: &mut Command, data_dir: &Path) -> Self {
        let log = data_dir.join("daemon.log");
        let stderr = fs::File::create(&log).unwrap();
        let child = command.stderr(stderr).spawn().unwrap();
        Self {
            child: Some(child),
            log,
        }
    }

    fn child(&mut self) -> &mut Child {
        self.child.as_mut().unwrap()
    }

    fn pid(&mut self) -> u32 {
        self.child().id()
    }

    fn finish(mut self) -> Output {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.child().try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "daemon did not stop after shutdown"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let mut output = self.child.take().unwrap().wait_with_output().unwrap();
        output.stderr = fs::read(&self.log).unwrap();
        output
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        // State before the kill: "running" means the daemon did not exit on its own.
        let state = match child.try_wait() {
            Ok(None) => "running".to_string(),
            Ok(Some(status)) => format!("exited ({status})"),
            Err(error) => format!("unknown ({error})"),
        };
        let _ = child.kill();
        let _ = child.wait();
        if thread::panicking() {
            let text =
                orchestrator_diagnostics::tail_redacted(&self.log, 64 * 1024).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            let tail = lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n");
            eprintln!("--- daemon at failure: {state} ---");
            eprintln!(
                "--- daemon log tail ({}) ---\n{tail}\n--- end daemon log ---",
                self.log.display()
            );
        }
    }
}

fn wait_for_ipc(dir: &Path, daemon: &mut Daemon) {
    // A CI runner that builds in parallel can stall daemon startup for tens of seconds.
    let deadline = Instant::now() + Duration::from_secs(60);
    while !dir.join("daemon.token").exists() || !dir.join("ipc/daemon.sock").exists() {
        assert!(
            daemon.child().try_wait().unwrap().is_none(),
            "daemon exited before IPC startup"
        );
        assert!(Instant::now() < deadline, "daemon IPC startup timed out");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn rejected_authentication_does_not_log_either_token() {
    let dir = TempDir::new().unwrap();
    let mut daemon = Daemon::start(dir.path());
    wait_for_ipc(dir.path(), &mut daemon);
    let token = std::fs::read_to_string(dir.path().join("daemon.token")).unwrap();
    let mut wrong = token.clone();
    wrong.replace_range(..1, if token.starts_with('0') { "1" } else { "0" });

    let mut stream = UnixStream::connect(dir.path().join("ipc/daemon.sock")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let body = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"handshake\",\"params\":{{\"token\":\"{wrong}\",\"versions\":[1],\"capabilities\":[]}}}}");
    stream.write_all(&1u16.to_be_bytes()).unwrap();
    stream
        .write_all(&(body.len() as u32).to_be_bytes())
        .unwrap();
    stream.write_all(body.as_bytes()).unwrap();
    let mut header = [0; 6];
    stream.read_exact(&mut header).unwrap();
    let length = u32::from_be_bytes(header[2..6].try_into().unwrap()) as usize;
    let mut response = vec![0; length];
    stream.read_exact(&mut response).unwrap();
    drop(stream);

    let mut client = Client::connect(dir.path()).unwrap();
    client.shutdown().unwrap();
    let output = daemon.finish();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success());
    assert!(!stdout.contains(&token) && !stdout.contains(&wrong));
    assert!(!stderr.contains(&token) && !stderr.contains(&wrong));
}

#[test]
fn the_approver_flag_without_a_secret_fails_startup() {
    let dir = TempDir::new().unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
    command
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--approver-stdin")
        // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
        .env("AGENT_ORCH_LOAD_GATE", "off")
        .env("HOME", dir.path().join("no-home"))
        .env("USERPROFILE", dir.path().join("no-home"))
        .env("AGENT_ORCH_OMP_PROGRAM", dir.path().join("no-such-omp"))
        .stdin(Stdio::null());
    clear_admission_env(&mut command);
    let output = command.output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("daemon_failed"), "{stderr}");
    assert!(
        stderr.contains("approver secret on stdin is missing or malformed"),
        "{stderr}"
    );
    // No token, socket, lock or store: the secret is read before any of them exists.
    let left: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        left.is_empty(),
        "the daemon created {left:?} without a secret"
    );
}

#[test]
fn an_overlong_socket_path_fails_startup_before_the_store_opens() {
    let dir = TempDir::new().unwrap();
    // The socket path is the data directory plus `/ipc/daemon.sock`, so it is more than 137 bytes:
    // past both the Linux and the macOS limit, so the daemon must refuse it.
    let data = dir.path().join("d".repeat(120));
    fs::create_dir(&data).unwrap();
    let listing = || {
        let mut names: Vec<_> = fs::read_dir(&data)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    };
    let before = listing();
    let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
    command
        .arg("--data-dir")
        .arg(&data)
        // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
        .env("AGENT_ORCH_LOAD_GATE", "off")
        .env("HOME", dir.path().join("no-home"))
        .env("USERPROFILE", dir.path().join("no-home"))
        .env("AGENT_ORCH_OMP_PROGRAM", dir.path().join("no-such-omp"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    clear_admission_env(&mut command);
    let mut child = command.spawn().unwrap();
    // A daemon that starts anyway serves until stopped, so the wait is bounded rather than hung.
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the daemon kept running past the socket check");
        }
        thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    for expected in ["daemon socket path is", "Use a shorter data directory"] {
        assert!(stderr.contains(expected), "{stderr}");
    }
    // The check runs before the lock, the store and the socket exist, so nothing was created.
    assert_eq!(
        listing(),
        before,
        "the daemon created files in its data directory"
    );
}

#[test]
fn a_token_only_client_cannot_resolve_an_approval() {
    let dir = TempDir::new().unwrap();
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let mut daemon = Daemon::start_with_approver(dir.path(), &approver);
    wait_for_ipc(dir.path(), &mut daemon);

    // The same unknown approval: the gate answers a token-only client before the lookup.
    let mut bare = Client::connect(dir.path()).unwrap();
    assert!(!bare.is_approver());
    assert!(matches!(
        bare.approvals_resolve("missing", "approve", "gate-1"),
        Err(IpcError::Forbidden)
    ));
    let mut decider = Client::connect_with_approver(
        dir.path(),
        &Capability::ALL,
        DEFAULT_IO_TIMEOUT,
        Some(approver),
    )
    .unwrap();
    assert!(decider.is_approver());
    assert!(matches!(
        decider.approvals_resolve("missing", "approve", "gate-1"),
        Err(IpcError::NotFound)
    ));
    drop(bare);
    decider.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

#[test]
fn second_daemon_reports_holder_and_shutdown_removes_resources() {
    let dir = TempDir::new().unwrap();
    let mut daemon = Daemon::start(dir.path());
    wait_for_ipc(dir.path(), &mut daemon);
    let holder = daemon.pid();

    let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
    command
        .arg("--data-dir")
        .arg(dir.path())
        // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
        .env("AGENT_ORCH_LOAD_GATE", "off")
        .env("HOME", dir.path().join("no-home"))
        .env("USERPROFILE", dir.path().join("no-home"))
        .env("AGENT_ORCH_OMP_PROGRAM", dir.path().join("no-such-omp"));
    clear_admission_env(&mut command);
    let second = command.output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains(&holder.to_string()));

    let mut client = Client::connect(dir.path()).unwrap();
    let health = client.health().unwrap();
    assert_eq!(health.package_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(health.data_directory.as_path(), dir.path());
    client.shutdown().unwrap();

    let output = daemon.finish();
    assert!(output.status.success());
    assert!(!dir.path().join("daemon.token").exists());
    assert!(!dir.path().join("ipc/daemon.sock").exists());
}

/// Descriptor exhaustion is transient: `accept` fails with EMFILE while the
/// connections that caused it are still open. The daemon must report it and
/// keep serving once descriptors are free, not exit.
#[test]
fn daemon_survives_accept_descriptor_exhaustion() {
    let dir = TempDir::new().unwrap();
    // `ulimit` lowers the limit for this child only; `exec` keeps its pid.
    let mut command = Command::new("sh");
    command
        .args(["-c", "ulimit -n 32 && exec \"$0\" \"$@\""])
        .arg(env!("CARGO_BIN_EXE_orchestrator-daemon"))
        .arg("--data-dir")
        .arg(dir.path())
        // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
        .env("AGENT_ORCH_LOAD_GATE", "off")
        .env("HOME", dir.path().join("no-home"))
        .env("USERPROFILE", dir.path().join("no-home"))
        .env("AGENT_ORCH_OMP_PROGRAM", dir.path().join("no-such-omp"))
        .stdout(Stdio::piped());
    clear_admission_env(&mut command);
    let mut daemon = Daemon::spawn(&mut command, dir.path());
    wait_for_ipc(dir.path(), &mut daemon);

    let idle: Vec<_> = (0..64)
        .filter_map(|_| UnixStream::connect(dir.path().join("ipc/daemon.sock")).ok())
        .collect();
    assert!(
        idle.len() > 24,
        "not enough idle connections: {}",
        idle.len()
    );
    thread::sleep(Duration::from_millis(300));
    assert!(
        daemon.child().try_wait().unwrap().is_none(),
        "daemon exited while out of descriptors"
    );
    drop(idle);

    // The daemon frees its descriptors only as it reads EOF on the dropped
    // connections, so a client that connects meanwhile can still be refused.
    // Serving again within the deadline is the requirement.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut client = loop {
        match Client::connect(dir.path()) {
            Ok(client) => break client,
            Err(error) => {
                assert!(
                    Instant::now() < deadline,
                    "daemon did not serve again after descriptors were freed: {error:?}"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
    };
    client.health().unwrap();
    client.shutdown().unwrap();
    let output = daemon.finish();
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("accept failed"));
}

fn blocker_contract() -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: "blocker".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Never finishes, so dependents stay queued".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

#[test]
fn recent_task_events_returns_only_the_newest_rows_without_a_session() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            settings: json!({}),
        })
        .unwrap();
    let mut contract = blocker_contract();
    contract.id = "cloud-task".into();
    contract.execution_target = Some(orchestrator_core::contract::ExecutionTarget::Cloud);
    store
        .create(
            &contract,
            &seed::assignment_for(&contract, seed::NO_REPO_BASE),
        )
        .unwrap();
    let id = &contract.id;
    store.transition(id, TaskEvent::Admit).unwrap();
    store.transition(id, TaskEvent::ExecutionStarted).unwrap();
    for _ in 0..130 {
        store
            .transition(
                id,
                TaskEvent::WorkerWaiting {
                    reason: WaitReason::Blocker,
                },
            )
            .unwrap();
        store.transition(id, TaskEvent::ResumeStarted).unwrap();
    }
    store.transition(id, TaskEvent::CandidateReady).unwrap();
    store.transition(id, TaskEvent::VerificationNotRun).unwrap();
    let other_task = blocker_contract();
    store
        .create(
            &other_task,
            &seed::assignment_for(&other_task, seed::NO_REPO_BASE),
        )
        .unwrap();
    drop(store);

    let mut daemon = Daemon::start(dir.path());
    wait_for_ipc(dir.path(), &mut daemon);
    let mut client = Client::connect(dir.path()).unwrap();
    let tail = client.tasks_recent_events(id).unwrap();
    let events = tail.as_array().unwrap();
    assert_eq!(
        events
            .iter()
            .map(|event| event["audit"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "VerificationNotRun",
            "CandidateRecorded",
            "ExecutionResumed",
            "WorkerBlocked",
            "ExecutionResumed",
            "WorkerBlocked",
        ],
    );
    assert_eq!(events[0]["kind"], "task.transition");
    assert!(events[0]["sequence"].as_i64().unwrap() > 256);
    assert!(events[0]["created_at"].as_str().unwrap().ends_with('Z'));
    assert!(matches!(
        client.tasks_recent_events("unknown-task"),
        Err(IpcError::NotFound)
    ));
    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

#[test]
fn daemon_refuses_to_resume_a_cursor_against_a_replaced_journal() {
    let dir = TempDir::new().unwrap();
    let seed = |tasks: &[&str]| {
        let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: "project-1".into(),
                root_path: "/private/project-root".into(),
                settings: json!({}),
            })
            .unwrap();
        for id in tasks {
            let mut contract = blocker_contract();
            contract.id = (*id).into();
            store
                .create(
                    &contract,
                    &seed::assignment_for(&contract, seed::NO_REPO_BASE),
                )
                .unwrap();
        }
        store.store_epoch().unwrap()
    };
    let first_epoch = seed(&["old-1"]);

    let mut daemon = Daemon::start(dir.path());
    wait_for_ipc(dir.path(), &mut daemon);
    let mut client = Client::connect(dir.path()).unwrap();
    assert_eq!(client.journal_epoch(), Some(first_epoch.as_str()));
    client.events_subscribe(None).unwrap();
    assert_eq!(client.next_event().unwrap().task_id, "old-1");
    let cursor = client.last_event_sequence().unwrap();
    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());

    // Swap in a different database whose journal is longer than the cursor.
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.path().join(format!("store.sqlite{suffix}")));
    }
    let second_epoch = seed(&["new-1", "new-2", "new-3"]);
    assert_ne!(first_epoch, second_epoch);

    let mut daemon = Daemon::start(dir.path());
    wait_for_ipc(dir.path(), &mut daemon);
    let mut stale = connect_when_ready(dir.path());
    // Rebuild the stale client state the way a surviving client has it.
    assert_eq!(stale.journal_epoch(), Some(second_epoch.as_str()));
    assert!(matches!(
        stale.events_subscribe_in_epoch(Some(cursor), Some(&first_epoch)),
        Err(IpcError::EpochMismatch)
    ));
    assert!(matches!(
        stale.sessions_events_in_epoch("new-1", "none", Some(cursor), Some(&first_epoch)),
        Err(IpcError::EpochMismatch)
    ));
    stale
        .events_subscribe_in_epoch(Some(cursor), Some(&second_epoch))
        .unwrap();
    assert_eq!(stale.cursor_epoch(), Some(second_epoch.as_str()));
    stale.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

#[test]
fn daemon_clients_submit_cancel_and_resume_durable_events() {
    let dir = TempDir::new().unwrap();
    let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            // Not a git repository, so admission takes its tasks only as in-place (DPES-763).
            settings: json!({"in_place": true}),
        })
        .unwrap();
    // The daemon launches every runnable task. A task that depends on one
    // that never finishes stays Queued, so the cancel is not racing a launch.
    let blocker = blocker_contract();
    store
        .create(
            &blocker,
            &seed::assignment_for(&blocker, seed::NO_REPO_BASE),
        )
        .unwrap();
    drop(store);

    // `approvals.resolve` below is a user-only method: the client must be an approver.
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let mut daemon = Daemon::start_with_approver(dir.path(), &approver);
    wait_for_ipc(dir.path(), &mut daemon);
    let mut client = Client::connect_with_approver(
        dir.path(),
        &Capability::ALL,
        DEFAULT_IO_TIMEOUT,
        Some(approver),
    )
    .unwrap();
    let projects = client.projects_list().unwrap();
    assert_eq!(projects.as_array().map(Vec::len), Some(1));
    let project = &projects[0];
    assert_eq!(project["id"], "project-1");
    assert_eq!(project["in_place"], true);
    assert_eq!(project["root_state"], "missing");
    assert!(project["code"].as_str().is_some_and(|c| c.starts_with("p-")));
    client.events_subscribe(None).unwrap();
    let params = json!({
        "idempotency_key": "client-submit-1",
        "contract": {
            "execution_target": "local",
            "project_id": "project-1",
            "parent_id": null,
            "objective": "Persist this task across reconnects",
            "kind": "Implement",
            "agent": "codex",
            "dependencies": ["blocker"],
            "verification": "None",
            "delivery": "ReportOnly",
            "autonomy": "WorkspaceWrites",
            "max_retries": 0,
            "max_repairs": 0,
            "profile": "standard"
        }
    });
    let submitted = client.tasks_submit(params.clone()).unwrap();
    assert_eq!(client.tasks_submit(params).unwrap(), submitted);
    let task_id = submitted["contract"]["id"].as_str().unwrap().to_owned();
    assert_eq!(client.tasks_get(&task_id).unwrap(), submitted);
    assert_eq!(client.tasks_list().unwrap().as_array().unwrap().len(), 2);
    assert!(client
        .sessions_list(None)
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    assert!(client
        .approvals_list()
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    assert!(matches!(
        client.sessions_events(&task_id, "missing", None),
        Err(IpcError::NotFound)
    ));
    assert!(matches!(
        client.workspaces_diff(&task_id, None, None),
        Err(IpcError::NotFound)
    ));
    assert!(matches!(
        client.approvals_resolve("missing", "invalid", "client-approval-1"),
        Err(IpcError::InvalidParams)
    ));
    assert!(matches!(
        client.delivery_request(serde_json::Value::Null),
        Err(IpcError::InvalidParams)
    ));

    assert_eq!(client.next_event().unwrap().sequence, 1);
    assert_eq!(client.next_event().unwrap().sequence, 2);
    assert_eq!(client.next_event().unwrap().sequence, 3);
    assert_eq!(
        client.tasks_cancel(&task_id, "client-cancel-1").unwrap()["state"],
        "Cancelled"
    );
    assert_eq!(client.next_event().unwrap().sequence, 4);
    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

/// Builds the CLI next to the daemon test binary so a real run owner can be
/// launched. Cargo only provides `CARGO_BIN_EXE_*` for this package, so the
/// sibling package is built with the same profile and target directory. The
/// build is incremental and a no-op when the binary is already current.
fn build_cli_binary() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let profile_dir = exe.parent().and_then(Path::parent).unwrap().to_path_buf();
    let target_dir = profile_dir.parent().unwrap();
    let mut build = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    build
        .args([
            "build",
            "--locked",
            "-p",
            "orchestrator-cli",
            "--manifest-path",
        ])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml"))
        .arg("--target-dir")
        .arg(target_dir);
    if profile_dir
        .file_name()
        .is_some_and(|name| name == "release")
    {
        build.arg("--release");
    }
    let status = build.status().expect("run cargo build for the CLI");
    assert!(status.success(), "cannot build orchestrator-cli");
    let cli = profile_dir.join("orchestrator-cli");
    assert!(cli.exists(), "missing {}", cli.display());
    cli
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

fn wait_for_agent_pid(run: &mut Child, metadata: &Path) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(pid) = fs::read(metadata)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|value| value["agent_pid"].as_u64())
        {
            return pid as u32;
        }
        if let Some(status) = run.try_wait().unwrap() {
            panic!("CLI run exited before agent launch with {status}");
        }
        assert!(Instant::now() < deadline, "agent PID was not recorded");
        thread::sleep(Duration::from_millis(20));
    }
}

/// A real run owner (not a fake) must be able to confirm a cancellation that
/// the daemon queued, even though the daemon holds the data lock for its whole
/// lifetime. This is the live path that previously left the task Running and
/// the next cancel returning Conflict.
#[test]
fn daemon_cancel_reaches_cancelled_through_real_run_owner() {
    let cli = build_cli_binary();
    let root = TempDir::new().unwrap();
    let repo = root.path().join("repo");
    let data = root.path().join("data");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main"]);
    git(&repo, &["config", "user.name", "daemon test"]);
    git(
        &repo,
        &["config", "user.email", "daemon-test@example.invalid"],
    );
    fs::write(repo.join("sample.txt"), "base\n").unwrap();
    git(&repo, &["add", "sample.txt"]);
    git(&repo, &["commit", "-m", "initial"]);
    let agent = root.path().join("fake-codex");
    fs::write(
        &agent,
        "#!/bin/sh\nprintf '{\"type\":\"thread.started\",\"thread_id\":\"01a1b721-1f91-7393-ae1d-6aace8e4646a\"}\\n'\nprintf '{\"type\":\"turn.started\"}\\n'\nexec sleep 60\n",
    )
    .unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();

    // The run owner needs the data lock for setup, so it starts first. The
    // daemon starts after the agent is live and then holds the lock until exit.
    let mut run = Command::new(&cli)
        .arg("--data-dir")
        .arg(&data)
        .args(["run", "--repo"])
        .arg(&repo)
        .args(["--task-id", "live-cancel", "--objective", "wait for cancel"])
        .args(["--base-ref", "main", "--agent-program"])
        .arg(&agent)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let agent_pid = wait_for_agent_pid(&mut run, &data.join("cli/live-cancel/metadata.json"));

    let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
    let owners = store.open_cancellation_owners().unwrap();
    assert_eq!(owners.len(), 1, "real run owner must be registered");
    let owner = owners.into_iter().next().unwrap();

    let mut daemon = Daemon::start(&data);
    wait_for_ipc(&data, &mut daemon);
    let mut client = Client::connect(&data).unwrap();
    let cancelled = client.tasks_cancel("live-cancel", "live-cancel-1");
    let cancelled = cancelled.unwrap_or_else(|error| {
        let _ = run.kill();
        panic!("daemon cancel failed: {error:?}");
    });
    // The request is queued for the owner; the owner confirms it afterwards.
    assert!(cancelled["state"] == "Running" || cancelled["state"] == "Cancelled");

    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = run.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "run owner did not exit after cancel"
        );
        thread::sleep(Duration::from_millis(20));
    };
    let output = run.wait_with_output().unwrap();
    assert_eq!(
        status.code(),
        Some(130),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!orchestrator_runtime::is_process_running(agent_pid));

    let task = client.tasks_get("live-cancel").unwrap();
    assert_eq!(task["state"], "Cancelled");
    assert!(store.open_cancellation_owners().unwrap().is_empty());
    assert_eq!(
        store.cancellation_request(&owner).unwrap(),
        Some(orchestrator_store::CancellationStatus::Confirmed)
    );

    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

/// A repository, a registered project and a fake `codex` that records its pid
/// and then sleeps, so tests can observe a launched agent from outside.
struct RunningAgentFixture {
    root: TempDir,
    data: PathBuf,
    repo: PathBuf,
    pid_file: PathBuf,
    agent: PathBuf,
}

impl RunningAgentFixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let base = fs::canonicalize(root.path()).unwrap();
        let repo = base.join("repo");
        let data = base.join("data");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&data).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.name", "daemon test"]);
        git(
            &repo,
            &["config", "user.email", "daemon-test@example.invalid"],
        );
        fs::write(repo.join("sample.txt"), "base\n").unwrap();
        git(&repo, &["add", "sample.txt"]);
        git(&repo, &["commit", "-m", "initial"]);
        let pid_file = base.join("agent.pid");
        let agent = base.join("fake-codex");
        fs::write(
            &agent,
            format!(
                "#!/bin/sh\nif [ \"$1\" = exec ] && [ \"$2\" = --help ]; then\n  printf '%s\\n' --json --sandbox --ignore-user-config --approve-for-me --add-dir -c\n  exit 0\nfi\n\
                 printf '{{\"type\":\"thread.started\",\"thread_id\":\"01a1b721-1f91-7393-ae1d-6aace8e4646a\"}}\\n'\nprintf '{{\"type\":\"turn.started\"}}\\n'\necho $$ > '{}'\nexec sleep 60\n",
                pid_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
        let store = SqliteStore::new(&data.join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: repo.display().to_string(),
                root_path: repo.display().to_string(),
                settings: json!({}),
            })
            .unwrap();
        Self {
            root,
            data,
            repo,
            pid_file,
            agent,
        }
    }

    fn start_daemon(&self) -> Daemon {
        self.start_daemon_with(None)
    }

    /// Starts the daemon with the given passthrough list, as the desktop host does.
    fn start_daemon_logging(&self, passthrough: &str) -> Daemon {
        self.start_daemon_with(Some(passthrough))
    }

    fn start_daemon_with(&self, passthrough: Option<&str>) -> Daemon {
        let mut command = Command::new(env!("CARGO_BIN_EXE_orchestrator-daemon"));
        command
            .arg("--data-dir")
            .arg(&self.data)
            // The real machine load must not decide whether a test task starts (DPES-1105 part 2c).
            .env("AGENT_ORCH_LOAD_GATE", "off")
            .env("HOME", self.data.join("no-home"))
            .env("USERPROFILE", self.data.join("no-home"))
            .env("AGENT_ORCH_OMP_PROGRAM", self.data.join("no-such-omp"))
            .env("AGENT_ORCH_CODEX_PROGRAM", &self.agent)
            // Never probe a real claude or pi: the report must not depend
            // on what is installed on the machine or on CPU load.
            .env("AGENT_ORCH_CLAUDE_PROGRAM", &self.agent)
            .env("AGENT_ORCH_PI_PROGRAM", self.root.path().join("no-such-pi"))
            .env(
                "AGENT_ORCH_COPILOT_PROGRAM",
                self.root.path().join("no-such-copilot"),
            )
            .stdout(Stdio::null());
        if let Some(list) = passthrough {
            command.env("AGENT_ORCH_ENV_PASSTHROUGH", list);
        }
        clear_admission_env(&mut command);
        Daemon::spawn(&mut command, &self.data)
    }

    fn submit(&self, client: &mut Client, key: &str, max_retries: u32) -> String {
        let task = client
            .tasks_submit(json!({
                "idempotency_key": key,
                "contract": {
                    "execution_target": "local",
                    "project_id": self.repo.display().to_string(),
                    "parent_id": null,
                    "objective": "run until canceled",
                    "kind": "Implement",
                    "agent": "codex",
                    "dependencies": [],
                    "verification": "None",
                    "delivery": "ReportOnly",
                    "autonomy": "WorkspaceWrites",
                    "max_retries": max_retries,
                    "max_repairs": 0,
                    "profile": "standard"
                }
            }))
            .unwrap();
        task["contract"]["id"].as_str().unwrap().to_owned()
    }

    fn wait_for_agent(&self) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(pid) = fs::read_to_string(&self.pid_file)
                .ok()
                .and_then(|text| text.trim().parse::<u32>().ok())
            {
                return pid;
            }
            assert!(Instant::now() < deadline, "agent never started");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn connect_when_ready(data: &Path) -> Client {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match Client::connect(data) {
            Ok(client) => return client,
            Err(error) => {
                assert!(
                    Instant::now() < deadline,
                    "daemon never accepted: {error:?}"
                );
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

fn wait_for_task_state(client: &mut Client, task_id: &str, state: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let task = client.tasks_get(task_id).unwrap();
        if task["state"] == state {
            return task;
        }
        assert!(
            Instant::now() < deadline,
            "task {task_id} stuck in {} waiting for {state}",
            task["state"]
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_for_process_exit(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while orchestrator_runtime::is_process_running(pid) {
        assert!(Instant::now() < deadline, "process {pid} did not exit");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn daemon_launches_submitted_work_and_a_client_disconnect_does_not_stop_it() {
    let fixture = RunningAgentFixture::new();
    let mut daemon = fixture.start_daemon();
    wait_for_ipc(&fixture.data, &mut daemon);
    let mut client = connect_when_ready(&fixture.data);
    let task_id = fixture.submit(&mut client, "disconnect-1", 0);
    let agent_pid = fixture.wait_for_agent();
    // The server closes a connection idle for 2 s, so a client that waited
    // for the agent reconnects instead of reusing a possibly closed stream.
    drop(client);
    let mut client = connect_when_ready(&fixture.data);
    wait_for_task_state(&mut client, &task_id, "Running");

    drop(client);
    thread::sleep(Duration::from_millis(500));
    assert!(orchestrator_runtime::is_process_running(agent_pid));
    let mut reconnected = connect_when_ready(&fixture.data);
    let task = reconnected.tasks_get(&task_id).unwrap();
    assert_eq!(task["state"], "Running");
    assert_eq!(task["attempts"][0]["state"], "Running");

    // The daemon, not the submitting client, owns the run: it can cancel it.
    let deadline = Instant::now() + Duration::from_secs(30);
    while reconnected
        .tasks_cancel(&task_id, "disconnect-cancel")
        .is_err()
    {
        assert!(Instant::now() < deadline, "cancel never accepted");
        thread::sleep(Duration::from_millis(25));
    }
    wait_for_task_state(&mut reconnected, &task_id, "Cancelled");
    drop(reconnected);
    wait_for_process_exit(agent_pid);
    connect_when_ready(&fixture.data).shutdown().unwrap();
    assert!(daemon.finish().status.success());
    drop(fixture.root);
}

#[test]
fn daemon_restart_after_sigkill_terminates_the_orphan_and_retry_relaunches() {
    let fixture = RunningAgentFixture::new();
    let mut daemon = fixture.start_daemon();
    wait_for_ipc(&fixture.data, &mut daemon);
    let mut client = connect_when_ready(&fixture.data);
    let task_id = fixture.submit(&mut client, "crash-1", 1);
    let first_agent = fixture.wait_for_agent();
    drop(client);
    let mut client = connect_when_ready(&fixture.data);
    wait_for_task_state(&mut client, &task_id, "Running");
    drop(client);

    // SIGKILL leaves the agent running with nobody to supervise it.
    daemon.child().kill().unwrap();
    daemon.child().wait().unwrap();
    assert!(orchestrator_runtime::is_process_running(first_agent));
    fs::remove_file(&fixture.pid_file).unwrap();

    let restarted = fixture.start_daemon();
    let client = connect_when_ready(&fixture.data);
    wait_for_process_exit(first_agent);
    drop(client);
    let mut client = connect_when_ready(&fixture.data);
    let failed = wait_for_task_state(&mut client, &task_id, "Failed");
    assert_eq!(failed["attempts"][0]["state"], "Failed");
    assert!(
        !fixture.pid_file.exists(),
        "the interrupted task must not be relaunched without a retry"
    );

    let retried = client.tasks_retry(&task_id, "crash-retry-1").unwrap();
    assert!(retried["state"] == "Queued" || retried["state"] == "Running");
    let second_agent = fixture.wait_for_agent();
    assert_ne!(first_agent, second_agent);
    drop(client);
    let mut client = connect_when_ready(&fixture.data);
    let task = wait_for_task_state(&mut client, &task_id, "Running");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(task["attempts"][0]["state"], "Failed");

    let deadline = Instant::now() + Duration::from_secs(30);
    while client.tasks_cancel(&task_id, "crash-cancel").is_err() {
        assert!(Instant::now() < deadline, "cancel never accepted");
        thread::sleep(Duration::from_millis(25));
    }
    wait_for_task_state(&mut client, &task_id, "Cancelled");
    drop(client);
    wait_for_process_exit(second_agent);
    connect_when_ready(&fixture.data).shutdown().unwrap();
    assert!(restarted.finish().status.success());
}

/// F-Q1 and F-Q2: a rejected passthrough entry reaches `daemon.log` by name
/// only, and the daemon makes its data directory and files owner-only.
#[test]
fn daemon_log_never_holds_a_passthrough_value_and_the_data_dir_is_private() {
    const CANARY: &str = "sk-LEAKCANARY-123";
    let fixture = RunningAgentFixture::new();
    fs::set_permissions(&fixture.data, fs::Permissions::from_mode(0o755)).unwrap();
    let mut daemon =
        fixture.start_daemon_logging(&format!("OPENAI_API_KEY={CANARY},HARMLESS_NAME"));
    wait_for_ipc(&fixture.data, &mut daemon);
    let mut client = connect_when_ready(&fixture.data);
    let task_id = fixture.submit(&mut client, "canary-1", 0);
    let agent_pid = fixture.wait_for_agent();
    drop(client);

    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&fixture.data), 0o700);
    for file in ["store.sqlite", ".orchestrator.lock"] {
        assert_eq!(mode(&fixture.data.join(file)), 0o600, "{file}");
    }
    for sidecar in ["store.sqlite-wal", "store.sqlite-shm"] {
        let path = fixture.data.join(sidecar);
        if path.exists() {
            assert_eq!(mode(&path), 0o600, "{sidecar}");
        }
    }

    let mut client = connect_when_ready(&fixture.data);
    let deadline = Instant::now() + Duration::from_secs(30);
    while client.tasks_cancel(&task_id, "canary-cancel").is_err() {
        assert!(Instant::now() < deadline, "cancel never accepted");
        thread::sleep(Duration::from_millis(25));
    }
    wait_for_task_state(&mut client, &task_id, "Cancelled");
    drop(client);
    wait_for_process_exit(agent_pid);
    connect_when_ready(&fixture.data).shutdown().unwrap();
    assert!(daemon.finish().status.success());

    let log = fs::read_to_string(fixture.data.join("daemon.log")).unwrap();
    assert!(
        log.contains("ignoring AGENT_ORCH_ENV_PASSTHROUGH entry #1 (OPENAI_API_KEY)"),
        "the rejection must be reported by name: {log}"
    );
    assert!(!log.contains(CANARY), "a value reached daemon.log: {log}");
}

#[test]
fn daemon_reports_agent_capabilities_without_paths() {
    let fixture = RunningAgentFixture::new();
    let mut daemon = fixture.start_daemon();
    wait_for_ipc(&fixture.data, &mut daemon);
    let mut client = connect_when_ready(&fixture.data);
    let report = client.agents_capabilities().unwrap();
    let codex = report
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["agent"] == "codex")
        .unwrap();
    assert_eq!(codex["installed"], true);
    assert_eq!(codex["launchable"], true);
    assert!(report
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["agent"] != "pi"));
    // No executable, data, repository, or temp-root path may appear.
    let text = report.to_string();
    for path in [
        &fixture.data,
        &fixture.agent,
        &fixture.repo,
        fixture.root.path(),
    ] {
        assert!(!text.contains(&path.display().to_string()), "{text}");
    }
    assert!(!text.contains('/'), "{text}");
    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}

#[test]
fn daemon_serves_the_agent_catalog_and_selection_check_over_ipc() {
    let fixture = RunningAgentFixture::new();
    let mut daemon = fixture.start_daemon();
    wait_for_ipc(&fixture.data, &mut daemon);
    let mut client = connect_when_ready(&fixture.data);

    let catalog = client.agents_catalog().unwrap();
    let agents: Vec<_> = catalog
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["agent"].as_str().unwrap())
        .collect();
    assert_eq!(agents, ["codex", "claude-code", "github-copilot", "omp"]);
    let text = catalog.to_string();
    for path in [&fixture.data, &fixture.agent, &fixture.repo] {
        assert!(!text.contains(&path.display().to_string()), "{text}");
    }

    let refused = client
        .agents_validate_selection("pi", Some("any-model"), None)
        .unwrap();
    assert_eq!(refused["valid"], false);
    assert_eq!(refused["reason"], "agent_unsupported");
    assert!(client
        .agents_validate_selection("codex", None, None)
        .is_err());
    client.shutdown().unwrap();
    assert!(daemon.finish().status.success());
}
