//! Daemon-level session tests (DPES-1220). They drive `conversations.send` through the real store,
//! service and `AgentRuntime`, with the `fake_agent` example as the Claude CLI and as the Copilot
//! ACP server (behind a wrapper that answers its version). Declared from `api_conversations.rs` so
//! they reach the daemon's dispatch, as the conversation tests do.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::retention::RetentionSettings;
use orchestrator_core::workstream::{Workstream, WorkstreamState};
use orchestrator_ipc::{CallContext, Capability, RpcError};
use orchestrator_store::{ConversationTarget, McpPatch, SessionHandoff, SettingsPatch, WakeKind};
use serde_json::{json, Value};

use super::super::conversation_agent::{
    AgentRuntime, ConversationConfig, StoreWorkstreams, CLAUDE, CODEX, GITHUB_COPILOT, OMP,
};
use super::super::conversation_runtime::{ConversationService, RuntimeIdentity, WakeBrief};
use super::super::conversation_session::{image_refusal, session_route_allowed, RouteFacts};
use super::super::wake::WakeRoute;
use super::*;
use crate::executor::ExecutorConfig;

/// How long a test waits for a turn, a handoff or a process to settle.
const WAIT: Duration = Duration::from_secs(20);

/// The example binary built next to the test binary, as `tests/conversation_runtime.rs` finds it.
fn fake_agent() -> PathBuf {
    let mut path = std::env::current_exe().unwrap();
    path.pop();
    path.pop();
    path.push("examples");
    path.push(format!("fake_agent{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.exists(),
        "missing {}; run `cargo build -p orchestrator-daemon --examples`",
        path.display()
    );
    path
}

/// The program Copilot runs: a wrapper that answers `--version` with a version the Copilot CLI
/// parser accepts (the fake's own banner has a suffix Copilot does not use), and runs the fake for
/// everything else. A file written while another test forks can stay busy for a moment, so the
/// wrapper is started once before it is used. `env` is shell text run before the fake starts, such
/// as an `export` line that changes how the fake behaves.
#[cfg(unix)]
fn copilot_wrapper(dir: &Path, env: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("copilot");
    let script = format!(
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.0.109; exit 0; fi\n{env}exec '{}' \"$@\"\n",
        fake_agent().display()
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    for _ in 0..100 {
        let started = std::process::Command::new(&path)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok();
        if started {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    path
}

#[cfg(unix)]
fn copilot_program(dir: &Path) -> PathBuf {
    copilot_wrapper(dir, "")
}

/// Copilot's wrapper is a unix script. Elsewhere the fake stands in for it as it is.
#[cfg(not(unix))]
fn copilot_program(_dir: &Path) -> PathBuf {
    fake_agent()
}

/// A daemon whose conversations run on `agent`, the fake, pinned to the fake's version, with a
/// short session idle time. The read-only tools view starts off, so a chat turn is eligible for a
/// session. The CLI state folders sit under `dir`, so a stopped session never reaches the user's.
fn session_api_for(dir: &Path, idle: Duration, agent: &'static str) -> DaemonApi {
    session_api_with(dir, idle, agent, copilot_program(dir))
}

/// [`session_api_for`] with `copilot` as the program Copilot runs.
fn session_api_with(
    dir: &Path,
    idle: Duration,
    agent: &'static str,
    copilot: PathBuf,
) -> DaemonApi {
    let mut api = DaemonApi::new(dir).unwrap();
    set_read_only_tools(&api, false);
    let mut exec = ExecutorConfig::for_data_dir(dir);
    exec.claude_program = Some(fake_agent());
    exec.copilot_program = Some(copilot);
    exec.codex_program = Some(dir.join("no-such-codex"));
    exec.catalog_timeout = Duration::from_secs(5);
    exec.catalog_wait = Duration::from_secs(10);
    let mut config = ConversationConfig::for_data_dir(dir);
    config.agent = Some(agent.to_owned());
    config.model = (agent == GITHUB_COPILOT).then(|| "fake-model".to_owned());
    config.effort = None;
    config.extra_pins = match agent {
        CLAUDE => vec![RuntimeIdentity {
            name: CLAUDE.to_owned(),
            version: "0.0.0-fake".to_owned(),
        }],
        _ => Vec::new(),
    };
    config.session_agents = vec![agent];
    config.session_idle_override = Some(idle);
    config.claude_home = Some(dir.join("claude-home"));
    config.copilot_home = Some(dir.join("copilot-home"));
    let runtime = Arc::new(AgentRuntime::new(
        exec,
        Arc::default(),
        config,
        api.store.clone(),
    ));
    let pinned = !runtime.pins().is_empty();
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        runtime,
        Arc::new(StoreWorkstreams(api.store.clone())),
        pinned,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );
    api
}

/// A Claude daemon: [`session_api_for`] with Claude as the agent.
fn session_api(dir: &Path, idle: Duration) -> DaemonApi {
    session_api_for(dir, idle, CLAUDE)
}

fn set_read_only_tools(api: &DaemonApi, enabled: bool) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            mcp: McpPatch {
                enabled: Some(enabled),
            },
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(
        api.store.orchestrator_settings().unwrap().mcp.enabled,
        enabled
    );
}

/// Sets how many sessions may be live at once (the retention setting).
fn cap_live_sessions(api: &DaemonApi, max: u32) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            retention: Some(RetentionSettings {
                max_live_sessions: max,
                ..RetentionSettings::default()
            }),
            ..SettingsPatch::default()
        })
        .unwrap();
}

fn add_workstream(api: &DaemonApi, id: &str) {
    api.store
        .create_workstream(
            &Workstream {
                id: id.into(),
                title: id.into(),
                summary: String::new(),
                state: WorkstreamState::Active,
                // Creation takes the store's initial revision.
                revision: 1,
                repositories: Vec::new(),
                parent_id: None,
            },
            "user",
        )
        .unwrap();
}

