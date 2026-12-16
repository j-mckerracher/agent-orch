//! Integration tests for the metadata-only task timeline projection (DPES-749).

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::force_stop::{ForceStopProof, UnconfirmedReason};
use orchestrator_core::landing::{CheckState, PrState};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};
use orchestrator_store::{
    task_timeline, task_timeline_with_page_size, DeliveryOutcome, DeliveryStepRecord,
    PullRequestSeen, SqliteStore, Store, StoredCheck,
};
use serde_json::{json, Value};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;
use tempfile::TempDir;

const TASK: &str = "task-1";
const OTHER_TASK: &str = "task-2";
const SESSION: &str = "session-1";
const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PR_OBSERVED_MS: i64 = 1_794_901_798_000;

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn task_contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "project metadata-only task timeline".into(),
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

fn new_store() -> (TempDir, PathBuf, SqliteStore) {
    let directory = tempfile::tempdir().expect("temporary SQLite directory");
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).expect("open SQLite store");
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .expect("register project");
    (directory, path, store)
}

fn delivery_action(task_id: &str) -> ApprovalAction {
    ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256([7; 32]),
        CANDIDATE,
        task_id,
    )
    .expect("valid delivery action")
}

fn allowlist() -> ApproverAllowlist {
    ApproverAllowlist::new("user-1", ["reviewer-1"]).expect("approver allowlist")
}

