//! Recorded durable_events stream mapped into mcao.audit-envelope.v1 activity projections.
//!
//! Every journal row comes from real SqliteStore APIs. Writer-owned fields (event ID, seq,
//! prev_hash, millisecond ts, actor) and trusted context (home, identity, timezone, role) are
//! synthetic test inputs: this repository has no Firmstate writer or identity binding.

use std::fs;
use std::path::Path;

use ed25519_dalek::SigningKey;
use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::supervision::MonitoringMode;
use orchestrator_core::task::{
    Attempt, AttemptState, AuditEvent, Session, SessionState, TaskEvent, WaitReason,
};
use orchestrator_core::workstream::Workstream;
use orchestrator_store::audit_batch::{
    build_signed_batch, verify_signed_batch, BatchError, BatchHeader,
};
use orchestrator_store::audit_envelope::{
    project_activity, project_session_activity, project_task_activity, ActorType, AgentRole,
    AuditActivity, IdentitySource, ProjectedActivity, ProjectionError, ResolvedIdentity,
    TrustedContext, WriterFields,
};
use orchestrator_store::audit_identity::resolve_local_identity;
use orchestrator_store::{
    CancellationOwner, DeliveryLineage, DeliveryOutcome, DeliveryStepRecord, NewWakeRecord,
    ReplacementTask, SqliteStore, Store, TaskDurableEvent, TaskReplacement, WakeKind,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const TASK: &str = "task-1";
const SESSION: &str = "session-1";
const WORKSTREAM: &str = "w1";
const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const HOME_ID: &str = "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6";
const USER_ID: &str =
    "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";
const SESSION_CREATED_EVENT_ID: &str = "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f";
const CANCELLATION_EVENT_ID: &str = "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e61";
const RELAUNCH_EVENT_ID: &str = "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e62";
const PREV_HASH_0123: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const PREV_HASH_FEDCBA: &str =
    "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";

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
        objective: "record audit lineage".into(),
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
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

fn new_store() -> (TempDir, SqliteStore) {
    let directory = tempfile::tempdir().expect("temporary SQLite directory");
    let store =
        SqliteStore::new(&directory.path().join("store.sqlite")).expect("open SQLite store");
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .expect("register project");
    (directory, store)
}

fn delivery_action() -> ApprovalAction {
    ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::LocalReviewMerge),
        ParameterDigest::from_sha256([7; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid delivery action")
}

fn allowlist() -> ApproverAllowlist {
    ApproverAllowlist::new("user-1", ["reviewer-1"]).expect("approver allowlist")
}

/// Drives dispatch, session, approval, and delivery through the store API and returns
/// task-1's journal. A second task is written afterwards to prove the query isolates tasks.
fn record_task_stream(store: &SqliteStore) -> Vec<TaskDurableEvent> {
    store
        .create(&task_contract(TASK), &assignment_for(&task_contract(TASK)))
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
    let action = delivery_action();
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
        .create(
            &task_contract("task-2"),
            &assignment_for(&task_contract("task-2")),
        )
        .expect("create second task");
    store
        .transition("task-2", TaskEvent::Admit)
        .expect("admit second task");
    store
        .task_events_after(TASK, 0, 100)
        .expect("query task lineage")
}

/// Records task-1's stream, then releases its cancellation owner with `reason`.
fn record_released_cancellation(store: &SqliteStore, reason: &str) {
    record_task_stream(store);
    let owner = CancellationOwner::new(
        TASK.into(),
        "attempt-1".into(),
        SESSION.into(),
        "0123456789abcdef0123456789abcdef".into(),
    )
    .expect("valid cancellation owner");
    store
        .register_cancellation_owner(&owner)
        .expect("register cancellation owner");
    store
        .update_session_state(TASK, SESSION, SessionState::Aborted)
        .expect("abort session");
    store
        .update_attempt_state(TASK, "attempt-1", AttemptState::Cancelled)
        .expect("cancel attempt");
    store
        .manually_resolve_cancellation_owner(&owner, true, None, reason)
        .expect("manually release cancellation owner");
}

fn trusted_context() -> TrustedContext {
    TrustedContext {
        home_id: HOME_ID.into(),
        identity: Some(ResolvedIdentity {
            user_id: USER_ID.into(),
            source: IdentitySource::GithubLogin,
        }),
        timezone: "America/Chicago".into(),
        role: AgentRole::Firstmate,
    }
}

fn writer_fields(event_id: &str, ts: &str, seq: u64, prev_hash: Option<&str>) -> WriterFields {
    WriterFields {
        event_id: event_id.into(),
        seq,
        prev_hash: prev_hash.map(str::to_owned),
        ts: ts.into(),
        actor_type: ActorType::System,
        actor_id: "orchestrator".into(),
    }
}

fn siem_fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/audit-envelope/fixtures/siem")
        .join(name);
    let text = fs::read_to_string(&path).expect("read siem fixture");
    serde_json::from_str(&text).expect("parse siem fixture")
}

fn to_json(activity: AuditActivity) -> Value {
    serde_json::to_value(activity).expect("serialize activity")
}

#[test]
fn recorded_stream_correlates_task_lineage_in_one_query() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let kinds: Vec<&str> = rows.iter().map(|row| row.kind.as_str()).collect();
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
            "approval.requested",
            "approval.approved",
            "delivery.review_ref_created",
        ]
    );
    assert!(rows.iter().all(|row| row.task_id == TASK));
    assert_eq!(rows[2].payload["attempt_id"], "attempt-1");
    assert_eq!(rows[5].payload["session_id"], SESSION);
    assert_eq!(rows[8].payload["approval_id"], "approval-1");
    assert_eq!(
        rows[9].delivery,
        Some(DeliveryLineage {
            approval_id: "approval-1".into(),
            verification_run_id: "verification-1".into(),
            candidate_sha: CANDIDATE.into(),
        })
    );
    let after_attempt = store
        .task_events_after(TASK, rows[2].sequence, 100)
        .expect("page after attempt");
    assert_eq!(after_attempt, rows[3..].to_vec());
}