/// Registers a project and adds its coordinator, which registration alone does not do.
fn register_coordinator_project(api: &DaemonApi, id: &str) {
    api.store
        .register_project(&orchestrator_core::records::Project {
            id: id.into(),
            root_path: format!("/work/{id}"),
            settings: json!({}),
        })
        .unwrap();
    api.store.thaw_repository_coordination().unwrap();
    api.store.restore_coordinator(id).unwrap();
}

/// Settles the agent selection the way the daemon does before a send: `prepare` reads the
/// catalog and the version, and a `Conflict` means the read is still running and is retried.
fn settle(api: &DaemonApi) {
    for _ in 0..400 {
        match api.conversations.prepare(None) {
            Ok(()) => return,
            Err(RpcError::Conflict) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => panic!("the selection did not settle: {error:?}"),
        }
    }
    panic!("the selection stayed unsettled");
}

fn global() -> Value {
    json!({"kind": "global"})
}

fn workstream(id: &str) -> Value {
    json!({"kind": "workstream", "workstream_id": id})
}

fn project(id: &str) -> Value {
    json!({"kind": "project", "project_id": id})
}

/// Sends `text` to `target` at `permission`. A send returns as soon as its turn starts.
fn send_to(
    api: &DaemonApi,
    target: &Value,
    text: &str,
    key: &str,
    permission: &str,
) -> Result<Value, RpcError> {
    settle(api);
    api.dispatch(
        "conversations.send",
        json!({"target": target, "text": text, "idempotency_key": key, "permission": permission}),
    )
}

/// Sends a Restricted chat message to the global conversation.
fn send(api: &DaemonApi, text: &str, key: &str) -> Result<Value, RpcError> {
    send_to(api, &global(), text, key, "restricted")
}

/// The transcript page of `target`, read as the store holds it now.
fn page(api: &DaemonApi, target: &Value) -> Value {
    api.dispatch(
        "conversations.get",
        json!({"target": target, "after_sequence": 0}),
    )
    .unwrap()
}

/// The transcript page once the newest turn of `target` has stopped running. A send returns as
/// soon as its turn starts, so every check of a turn's outcome waits here first.
fn settled(api: &DaemonApi, target: &Value) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let current = page(api, target);
        if current["turn"]["state"] != "running" {
            return current;
        }
        assert!(Instant::now() < deadline, "turn still running: {current}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The id of the turn a send or a transcript page names.
fn id_of(value: &Value) -> &str {
    value["turn"]["id"].as_str().unwrap()
}

/// The reply text `target` stored for the turn `turn_id`.
fn reply_of(api: &DaemonApi, target: &Value, turn_id: &str) -> String {
    page(api, target)["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["turn_id"] == turn_id && entry["kind"] == "reply_chunk")
        .map(|entry| entry["body"].as_str().unwrap().to_owned())
        .collect()
}

/// The process ids of the live session agents the daemon has started. On Unix this reads the
/// orphan registry (`conversation-agents/`); on Windows, where `AgentRecord::register` is a no-op,
/// it reads the `session-pid` file written inside each live `conversation-scratch/session-*` folder.
fn registered_pids(dir: &Path) -> Vec<u32> {
    let mut pids: Vec<u32> = if cfg!(unix) {
        std::fs::read_dir(dir.join("conversation-agents"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                entry
                    .path()
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .and_then(|stem| stem.parse().ok())
            })
            .collect()
    } else {
        std::fs::read_dir(dir.join("conversation-scratch"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("session-"))
            })
            .filter_map(|entry| {
                std::fs::read_to_string(entry.path().join("session-pid"))
                    .ok()
                    .and_then(|text| text.trim().parse().ok())
            })
            .collect()
    };
    pids.sort_unstable();
    pids
}
/// Waits until the daemon knows `count` live session processes, and returns them.
fn wait_for_sessions(dir: &Path, count: usize) -> Vec<u32> {
    let deadline = Instant::now() + WAIT;
    loop {
        let pids = registered_pids(dir);
        if pids.len() == count {
            return pids;
        }
        assert!(
            Instant::now() < deadline,
            "expected {count} live sessions, got {pids:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// The one live session process of the test's daemon.
fn live_session_pid(dir: &Path) -> u32 {
    wait_for_sessions(dir, 1)[0]
}

/// Waits until `pid` has exited and been reaped.
fn wait_gone(pid: u32) {
    let deadline = Instant::now() + WAIT;
    while orchestrator_runtime::is_process_running(pid) {
        assert!(Instant::now() < deadline, "process {pid} is still running");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Kills `pid` with SIGKILL, as a crash would.
#[cfg(unix)]
fn kill_hard(pid: u32) {
    let signalled = unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    assert_eq!(signalled, 0, "cannot kill process {pid}");
}

/// Waits until the newest handoff of the scope has `reason`, and returns it. A handoff is stored
/// by the session that stops, so it can land after the turn that caused it.
fn wait_handoff(api: &DaemonApi, kind: &str, id: Option<&str>, reason: &str) -> SessionHandoff {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(handoff) = api.store.latest_session_handoff(kind, id).unwrap() {
            if handoff.reason == reason {
                return handoff;
            }
        }
        assert!(
            Instant::now() < deadline,
            "no {reason} handoff for the {kind} scope {id:?}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Two user turns on one global session reuse one process and keep its context. The second
/// prompt does not repeat the first exchange, because the session already holds it.
#[test]
fn two_user_turns_reuse_one_process_and_keep_context() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));

    send(&api, "remember the code word ember", "t1").unwrap();
    let first = settled(&api, &global());
    assert_eq!(first["turn"]["state"], "completed", "{first}");
    let pid_after_first = live_session_pid(dir.path());

    send(&api, "[fake:echo] what is the code word", "t2").unwrap();
    let second = settled(&api, &global());
    assert_eq!(second["turn"]["state"], "completed", "{second}");
    assert_eq!(
        live_session_pid(dir.path()),
        pid_after_first,
        "the second turn ran in the first turn's process"
    );
    let echo = reply_of(&api, &global(), id_of(&second));
    assert!(echo.contains("what is the code word"), "{echo}");
    assert!(
        !echo.contains("remember the code word ember"),
        "the second prompt repeats the first exchange: {echo}"
    );
}

/// Only a Restricted turn with the read-only tools view runs one-shot. An Auto turn enters the
/// session even with the view on.
#[test]
fn read_only_tools_keep_a_restricted_turn_one_shot_and_an_auto_turn_in_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    set_read_only_tools(&api, true);

    send(&api, "hello", "r1").unwrap();
    let restricted = settled(&api, &global());
    assert_eq!(restricted["turn"]["state"], "completed", "{restricted}");
    assert!(
        registered_pids(dir.path()).is_empty(),
        "a Restricted turn with the tools view runs one-shot"
    );

    send_to(&api, &global(), "hello again", "a1", "auto").unwrap();
    let auto = settled(&api, &global());
    assert_eq!(auto["turn"]["state"], "completed", "{auto}");
    live_session_pid(dir.path());
}

/// An approval the session did not expect is denied at once, and the turn completes. The session
/// goes on in the same process.
#[test]
fn an_unexpected_approval_in_a_session_is_denied_and_the_turn_completes() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));

    let sent = send(&api, "[fake:approval] run a shell command", "ap1").unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    let reply = reply_of(&api, &global(), id_of(&sent));
    assert!(reply.contains("approval answered: deny"), "{reply}");
    let pid = live_session_pid(dir.path());

    send(&api, "still there?", "ap2").unwrap();
    let next = settled(&api, &global());
    assert_eq!(next["turn"]["state"], "completed", "{next}");
    assert_eq!(live_session_pid(dir.path()), pid);
}

/// A level change replaces the session. The old process stops after a handoff turn, and the new
/// session starts with that handoff.
#[test]
fn a_level_change_hands_the_session_off_and_the_next_session_starts_with_the_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send(&api, "remember the code word ember", "t1").unwrap();
    settled(&api, &global());
    let old = live_session_pid(dir.path());

    let sent = send_to(
        &api,
        &global(),
        "[fake:echo] what is the code word",
        "t2",
        "auto",
    )
    .unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    wait_gone(old);
    assert_ne!(
        live_session_pid(dir.path()),
        old,
        "a new process replaced the old one"
    );

    let handoff = wait_handoff(&api, "global", None, "config");
    assert!(
        handoff.summary.contains("This session is about to stop"),
        "{}",
        handoff.summary
    );
    let echo = reply_of(&api, &global(), id_of(&sent));
    assert!(
        echo.contains("Handoff from this conversation's previous session"),
        "{echo}"
    );
    assert!(echo.contains(&handoff.summary), "{echo}");
}

