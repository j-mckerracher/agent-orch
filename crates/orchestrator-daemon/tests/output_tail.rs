//! `sessions.output_tail` over IPC against the real `orchestrator-daemon`
//! binary (DPES-848): a task's agent stderr reaches the in-memory output ring,
//! and the limit semantics hold through the client. The fake Codex is the
//! `fake_agent` example; `[fake:stderr]` in the objective makes it write one
//! diagnostic line to stderr. Runs on Unix and Windows.

mod support;

use orchestrator_ipc::Client;
use serde_json::json;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};
use support::process::{connect, Daemon, Layout};
use support::seed;

const STDERR_MARKER: &str = "fake_agent stderr marker";
const TASK_DEADLINE: Duration = Duration::from_secs(30);

/// The example binary built next to the test binary. `cargo test` builds it.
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

fn wait_for_state(client: &mut Client, task_id: &str, state: &str) {
    let deadline = Instant::now() + TASK_DEADLINE;
    loop {
        let task = client.tasks_get(task_id).unwrap();
        if task["state"] == state {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "task {task_id} did not reach {state}; it is {}",
            task["state"]
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn task_stderr_reaches_output_tail_and_limit_applies() {
    let layout = Layout::new();
    seed::init_repo(&layout.repo);
    seed::install_pstack_plugin(&layout.home);
    let agent = fake_agent();
    let _daemon =
        Daemon::start_with_env(&layout, &[("AGENT_ORCH_CODEX_PROGRAM", agent.as_os_str())]);
    let mut client = connect(&layout.data);
    let project = client
        .projects_register(&layout.repo.display().to_string())
        .unwrap();
    let project_id = project["id"].as_str().unwrap().to_owned();
    let submitted = client
        .tasks_submit(json!({
            "idempotency_key": "output-tail",
            "contract": {
                "execution_target": "local",
                "project_id": project_id,
                "parent_id": null,
                "objective": "[fake:stderr] reply after one diagnostic line",
                "kind": "Investigate",
                "agent": "codex",
                "dependencies": [],
                "verification": "None",
                "delivery": "ReportOnly",
                "autonomy": "WorkspaceWrites",
                "max_retries": 0,
                "max_repairs": 0,
                "profile": "standard"
            }
        }))
        .unwrap();
    let task_id = submitted["contract"]["id"].as_str().unwrap().to_owned();
    wait_for_state(&mut client, &task_id, "Succeeded");

    let sessions = client.sessions_list(Some(task_id.as_str())).unwrap();
    assert_eq!(sessions.as_array().unwrap().len(), 1);
    let session_id = sessions[0]["session"]["id"].as_str().unwrap().to_owned();

    // Assertion messages name fields only: the stderr text must not reach the log.
    // The reply echoes the brief, so the stderr line sits past the default 40-line tail.
    let tail = client
        .sessions_output_tail(&task_id, &session_id, Some(100), None)
        .unwrap();
    assert_eq!(tail["available"], true);
    assert_eq!(tail["ended"], true);
    let lines = tail["lines"].as_array().unwrap();
    let stderr: Vec<_> = lines
        .iter()
        .filter(|line| line["stream"] == "stderr")
        .collect();
    assert_eq!(stderr.len(), 1, "expected one stderr line");
    assert!(
        stderr[0]["text"].as_str().unwrap().contains(STDERR_MARKER),
        "stderr line lacks the marker"
    );
    assert!(
        lines.iter().any(|line| line["stream"] == "stdout"
            && line["text"]
                .as_str()
                .is_some_and(|text| text.contains("fake reply to:"))),
        "no stdout line carries the agent message"
    );

    let one = client
        .sessions_output_tail(&task_id, &session_id, Some(1), None)
        .unwrap();
    assert_eq!(one["lines"].as_array().unwrap().len(), 1);
    assert_eq!(one["truncated_lines"], true);
}