#[test]
fn only_session_rows_project_and_the_rest_refuse_with_their_kind() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let contract = task_contract(TASK);
    let context = trusted_context();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    for row in &rows {
        let result = project_session_activity(row, &contract, &context, &fields);
        if row.session_id.is_some() {
            assert!(result.is_ok(), "{} must project", row.kind);
        } else {
            assert_eq!(
                result,
                Err(ProjectionError::SessionRequired {
                    kind: row.kind.clone()
                })
            );
        }
    }
}

#[test]
fn recorded_session_rows_match_released_golden_fixtures() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let contract = task_contract(TASK);
    let cases = [
        (
            5,
            "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f",
            "2026-01-03T04:05:06.789Z",
            0,
            None,
            "session-created.json",
        ),
        (
            6,
            "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e60",
            "2026-01-03T04:05:07.000Z",
            1,
            Some(PREV_HASH_0123),
            "session-state-changed.json",
        ),
        (
            6,
            "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e62",
            "2026-01-03T05:59:59.999Z",
            3,
            Some(PREV_HASH_0123),
            "midnight-before.json",
        ),
        (
            6,
            "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e63",
            "2026-01-03T06:00:00.000Z",
            4,
            Some(PREV_HASH_FEDCBA),
            "midnight-after.json",
        ),
    ];
    for (index, event_id, ts, seq, prev_hash, fixture) in cases {
        let fields = writer_fields(event_id, ts, seq, prev_hash);
        let activity =
            project_session_activity(&rows[index], &contract, &trusted_context(), &fields)
                .expect("recorded session row projects");
        assert_eq!(to_json(activity), siem_fixture(fixture), "{fixture}");
    }
}

#[test]
fn projection_refuses_unresolved_identity_and_malformed_inputs() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let row = &rows[5];
    let good = trusted_context();
    let contract = task_contract(TASK);
    let ts = "2026-01-03T04:05:06.789Z";
    let good_fields = || writer_fields(SESSION_CREATED_EVENT_ID, ts, 0, None);

    let unresolved = TrustedContext {
        identity: None,
        ..good.clone()
    };
    assert_eq!(
        project_session_activity(row, &contract, &unresolved, &good_fields()),
        Err(ProjectionError::IdentityUnresolved)
    );

    let v7_home = TrustedContext {
        home_id: "6f1c2a4e-9b3d-7c5e-8f60-718293a4b5c6".into(),
        ..good.clone()
    };
    assert_eq!(
        project_session_activity(row, &contract, &v7_home, &good_fields()),
        Err(ProjectionError::InvalidHomeId)
    );

    let malformed_user = TrustedContext {
        identity: Some(ResolvedIdentity {
            user_id: "hmac-sha256:NOT-HEX".into(),
            source: IdentitySource::GithubLogin,
        }),
        ..good.clone()
    };
    assert_eq!(
        project_session_activity(row, &contract, &malformed_user, &good_fields()),
        Err(ProjectionError::InvalidUserId)
    );

    let bad_zone = TrustedContext {
        timezone: "Mars/Olympus".into(),
        ..good.clone()
    };
    assert_eq!(
        project_session_activity(row, &contract, &bad_zone, &good_fields()),
        Err(ProjectionError::InvalidTimezone("Mars/Olympus".into()))
    );

    let v4_event = writer_fields("0190a6f0-7c1d-4e2a-9b3c-0a1b2c3d4e5f", ts, 0, None);
    assert_eq!(
        project_session_activity(row, &contract, &good, &v4_event),
        Err(ProjectionError::InvalidEventId)
    );

    let missing_prev = writer_fields(SESSION_CREATED_EVENT_ID, ts, 1, None);
    assert_eq!(
        project_session_activity(row, &contract, &good, &missing_prev),
        Err(ProjectionError::InvalidPrevHash(1))
    );

    let genesis_with_prev = writer_fields(SESSION_CREATED_EVENT_ID, ts, 0, Some(PREV_HASH_0123));
    assert_eq!(
        project_session_activity(row, &contract, &good, &genesis_with_prev),
        Err(ProjectionError::InvalidPrevHash(0))
    );

    let impossible_date = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-02-30T04:05:06.789Z",
        0,
        None,
    );
    assert_eq!(
        project_session_activity(row, &contract, &good, &impossible_date),
        Err(ProjectionError::InvalidTimestamp)
    );

    let no_millis = writer_fields(SESSION_CREATED_EVENT_ID, "2026-01-03T04:05:06Z", 0, None);
    assert_eq!(
        project_session_activity(row, &contract, &good, &no_millis),
        Err(ProjectionError::InvalidTimestamp)
    );

    let foreign_user_actor = WriterFields {
        actor_type: ActorType::User,
        actor_id: "someone-else".into(),
        ..good_fields()
    };
    assert_eq!(
        project_session_activity(row, &contract, &good, &foreign_user_actor),
        Err(ProjectionError::InvalidActor)
    );

    let empty_harness = TaskContract {
        agent: String::new(),
        ..task_contract(TASK)
    };
    assert_eq!(
        project_session_activity(row, &empty_harness, &good, &good_fields()),
        Err(ProjectionError::InvalidAgent)
    );

    assert_eq!(
        project_session_activity(row, &task_contract("task-2"), &good, &good_fields()),
        Err(ProjectionError::TaskMismatch {
            contract: "task-2".into(),
            task: TASK.into(),
        })
    );
}

#[test]
fn unknown_payload_keys_do_not_change_the_projection() {
    let (_directory, store) = new_store();
    let mut row = record_task_stream(&store).swap_remove(5);
    row.payload["future_extension"] = json!({"tolerated": true});
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let activity =
        project_session_activity(&row, &task_contract(TASK), &trusted_context(), &fields)
            .expect("unknown payload keys are ignored");
    assert_eq!(to_json(activity), siem_fixture("session-created.json"));
}

#[test]
fn released_cancellation_row_matches_golden_fixture() {
    let (_directory, store) = new_store();
    record_released_cancellation(&store, "operator confirmed exit");
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task lineage");
    let row = rows.last().expect("release is the last journal row");
    assert_eq!(row.kind, "cancellation.owner_manually_released");
    let fields = WriterFields {
        actor_type: ActorType::User,
        actor_id: USER_ID.into(),
        ..writer_fields(
            CANCELLATION_EVENT_ID,
            "2026-01-03T04:05:08.000Z",
            2,
            Some(PREV_HASH_FEDCBA),
        )
    };
    let activity = project_session_activity(row, &task_contract(TASK), &trusted_context(), &fields)
        .expect("cancellation release projects");
    assert_eq!(
        to_json(activity),
        siem_fixture("cancellation-released.json")
    );
}