/// A context threshold replaces the session before its next turn, with the same handoff.
#[test]
fn a_context_threshold_hands_the_session_off_before_its_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send(
        &api,
        "[fake:context:160000] remember the code word ember",
        "t1",
    )
    .unwrap();
    settled(&api, &global());
    let old = live_session_pid(dir.path());

    let sent = send(&api, "[fake:echo] what is the code word", "t2").unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    wait_gone(old);
    assert_ne!(live_session_pid(dir.path()), old);

    let handoff = wait_handoff(&api, "global", None, "context");
    let echo = reply_of(&api, &global(), id_of(&sent));
    assert!(echo.contains(&handoff.summary), "{echo}");
}

/// A session process that is killed is rebuilt on the next turn from the record: the brief and the
/// exchanges of the conversation.
#[cfg(unix)]
#[test]
fn a_killed_session_process_is_rebuilt_from_the_record_on_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    api.dispatch(
        "memory.set",
        json!({
            "kind": "brief",
            "scope": "global",
            "key": "goal",
            "text": "Ship the ember fix.",
            "idempotency_key": "m1",
        }),
    )
    .unwrap();
    send(&api, "remember the code word ember", "t1").unwrap();
    settled(&api, &global());
    let old = live_session_pid(dir.path());

    kill_hard(old);
    wait_gone(old);
    let sent = send(&api, "[fake:echo] what is the code word", "t2").unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    assert_ne!(
        live_session_pid(dir.path()),
        old,
        "a fresh process replaced the killed one"
    );

    let echo = reply_of(&api, &global(), id_of(&sent));
    assert!(
        echo.contains("remember the code word ember"),
        "history: {echo}"
    );
    assert!(echo.contains("Ship the ember fix."), "brief: {echo}");
}

/// Each orchestrator has its own session, and its own brief and handoffs. Rotating one does not
/// touch the other.
#[test]
fn two_orchestrators_keep_separate_sessions_briefs_and_handoffs() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    register_coordinator_project(&api, "p1");
    for (target, key, text) in [
        (global(), "g1", "remember ember-global"),
        (project("p1"), "p1", "remember ember-project"),
    ] {
        send_to(&api, &target, text, key, "restricted").unwrap();
        settled(&api, &target);
    }
    wait_for_sessions(dir.path(), 2);
    for (kind, id, text) in [
        ("global", None, "Global goal: ember-global."),
        ("project", Some("p1"), "Project goal: ember-project."),
    ] {
        api.dispatch(
            "memory.set",
            json!({
                "kind": "brief",
                "scope": if id.is_some() { "project:p1" } else { "global" },
                "key": kind,
                "text": text,
                "idempotency_key": format!("brief-{kind}"),
            }),
        )
        .unwrap();
    }

    let project_sent = send_to(&api, &project("p1"), "[fake:echo] status", "p2", "auto").unwrap();
    let project_page = settled(&api, &project("p1"));
    assert_eq!(project_page["turn"]["state"], "completed", "{project_page}");
    let project_echo = reply_of(&api, &project("p1"), id_of(&project_sent));
    assert!(
        project_echo.contains("Project goal: ember-project."),
        "{project_echo}"
    );
    assert!(
        !project_echo.contains("Global goal: ember-global."),
        "{project_echo}"
    );
    wait_handoff(&api, "project", Some("p1"), "config");
    assert!(
        api.store
            .latest_session_handoff("global", None)
            .unwrap()
            .is_none(),
        "the project's rotation left the global scope alone"
    );
}