fn record_synthetic_task(store: &SqliteStore, task_id: &str) {
    let contract = task_contract(task_id);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    store
        .transition(task_id, TaskEvent::Admit)
        .expect("admit task");
    store
        .add_attempt(
            task_id,
            &Attempt {
                id: format!("{task_id}-attempt-1"),
                task_id: task_id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .expect("start execution");
    store
        .update_attempt_state(
            task_id,
            &format!("{task_id}-attempt-1"),
            AttemptState::Running,
        )
        .expect("run attempt");
    store
        .add_session(
            task_id,
            &Session {
                id: SESSION.into(),
                attempt_id: format!("{task_id}-attempt-1"),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .expect("add session");
    store
        .update_session_state(task_id, SESSION, SessionState::Running)
        .expect("run session");
    store
        .record_tool_call_started(
            task_id,
            SESSION,
            "toolu_1",
            "shell",
            "cargo test --workspace",
        )
        .expect("record tool call started");
    store
        .record_tool_call_finished(task_id, SESSION, "toolu_1", true, Some(420))
        .expect("record tool call finished");
    let action = delivery_action(task_id);
    store
        .request_approval(
            "approval-1",
            &action,
            &Actor::Agent("agent-1".into()),
            &allowlist(),
        )
        .expect("request approval");
    store
        .approve_approval("approval-1", &Actor::User("user-1".into()), &allowlist())
        .expect("approve");
    store
        .record_delivery_step(&DeliveryStepRecord {
            id: "delivery-1",
            approval_id: "approval-1",
            verification_run_id: "verification-1",
            action: &action,
            destination: "/repo",
            target_ref: Some("refs/heads/orchestrator/review/task-1"),
            outcome: DeliveryOutcome::ReviewRefCreated,
            diff_summary: Some("1 file changed, 1 insertion(+)"),
        })
        .expect("record delivery step");
    store
        .observe_pull_request(
            &PullRequestSeen {
                task_id: task_id.into(),
                project_id: "project-1".into(),
                number: 42,
                branch: "feat/task-timeline".into(),
                base_branch: "main".into(),
                state: PrState::Open,
                head_sha: CANDIDATE.into(),
                mergeable: Some(true),
                checks: vec![StoredCheck {
                    name: "ci".into(),
                    state: CheckState::Passed,
                }],
                title: "Project metadata-only task timeline".into(),
                merged_at: None,
                closed_at: None,
            },
            PR_OBSERVED_MS,
        )
        .expect("observe pull request");
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn pin_deterministic_timestamps(db_path: &Path, task_id: &str) {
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
        .bind(task_id)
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

fn insert_raw_event(
    db_path: &Path,
    task_id: &str,
    session_id: Option<&str>,
    kind: &str,
    payload: &Value,
) {
    let payload_text = serde_json::to_string(payload).expect("serialize raw payload");
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("open raw sqlite connection");
        sqlx::query(
            "INSERT INTO durable_events (task_id, session_id, kind, payload) VALUES (?, ?, ?, ?)",
        )
        .bind(task_id)
        .bind(session_id)
        .bind(kind)
        .bind(payload_text)
        .execute(&mut connection)
        .await
        .expect("insert raw durable event");
        connection.close().await.expect("close raw connection");
    });
}

#[test]
fn timeline_is_ordered_by_sequence_across_pages() {
    let (_dir, _path, store) = new_store();
    record_synthetic_task(&store, TASK);

    let full = task_timeline(&store, TASK).expect("project full timeline");
    let paged = task_timeline_with_page_size(&store, TASK, 3).expect("project paged timeline");

    assert_eq!(full.len(), 13);
    assert_eq!(paged, full);
    assert!(
        paged
            .windows(2)
            .all(|pair| pair[0].sequence < pair[1].sequence),
        "timeline entries must be strictly ascending by sequence"
    );

    let kinds: Vec<&str> = paged.iter().map(|entry| entry.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "task.created",
            "task.transition",
            "attempt.created",
            "task.transition",
            "attempt.state_changed",
            "session.created",
            "session.state_changed",
            "tool.call_started",
            "tool.call_finished",
            "approval.requested",
            "approval.approved",
            "delivery.review_ref_created",
            "pr.changed",
        ]
    );
}

#[test]
fn timeline_excludes_command_summary_and_arbitrary_payload_keys() {
    const SECRET_MARKER: &str = "UNIQUE_NO_EXPORT_MARKER_8f4c2e1b";

    let (_dir, db_path, store) = new_store();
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
                id: "attempt-1".into(),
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
        .update_attempt_state(TASK, "attempt-1", AttemptState::Running)
        .expect("run attempt");
    store
        .add_session(
            TASK,
            &Session {
                id: SESSION.into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .expect("add session");
    store
        .update_session_state(TASK, SESSION, SessionState::Running)
        .expect("run session");
    store
        .record_tool_call_started(TASK, SESSION, "toolu_secret", "shell", SECRET_MARKER)
        .expect("record tool call started");

    // Verify command_summary actually landed in the journal so the test proves the timeline strips it.
    let raw_events = store
        .task_events_after(TASK, 0, 100)
        .expect("read raw events");
    let tool_started = raw_events
        .iter()
        .find(|event| event.kind == "tool.call_started")
        .expect("tool.call_started row");
    assert_eq!(tool_started.payload["command_summary"], SECRET_MARKER);

    // Also insert a row with arbitrary extra payload keys directly into durable_events.
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "task.note",
        &json!({
            "reason": "operator_note",
            "prompt": SECRET_MARKER,
            "arbitrary_extra_key": SECRET_MARKER,
        }),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let serialized = serde_json::to_string(&timeline).expect("serialize timeline");
    assert!(
        !serialized.contains(SECRET_MARKER),
        "marker must not appear in serialized timeline: {serialized}"
    );

    let started_entry = timeline
        .iter()
        .find(|entry| entry.kind == "tool.call_started")
        .expect("tool.call_started timeline entry");
    assert!(!started_entry.detail.contains_key("tool_id"));
    assert_eq!(started_entry.detail.get("tool_name"), Some(&json!("shell")));
    assert!(!started_entry.detail.contains_key("command_summary"));

    let note_entry = timeline
        .iter()
        .find(|entry| entry.kind == "task.note")
        .expect("task.note timeline entry");
    assert!(!note_entry.detail.contains_key("reason"));
    assert!(!note_entry.detail.contains_key("prompt"));
    assert!(!note_entry.detail.contains_key("arbitrary_extra_key"));
}

#[test]
fn timeline_matches_golden_fixture() {
    let (_dir, db_path, store) = new_store();
    record_synthetic_task(&store, TASK);
    pin_deterministic_timestamps(&db_path, TASK);

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let actual = serde_json::to_value(&timeline).expect("serialize timeline to JSON");

    let fixture_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/task_timeline/golden.json");
    let expected_text = fs::read_to_string(&fixture_path).expect("read golden timeline fixture");
    let expected: Value =
        serde_json::from_str(&expected_text).expect("parse golden timeline fixture");

    assert_eq!(
        actual,
        expected,
        "actual timeline JSON:\n{}",
        serde_json::to_string_pretty(&actual).expect("pretty print actual timeline")
    );
}

#[test]
fn timeline_isolates_rows_from_other_tasks() {
    let (_dir, _path, store) = new_store();
    let c1 = task_contract(TASK);
    let c2 = task_contract(OTHER_TASK);

    store
        .create(&c1, &assignment_for(&c1))
        .expect("create task-1");
    store
        .create(&c2, &assignment_for(&c2))
        .expect("create task-2");
    store
        .transition(TASK, TaskEvent::Admit)
        .expect("admit task-1");
    store
        .transition(OTHER_TASK, TaskEvent::Admit)
        .expect("admit task-2");
    store
        .add_attempt(
            OTHER_TASK,
            &Attempt {
                id: "other-attempt".into(),
                task_id: OTHER_TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt for task-2");
    store
        .transition(OTHER_TASK, TaskEvent::ExecutionStarted)
        .expect("start execution for task-2");
    store
        .update_attempt_state(OTHER_TASK, "other-attempt", AttemptState::Running)
        .expect("run attempt for task-2");
    store
        .add_session(
            OTHER_TASK,
            &Session {
                id: "other-session".into(),
                attempt_id: "other-attempt".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .expect("add session for task-2");
    store
        .update_session_state(OTHER_TASK, "other-session", SessionState::Running)
        .expect("run session for task-2");
    store
        .record_tool_call_started(OTHER_TASK, "other-session", "toolu_other", "shell", "ls")
        .expect("record tool call for task-2");

    let timeline_1 = task_timeline(&store, TASK).expect("project task-1 timeline");
    let timeline_2 = task_timeline(&store, OTHER_TASK).expect("project task-2 timeline");

    let seqs_1: Vec<i64> = timeline_1.iter().map(|entry| entry.sequence).collect();
    let seqs_2: Vec<i64> = timeline_2.iter().map(|entry| entry.sequence).collect();

    assert_eq!(timeline_1.len(), 2);
    assert_eq!(timeline_2.len(), 8);
    assert!(seqs_1.iter().all(|seq| !seqs_2.contains(seq)));
    let serialized_1 = serde_json::to_string(&timeline_1).expect("serialize task-1");
    assert!(!serialized_1.contains("other-session"));
    assert!(!serialized_1.contains("toolu_other"));
}

#[test]
fn timeline_keeps_unknown_kinds_with_empty_detail() {
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    let unknown_kinds = [
        "future.unrecognized_event",
        "approval.future_event",
        "delivery.future_event",
    ];
    for kind in unknown_kinds {
        insert_raw_event(
            &db_path,
            TASK,
            None,
            kind,
            &json!({
                "state": "Running",
                "reason": "should not be kept for unknown kind",
                "tool_id": "toolu_99",
                "approval_id": "approval-9",
                "outcome": "review_ref_created",
            }),
        );
    }

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    for kind in unknown_kinds {
        let unknown = timeline
            .iter()
            .find(|entry| entry.kind == kind)
            .unwrap_or_else(|| panic!("unknown kind {kind} must be preserved"));
        assert!(
            unknown.detail.is_empty(),
            "unknown kind {kind} detail must be empty, got: {:?}",
            unknown.detail
        );
    }
}

#[test]
fn timeline_keeps_the_force_stop_intent_and_its_closed_outcome() {
    let (_dir, _db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");

    store
        .append_force_stop_requested(TASK)
        .expect("journal intent");
    store
        .append_force_stop_outcome(
            TASK,
            &ForceStopProof::unconfirmed(
                UnconfirmedReason::CloudStopPending,
                "cancel_requested".to_owned(),
            ),
        )
        .expect("journal outcome");

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let kinds: Vec<&str> = timeline.iter().map(|entry| entry.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [
            "task.created",
            "task.force_stop_requested",
            "task.force_stop_unconfirmed",
        ]
    );
    assert_eq!(
        timeline[2].detail.get("reason"),
        Some(&json!("cloud_stop_pending"))
    );
    assert_eq!(
        timeline[2].detail.get("state"),
        Some(&json!("cancel_requested"))
    );
}

#[test]
fn timeline_drops_free_text_reasons() {
    const FREE_TEXT: &str = "cloud run run-7 ended Failed: quota UNIQUE_FREE_TEXT_MARKER";
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    for (kind, reason) in [
        ("task.transition", FREE_TEXT),
        ("cancellation.owner_manually_released", "whoami"),
        ("task.note", "internal-prod-host-7"),
    ] {
        insert_raw_event(
            &db_path,
            TASK,
            None,
            kind,
            &json!({"state": "Failed", "reason": reason}),
        );
    }

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    for kind in [
        "task.transition",
        "cancellation.owner_manually_released",
        "task.note",
    ] {
        assert!(
            timeline.iter().any(|entry| entry.kind == kind),
            "{kind} must be projected"
        );
    }
    for entry in &timeline {
        assert!(
            !entry.detail.contains_key("reason"),
            "{} must not project a reason",
            entry.kind
        );
    }
    let serialized = serde_json::to_string(&timeline).expect("serialize timeline");
    for marker in ["UNIQUE_FREE_TEXT_MARKER", "whoami", "internal-prod-host-7"] {
        assert!(
            !serialized.contains(marker),
            "reason text must not appear: {serialized}"
        );
    }
}

#[test]
fn timeline_keeps_only_scalar_metadata_values() {
    const MARKER: &str = "UNIQUE_NESTED_MARKER_5d1e9a03";
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "task.note",
        &json!({
            "reason": {"command_summary": MARKER},
            "state": ["Running", MARKER],
            "outcome": "review_ref_created",
        }),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let serialized = serde_json::to_string(&timeline).expect("serialize timeline");
    assert!(
        !serialized.contains(MARKER),
        "nested value must not appear: {serialized}"
    );
    let note = timeline
        .iter()
        .find(|entry| entry.kind == "task.note")
        .expect("task.note timeline entry");
    assert!(!note.detail.contains_key("reason"));
    assert!(!note.detail.contains_key("state"));
    assert_eq!(
        note.detail.get("outcome"),
        Some(&json!("review_ref_created"))
    );
}

#[test]
fn migrated_session_snapshot_projects_its_state() {
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "session.snapshot",
        &json!({"state": "Running"}),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let snapshot = timeline
        .iter()
        .find(|entry| entry.kind == "session.snapshot")
        .expect("session.snapshot timeline entry");
    assert_eq!(snapshot.detail.get("state"), Some(&json!("Running")));
}

#[test]
fn timeline_projects_reason_only_for_closed_codes() {
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    for reason in ["whoami", "unauthorized_actor"] {
        insert_raw_event(
            &db_path,
            TASK,
            None,
            "approval.refused",
            &json!({
                "approval_id": "approval-1",
                "action_kind": "delivery.pull_request_create",
                "by": "stranger",
                "reason": reason,
            }),
        );
    }
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "task.transition",
        &json!({
            "state": "Failed",
            "reason": orchestrator_core::execution_guard::AWAITING_SETTLEMENT,
        }),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let refusals: Vec<_> = timeline
        .iter()
        .filter(|entry| entry.kind == "approval.refused")
        .map(|entry| entry.detail.get("reason").cloned())
        .collect();
    assert_eq!(refusals, [None, Some(json!("unauthorized_actor"))]);
    assert!(timeline.iter().any(|entry| entry.kind == "task.transition"
        && entry.detail.get("reason") == Some(&json!("awaiting_settlement"))));
    let serialized = serde_json::to_string(&timeline).expect("serialize timeline");
    assert!(
        !serialized.contains("whoami"),
        "non-code reason must not appear: {serialized}"
    );
    assert!(
        !serialized.contains("stranger"),
        "actor id is not a timeline field: {serialized}"
    );
}

/// Sets `created_at` on every row of `task_id` to `at`, then on the newest row to `newest_at`.
/// That may be earlier, as a clock stepped backwards would leave it.
fn pin_created_at(db_path: &Path, task_id: &str, at: &str, newest_at: &str) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("open raw sqlite connection");
        sqlx::query("UPDATE durable_events SET created_at = ? WHERE task_id = ?")
            .bind(at)
            .bind(task_id)
            .execute(&mut connection)
            .await
            .expect("pin created_at");
        sqlx::query(
            "UPDATE durable_events SET created_at = ? \
             WHERE sequence = (SELECT MAX(sequence) FROM durable_events WHERE task_id = ?)",
        )
        .bind(newest_at)
        .bind(task_id)
        .execute(&mut connection)
        .await
        .expect("rewind newest created_at");
        connection.close().await.expect("close raw connection");
    });
}

/// Overwrites the approval id and verification run id of one delivery step. The store accepts any
/// non-empty text in both columns.
fn set_delivery_ids(db_path: &Path, step_id: &str, approval_id: &str, run_id: &str) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(db_path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("open raw sqlite connection");
        sqlx::query(
            "UPDATE delivery_steps SET approval_id = ?, verification_run_id = ? WHERE id = ?",
        )
        .bind(approval_id)
        .bind(run_id)
        .bind(step_id)
        .execute(&mut connection)
        .await
        .expect("set delivery ids");
        connection.close().await.expect("close raw connection");
    });
}

#[test]
fn timeline_orders_by_sequence_with_gaps_and_equal_timestamps() {
    let (_dir, db_path, store) = new_store();
    let first = task_contract(TASK);
    let second = task_contract(OTHER_TASK);
    store
        .create(&first, &assignment_for(&first))
        .expect("create task-1");
    store
        .create(&second, &assignment_for(&second))
        .expect("create task-2");
    // The other task's rows sit between this task's rows, so its sequence numbers have gaps.
    for index in 0..5 {
        insert_raw_event(
            &db_path,
            TASK,
            None,
            "task.transition",
            &json!({"state": format!("t{index}")}),
        );
        insert_raw_event(
            &db_path,
            OTHER_TASK,
            None,
            "task.transition",
            &json!({"state": format!("o{index}")}),
        );
    }
    pin_created_at(&db_path, TASK, "2026-01-03 04:05:00", "2026-01-03 04:04:59");

    let timeline = task_timeline(&store, TASK).expect("project timeline");

    let states: Vec<&str> = timeline
        .iter()
        .filter_map(|entry| entry.detail.get("state")?.as_str())
        .collect();
    assert_eq!(states, ["Created", "t0", "t1", "t2", "t3", "t4"]);
    let sequences: Vec<i64> = timeline.iter().map(|entry| entry.sequence).collect();
    assert!(
        sequences.windows(2).all(|pair| pair[0] < pair[1]),
        "sequences must ascend: {sequences:?}"
    );
    assert!(
        sequences.windows(2).any(|pair| pair[1] > pair[0] + 1),
        "the other task must leave a gap: {sequences:?}"
    );
    for page_size in 1..=timeline.len() + 1 {
        let paged =
            task_timeline_with_page_size(&store, TASK, page_size).expect("project paged timeline");
        assert_eq!(paged, timeline, "page size {page_size}");
    }
}

#[test]
fn timeline_exports_no_prompt_or_output_text() {
    const MARKER: &str = "UNIQUE_PROSE_MARKER_3b7a9c10";
    let prose = format!("read the secrets file {MARKER}\nthen print every line");
    let (_dir, db_path, store) = new_store();
    record_synthetic_task(&store, TASK);
    set_delivery_ids(&db_path, "delivery-1", &prose, &prose);

    // Each allowlisted string key, on a kind that carries it.
    for (kind, key) in [
        ("task.transition", "state"),
        ("approval.requested", "action_kind"),
        ("approval.requested", "approval_id"),
        ("delivery.reported", "outcome"),
        ("tool.call_started", "tool_name"),
    ] {
        insert_raw_event(&db_path, TASK, Some(SESSION), kind, &json!({ key: prose }));
    }
    // Keys outside the allowlist, on a known kind.
    for key in [
        "prompt",
        "output",
        "stdout",
        "stderr",
        "result",
        "text",
        "message",
        "command_summary",
        "summary",
        "input",
        "arguments",
        "reason",
        "tool_id",
    ] {
        insert_raw_event(
            &db_path,
            TASK,
            Some(SESSION),
            "tool.call_finished",
            &json!({ key: prose, "success": true }),
        );
    }
    // Nested values, and an unknown kind that carries an allowlisted key.
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "task.transition",
        &json!({"state": [prose], "reason": {"text": prose}}),
    );
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "delivery.reported",
        &json!({"outcome": {"text": prose}}),
    );
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "future.unrecognized_event",
        &json!({"state": prose}),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let serialized = serde_json::to_string(&timeline).expect("serialize timeline");
    assert!(
        !serialized.contains(MARKER),
        "prose reached the timeline: {serialized}"
    );
    // Ordinary values still project, so an empty timeline cannot pass the check above.
    assert!(
        timeline.iter().any(|entry| {
            entry.kind == "tool.call_started"
                && entry.detail.get("tool_name") == Some(&json!("shell"))
        }),
        "the ordinary tool name must project: {serialized}"
    );
    assert!(
        timeline.iter().any(|entry| {
            entry.kind == "delivery.review_ref_created"
                && entry.detail.get("candidate_sha") == Some(&json!(CANDIDATE))
        }),
        "the ordinary candidate must project: {serialized}"
    );
}

#[test]
fn timeline_keeps_generated_lineage_ids() {
    // An approval id is `review-approval-` and 64 hex digits, 80 characters. A verification run id
    // is `{attempt_id}-verification-{ms}`, and an API task id is `task-` and 64 hex digits, so the
    // run id comes to 106 characters.
    let hex = "0123456789abcdef".repeat(4);
    let approval_id = format!("review-approval-{hex}");
    let run_id = format!("task-{hex}-attempt-1-verification-1796398000000");
    let (_dir, db_path, store) = new_store();
    record_synthetic_task(&store, TASK);
    set_delivery_ids(&db_path, "delivery-1", &approval_id, &run_id);

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let delivery = timeline
        .iter()
        .find(|entry| entry.kind == "delivery.review_ref_created")
        .expect("delivery.review_ref_created timeline entry");
    assert_eq!(
        delivery.detail.get("approval_id"),
        Some(&json!(approval_id))
    );
    assert_eq!(
        delivery.detail.get("verification_run_id"),
        Some(&json!(run_id))
    );
    assert_eq!(
        delivery.detail.get("candidate_sha"),
        Some(&json!(CANDIDATE))
    );
}

#[test]
fn timeline_bounds_tool_names_to_the_daemon_limit() {
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    // The daemon bounds a tool name to `NAME_CHARS`, 64 characters.
    let longest = "a".repeat(64);
    let too_long = "a".repeat(65);
    for (tool_id, name) in [("toolu_64", &longest), ("toolu_65", &too_long)] {
        insert_raw_event(
            &db_path,
            TASK,
            Some(SESSION),
            "tool.call_started",
            &json!({"tool_id": tool_id, "tool_name": name}),
        );
    }

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let names: Vec<Option<Value>> = timeline
        .iter()
        .filter(|entry| entry.kind == "tool.call_started")
        .map(|entry| entry.detail.get("tool_name").cloned())
        .collect();
    assert_eq!(names, [Some(json!(longest)), None]);
}

#[test]
fn timeline_keeps_attempt_id_on_session_less_relaunch() {
    let (_dir, db_path, store) = new_store();
    let contract = task_contract(TASK);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    insert_raw_event(
        &db_path,
        TASK,
        None,
        "task.relaunch_requested",
        &json!({"attempt_id": "attempt-1"}),
    );

    let timeline = task_timeline(&store, TASK).expect("project timeline");
    let relaunch = timeline
        .iter()
        .find(|entry| entry.kind == "task.relaunch_requested")
        .expect("task.relaunch_requested timeline entry");
    assert_eq!(relaunch.session_id, None);
    assert_eq!(relaunch.detail.get("attempt_id"), Some(&json!("attempt-1")));
}