#[test]
fn unmapped_kind_and_empty_session_refuse_without_a_partial_event() {
    let (_directory, store) = new_store();
    // The journal writes no session-scoped kind outside the released mapping (session.created,
    // session.state_changed, cancellation.owner_manually_released). These boundary inputs alter a
    // real session row's kind and session to reach both refusals.
    let mut row = record_task_stream(&store).swap_remove(5);
    let contract = task_contract(TASK);
    let context = trusted_context();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    row.kind = "tool.invoked".into();
    assert_eq!(
        project_session_activity(&row, &contract, &context, &fields),
        Err(ProjectionError::UnmappedKind("tool.invoked".into()))
    );
    row.kind = "session.created".into();
    row.session_id = Some(String::new());
    assert_eq!(
        project_session_activity(&row, &contract, &context, &fields),
        Err(ProjectionError::SessionRequired {
            kind: "session.created".into(),
        })
    );
}

fn replace_task_by_policy(store: &SqliteStore, source: &str, replacement: &str) {
    store
        .create_workstream(
            &Workstream::new(WORKSTREAM, "Initiative", "").expect("valid workstream"),
            "user",
        )
        .expect("create workstream");
    store
        .replace_tasks(TaskReplacement {
            workstream_id: WORKSTREAM.into(),
            objective_id: None,
            cancel: Vec::new(),
            replacements: vec![ReplacementTask {
                assignment: assignment_for(&task_contract(replacement)),
                contract: task_contract(replacement),
                source_task_id: source.into(),
                note: "execution policy changed".into(),
                routed_request: None,
            }],
            orchestrator_proposed: false,
            journal_policy_change: true,
            cloud_queue_limit: 100,
        })
        .expect("replace task policy");
}

fn retried_store_journal(store: &SqliteStore) -> Vec<TaskDurableEvent> {
    record_task_stream(store);
    store
        .transition(TASK, TaskEvent::ExecutionFailed)
        .expect("fail execution");
    store
        .transition(TASK, TaskEvent::RetryRequested)
        .expect("retry task");
    replace_task_by_policy(store, TASK, "task-3");
    store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal")
}

#[test]
fn relaunch_projects_as_supervision_with_the_local_account_as_requester() {
    let (_directory, store) = new_store();
    let rows = retried_store_journal(&store);
    let relaunch = rows
        .iter()
        .find(|row| row.kind == "session.relaunch_requested")
        .expect("relaunch row");
    let home = TempDir::new().expect("create home");
    let identity =
        resolve_local_identity(home.path(), "local-user").expect("resolve local account identity");
    let user_id = identity.user_id.clone();
    let context = TrustedContext {
        identity: Some(identity),
        ..trusted_context()
    };
    let requester = WriterFields {
        event_id: RELAUNCH_EVENT_ID.into(),
        seq: 0,
        prev_hash: None,
        ts: "2026-01-03T04:05:06.789Z".into(),
        actor_type: ActorType::User,
        actor_id: user_id.clone(),
    };
    let activity = project_session_activity(relaunch, &task_contract(TASK), &context, &requester)
        .expect("project relaunch");
    let activity = to_json(activity);
    assert_eq!(activity["data"]["session_id"], SESSION);
    assert_eq!(activity["data"]["category"], "supervision");
    assert_eq!(
        activity["data"]["actor"],
        json!({"type": "user", "id": user_id})
    );
    assert_eq!(activity["data"]["user"]["id"], user_id);
    assert_eq!(activity["data"]["user"]["identity_source"], "local_account");
    assert!(!activity.to_string().contains("local-user"));
}

#[test]
fn session_less_relaunch_projects_task_scoped_with_requester_identity() {
    let (_directory, store) = new_store();
    drive_lifecycle(
        &store,
        TASK,
        &[
            TaskEvent::Admit,
            TaskEvent::ExecutionStarted,
            TaskEvent::ExecutionFailed,
            TaskEvent::RetryRequested,
        ],
    );
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal");
    let relaunch = rows
        .iter()
        .find(|row| row.kind == "task.relaunch_requested")
        .expect("task-scoped relaunch row");
    assert_eq!(relaunch.session_id, None);
    assert_eq!(
        relaunch.payload,
        json!({"attempt_id": format!("{TASK}-attempt-1")})
    );
    let home = TempDir::new().expect("create home");
    let identity =
        resolve_local_identity(home.path(), "local-user").expect("resolve local account identity");
    let user_id = identity.user_id.clone();
    let context = TrustedContext {
        identity: Some(identity),
        ..trusted_context()
    };
    let requester = WriterFields {
        event_id: RELAUNCH_EVENT_ID.into(),
        seq: 0,
        prev_hash: None,
        ts: "2026-01-03T04:05:06.789Z".into(),
        actor_type: ActorType::User,
        actor_id: user_id.clone(),
    };
    let projected = project_activity(relaunch, &task_contract(TASK), &context, &requester)
        .expect("project task-scoped relaunch");
    let value = serde_json::to_value(projected).expect("serialize relaunch");
    assert_eq!(value["schema"], "mcao.siem.event/v2");
    assert_eq!(value["data"]["event"], "task.relaunch_requested");
    assert_eq!(value["data"]["scope"], "task");
    assert_eq!(value["data"]["task_id"], TASK);
    assert_eq!(value["data"]["category"], "supervision");
    assert_eq!(value["data"]["user"]["id"], user_id);
    assert!(value["data"].get("session_id").is_none());
    assert!(!value.to_string().contains("local-user"));
}