/// With a cap of two, a third orchestrator evicts the session that has been idle longest, after a
/// handoff turn. Its next turn still starts with that handoff and its history.
#[test]
fn the_session_cap_evicts_the_idle_longest_session_with_a_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    cap_live_sessions(&api, 2);
    add_workstream(&api, "w1");
    register_coordinator_project(&api, "p1");

    send(&api, "remember ember-global", "g1").unwrap();
    settled(&api, &global());
    send_to(
        &api,
        &workstream("w1"),
        "remember ember-workstream",
        "w1",
        "restricted",
    )
    .unwrap();
    settled(&api, &workstream("w1"));
    send_to(
        &api,
        &project("p1"),
        "remember ember-project",
        "p1",
        "restricted",
    )
    .unwrap();
    settled(&api, &project("p1"));

    wait_handoff(&api, "global", None, "cap");
    wait_for_sessions(dir.path(), 2);

    let sent = send(&api, "[fake:echo] what is the code word", "g2").unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    let echo = reply_of(&api, &global(), id_of(&sent));
    assert!(
        echo.contains("Handoff from this conversation's previous session"),
        "{echo}"
    );
    assert!(echo.contains("remember ember-global"), "{echo}");
    wait_for_sessions(dir.path(), 2);
}

/// Clearing a conversation ends its session with no handoff, and the next turn starts fresh.
#[test]
fn clearing_a_conversation_drops_its_session_and_the_next_turn_starts_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send(&api, "remember the code word ember", "t1").unwrap();
    settled(&api, &global());
    let old = live_session_pid(dir.path());

    api.dispatch(
        "conversations.clear",
        json!({"target": global(), "idempotency_key": "c1"}),
    )
    .unwrap();
    wait_for_sessions(dir.path(), 0);
    wait_gone(old);

    let sent = send(&api, "[fake:echo] what is the code word", "t2").unwrap();
    let page_after = settled(&api, &global());
    assert_eq!(page_after["turn"]["state"], "completed", "{page_after}");
    assert_ne!(live_session_pid(dir.path()), old);
    let echo = reply_of(&api, &global(), id_of(&sent));
    assert!(!echo.contains("remember the code word ember"), "{echo}");
}

/// Removing a coordinator ends its project's session.
#[test]
fn removing_a_coordinator_drops_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    register_coordinator_project(&api, "p1");
    send_to(
        &api,
        &project("p1"),
        "remember ember-project",
        "p1",
        "restricted",
    )
    .unwrap();
    settled(&api, &project("p1"));
    let old = live_session_pid(dir.path());

    api.dispatch(
        "coordinator.remove",
        json!({"project_id": "p1", "idempotency_key": "r1"}),
    )
    .unwrap();
    wait_for_sessions(dir.path(), 0);
    wait_gone(old);
}

/// A daemon shutdown stops each live session with a handoff, and its process goes.
#[test]
fn shutdown_hands_off_each_live_session_and_ends_its_process() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send(&api, "remember the code word ember", "t1").unwrap();
    settled(&api, &global());
    let old = live_session_pid(dir.path());

    api.shutdown();

    wait_handoff(&api, "global", None, "shutdown");
    wait_gone(old);
}

/// The OMP flags the wrapper's `--help` lists: every flag the chat argv passes.
#[cfg(unix)]
const OMP_HELP_FLAGS: [&str; 10] = [
    "--mode",
    "--approval-mode",
    "--tools",
    "--config",
    "--model",
    "--thinking",
    "--session-dir",
    "--resume",
    "--plan",
    "--append-system-prompt",
];

/// The file the OMP wrapper appends each launch's argv to.
#[cfg(unix)]
const OMP_ARGS_LOG: &str = "omp-args.log";

/// The OMP program: a shell wrapper that answers `--version` as OMP 19.4.0 and `--help` with the
/// flags the chat argv passes. It appends each launch's argv to the log and runs the fake for
/// everything else, so the fake's `models --json`, login and RPC personality serve OMP.
#[cfg(unix)]
fn omp_program(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("omp");
    let help: String = OMP_HELP_FLAGS
        .iter()
        .map(|flag| format!("echo '  {flag} <value>'\n"))
        .collect();
    let script = format!(
        "#!/bin/sh\n\
         case \"$1\" in\n\
         --version) echo omp/19.4.0; exit 0 ;;\n\
         --help) echo 'Usage: omp [options]'\n{help}exit 0 ;;\n\
         esac\n\
         echo \"$*\" >> '{log}'\n\
         exec '{fake}' \"$@\"\n",
        log = dir.join(OMP_ARGS_LOG).display(),
        fake = fake_agent().display(),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    // As the Copilot wrapper waits: a file written while another test forks can stay busy.
    for _ in 0..100 {
        let started = std::process::Command::new(&path)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok();
        if started {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    path
}

/// A daemon whose chat turns can run OMP through the wrapper. OMP keeps sessions when `sessions`
/// says so. No agent is configured, so a message without a selection takes the default order,
/// which reaches the fake Claude and never OMP.
#[cfg(unix)]
fn omp_api(dir: &Path, sessions: bool) -> DaemonApi {
    let mut api = DaemonApi::new(dir).unwrap();
    set_read_only_tools(&api, false);
    let mut exec = ExecutorConfig::for_data_dir(dir);
    exec.omp_program = Some(omp_program(dir));
    exec.claude_program = Some(fake_agent());
    exec.codex_program = Some(dir.join("no-such-codex"));
    exec.catalog_timeout = Duration::from_secs(5);
    exec.catalog_wait = Duration::from_secs(10);
    let mut config = ConversationConfig::for_data_dir(dir);
    config.agent = None;
    config.model = None;
    config.effort = None;
    config.session_agents = if sessions { vec![OMP] } else { Vec::new() };
    config.session_idle_override = Some(Duration::from_secs(60));
    config.claude_home = Some(dir.join("claude-home"));
    config.copilot_home = Some(dir.join("copilot-home"));
    let runtime = Arc::new(AgentRuntime::new(
        exec,
        Arc::default(),
        config,
        api.store.clone(),
    ));
    let pinned = !runtime.pins().is_empty();
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        runtime,
        Arc::new(StoreWorkstreams(api.store.clone())),
        pinned,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );
    api
}

/// Sends `text` to the global conversation with `selection` (when given) and `mode`. The send
/// answers `Conflict` while its selection is still being read, and is retried with the same key.
#[cfg(unix)]
fn send_with(
    api: &DaemonApi,
    selection: Option<Value>,
    mode: Value,
    text: &str,
    key: &str,
) -> Value {
    let mut params =
        json!({"target": global(), "text": text, "idempotency_key": key, "mode": mode});
    if let Some(selection) = selection {
        params["selection"] = selection;
    }
    let deadline = Instant::now() + WAIT;
    loop {
        match api.dispatch("conversations.send", params.clone()) {
            Ok(sent) => return sent,
            Err(RpcError::Conflict) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(error) => panic!("the send was refused: {error:?}"),
        }
    }
}

/// The argv of each OMP chat launch the wrapper logged, in order. A chat launch always names its
/// session directory; the catalog's login probes launch OMP without one.
#[cfg(unix)]
fn omp_chat_launches(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join(OMP_ARGS_LOG))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("--mode rpc-ui") && line.contains("--session-dir"))
        .map(str::to_owned)
        .collect()
}

