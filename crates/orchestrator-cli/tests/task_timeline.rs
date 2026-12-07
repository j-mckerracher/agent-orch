//! Black-box checks for `orchestrator-cli timeline` (DPES-749): the JSON golden, the table, no
//! prompt or command text in either, and a failure for an unknown task.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};
use orchestrator_store::{SqliteStore, Store};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const CLI: &str = env!("CARGO_BIN_EXE_orchestrator-cli");
const STORE_FILE: &str = "store.sqlite";
const TASK: &str = "task-1";
const ATTEMPT: &str = "task-1-attempt-1";
const SESSION: &str = "session-1";
const COMMAND: &str = "cargo test --workspace";
const EXPECTED_TABLE: &str = "\
| seq | at | kind | detail |
| --- | --- | --- | --- |
| 1 | 2026-01-03T04:05:01Z | task.created | state=Created |
| 2 | 2026-01-03T04:05:02Z | task.transition | state=Queued |
| 3 | 2026-01-03T04:05:03Z | attempt.created | state=Pending |
| 4 | 2026-01-03T04:05:04Z | task.transition | state=Running |
| 5 | 2026-01-03T04:05:05Z | attempt.state_changed | state=Running |
| 6 | 2026-01-03T04:05:06Z | session.created | state=Spawning |
| 7 | 2026-01-03T04:05:07Z | session.state_changed | state=Running |
| 8 | 2026-01-03T04:05:08Z | tool.call_started | tool_name=shell |
| 9 | 2026-01-03T04:05:09Z | tool.call_finished | duration_ms=420, success=true |
";

fn task_contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "metadata-only task timeline".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    }
}

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

/// Seeds one task through the store's public API and returns the store file. `command` is the
/// shell command recorded on the tool call.
fn seed_store(data_dir: &Path, command: &str) -> PathBuf {
    let db_path = data_dir.join(STORE_FILE);
    let store = SqliteStore::new(&db_path).expect("open SQLite store");
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .expect("register project");
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    store
        .transition(TASK, TaskEvent::Admit)
        .expect("admit task");
    store
        .add_attempt(
            TASK,
            &Attempt {
                id: ATTEMPT.into(),
                task_id: TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    store
        .transition(TASK, TaskEvent::ExecutionStarted)
        .expect("start execution");
    store
        .update_attempt_state(TASK, ATTEMPT, AttemptState::Running)
        .expect("run attempt");
    store
        .add_session(
            TASK,
            &Session {
                id: SESSION.into(),
                attempt_id: ATTEMPT.into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .expect("add session");
    store
        .update_session_state(TASK, SESSION, SessionState::Running)
        .expect("run session");
    store
        .record_tool_call_started(TASK, SESSION, "toolu_1", "shell", command)
        .expect("record tool call started");
    store
        .record_tool_call_finished(TASK, SESSION, "toolu_1", true, Some(420))
        .expect("record tool call finished");
    db_path
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

/// Gives every journal row of `TASK` a fixed write time, so the `at` column is deterministic.
fn pin_deterministic_timestamps(db_path: &Path) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("open raw sqlite connection");
        let sequences = sqlx::query_scalar::<_, i64>(
            "SELECT sequence FROM durable_events WHERE task_id = ? ORDER BY sequence",
        )
        .bind(TASK)
        .fetch_all(&mut connection)
        .await
        .expect("read task sequences");
        for (index, sequence) in sequences.into_iter().enumerate() {
            let timestamp = format!("2026-01-03 04:05:{:02}", index + 1);
            sqlx::query("UPDATE durable_events SET created_at = ? WHERE sequence = ?")
                .bind(timestamp)
                .bind(sequence)
                .execute(&mut connection)
                .await
                .expect("pin created_at");
        }
        connection.close().await.expect("close raw connection");
    });
}

/// Appends one raw journal row of `kind`, bypassing the store's write-path sanitizer.
fn append_event(db_path: &Path, kind: &str, payload: &serde_json::Value) {
    let payload_text = serde_json::to_string(payload).expect("serialize raw payload");
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("open raw sqlite connection");
        sqlx::query("INSERT INTO durable_events (task_id, kind, payload) VALUES (?, ?, ?)")
            .bind(TASK)
            .bind(kind)
            .bind(payload_text)
            .execute(&mut connection)
            .await
            .expect("insert raw durable event");
        connection.close().await.expect("close raw connection");
    });
}

fn run_timeline(data_dir: &Path, args: &[&str]) -> Output {
    Command::new(CLI)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("timeline")
        .args(args)
        .output()
        .expect("run orchestrator-cli timeline")
}

fn timeline_stdout(data_dir: &Path, args: &[&str]) -> String {
    let output = run_timeline(data_dir, args);
    assert!(
        output.status.success(),
        "timeline failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("UTF-8 stdout")
}

#[test]
fn timeline_json_matches_golden_fixture() {
    let data = tempfile::tempdir().expect("create data directory");
    let db_path = seed_store(data.path(), COMMAND);
    pin_deterministic_timestamps(&db_path);

    let stdout = timeline_stdout(data.path(), &[TASK, "--json"]);

    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/task_timeline.json");
    let expected = fs::read_to_string(golden).expect("read golden timeline fixture");
    assert_eq!(stdout, expected);
}

#[test]
fn timeline_table_lists_entries_in_sequence_order() {
    let data = tempfile::tempdir().expect("create data directory");
    let db_path = seed_store(data.path(), COMMAND);
    pin_deterministic_timestamps(&db_path);

    let stdout = timeline_stdout(data.path(), &[TASK]);

    assert_eq!(stdout, EXPECTED_TABLE);
}

#[test]
fn timeline_output_excludes_prompt_and_command_text() {
    const MARKER: &str = "UNIQUE_NO_EXPORT_MARKER_8f4c2e1b";
    let data = tempfile::tempdir().expect("create data directory");
    let db_path = seed_store(data.path(), MARKER);
    append_event(
        &db_path,
        "task.note",
        &json!({"prompt": MARKER, "reason": MARKER, "arbitrary_extra_key": MARKER}),
    );
    append_event(
        &db_path,
        "tool.call_started",
        &json!({
            "tool_id": "toolu_prose",
            "tool_name": format!("read the secrets file {MARKER}"),
            "command_summary": MARKER,
        }),
    );

    for stdout in [
        timeline_stdout(data.path(), &[TASK, "--json"]),
        timeline_stdout(data.path(), &[TASK]),
    ] {
        assert!(
            stdout.contains("task.note"),
            "the note row is missing:\n{stdout}"
        );
        assert!(
            !stdout.contains(MARKER),
            "marker leaked into the timeline:\n{stdout}"
        );
    }
}

#[test]
fn timeline_unknown_task_exits_nonzero_with_error_on_stderr() {
    let data = tempfile::tempdir().expect("create data directory");
    seed_store(data.path(), COMMAND);

    let output = run_timeline(data.path(), &["no-such-task"]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no-such-task"), "stderr was: {stderr}");
}