#[test]
fn every_session_move_journals_session_state_changed() {
    // The moves `SESSION_MOVE` allows in orchestrator-core. Each one must reach the journal with
    // its target state, so a clean exit and an aborted process stay distinct in the record.
    for (from, to) in [
        (SessionState::Spawning, SessionState::Running),
        (SessionState::Spawning, SessionState::Exited),
        (SessionState::Spawning, SessionState::Aborted),
        (SessionState::Running, SessionState::Exited),
        (SessionState::Running, SessionState::Aborted),
    ] {
        let (_directory, store) = new_store();
        drive_lifecycle(
            &store,
            TASK,
            &[TaskEvent::Admit, TaskEvent::ExecutionStarted],
        );
        store
            .add_session(
                TASK,
                &Session {
                    id: SESSION.into(),
                    attempt_id: format!("{TASK}-attempt-1"),
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .expect("add session");
        if from == SessionState::Running {
            store
                .update_session_state(TASK, SESSION, SessionState::Running)
                .expect("start session");
        }
        store
            .update_session_state(TASK, SESSION, to)
            .expect("move session");
        let journaled = store
            .task_events_after(TASK, 0, 100)
            .expect("query task journal")
            .into_iter()
            .rfind(|row| row.kind == "session.state_changed")
            .expect("session move row");
        assert_eq!(journaled.payload["state"], json!(to), "{from:?} -> {to:?}");
    }
}

#[test]
fn policy_change_is_journaled_on_the_replaced_task_and_projects_task_scoped() {
    let (_directory, store) = new_store();
    record_task_stream(&store);
    replace_task_by_policy(&store, TASK, "task-3");
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal");
    let change = rows.last().expect("policy change row");
    assert_eq!(change.kind, "policy.changed");
    assert_eq!(change.session_id, None);
    assert_eq!(change.payload, json!({"replacement_task_id": "task-3"}));
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    assert_eq!(
        project_session_activity(change, &task_contract(TASK), &trusted_context(), &fields),
        Err(ProjectionError::SessionRequired {
            kind: "policy.changed".into()
        })
    );
    let projected = serde_json::to_value(
        project_activity(change, &task_contract(TASK), &trusted_context(), &fields)
            .expect("policy change projects task-scoped"),
    )
    .expect("serialize policy change");
    assert_eq!(projected["schema"], "mcao.siem.event/v2");
    assert_eq!(projected["data"]["scope"], "task");
    assert_eq!(projected["data"]["task_id"], TASK);
    assert_eq!(projected["data"]["category"], "supervision");
    assert!(projected["data"].get("session_id").is_none());
}

/// How a journal kind projects, as reviewed for DPES-739. `Session` and `Task` name the released
/// category, and `Task` also names the outcome. `Unprojected` kinds are walked past by the spool.
#[derive(Debug)]
enum Reviewed {
    Session(&'static str),
    Task(&'static str, &'static str),
    Unprojected,
}

/// Every journal kind the driven lifecycle flows write, in sorted order, with its reviewed
/// projection.
const REVIEWED_KINDS: &[(&str, Reviewed)] = &[
    (
        "approval.approved",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    (
        "approval.rejected",
        Reviewed::Task("supervision", "rejected"),
    ),
    (
        "approval.requested",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    (
        "approval.superseded",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    ("attempt.created", Reviewed::Unprojected),
    ("attempt.state_changed", Reviewed::Unprojected),
    (
        "cancellation.owner_manually_released",
        Reviewed::Session("supervision"),
    ),
    ("delivery.review_ref_created", Reviewed::Unprojected),
    (
        "policy.changed",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    ("session.created", Reviewed::Session("lifecycle")),
    (
        "session.relaunch_requested",
        Reviewed::Session("supervision"),
    ),
    ("session.state_changed", Reviewed::Session("lifecycle")),
    ("task.created", Reviewed::Unprojected),
    (
        "task.relaunch_requested",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    (
        "task.stalled",
        Reviewed::Task("supervision", "not_applicable"),
    ),
    ("task.transition", Reviewed::Unprojected),
];

fn scoped_validator() -> jsonschema::Validator {
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/audit-envelope/fixtures/aec-v2.0.0/schemas/v2/event.schema.json"
    ))
    .expect("released v2 event schema parses");
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("released v2 event schema compiles")
}

#[test]
fn driven_lifecycle_flows_journal_only_reviewed_kinds() {
    let (_recorded_directory, recorded) = new_store();
    let (_retried_directory, retried) = new_store();
    let (_cancelled_directory, cancelled) = new_store();
    let (_stalled_directory, stalled) = new_store();
    let (_unstarted_directory, unstarted) = new_store();
    record_task_stream(&recorded);
    supersede_and_reject_approvals(&recorded);
    replace_task_by_policy(&recorded, TASK, "task-3");
    let mut rows = recorded
        .task_events_after(TASK, 0, 100)
        .expect("query recorded journal");
    rows.extend(retried_store_journal(&retried));
    record_released_cancellation(&cancelled, "operator confirmed exit");
    rows.extend(
        cancelled
            .task_events_after(TASK, 0, 100)
            .expect("query cancelled journal"),
    );
    drive_lifecycle(&stalled, TASK, &[TaskEvent::Admit]);
    stalled
        .record_wake_events(&[stall_wake_record(TASK)], MonitoringMode::On, 1)
        .expect("record stall wake");
    rows.extend(
        stalled
            .task_events_after(TASK, 0, 100)
            .expect("query stalled journal"),
    );
    drive_lifecycle(
        &unstarted,
        TASK,
        &[
            TaskEvent::Admit,
            TaskEvent::ExecutionStarted,
            TaskEvent::ExecutionFailed,
            TaskEvent::RetryRequested,
        ],
    );
    rows.extend(
        unstarted
            .task_events_after(TASK, 0, 100)
            .expect("query unstarted journal"),
    );
    let mut kinds: Vec<&str> = rows.iter().map(|row| row.kind.as_str()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    let reviewed: Vec<&str> = REVIEWED_KINDS.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, reviewed);
    let contract = task_contract(TASK);
    let context = trusted_context();
    let validator = scoped_validator();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    for row in &rows {
        let (_, expected) = REVIEWED_KINDS
            .iter()
            .find(|(kind, _)| *kind == row.kind)
            .expect("journal kind is reviewed");
        match (
            expected,
            project_activity(row, &contract, &context, &fields),
        ) {
            (Reviewed::Session(category), Ok(ProjectedActivity::Session(activity))) => {
                assert_eq!(activity.data.category, *category);
            }
            (Reviewed::Task(category, outcome), Ok(projected @ ProjectedActivity::Task(_))) => {
                let value = serde_json::to_value(projected).expect("serialize task activity");
                assert!(
                    validator.is_valid(&value),
                    "{} violates the released v2 schema: {value}",
                    row.kind
                );
                assert_eq!(value["data"]["category"], *category);
                assert_eq!(value["data"]["outcome"], *outcome);
            }
            (Reviewed::Unprojected, Err(ProjectionError::UnmappedKind(kind))) => {
                assert_eq!(kind, row.kind);
            }
            (expected, actual) => panic!("{} expected {expected:?}, got {actual:?}", row.kind),
        }
    }
}

const LIFECYCLE_AUDIT_EVENTS: [AuditEvent; 17] = [
    AuditEvent::TaskAdmitted,
    AuditEvent::ExecutionStarted,
    AuditEvent::CandidateRecorded,
    AuditEvent::VerificationPassed,
    AuditEvent::VerificationFailed,
    AuditEvent::ExecutionFailed,
    AuditEvent::RetryScheduled,
    AuditEvent::TaskCancelled,
    AuditEvent::VerificationCancelled,
    AuditEvent::WorkerNeedsDecision,
    AuditEvent::WorkerBlocked,
    AuditEvent::WorkerAwaitingPullRequest,
    AuditEvent::ExecutionResumed,
    AuditEvent::FollowUpQueued,
    AuditEvent::PullRequestMerged,
    AuditEvent::VerificationNotRun,
    AuditEvent::ExecutionParked,
];

/// Position of each audit event in `LIFECYCLE_AUDIT_EVENTS`. A new variant fails to compile here
/// until the coverage list names it.
fn listed_position(event: AuditEvent) -> usize {
    match event {
        AuditEvent::TaskAdmitted => 0,
        AuditEvent::ExecutionStarted => 1,
        AuditEvent::CandidateRecorded => 2,
        AuditEvent::VerificationPassed => 3,
        AuditEvent::VerificationFailed => 4,
        AuditEvent::ExecutionFailed => 5,
        AuditEvent::RetryScheduled => 6,
        AuditEvent::TaskCancelled => 7,
        AuditEvent::VerificationCancelled => 8,
        AuditEvent::WorkerNeedsDecision => 9,
        AuditEvent::WorkerBlocked => 10,
        AuditEvent::WorkerAwaitingPullRequest => 11,
        AuditEvent::ExecutionResumed => 12,
        AuditEvent::FollowUpQueued => 13,
        AuditEvent::PullRequestMerged => 14,
        AuditEvent::VerificationNotRun => 15,
        AuditEvent::ExecutionParked => 16,
    }
}

#[test]
fn lifecycle_coverage_list_names_every_audit_event_once() {
    for (position, event) in LIFECYCLE_AUDIT_EVENTS.iter().enumerate() {
        assert_eq!(
            listed_position(*event),
            position,
            "{event:?} is listed out of place"
        );
    }
}

const VERIFICATION_FAILS_THEN_RETRY: [TaskEvent; 5] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::CandidateReady,
    TaskEvent::VerificationOutcome { passed: false },
    TaskEvent::RetryRequested,
];

const VERIFICATION_PASSES_THEN_FOLLOW_UP: [TaskEvent; 5] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::CandidateReady,
    TaskEvent::VerificationOutcome { passed: true },
    TaskEvent::FollowUpRequested,
];

const VERIFICATION_NOT_RUN_THEN_FOLLOW_UP: [TaskEvent; 5] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::CandidateReady,
    TaskEvent::VerificationNotRun,
    TaskEvent::FollowUpRequested,
];

const WAITS_FAIL_FOLLOW_UP_THEN_CANCEL: [TaskEvent; 10] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::ExecutionParked,
    TaskEvent::ResumeStarted,
    TaskEvent::WorkerWaiting {
        reason: WaitReason::Decision,
    },
    TaskEvent::ResumeStarted,
    TaskEvent::WorkerWaiting {
        reason: WaitReason::Blocker,
    },
    TaskEvent::ExecutionFailed,
    TaskEvent::FollowUpRequested,
    TaskEvent::CancelRequested,
];

const WAITS_FOR_PULL_REQUEST_THEN_MERGES: [TaskEvent; 4] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::WorkerWaiting {
        reason: WaitReason::PullRequest,
    },
    TaskEvent::PullRequestMerged,
];

const CANCELLED_DURING_VERIFICATION: [TaskEvent; 4] = [
    TaskEvent::Admit,
    TaskEvent::ExecutionStarted,
    TaskEvent::CandidateReady,
    TaskEvent::CancelRequested,
];

fn drive_lifecycle(store: &SqliteStore, task: &str, events: &[TaskEvent]) {
    let (admit, rest) = events.split_first().expect("path starts with admission");
    let contract = task_contract(task);
    store
        .create(&contract, &assignment_for(&contract))
        .expect("create task");
    store.transition(task, *admit).expect("admit task");
    store
        .add_attempt(
            task,
            &Attempt {
                id: format!("{task}-attempt-1"),
                task_id: task.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    for event in rest {
        store
            .transition(task, *event)
            .expect("apply lifecycle event");
    }
}

#[test]
fn every_lifecycle_transition_journals_its_audit_event() {
    let (_directory, store) = new_store();
    drive_lifecycle(&store, "task-retry", &VERIFICATION_FAILS_THEN_RETRY);
    drive_lifecycle(
        &store,
        "task-follow-up",
        &VERIFICATION_PASSES_THEN_FOLLOW_UP,
    );
    drive_lifecycle(&store, "task-wait", &WAITS_FAIL_FOLLOW_UP_THEN_CANCEL);
    drive_lifecycle(&store, "task-verify", &CANCELLED_DURING_VERIFICATION);
    drive_lifecycle(&store, "task-pr", &WAITS_FOR_PULL_REQUEST_THEN_MERGES);
    drive_lifecycle(&store, "task-not-run", &VERIFICATION_NOT_RUN_THEN_FOLLOW_UP);
    let journaled: Vec<AuditEvent> = [
        "task-retry",
        "task-follow-up",
        "task-wait",
        "task-verify",
        "task-pr",
        "task-not-run",
    ]
    .into_iter()
    .flat_map(|task| {
        store
            .task_events_after(task, 0, 100)
            .expect("query task journal")
    })
    .filter(|row| row.kind == "task.transition")
    .map(|row| serde_json::from_value(row.payload["audit"].clone()).expect("audit payload"))
    .collect();
    for event in LIFECYCLE_AUDIT_EVENTS {
        assert!(
            journaled.contains(&event),
            "{event:?} has no task.transition row"
        );
    }
}

fn stall_wake_record(task: &str) -> NewWakeRecord {
    NewWakeRecord {
        scope: "global".into(),
        kind: WakeKind::TaskStalled,
        subject: task.into(),
        dedupe_key: format!("stall:{task}-attempt-1:wall_time"),
        notice: format!("{task} has run for 3 minutes, over its time limit."),
        needs_model: false,
        stalled_task_id: Some(task.into()),
        task_id: None,
    }
}

fn supersede_and_reject_approvals(store: &SqliteStore) {
    let replacement = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::ReportPublish),
        ParameterDigest::from_sha256([9; 32]),
        CANDIDATE,
        TASK,
    )
    .expect("valid replacement action");
    store
        .request_approval(
            "approval-2",
            &replacement,
            &Actor::Agent("agent-1".into()),
            &allowlist(),
        )
        .expect("request replacement approval");
    store
        .reject_approval("approval-2", &Actor::User("user-1".into()), &allowlist())
        .expect("reject replacement approval");
}

#[test]
fn approval_journal_rows_name_the_action_kind_each_decision_concerns() {
    let (_directory, store) = new_store();
    record_task_stream(&store);
    supersede_and_reject_approvals(&store);
    let labelled: Vec<(String, String)> = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal")
        .into_iter()
        .filter(|row| row.kind.starts_with("approval."))
        .map(|row| {
            let label = row.payload["action_kind"]
                .as_str()
                .expect("approval row names its action kind");
            (row.kind, label.to_owned())
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("approval.requested", "delivery.local_review_merge"),
        ("approval.approved", "delivery.local_review_merge"),
        ("approval.superseded", "delivery.local_review_merge"),
        ("approval.requested", "delivery.report_publish"),
        ("approval.rejected", "delivery.report_publish"),
    ]
    .into_iter()
    .map(|(kind, label)| (kind.to_owned(), label.to_owned()))
    .collect();
    assert_eq!(labelled, expected);
}

#[test]
fn a_stall_journals_one_task_row_across_replays_and_ignores_other_wake_kinds() {
    let (_directory, store) = new_store();
    drive_lifecycle(&store, TASK, &[TaskEvent::Admit]);
    let first = store
        .record_wake_events(&[stall_wake_record(TASK)], MonitoringMode::On, 1)
        .expect("record stall");
    let replay = store
        .record_wake_events(&[stall_wake_record(TASK)], MonitoringMode::On, 1)
        .expect("replay stall");
    let other = NewWakeRecord {
        kind: WakeKind::WorkerBlocked,
        dedupe_key: format!("blocked:{TASK}"),
        stalled_task_id: None,
        ..stall_wake_record(TASK)
    };
    store
        .record_wake_events(&[other], MonitoringMode::On, 2)
        .expect("record blocked wake");
    assert_eq!(first.len(), 1);
    assert!(replay.is_empty());
    let stalls: Vec<Value> = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal")
        .into_iter()
        .filter(|row| row.kind == "task.stalled")
        .map(|row| row.payload)
        .collect();
    assert_eq!(
        stalls,
        vec![json!({"dedupe_key": format!("stall:{TASK}-attempt-1:wall_time")})]
    );
}

#[test]
fn a_stall_for_a_task_id_longer_than_the_wake_subject_limit_journals_under_the_full_id() {
    let (_directory, store) = new_store();
    let long_task = "t".repeat(200);
    drive_lifecycle(&store, &long_task, &[TaskEvent::Admit]);
    let record = NewWakeRecord {
        subject: long_task[..64].to_owned(),
        dedupe_key: "stall:attempt-1:wall_time".to_owned(),
        ..stall_wake_record(&long_task)
    };
    let recorded = store
        .record_wake_events(&[record], MonitoringMode::On, 1)
        .expect("record stall for a long task id");
    assert_eq!(recorded.len(), 1);
    let stalls = store
        .task_events_after(&long_task, 0, 100)
        .expect("query task journal")
        .into_iter()
        .filter(|row| row.kind == "task.stalled")
        .count();
    assert_eq!(stalls, 1);
}

#[test]
fn a_stall_notice_copy_without_a_stalled_task_id_writes_no_journal_row() {
    let (_directory, store) = new_store();
    drive_lifecycle(&store, TASK, &[TaskEvent::Admit]);
    let copy = NewWakeRecord {
        dedupe_key: format!("up:stall:{TASK}-attempt-1:wall_time"),
        stalled_task_id: None,
        ..stall_wake_record(TASK)
    };
    let recorded = store
        .record_wake_events(&[copy], MonitoringMode::On, 1)
        .expect("record stall notice copy");
    assert_eq!(recorded.len(), 1);
    let stalls = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal")
        .into_iter()
        .filter(|row| row.kind == "task.stalled")
        .count();
    assert_eq!(stalls, 0);
}

#[test]
fn a_stall_for_a_missing_task_rolls_back_its_wake_record_and_the_cursor() {
    let (_directory, store) = new_store();
    let cursor_before = store.wake_cursor().expect("read wake cursor");
    let result = store.record_wake_events(
        &[stall_wake_record("no-such-task")],
        MonitoringMode::On,
        cursor_before + 7,
    );
    assert!(result.is_err());
    assert_eq!(
        store.wake_cursor().expect("read wake cursor"),
        cursor_before
    );
}

const CREDENTIAL: &str = "ghp_0123456789abcdefghijABCDEFGHIJ";

#[test]
fn stored_release_row_masks_credentials_in_operator_reason() {
    let (_directory, store) = new_store();
    let reason = format!("operator confirmed exit, pasted {CREDENTIAL} by mistake");
    record_released_cancellation(&store, &reason);
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task lineage");
    let row = rows.last().expect("release is the last journal row");
    assert_eq!(row.kind, "cancellation.owner_manually_released");
    assert!(
        !row.payload.to_string().contains(CREDENTIAL),
        "credential reached the stored audit row: {}",
        row.payload
    );
    assert_eq!(row.payload["attempt_id"], "attempt-1");
    assert_eq!(row.payload["session_id"], SESSION);
    assert_eq!(row.payload["process_exit_confirmed_by_operator"], true);
}

#[test]
fn signed_batch_of_released_rows_verifies_and_carries_no_credentials() {
    let (_directory, store) = new_store();
    let reason = format!("operator confirmed exit, pasted {CREDENTIAL} by mistake");
    record_released_cancellation(&store, &reason);
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task lineage");
    let created = rows
        .iter()
        .find(|row| row.kind == "session.created")
        .expect("session.created row");
    let released = rows.last().expect("release is the last journal row");
    assert!(
        !released.payload.to_string().contains(CREDENTIAL),
        "credential reached the stored audit row"
    );
    let created_writer = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let released_writer = WriterFields {
        actor_type: ActorType::User,
        actor_id: USER_ID.into(),
        ..writer_fields(
            CANCELLATION_EVENT_ID,
            "2026-01-03T04:05:08.000Z",
            2,
            Some(PREV_HASH_FEDCBA),
        )
    };
    let key = SigningKey::from_bytes(&[7; 32]);
    let header = BatchHeader {
        batch_id: "01J00000000000000000000001",
        created_at_utc: "2026-01-03T04:06:00Z",
        signing_principal_id: "service:synthetic-recorder-v2",
        signing_key_id: "synthetic-ed25519-v1",
    };
    let batch = build_signed_batch(
        &task_contract(TASK),
        &trusted_context(),
        &header,
        &[(created, &created_writer), (released, &released_writer)],
        &key,
    )
    .expect("build signed batch");
    let verifying_key = key.verifying_key();
    verify_signed_batch(&batch, &verifying_key).expect("signed batch verifies");
    let text = String::from_utf8(batch.clone()).expect("canonical JSON is UTF-8");
    assert!(
        !text.contains(CREDENTIAL),
        "credential reached the signed batch"
    );
    let mut tampered: Value = serde_json::from_slice(&batch).expect("parse signed batch");
    tampered["events"][1]["data"]["outcome"] = json!("failed");
    let tampered = serde_json::to_vec(&tampered).expect("serialize tampered batch");
    assert!(matches!(
        verify_signed_batch(&tampered, &verifying_key),
        Err(BatchError::SignatureInvalid)
    ));
}

#[test]
fn mixed_profile_batch_carries_each_event_on_its_released_schema_and_verifies() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let session = &rows[5];
    let approval = &rows[7];
    assert_eq!(session.kind, "session.created");
    assert_eq!(approval.kind, "approval.requested");
    let session_writer = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let approval_writer = writer_fields(
        CANCELLATION_EVENT_ID,
        "2026-01-03T04:05:07.000Z",
        1,
        Some(PREV_HASH_0123),
    );
    let key = SigningKey::from_bytes(&[7; 32]);
    let header = BatchHeader {
        batch_id: "01J00000000000000000000002",
        created_at_utc: "2026-01-03T04:06:00Z",
        signing_principal_id: "service:synthetic-recorder-v2",
        signing_key_id: "synthetic-ed25519-v1",
    };
    let batch = build_signed_batch(
        &task_contract(TASK),
        &trusted_context(),
        &header,
        &[(session, &session_writer), (approval, &approval_writer)],
        &key,
    )
    .expect("build mixed-profile signed batch");
    verify_signed_batch(&batch, &key.verifying_key()).expect("mixed-profile batch verifies");
    let frame: Value = serde_json::from_slice(&batch).expect("parse signed batch");
    let events = frame["events"].as_array().expect("events array");
    assert_eq!(events[0]["schema"], "mcao.siem.event/v1");
    assert_eq!(events[1]["schema"], "mcao.siem.event/v2");
    assert!(
        released_validator("schemas/v1/event.schema.json").is_valid(&events[0]),
        "session event violates the released v1 schema: {}",
        events[0]
    );
    assert!(
        released_validator("schemas/v2/event.schema.json").is_valid(&events[1]),
        "task event violates the released v2 schema: {}",
        events[1]
    );
}

/// Validator for one schema of the vendored motif-audit-event-contracts v2.0.0 tree.
fn released_validator(schema: &str) -> jsonschema::Validator {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/audit-envelope/fixtures/aec-v2.0.0")
        .join(schema);
    let schema: Value =
        serde_json::from_str(&fs::read_to_string(path).expect("read released schema"))
            .expect("released schema parses");
    jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("released schema compiles")
}

#[test]
fn empty_source_task_id_projects_to_null_that_the_released_schema_accepts() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let mut row = rows[5].clone();
    row.task_id = String::new();
    let activity = project_session_activity(
        &row,
        &task_contract(""),
        &trusted_context(),
        &writer_fields(
            SESSION_CREATED_EVENT_ID,
            "2026-01-03T04:05:06.789Z",
            0,
            None,
        ),
    )
    .expect("session row with an empty task id projects");
    let event = to_json(activity);
    let schema: Value = serde_json::from_str(include_str!(
        "../../../docs/audit-envelope/fixtures/aec-v2.0.0/schemas/v1/event.schema.json"
    ))
    .expect("released event schema parses");
    let validator = jsonschema::options()
        .with_draft(jsonschema::Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("released event schema compiles");
    assert!(validator.is_valid(&event));
    assert_eq!(event["data"]["task_id"], Value::Null);
}

#[test]
fn tool_calls_project_to_status_events_with_the_adapter_success_as_outcome() {
    let (_directory, store) = new_store();
    let stream = record_task_stream(&store);
    let after = stream.last().expect("stream has rows").sequence;
    store
        .record_tool_call_started(TASK, SESSION, "tool-1", "shell", "ls -la")
        .expect("record tool start");
    store
        .record_tool_call_finished(TASK, SESSION, "tool-1", false, None)
        .expect("record tool finish");
    let rows = store
        .task_events_after(TASK, after, 100)
        .expect("tool rows");
    let kinds: Vec<&str> = rows.iter().map(|row| row.kind.as_str()).collect();
    assert_eq!(kinds, ["tool.call_started", "tool.call_finished"]);
    assert_eq!(rows[1].payload["success"], false);
    assert!(rows[1].payload.get("duration_ms").is_none());
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let contract = task_contract(TASK);
    let context = trusted_context();
    let started = project_session_activity(&rows[0], &contract, &context, &fields)
        .expect("tool start projects");
    let finished = project_session_activity(&rows[1], &contract, &context, &fields)
        .expect("tool finish projects");
    assert_eq!(
        (started.data.category, started.data.outcome),
        ("status", "not_applicable")
    );
    assert_eq!(
        (finished.data.category, finished.data.outcome),
        ("status", "failure")
    );
    assert_eq!(finished.data.session_id, SESSION);
    assert_eq!(finished.data.task_id.as_deref(), Some(TASK));
}

#[test]
fn tool_call_finished_projects_to_the_golden_siem_fixture() {
    let (_directory, store) = new_store();
    let stream = record_task_stream(&store);
    let after = stream.last().expect("stream has rows").sequence;
    store
        .record_tool_call_finished(TASK, SESSION, "tool-1", false, Some(42))
        .expect("record tool finish");
    let rows = store
        .task_events_after(TASK, after, 100)
        .expect("tool rows");
    let fields = writer_fields(
        "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e63",
        "2026-01-03T04:05:07.000Z",
        0,
        None,
    );
    let activity =
        project_session_activity(&rows[0], &task_contract(TASK), &trusted_context(), &fields)
            .expect("tool finish projects");
    assert_eq!(to_json(activity), siem_fixture("tool-call-finished.json"));
}

#[test]
fn a_finished_tool_call_without_its_success_flag_refuses_projection() {
    let (_directory, store) = new_store();
    let stream = record_task_stream(&store);
    let after = stream.last().expect("stream has rows").sequence;
    store
        .record_tool_call_finished(TASK, SESSION, "tool-1", true, None)
        .expect("record tool finish");
    let mut row = store
        .task_events_after(TASK, after, 100)
        .expect("tool rows")
        .remove(0);
    row.payload = json!({"tool_id": "tool-1"});
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    assert_eq!(
        project_session_activity(&row, &task_contract(TASK), &trusted_context(), &fields),
        Err(ProjectionError::MissingToolSuccess)
    );
}

#[test]
fn a_repeated_tool_call_start_or_finish_journals_once() {
    let (_directory, store) = new_store();
    let stream = record_task_stream(&store);
    let after = stream.last().expect("stream has rows").sequence;
    for _ in 0..2 {
        store
            .record_tool_call_started(TASK, SESSION, "tool-1", "shell", "ls -la")
            .expect("record tool start");
        store
            .record_tool_call_finished(TASK, SESSION, "tool-1", true, Some(7))
            .expect("record tool finish");
    }
    let kinds: Vec<String> = store
        .task_events_after(TASK, after, 100)
        .expect("tool rows")
        .into_iter()
        .map(|row| row.kind)
        .collect();
    assert_eq!(kinds, ["tool.call_started", "tool.call_finished"]);
}

#[test]
fn approval_decisions_project_task_scoped_with_the_requester_identity() {
    let (_directory, store) = new_store();
    record_task_stream(&store);
    supersede_and_reject_approvals(&store);
    let rows = store
        .task_events_after(TASK, 0, 100)
        .expect("query task journal");
    let contract = task_contract(TASK);
    let context = trusted_context();
    let validator = scoped_validator();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let mut outcomes = Vec::new();
    for row in rows.iter().filter(|row| row.kind.starts_with("approval.")) {
        let projected = project_activity(row, &contract, &context, &fields)
            .expect("approval decision projects");
        let value = serde_json::to_value(projected).expect("serialize approval decision");
        assert!(
            validator.is_valid(&value),
            "{} violates the released v2 schema: {value}",
            row.kind
        );
        assert_eq!(value["data"]["scope"], "task");
        assert_eq!(value["data"]["task_id"], TASK);
        assert!(value["data"].get("session_id").is_none());
        assert_eq!(value["data"]["user"]["id"], USER_ID);
        assert_eq!(value["data"]["user"]["identity_source"], "github_login");
        let text = value.to_string();
        assert!(
            !text.contains("user-1") && !text.contains("reviewer-1"),
            "approver name reached the envelope: {text}"
        );
        outcomes.push((row.kind.clone(), value["data"]["outcome"].clone()));
    }
    let expected = vec![
        ("approval.requested".to_owned(), json!("not_applicable")),
        ("approval.approved".to_owned(), json!("not_applicable")),
        ("approval.superseded".to_owned(), json!("not_applicable")),
        ("approval.requested".to_owned(), json!("not_applicable")),
        ("approval.rejected".to_owned(), json!("rejected")),
    ];
    assert_eq!(outcomes, expected);
}

#[test]
fn refused_approval_attempt_projects_as_a_rejected_task_event() {
    let (_directory, store) = new_store();
    let mut row = record_task_stream(&store).swap_remove(7);
    assert_eq!(row.kind, "approval.requested");
    row.kind = "approval.refused".into();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let value = serde_json::to_value(
        project_activity(&row, &task_contract(TASK), &trusted_context(), &fields)
            .expect("refused approval attempt projects"),
    )
    .expect("serialize refusal");
    assert_eq!(value["data"]["event"], "approval.refused");
    assert_eq!(value["data"]["outcome"], "rejected");
    assert_eq!(value["data"]["scope"], "task");
}

#[test]
fn task_scoped_projection_refuses_a_session_an_empty_task_and_an_unmapped_kind() {
    let (_directory, store) = new_store();
    let rows = record_task_stream(&store);
    let context = trusted_context();
    let fields = writer_fields(
        SESSION_CREATED_EVENT_ID,
        "2026-01-03T04:05:06.789Z",
        0,
        None,
    );
    let mut with_session = rows[7].clone();
    with_session.session_id = Some(SESSION.into());
    assert_eq!(
        project_task_activity(&with_session, &task_contract(TASK), &context, &fields),
        Err(ProjectionError::SessionNotAllowed {
            kind: "approval.requested".into()
        })
    );
    let mut untasked = rows[7].clone();
    untasked.task_id = String::new();
    assert_eq!(
        project_task_activity(&untasked, &task_contract(""), &context, &fields),
        Err(ProjectionError::TaskRequired {
            kind: "approval.requested".into()
        })
    );
    let mut unmapped = rows[5].clone();
    unmapped.session_id = None;
    assert_eq!(
        project_activity(&unmapped, &task_contract(TASK), &context, &fields),
        Err(ProjectionError::UnmappedKind("session.created".into()))
    );
}