/// A message that chooses OMP streams the reply of a one-shot OMP process, which is closed when
/// its turn ends.
#[cfg(unix)]
#[test]
fn an_omp_message_streams_its_reply_through_a_one_shot_process() {
    let dir = tempfile::tempdir().unwrap();
    let api = omp_api(dir.path(), false);
    let sent = send_with(
        &api,
        Some(json!({"agent": "omp"})),
        json!({"permission": "restricted"}),
        "hello",
        "t1",
    );
    let page = settled(&api, &global());
    assert_eq!(page["turn"]["state"], "completed", "{page}");
    assert!(reply_of(&api, &global(), id_of(&sent)).contains("omp reply to: hello"));
    let launches = omp_chat_launches(dir.path());
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(
        launches[0].contains("--approval-mode always-ask --tools read,grep,find --session-dir ")
    );
}

/// A plan message at Auto reaches OMP with its level's approval mode and config, the plan flag,
/// and the model and thinking level the user chose.
#[cfg(unix)]
#[test]
fn an_omp_plan_message_at_auto_reaches_omp_with_its_plan_model_and_thinking_flags() {
    let dir = tempfile::tempdir().unwrap();
    let api = omp_api(dir.path(), false);
    send_with(
        &api,
        Some(json!({
            "agent": "omp",
            "model": "anthropic/claude-sonnet-4-5",
            "effort": "medium"
        })),
        json!({"permission": "auto", "work": "plan"}),
        "plan it",
        "t1",
    );
    let page = settled(&api, &global());
    assert_eq!(page["turn"]["state"], "completed", "{page}");
    let launches = omp_chat_launches(dir.path());
    assert_eq!(launches.len(), 1, "{launches:?}");
    assert!(launches[0].contains("--approval-mode write --config "));
    assert!(launches[0]
        .contains("--plan --model anthropic/claude-sonnet-4-5 --thinking medium --session-dir "));
}

/// An OMP session keeps one process across turns, and the second turn reaches that process.
#[cfg(unix)]
#[test]
fn an_omp_session_keeps_one_process_across_turns() {
    let dir = tempfile::tempdir().unwrap();
    let api = omp_api(dir.path(), true);
    send_with(
        &api,
        Some(json!({"agent": "omp"})),
        json!({"permission": "restricted"}),
        "first",
        "t1",
    );
    assert_eq!(settled(&api, &global())["turn"]["state"], "completed");
    let pid = live_session_pid(dir.path());
    let second = send_with(
        &api,
        Some(json!({"agent": "omp"})),
        json!({"permission": "restricted"}),
        "second",
        "t2",
    );
    let page = settled(&api, &global());
    assert_eq!(page["turn"]["state"], "completed", "{page}");
    assert_eq!(registered_pids(dir.path()), [pid]);
    assert!(reply_of(&api, &global(), id_of(&second)).contains("omp reply to: second"));
    assert_eq!(omp_chat_launches(dir.path()).len(), 1);
}

/// A message that names no agent is answered by the default agent, and no OMP process starts.
#[cfg(unix)]
#[test]
fn a_message_without_a_selection_is_answered_by_the_default_agent_and_never_by_omp() {
    let dir = tempfile::tempdir().unwrap();
    let api = omp_api(dir.path(), false);
    // Claude's Restricted option: the default agent is Claude, and it knows no `restricted` option.
    send_with(&api, None, json!({"permission": "dontAsk"}), "hello", "t1");
    let page = settled(&api, &global());
    assert_eq!(page["turn"]["state"], "completed", "{page}");
    assert!(omp_chat_launches(dir.path()).is_empty());
}

/// A daemon shutdown stops an OMP session with a handoff through its RPC channel, and its process
/// goes.
#[cfg(unix)]
#[test]
fn shutdown_hands_off_an_omp_session_and_ends_its_process() {
    let dir = tempfile::tempdir().unwrap();
    let api = omp_api(dir.path(), true);
    send_with(
        &api,
        Some(json!({"agent": "omp"})),
        json!({"permission": "restricted"}),
        "remember the code word ember",
        "t1",
    );
    settled(&api, &global());
    let old = live_session_pid(dir.path());
    api.shutdown();
    wait_handoff(&api, "global", None, "shutdown");
    wait_gone(old);
}

/// A Copilot session keeps one process across turns. Stopping it removes the Copilot state the
/// session left: its folder and its operation lock.
#[cfg(unix)]
#[test]
fn a_copilot_session_reuses_its_process_and_removes_its_state_on_stop() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api_for(dir.path(), Duration::from_secs(60), GITHUB_COPILOT);
    // The session id the fake's ACP server answers with: the folder and lock a stop must remove.
    let session = "01a1b721-1f91-7393-ae1d-6aace8e4646a";
    let state = dir.path().join("copilot-home").join("session-state");
    let lock = state
        .join(".session-operation-locks")
        .join(format!("{session}.lock"));
    std::fs::create_dir_all(state.join(session)).unwrap();
    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, "").unwrap();

    send(&api, "remember the code word ember", "c1").unwrap();
    let first = settled(&api, &global());
    assert_eq!(first["turn"]["state"], "completed", "{first}");
    let pid = live_session_pid(dir.path());
    send(&api, "[fake:echo] what is the code word", "c2").unwrap();
    let second = settled(&api, &global());
    assert_eq!(second["turn"]["state"], "completed", "{second}");
    assert_eq!(
        live_session_pid(dir.path()),
        pid,
        "the second turn ran in the first turn's process"
    );

    api.dispatch(
        "conversations.clear",
        json!({"target": global(), "idempotency_key": "c3"}),
    )
    .unwrap();
    wait_for_sessions(dir.path(), 0);
    wait_gone(pid);
    let deadline = Instant::now() + WAIT;
    while state.join(session).exists() || lock.exists() {
        assert!(
            Instant::now() < deadline,
            "the stopped session left its Copilot state behind"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A session whose agent did not advertise image prompts refuses a turn's images before writing
/// them. The turn fails as `images_unsupported`, not as a runtime failure, and the process, which
/// holds the conversation's context, serves the next text turn.
#[cfg(unix)]
#[test]
fn a_copilot_session_without_image_support_refuses_images_and_keeps_its_process() {
    let dir = tempfile::tempdir().unwrap();
    let copilot = copilot_wrapper(dir.path(), "export FAKE_AGENT_ACP_NO_IMAGES=1\n");
    let api = session_api_with(dir.path(), Duration::from_secs(60), GITHUB_COPILOT, copilot);

    send(&api, "remember the code word ember", "c1").unwrap();
    let first = settled(&api, &global());
    assert_eq!(first["turn"]["state"], "completed", "{first}");
    let pid = live_session_pid(dir.path());

    settle(&api);
    api.dispatch(
        "conversations.send",
        json!({
            "target": global(),
            "text": "look at this",
            "idempotency_key": "c2",
            "permission": "restricted",
            "images": [{"mime_type": "image/png", "data": "iVBORw0KGgoAAAAA"}],
        }),
    )
    .unwrap();
    let refused = settled(&api, &global());
    assert_eq!(refused["turn"]["state"], "failed", "{refused}");
    assert_eq!(
        refused["turn"]["error_code"], "images_unsupported",
        "{refused}"
    );
    assert_eq!(
        live_session_pid(dir.path()),
        pid,
        "the refused turn left the session's process running"
    );

    send(&api, "[fake:echo] what is the code word", "c3").unwrap();
    let third = settled(&api, &global());
    assert_eq!(third["turn"]["state"], "completed", "{third}");
    assert_eq!(live_session_pid(dir.path()), pid);
}

/// An image turn whose session folder cannot be made fails as `runtime_failed`. The runtime has room,
/// so it must not tell the person to wait for other conversations with `runtime_busy`.
#[cfg(unix)]
#[test]
fn an_image_turn_whose_session_folder_cannot_be_made_fails_instead_of_reporting_busy() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api_for(dir.path(), Duration::from_secs(60), GITHUB_COPILOT);
    let scratch = ConversationConfig::for_data_dir(dir.path()).scratch;
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::write(&scratch, "not a folder").unwrap();

    settle(&api);
    api.dispatch(
        "conversations.send",
        json!({
            "target": global(),
            "text": "look at this",
            "idempotency_key": "c1",
            "permission": "restricted",
            "images": [{"mime_type": "image/png", "data": "iVBORw0KGgoAAAAA"}],
        }),
    )
    .unwrap();
    let failed = settled(&api, &global());
    assert_eq!(failed["turn"]["state"], "failed", "{failed}");
    assert_eq!(failed["turn"]["error_code"], "runtime_failed", "{failed}");
}

/// Sends `text` with the actions capability negotiated, as the desktop does. A chat turn and a
/// wake turn then share one session key, so a wake joins the session the chat keeps.
fn send_negotiated(
    api: &DaemonApi,
    target: &Value,
    text: &str,
    key: &str,
    permission: &str,
) -> Result<Value, RpcError> {
    settle(api);
    api.dispatch_in(
        "conversations.send",
        json!({"target": target, "text": text, "idempotency_key": key, "permission": permission}),
        &CallContext::new(&[Capability::OrchestratorActions]),
    )
}

/// Starts a wake of `kind` in `target` on `route` with one event line, and returns its turn id.
fn wake_turn(
    api: &DaemonApi,
    target: &ConversationTarget,
    id: &str,
    kind: WakeKind,
    text: &str,
    route: WakeRoute,
) -> String {
    let brief = WakeBrief {
        events: vec![text.to_owned()],
        kinds: vec![kind],
        may_be_quiet: false,
        open_items: Vec::new(),
    };
    api.conversations
        .start_wake(target, id, &brief, None, route)
        .unwrap()
        .turn
        .id
}

/// The reply a turn stored. Read from the store: a transcript page is bounded and oldest first.
fn reply_text(api: &DaemonApi, turn_id: &str) -> String {
    api.store.turn_reply_text(turn_id, 1 << 20).unwrap()
}

/// The turn of `target` once it has settled, which must have completed.
fn completed(api: &DaemonApi, target: &Value) -> Value {
    let page = settled(api, target);
    assert_eq!(page["turn"]["state"], "completed", "{page}");
    page
}

/// Waits for a session process the daemon did not know before, and returns it.
fn wait_new_session(dir: &Path, before: &[u32]) -> u32 {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(pid) = registered_pids(dir)
            .into_iter()
            .find(|pid| !before.contains(pid))
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "no new session process");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// A candidate's wake runs one-shot at Restricted, in a process of its own. A failure's wake joins
/// the live session the chat keeps, at the chat's level.
#[test]
fn a_candidate_wake_runs_one_shot_and_a_failure_wake_joins_the_live_session() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send_negotiated(
        &api,
        &global(),
        "remember the code word ember",
        "t1",
        "restricted",
    )
    .unwrap();
    settled(&api, &global());
    let session = live_session_pid(dir.path());

    let candidate = wake_turn(
        &api,
        &ConversationTarget::Global,
        "w-candidate",
        WakeKind::CandidateReady,
        "[fake:echo] candidate ready",
        WakeRoute::OneShot,
    );
    let page = completed(&api, &global());
    assert_eq!(id_of(&page), candidate, "{page}");
    assert_eq!(page["turn"]["permission_level"], "restricted", "{page}");
    let reply = reply_text(&api, &candidate);
    assert!(
        reply.contains("remember the code word ember"),
        "a one-shot turn reads the history: {reply}"
    );
    assert_eq!(
        live_session_pid(dir.path()),
        session,
        "the one-shot wake left the session alone"
    );

    let failure = wake_turn(
        &api,
        &ConversationTarget::Global,
        "w-failed",
        WakeKind::TaskFailed,
        "[fake:echo] task failed",
        WakeRoute::Session,
    );
    let page = completed(&api, &global());
    assert_eq!(id_of(&page), failure, "{page}");
    assert_eq!(page["turn"]["permission_level"], "restricted", "{page}");
    let reply = reply_text(&api, &failure);
    assert!(reply.contains("task failed"), "{reply}");
    // The one-shot reply echoes its prompt, so the session's catch-up carries that history too.
    assert_eq!(
        live_session_pid(dir.path()),
        session,
        "the failure wake joined the live session"
    );
}

/// A chat on Auto keeps an Auto session, and a failure's wake joins it at Auto.
#[test]
fn a_session_wake_runs_at_the_chats_auto_level_in_its_session() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    send_negotiated(
        &api,
        &global(),
        "remember the code word ember",
        "a1",
        "auto",
    )
    .unwrap();
    settled(&api, &global());
    let session = live_session_pid(dir.path());

    let failure = wake_turn(
        &api,
        &ConversationTarget::Global,
        "w-auto",
        WakeKind::TaskFailed,
        "[fake:echo] task failed",
        WakeRoute::Session,
    );
    let page = completed(&api, &global());
    assert_eq!(id_of(&page), failure, "{page}");
    assert_eq!(page["turn"]["permission_level"], "auto", "{page}");
    assert_eq!(
        live_session_pid(dir.path()),
        session,
        "the wake joined the Auto session"
    );
}

/// One orchestrator of the retention scenario: its target, the memory scope of its brief, the
/// scope its handoffs are kept under, and the constraint word it is given.
struct Scope {
    target: ConversationTarget,
    json: Value,
    memory: &'static str,
    handoff: (&'static str, Option<&'static str>),
    token: &'static str,
}

/// Runs the constraint scenario for one orchestrator and returns its closing answer. The constraint
/// is stated in a user turn; ten reporting wakes join the session; then the constraint is asked for
/// mid-session, one-shot, after a forced rotation and after a crash. Each answer holds the
/// constraint and the brief.
#[cfg(unix)]
fn keeps_its_constraint(api: &DaemonApi, dir: &Path, scope: &Scope) -> String {
    let token = scope.token;
    let key = |step: &str| format!("{token}-{step}");
    api.dispatch(
        "memory.set",
        json!({
            "kind": "brief",
            "scope": scope.memory,
            "key": "goal",
            "text": format!("Goal for {token}: ship it."),
            "idempotency_key": key("brief"),
        }),
    )
    .unwrap();

    // The constraint, stated in a user turn, starts the session.
    let before = registered_pids(dir);
    send_negotiated(
        api,
        &scope.json,
        &format!("Constraint {token}: keep billing untouched."),
        &key("state"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    let session = wait_new_session(dir, &before);

    // Ten reporting wakes join the same session at the chat's level.
    for i in 0..10 {
        wake_turn(
            api,
            &scope.target,
            &format!("{token}-wake-{i}"),
            WakeKind::CoordinatorReport,
            &format!("Report {i} for {token}."),
            WakeRoute::Session,
        );
        completed(api, &scope.json);
    }
    assert!(
        registered_pids(dir).contains(&session),
        "the wakes kept the session process"
    );

    // Mid-session: the same process still holds the constraint.
    let recall = send_negotiated(
        api,
        &scope.json,
        "[fake:recall] what do you hold",
        &key("recall"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    let held = reply_text(api, id_of(&recall));
    assert!(
        held.contains(&format!("Constraint {token}")),
        "mid-session: {held}"
    );
    assert!(
        registered_pids(dir).contains(&session),
        "the recall ran in the same process"
    );

    // One-shot: with the read-only tools view on, a chat turn runs in a process of its own. Its
    // prompt carries the history the wakes did not push out, and the brief.
    set_read_only_tools(api, true);
    let one_shot = send_negotiated(
        api,
        &scope.json,
        "[fake:echo] what is my constraint",
        &key("oneshot"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    set_read_only_tools(api, false);
    let answer = reply_text(api, id_of(&one_shot));
    assert!(
        answer.contains(&format!("Constraint {token}")),
        "one-shot history: {answer}"
    );
    assert!(
        answer.contains(&format!("Goal for {token}")),
        "one-shot brief: {answer}"
    );
    assert!(
        registered_pids(dir).contains(&session),
        "the one-shot turn left the session alone"
    );

    // Rotation: a context threshold replaces the session before its next turn. The old session's
    // handoff carries the constraint, and the new session starts with it and the brief.
    send_negotiated(
        api,
        &scope.json,
        "[fake:context:160000] keep going",
        &key("context"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    let before = registered_pids(dir);
    let rotate = send_negotiated(
        api,
        &scope.json,
        "[fake:echo] what is my constraint",
        &key("rotate"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    let handoff = wait_handoff(api, scope.handoff.0, scope.handoff.1, "context");
    assert!(
        handoff.summary.contains(&format!("Constraint {token}")),
        "handoff: {}",
        handoff.summary
    );
    let rotated = wait_new_session(dir, &before);
    let answer = reply_text(api, id_of(&rotate));
    assert!(
        answer.contains(&handoff.summary),
        "rotation handoff: {answer}"
    );
    assert!(
        answer.contains(&format!("Goal for {token}")),
        "rotation brief: {answer}"
    );

    // Crash: a killed process is rebuilt from the record, with the brief and the history.
    kill_hard(rotated);
    wait_gone(rotated);
    let before = registered_pids(dir);
    let rebuilt = send_negotiated(
        api,
        &scope.json,
        "[fake:echo] what is my constraint",
        &key("crash"),
        "restricted",
    )
    .unwrap();
    completed(api, &scope.json);
    assert_ne!(wait_new_session(dir, &before), rotated);
    let answer = reply_text(api, id_of(&rebuilt));
    assert!(
        answer.contains(&format!("Constraint {token}")),
        "rebuilt history: {answer}"
    );
    assert!(
        answer.contains(&format!("Goal for {token}")),
        "rebuilt brief: {answer}"
    );
    answer
}

/// A constraint a user states is kept by its own orchestrator through reporting wakes, a one-shot
/// turn, a forced rotation and a crash. The global, workstream and project orchestrators each keep
/// their own constraint and never another's.
#[cfg(unix)]
#[test]
fn each_orchestrator_keeps_its_own_constraint_through_wakes_rotation_and_a_crash() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    add_workstream(&api, "w1");
    register_coordinator_project(&api, "p1");
    let scopes = [
        Scope {
            target: ConversationTarget::Global,
            json: global(),
            memory: "global",
            handoff: ("global", None),
            token: "ember-global",
        },
        Scope {
            target: ConversationTarget::Workstream("w1".into()),
            json: workstream("w1"),
            memory: "workstream:w1",
            handoff: ("workstream", Some("w1")),
            token: "ember-workstream",
        },
        Scope {
            target: ConversationTarget::Project("p1".into()),
            json: project("p1"),
            memory: "project:p1",
            handoff: ("project", Some("p1")),
            token: "ember-project",
        },
    ];
    for scope in &scopes {
        let answer = keeps_its_constraint(&api, dir.path(), scope);
        assert!(
            answer.contains(&format!("Constraint {}", scope.token)),
            "{answer}"
        );
        for other in scopes.iter().filter(|other| other.token != scope.token) {
            assert!(
                !answer.contains(&format!("Constraint {}", other.token)),
                "{} leaked into {}: {answer}",
                other.token,
                scope.token
            );
        }
    }
}

/// An Auto session turn never tells the model that read-only MCP tools are available, even when
/// the read-only tools setting is on, because no per-turn MCP server is wired to a session.
#[cfg(unix)]
#[test]
fn an_auto_session_turn_omits_the_read_only_tools_line_even_with_mcp_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let api = session_api(dir.path(), Duration::from_secs(60));
    set_read_only_tools(&api, true);
    let target = global();
    let sent = send_to(&api, &target, "[fake:echo]", "auto-no-mcp", "auto").unwrap();
    settled(&api, &target);
    let reply = reply_of(&api, &target, id_of(&sent));
    assert!(
        !registered_pids(dir.path()).is_empty(),
        "auto turn should run in a session"
    );
    assert!(
        reply.contains("APP STATE"),
        "fake:echo should echo the full prompt: {reply}"
    );
    assert!(
        !reply.contains("Read-only tools may be available:"),
        "auto session prompt should not advertise unwired MCP tools: {reply}"
    );
}

/// An image turn runs on a route its agent can carry images on. The send pre-check and the route read
/// the same facts, so this table is what both decide.
#[test]
fn images_ride_only_the_routes_their_agent_can_carry() {
    let plain = RouteFacts {
        offers_tools: false,
        wake: false,
        reads_report: false,
        wake_routed: false,
        files: false,
    };
    let with_tools = RouteFacts {
        offers_tools: true,
        ..plain
    };
    // OMP, Claude Code and Codex carry images on either route. Copilot carries them in its session only.
    assert_eq!(image_refusal(OMP, false), None);
    assert_eq!(image_refusal(OMP, true), None);
    assert_eq!(image_refusal(CLAUDE, false), None);
    assert_eq!(image_refusal(CLAUDE, true), None);
    assert_eq!(image_refusal(CODEX, true), None);
    assert_eq!(image_refusal(CODEX, false), None);
    // GitHub Copilot carries images in its session only.
    assert_eq!(image_refusal(GITHUB_COPILOT, true), None);
    assert!(image_refusal(GITHUB_COPILOT, false).is_some());
    // A Restricted turn offered the read-only tools runs one-shot, so Copilot refuses its images.
    let session = |tier: PermissionLevel, facts: RouteFacts| {
        session_route_allowed(
            &[GITHUB_COPILOT],
            GITHUB_COPILOT,
            Some("model"),
            tier,
            facts,
        )
    };
    assert!(session(PermissionLevel::Restricted, plain));
    assert!(!session(PermissionLevel::Restricted, with_tools));
    assert!(session(PermissionLevel::Auto, with_tools));
    assert!(image_refusal(
        GITHUB_COPILOT,
        session(PermissionLevel::Restricted, with_tools)
    )
    .is_some());
}

/// A turn with files runs one-shot, in the turn directory its files are written to, so no session route takes
/// it. The send pre-check and the route read the same facts, so this holds for both.
#[test]
fn a_turn_with_files_never_takes_a_session_route() {
    let plain = RouteFacts {
        offers_tools: false,
        wake: false,
        reads_report: false,
        wake_routed: false,
        files: false,
    };
    let with_files = RouteFacts {
        files: true,
        ..plain
    };
    assert!(session_route_allowed(
        &[CLAUDE],
        CLAUDE,
        None,
        PermissionLevel::Auto,
        plain
    ));
    assert!(!session_route_allowed(
        &[CLAUDE],
        CLAUDE,
        None,
        PermissionLevel::Auto,
        with_files
    ));
    assert!(!session_route_allowed(
        &[GITHUB_COPILOT],
        GITHUB_COPILOT,
        Some("model"),
        PermissionLevel::Restricted,
        with_files
    ));
}
