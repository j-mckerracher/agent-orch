use super::*;
use orchestrator_core::records::Project;
use orchestrator_store::Store;
use serde_json::json;

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    (directory, api)
}

fn register_project(api: &DaemonApi) {
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            settings: json!({}),
        })
        .unwrap();
}

fn submit_params(key: &str, objective: &str) -> Value {
    json!({
        "idempotency_key": key,
        "contract": {
            "execution_target": "local",
            "project_id": "project-1",
            "parent_id": null,
            "objective": objective,
            "kind": "Implement",
            "agent": "codex",
            "dependencies": [],
            "verification": "None",
            "delivery": "ReportOnly",
            "autonomy": "WorkspaceWrites",
            "max_retries": 0,
            "max_repairs": 0,
            "profile": "standard"
        }
    })
}

fn create_running_task(api: &DaemonApi, task_id: &str) {
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};

    let contract = TaskContract {
        cloud_overflow: None,
        id: task_id.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Exercise daemon cancellation".into(),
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
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition(task_id, TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            task_id,
            &Attempt {
                id: "attempt-1".into(),
                task_id: task_id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state(task_id, "attempt-1", AttemptState::Running)
        .unwrap();
    api.store
        .add_session(
            task_id,
            &Session {
                id: "session-1".into(),
                attempt_id: "attempt-1".into(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(task_id, "session-1", SessionState::Running)
        .unwrap();
}

#[cfg(unix)]
struct TestChild(std::process::Child);

#[cfg(unix)]
impl TestChild {
    fn spawn_process_group() -> (Self, orchestrator_core::identity::ProcessIdentity) {
        Self::spawn_marked_process_group(None)
    }

    fn spawn_marked_process_group(
        marker: Option<&orchestrator_runtime::process_tree::RunMarker>,
    ) -> (Self, orchestrator_core::identity::ProcessIdentity) {
        use orchestrator_runtime::process_tree::RUN_MARKER_ENV;
        use std::os::unix::process::CommandExt;

        let mut command = std::process::Command::new("/bin/sleep");
        if let Some(marker) = marker {
            command.env(RUN_MARKER_ENV, marker.as_str());
        }
        let child = command
            .arg("30")
            .process_group(0)
            .spawn()
            .expect("spawn cancellation test process");
        let child = Self(child);
        let identity = orchestrator_runtime::reconcile::capture_process_identity(child.0.id())
            .expect("capture cancellation test process identity");
        (child, identity)
    }

    fn is_running(&mut self) -> bool {
        self.0
            .try_wait()
            .expect("observe cancellation test process")
            .is_none()
    }
}

#[cfg(unix)]
impl Drop for TestChild {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
        }
        let _ = self.0.wait();
    }
}

#[test]
fn every_rpc_method_rejects_malformed_parameters() {
    let (_directory, api) = new_api();
    let invalid = [
        ("projects.list", json!({"extra": true})),
        ("projects.register", json!({})),
        ("projects.register", json!({"path": 4})),
        ("projects.register", json!({"path": "/x", "extra": true})),
        ("tasks.submit", json!({"idempotency_key": 4})),
        ("tasks.list", json!({"extra": true})),
        ("tasks.get", json!({"task_id": 4})),
        ("tasks.cancel", json!({"task_id": "task-1"})),
        ("tasks.retry", json!({"task_id": "task-1"})),
        ("tasks.retry", json!({"idempotency_key": "k"})),
        ("tasks.retry", json!({"task_id": 4, "idempotency_key": "k"})),
        ("tasks.archive", json!({"idempotency_key": "k"})),
        (
            "tasks.archive",
            json!({"task_ids": [], "idempotency_key": "k"}),
        ),
        ("tasks.archive", json!({"task_ids": ["task-1"]})),
        (
            "tasks.archive",
            json!({"task_ids": [4], "idempotency_key": "k"}),
        ),
        ("agents.capabilities", json!({"extra": true})),
        ("agents.catalog", json!({"extra": true})),
        ("agents.validate_selection", json!({})),
        (
            "agents.validate_selection",
            json!({"agent": "codex", "extra": 1}),
        ),
        (
            "agents.validate_selection",
            json!({"agent": "codex", "model": "-bad"}),
        ),
        ("agents.validate_selection", json!({"agent": "codex"})),
        ("sessions.list", json!({"task_id": 4})),
        ("sessions.get", json!({"task_id": "task-1"})),
        ("sessions.events", json!({"task_id": "task-1"})),
        ("approvals.list", json!({"extra": true})),
        ("approvals.resolve", json!({"approval_id": "approval-1"})),
        ("workspaces.diff", json!({"task_id": 4})),
        ("delivery.request", json!({"task_id": "task-1"})),
    ];
    for (method, params) in invalid {
        assert_eq!(
            api.dispatch(method, params),
            Err(RpcError::InvalidParams),
            "{method}"
        );
    }
}

#[test]
fn task_submission_is_deduplicated_and_hides_project_path() {
    let (directory, api) = new_api();
    register_project(&api);
    let project_list = api.dispatch("projects.list", Value::Null).unwrap();
    assert_eq!(
        project_list,
        json!([{
            "id": "project-1", "code": actions::project_code("project-1"),
            "mode": "direct-pr", "cloud_execution": true
        }])
    );
    assert!(!project_list.to_string().contains("/private/project-root"));

    let params = submit_params("request-1", "Implement one safe task");
    let first = api.dispatch("tasks.submit", params.clone()).unwrap();
    assert_eq!(first["state"], "Queued");
    assert_eq!(api.dispatch("tasks.submit", params.clone()).unwrap(), first);
    assert_eq!(api.store.list().unwrap().len(), 1);
    assert_eq!(api.store.stream_events_after(0, 20).unwrap().len(), 2);
    assert_eq!(
        api.dispatch(
            "tasks.submit",
            submit_params("request-1", "different objective")
        ),
        Err(RpcError::IdempotencyConflict)
    );

    drop(api);
    let reopened = DaemonApi::new(directory.path()).unwrap();
    assert_eq!(reopened.dispatch("tasks.submit", params).unwrap(), first);
    assert_eq!(reopened.store.list().unwrap().len(), 1);
}

#[test]
fn canonical_agent_ids_map_each_launcher_and_its_display_name_only() {
    assert_eq!(canonical_agent_id("codex"), Some("codex"));
    assert_eq!(canonical_agent_id("Claude Code"), Some("claude-code"));
    assert_eq!(canonical_agent_id("github-copilot"), Some("github-copilot"));
    assert_eq!(canonical_agent_id("GitHub Copilot"), Some("github-copilot"));
    assert_eq!(canonical_agent_id("deepagents"), Some("deepagents"));
    assert_eq!(canonical_agent_id("pi"), Some("pi"));
    assert_eq!(canonical_agent_id("copilot"), None);
    assert_eq!(canonical_agent_id("GitHub"), None);
}

#[test]
fn copilot_task_submission_persists_the_launcher_id_for_either_name() {
    let (_directory, api) = new_api();
    register_project(&api);

    for (key, agent) in [
        ("copilot-id", "github-copilot"),
        ("copilot-name", "GitHub Copilot"),
    ] {
        let mut params = submit_params(key, "Submit a Copilot task");
        params["contract"]["agent"] = json!(agent);
        let accepted = api.dispatch("tasks.submit", params).unwrap();
        assert_eq!(accepted["contract"]["agent"], "github-copilot", "{agent}");
    }
    assert_eq!(api.store.list().unwrap().len(), 2);
}

#[test]
fn task_submission_normalizes_display_agent_names_and_rejects_unknown_agents() {
    let (_directory, api) = new_api();
    register_project(&api);

    let mut display_name = submit_params("display-agent", "Submit with a display name");
    display_name["contract"]["agent"] = json!("Codex");
    let accepted = api.dispatch("tasks.submit", display_name).unwrap();
    assert_eq!(accepted["contract"]["agent"], "codex");

    let mut unknown = submit_params("unknown-agent", "Reject an unsupported agent");
    unknown["contract"]["agent"] = json!("not-a-launcher");
    assert_eq!(
        api.dispatch("tasks.submit", unknown),
        Err(RpcError::InvalidParamsDetail(
            "the agent is not one this daemon runs for a task; choose one of codex, claude-code, github-copilot".to_owned()
        ))
    );
    assert_eq!(api.store.list().unwrap().len(), 1);
}

#[test]
fn task_submission_rejects_a_missing_parent_before_creating_a_task() {
    let (_directory, api) = new_api();
    register_project(&api);
    let mut params = submit_params("missing-parent", "Task with a missing parent");
    params["contract"]["parent_id"] = json!("not-a-task");

    assert_eq!(
        api.dispatch("tasks.submit", params.clone()),
        Err(RpcError::ParentNotFound)
    );
    assert_eq!(
        api.dispatch("tasks.submit", params),
        Err(RpcError::ParentNotFound),
        "the same request key must replay its validation failure"
    );
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn task_submission_rejects_a_missing_dependency_before_creating_a_task() {
    let (_directory, api) = new_api();
    register_project(&api);
    let mut params = submit_params("missing-dependency", "Task with a missing dependency");
    params["contract"]["dependencies"] = json!(["not-a-task"]);

    assert!(matches!(
        api.dispatch("tasks.submit", params),
        Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("dependency")
    ));
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn task_submission_accepts_an_existing_parent() {
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };

    let (_directory, api) = new_api();
    register_project(&api);
    let contract = TaskContract {
        cloud_overflow: None,
        id: "parent-task".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Parent task".into(),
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
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();

    let mut params = submit_params("valid-parent", "Child task");
    params["contract"]["parent_id"] = json!("parent-task");
    let child = api.dispatch("tasks.submit", params).unwrap();
    assert_eq!(child["contract"]["parent_id"], "parent-task");
}

#[test]
fn missing_task_returns_typed_not_found() {
    let (_directory, api) = new_api();
    assert_eq!(
        api.dispatch("tasks.get", json!({"task_id": "missing"})),
        Err(RpcError::NotFound)
    );
}

#[test]
fn session_events_replay_task_and_only_selected_session_events() {
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use orchestrator_core::records::Project;
    use orchestrator_core::task::{Attempt, AttemptState, Session, SessionState, TaskEvent};

    let (_directory, api) = new_api();
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/unused/project".into(),
            settings: json!({}),
        })
        .unwrap();
    let contract = TaskContract {
        cloud_overflow: None,
        id: "task-1".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Replay session history".into(),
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
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition("task-1", TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            "task-1",
            &Attempt {
                id: "attempt-1".into(),
                task_id: "task-1".into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .transition("task-1", TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state("task-1", "attempt-1", AttemptState::Running)
        .unwrap();
    for session_id in ["session-1", "session-2"] {
        api.store
            .add_session(
                "task-1",
                &Session {
                    id: session_id.into(),
                    attempt_id: "attempt-1".into(),
                    adapter: "codex".into(),
                    state: SessionState::Spawning,
                },
            )
            .unwrap();
        api.store
            .update_session_state("task-1", session_id, SessionState::Running)
            .unwrap();
    }

    let replay = api
        .dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": 0}),
        )
        .unwrap();
    let events = replay["events"].as_array().unwrap();
    let sequences = events
        .iter()
        .map(|event| event["sequence"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(events.iter().any(|event| event["session_id"].is_null()));
    assert!(events
        .iter()
        .any(|event| event["session_id"] == "session-1"));
    assert!(!events
        .iter()
        .any(|event| event["session_id"] == "session-2"));
    assert_eq!(
        api.dispatch("sessions.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let session = api
        .dispatch(
            "sessions.get",
            json!({"task_id": "task-1", "session_id": "session-1"}),
        )
        .unwrap();
    assert_eq!(session["session"]["state"], "Running");

    let cursor = sequences[2];
    let resumed = api
        .dispatch(
            "sessions.events",
            json!({
                "task_id": "task-1",
                "session_id": "session-1",
                "after_sequence": cursor
            }),
        )
        .unwrap();
    assert!(resumed["events"]
        .as_array()
        .unwrap()
        .iter()
        .all(|event| event["sequence"].as_i64().unwrap() > cursor));
}

#[test]
fn queued_task_cancellation_is_idempotent() {
    let (_directory, api) = new_api();
    register_project(&api);
    let submitted = api
        .dispatch(
            "tasks.submit",
            submit_params("submit-key", "Cancel this queued task"),
        )
        .unwrap();
    let task_id = submitted["contract"]["id"].as_str().unwrap();
    let params = json!({"task_id": task_id, "idempotency_key": "cancel-key"});
    let cancelled = api.dispatch("tasks.cancel", params.clone()).unwrap();
    assert_eq!(cancelled["state"], "Cancelled");
    assert_eq!(api.dispatch("tasks.cancel", params).unwrap(), cancelled);
    assert_eq!(
        api.dispatch("tasks.get", json!({"task_id": task_id}))
            .unwrap(),
        cancelled
    );
    assert_eq!(
        api.dispatch("tasks.list", Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn running_task_cancellation_rejects_owner_without_process_identity() {
    use orchestrator_store::{CancellationOwner, CancellationStatus};

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "running-with-owner-no-identity";
    create_running_task(&api, task_id);
    let owner = CancellationOwner::new(
        task_id.into(),
        "attempt-1".into(),
        "session-1".into(),
        "0123456789abcdef0123456789abcdef".into(),
    )
    .unwrap();
    api.store.register_cancellation_owner(&owner).unwrap();
    let before = api.store.get(task_id).unwrap();
    let audit_before = api.store.event_journal(0).unwrap();

    let result = api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-running-no-identity"}),
    );

    assert!(
        matches!(&result, Err(RpcError::Conflict)),
        "result={result:?}"
    );
    assert_eq!(before, api.store.get(task_id).unwrap());
    assert_eq!(audit_before, api.store.event_journal(0).unwrap());
    assert_eq!(
        api.store.cancellation_status_for_task(task_id).unwrap(),
        None::<CancellationStatus>,
        "no request may be created for an owner that is not provably alive"
    );
    assert_eq!(api.store.open_cancellation_owners().unwrap().len(), 1);
}

#[cfg(unix)]
#[test]
fn running_task_cancellation_requests_owner_without_mutating_run_state() {
    use orchestrator_core::task::{AttemptState, SessionState, TaskState};
    use orchestrator_store::{CancellationOwner, CancellationStatus};

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "running-with-owner";
    create_running_task(&api, task_id);
    let (mut child, identity) = TestChild::spawn_process_group();
    api.store
        .record_session_identity(task_id, "session-1", &identity)
        .unwrap();
    let owner = CancellationOwner::new(
        task_id.into(),
        "attempt-1".into(),
        "session-1".into(),
        "0123456789abcdef0123456789abcdef".into(),
    )
    .unwrap()
    .with_exact_process_identity(
        orchestrator_runtime::reconcile::capture_exact_process_identity(child.0.id()).unwrap(),
    );
    api.store.register_cancellation_owner(&owner).unwrap();
    let before = api.store.get(task_id).unwrap();
    let audit_before = api.store.event_journal(0).unwrap();
    let stream_before = api.store.stream_events_after(0, 100).unwrap();

    let (result, _) = std::thread::scope(|scope| {
        let (sender, receiver) = std::sync::mpsc::channel();
        let api = &api;
        scope.spawn(move || {
            sender
                .send(api.dispatch(
                    "tasks.cancel",
                    json!({"task_id": task_id, "idempotency_key": "cancel-running"}),
                ))
                .unwrap();
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            if child.0.try_wait().unwrap().is_some() {
                let result = receiver
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("cancellation response after reaping process");
                return (result, true);
            }
            if let Ok(result) = receiver.try_recv() {
                return (result, false);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cancellation did not finish or stop the process"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    });
    let running = child.is_running();
    let after = api.store.get(task_id).unwrap();
    let audit_after = api.store.event_journal(0).unwrap();
    let stream_after = api.store.stream_events_after(0, 100).unwrap();
    let cancellation = api.store.cancellation_status_for_task(task_id);
    let response_state = result
        .as_ref()
        .ok()
        .and_then(|value| value["state"].as_str());
    let cancellation_is_pending = matches!(&cancellation, Ok(Some(CancellationStatus::Pending)));

    assert!(
        response_state == Some("Running")
            && before == after
            && after.state == TaskState::Running
            && after.attempts[0].state == AttemptState::Running
            && after.sessions[0].state == SessionState::Running
            && audit_before == audit_after
            && stream_before == stream_after
            && cancellation_is_pending
            && running,
        "result={result:?}, task={:?}, attempt={:?}, session={:?}, \
         audit_events={}->{}, durable_events={}->{}, \
         cancellation={cancellation:?}, process_running={running}",
        after.state,
        after.attempts[0].state,
        after.sessions[0].state,
        audit_before.len(),
        audit_after.len(),
        stream_before.len(),
        stream_after.len()
    );
}

#[cfg(unix)]
#[test]
fn running_task_cancellation_with_crashed_owner_conflicts_and_retires_generation() {
    use orchestrator_core::task::TaskState;
    use orchestrator_store::{CancellationOwner, CancellationStatus};

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "running-with-crashed-owner";
    create_running_task(&api, task_id);
    let (mut owner_process, _) = TestChild::spawn_process_group();
    let owner = CancellationOwner::new(
        task_id.into(),
        "attempt-1".into(),
        "session-1".into(),
        "0123456789abcdef0123456789abcdef".into(),
    )
    .unwrap()
    .with_exact_process_identity(
        orchestrator_runtime::reconcile::capture_exact_process_identity(owner_process.0.id())
            .unwrap(),
    );
    api.store.register_cancellation_owner(&owner).unwrap();
    owner_process.0.kill().unwrap();
    owner_process.0.wait().unwrap();
    let before = api.store.get(task_id).unwrap();
    let audit_before = api.store.event_journal(0).unwrap();

    let result = api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-crashed-owner"}),
    );

    assert!(
        matches!(&result, Err(RpcError::Conflict)),
        "result={result:?}"
    );
    let after = api.store.get(task_id).unwrap();
    assert_eq!(before, after);
    assert_eq!(after.state, TaskState::Running);
    assert_eq!(audit_before, api.store.event_journal(0).unwrap());
    assert!(api.store.open_cancellation_owners().unwrap().is_empty());
    assert_ne!(
        api.store.cancellation_status_for_task(task_id).unwrap(),
        Some(CancellationStatus::Pending),
        "a dead owner must never leave a Pending request behind"
    );
    let retry = api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-crashed-owner-retry"}),
    );
    assert!(matches!(&retry, Err(RpcError::Conflict)), "retry={retry:?}");
}

#[cfg(unix)]
#[test]
fn running_task_without_owner_rejects_cancellation_without_partial_updates() {
    use orchestrator_core::task::TaskState;

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "running-without-owner";
    create_running_task(&api, task_id);
    let (mut child, identity) = TestChild::spawn_process_group();
    api.store
        .record_session_identity(task_id, "session-1", &identity)
        .unwrap();
    let before = api.store.get(task_id).unwrap();
    let audit_before = api.store.event_journal(0).unwrap();
    let stream_before = api.store.stream_events_after(0, 100).unwrap();

    let result = api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-without-owner"}),
    );
    let running = child.is_running();
    let after = api.store.get(task_id).unwrap();
    let audit_after = api.store.event_journal(0).unwrap();
    let stream_after = api.store.stream_events_after(0, 100).unwrap();

    assert!(
        matches!(&result, Err(RpcError::Conflict))
            && before == after
            && after.state == TaskState::Running
            && audit_before == audit_after
            && stream_before == stream_after
            && running,
        "result={result:?}, task={:?}, attempt={:?}, session={:?}, \
         audit_events={}->{}, durable_events={}->{}, process_running={running}",
        after.state,
        after.attempts[0].state,
        after.sessions[0].state,
        audit_before.len(),
        audit_after.len(),
        stream_before.len(),
        stream_after.len()
    );
}

/// A task whose candidate awaits verification. Its run has exited, so no session is live.
fn create_verifying_task(api: &DaemonApi, task_id: &str) {
    use orchestrator_core::task::{AttemptState, SessionState, TaskEvent};

    create_running_task(api, task_id);
    api.store
        .update_session_state(task_id, "session-1", SessionState::Exited)
        .unwrap();
    api.store
        .update_attempt_state(task_id, "attempt-1", AttemptState::CandidateReady)
        .unwrap();
    api.store
        .transition(task_id, TaskEvent::CandidateReady)
        .unwrap();
}

#[test]
fn verifying_task_cancellation_cancels_the_candidate_attempt() {
    use orchestrator_core::task::{AttemptState, AuditEvent, SessionState, TaskState};

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "verifying-task";
    create_verifying_task(&api, task_id);

    let result = api.dispatch(
        "tasks.cancel",
        json!({"task_id": task_id, "idempotency_key": "cancel-verifying"}),
    );
    let after = api.store.get(task_id).unwrap();
    let verification_cancels = after
        .events
        .iter()
        .filter(|event| **event == AuditEvent::VerificationCancelled)
        .count();

    assert!(
        matches!(&result, Ok(task) if task["state"] == "Cancelled")
            && after.state == TaskState::Cancelled
            && after.attempts[0].state == AttemptState::Cancelled
            && after.sessions[0].state == SessionState::Exited
            && verification_cancels == 1,
        "result={result:?}, task={:?}, attempt={:?}, session={:?}, \
         verification_cancels={verification_cancels}",
        after.state,
        after.attempts[0].state,
        after.sessions[0].state,
    );
}

#[test]
fn verifying_task_cancellation_leaves_reconcile_clean() {
    let (_directory, api) = new_api();
    register_project(&api);
    create_verifying_task(&api, "verifying-task");
    api.dispatch(
        "tasks.cancel",
        json!({"task_id": "verifying-task", "idempotency_key": "cancel-verifying"}),
    )
    .unwrap();

    assert_eq!(
        orchestrator_engine::reconcile::reconcile_before_scheduling(&api.store),
        Ok(())
    );
}

#[test]
fn in_place_task_with_a_verification_gate_is_refused_at_submit() {
    let (_directory, api) = new_api();
    api.store
        .register_project(&Project {
            id: "home".into(),
            root_path: "/private/home".into(),
            settings: json!({"in_place": true}),
        })
        .unwrap();
    let mut gated = submit_params("gated", "Verify in place");
    gated["contract"]["project_id"] = json!("home");
    gated["contract"]["verification"] = json!({"Commands": {"commands": [["cargo", "test"]]}});

    assert!(matches!(
        api.dispatch("tasks.submit", gated),
        Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("home directory")
    ));
    assert_eq!(api.store.list().unwrap().len(), 0);

    let mut ungated = submit_params("ungated", "Report in place");
    ungated["contract"]["project_id"] = json!("home");
    assert_eq!(
        api.dispatch("tasks.submit", ungated).unwrap()["state"],
        "Queued"
    );
}

#[test]
fn approval_resolution_uses_allowlisted_actor_and_is_idempotent() {
    use orchestrator_core::approval::{
        Actor, ApprovalAction, ApprovalActionKind, ApprovalState, ApproverAllowlist,
        ParameterDigest,
    };
    use orchestrator_core::authorization::ActionKind;
    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };

    let (_directory, api) = new_api();
    register_project(&api);
    let contract = TaskContract {
        cloud_overflow: None,
        id: "task-1".into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Approve a report".into(),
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
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    let allowlist = ApproverAllowlist::new("local-user", Vec::<String>::new()).unwrap();
    let action = ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::ReportPublish),
        ParameterDigest::from_sha256([7; 32]),
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "task-1",
    )
    .unwrap();
    api.store
        .request_approval(
            "approval-1",
            &action,
            &Actor::Agent("agent-1".into()),
            &allowlist,
        )
        .unwrap();
    assert_eq!(
        api.dispatch("approvals.list", Value::Null)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let params = json!({
        "approval_id": "approval-1",
        "decision": "approve",
        "idempotency_key": "approval-key"
    });
    let resolved = api.dispatch("approvals.resolve", params.clone()).unwrap();
    assert_eq!(resolved["state"]["state"], "approved");
    assert_eq!(api.dispatch("approvals.resolve", params).unwrap(), resolved);
    assert!(api
        .dispatch("approvals.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        api.store.get_approval("approval-1").unwrap().state,
        ApprovalState::Approved {
            by: Actor::User("local-user".into())
        }
    );
}

#[test]
fn running_task_keeps_daemon_alive_without_connected_clients() {
    use orchestrator_core::task::TaskEvent;

    let (_directory, api) = new_api();
    register_project(&api);
    let queued = api
        .dispatch(
            "tasks.submit",
            submit_params("lifecycle-key", "Keep running"),
        )
        .unwrap();
    assert!(!api.keep_alive());
    let task_id = queued["contract"]["id"].as_str().unwrap();
    api.store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .unwrap();
    assert!(api.keep_alive());
}

#[test]
fn update_idle_closes_admission_when_nothing_runs() {
    let (_directory, api) = new_api();
    register_project(&api);

    assert!(api.try_begin_idle_shutdown());
    for (method, params) in [
        ("projects.list", Value::Null),
        ("tasks.submit", submit_params("late-key", "Too late")),
    ] {
        assert_eq!(api.dispatch(method, params), Err(RpcError::Conflict));
    }
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn update_idle_is_refused_while_a_task_runs_and_leaves_the_daemon_serving() {
    let (_directory, api) = new_api();
    register_project(&api);
    create_running_task(&api, "running-task");

    assert!(!api.try_begin_idle_shutdown());
    assert!(api.dispatch("projects.list", Value::Null).is_ok());
}

#[test]
fn update_idle_is_refused_while_a_sign_in_waits_on_the_browser_but_not_after_it_fails() {
    let (_directory, api) = new_api();
    let pending = LoginResponse {
        provider: "anthropic".to_owned(),
        state: LoginFlowState::Pending,
        verification_url: Some("https://auth.example.test/authorize".to_owned()),
        user_code: None,
        detail: None,
    };
    lock_omp_logins(&api.omp_logins).insert("anthropic".to_owned(), Some(pending));
    assert!(!api.try_begin_idle_shutdown());

    lock_omp_logins(&api.omp_logins).insert(
        "anthropic".to_owned(),
        Some(login_failure("anthropic", "boom")),
    );
    assert!(api.try_begin_idle_shutdown());
}

#[test]
fn update_idle_is_refused_while_a_request_or_pass_holds_the_gate_then_accepted() {
    let (_directory, api) = new_api();
    let working = serving(&api.stop_gate).expect("gate is open");

    assert!(!api.try_begin_idle_shutdown());
    assert!(
        serving(&api.stop_gate).is_some(),
        "a refusal changes nothing"
    );
    drop(working);
    assert!(api.try_begin_idle_shutdown());
    assert!(serving(&api.stop_gate).is_none());
}

#[test]
fn update_idle_recovers_a_poisoned_gate_and_accepts_when_idle() {
    let (_directory, api) = new_api();
    let gate = api.stop_gate.clone();
    let poisoner = std::thread::spawn(move || {
        let _held = gate.write().unwrap();
        panic!("poison the gate");
    });
    assert!(poisoner.join().is_err());
    assert!(api.stop_gate.is_poisoned());

    assert!(api.try_begin_idle_shutdown());
    assert!(serving(&api.stop_gate).is_none());
}

#[test]
fn update_idle_is_refused_while_a_conversation_turn_runs() {
    use crate::api::conversation_runtime::{
        ConversationRuntime, ConversationService, ReplySink, RuntimeFailure, RuntimeIdentity,
        TurnControl, TurnRequest,
    };

    struct Turning;

    impl ConversationRuntime for Turning {
        fn identity(&self, _: Option<&conversation_runtime::Choice>) -> RuntimeIdentity {
            RuntimeIdentity {
                name: "turning".into(),
                version: "1.0.0".into(),
            }
        }

        fn has_active_turns(&self) -> bool {
            true
        }

        fn start_turn(
            &self,
            _: TurnRequest,
            _: ReplySink,
        ) -> Result<Box<dyn TurnControl>, RuntimeFailure> {
            Err(RuntimeFailure::Busy)
        }
    }

    let (_directory, mut api) = new_api();
    api.conversations = ConversationService::new(
        api.store.clone(),
        api.project_roots.clone(),
        Arc::new(Turning),
        Arc::new(conversation_agent::StoreWorkstreams(api.store.clone())),
        false,
        api.config.load.clone(),
        api.config.provider_limits.clone(),
    );

    assert!(!api.try_begin_idle_shutdown());
}

#[test]
fn idempotency_fingerprint_normalizes_omitted_optional_fields() {
    let (_directory, api) = new_api();
    let omitted = json!({
        "task_id": "missing",
        "approval_id": "approval-1",
        "verification_run_id": "verification-1",
        "action": "report_only",
        "idempotency_key": "normalized-key"
    });
    assert_eq!(
        api.dispatch("delivery.request", omitted),
        Err(RpcError::NotFound)
    );
    let explicit_null = json!({
        "task_id": "missing",
        "workspace_id": null,
        "approval_id": "approval-1",
        "verification_run_id": "verification-1",
        "action": "report_only",
        "target_ref": null,
        "idempotency_key": "normalized-key"
    });
    assert_eq!(
        api.dispatch("delivery.request", explicit_null),
        Err(RpcError::NotFound)
    );
}

#[path = "api_safety_tests.rs"]
mod safety;

fn git_init(path: &Path) {
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(path)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn project_registration_validates_the_repository_and_is_idempotent() {
    let (_directory, api) = new_api();
    let repository = tempfile::tempdir().unwrap();
    git_init(repository.path());
    std::fs::create_dir(repository.path().join("nested")).unwrap();
    let root = Repository::new(repository.path())
        .unwrap()
        .path()
        .display()
        .to_string();

    let registered = api
        .dispatch(
            "projects.register",
            json!({"path": repository.path().to_str().unwrap()}),
        )
        .unwrap();
    assert_eq!(registered, json!({"id": root}));
    let nested = repository.path().join("nested");
    assert_eq!(
        api.dispatch(
            "projects.register",
            json!({"path": nested.to_str().unwrap()})
        )
        .unwrap(),
        registered
    );
    assert_eq!(
        api.dispatch("projects.list", Value::Null).unwrap(),
        json!([{
            "id": root, "code": actions::project_code(&root),
            "mode": "direct-pr", "cloud_execution": true
        }])
    );
    assert_eq!(api.store.get_project(&root).unwrap().root_path, root);

    let plain = tempfile::tempdir().unwrap();
    for path in [plain.path().to_str().unwrap(), "relative/path", ""] {
        assert!(
            matches!(
                api.dispatch("projects.register", json!({"path": path})),
                Err(RpcError::InvalidParams | RpcError::InvalidParamsDetail(_))
            ),
            "{path}"
        );
    }
    assert_eq!(api.store.list_projects().unwrap().len(), 1);
}

#[test]
fn session_events_page_and_report_a_cursor_beyond_the_journal() {
    use orchestrator_core::approval::{
        Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
    };
    use orchestrator_core::authorization::ActionKind;

    let (_directory, api) = new_api();
    register_project(&api);
    create_running_task(&api, "task-1");
    let allowlist = ApproverAllowlist::new("local-user", Vec::<String>::new()).unwrap();
    for index in 0..130u8 {
        let action = ApprovalAction::new(
            ApprovalActionKind::Delivery(ActionKind::ReportPublish),
            ParameterDigest::from_sha256([index; 32]),
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "task-1",
        )
        .unwrap();
        api.store
            .request_approval(
                &format!("approval-{index}"),
                &action,
                &Actor::Agent("agent-1".into()),
                &allowlist,
            )
            .unwrap();
    }

    let mut cursor = 0;
    let mut sequences = Vec::new();
    let mut pages = 0;
    loop {
        let page = api
            .dispatch(
                "sessions.events",
                json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": cursor}),
            )
            .unwrap();
        pages += 1;
        let events = page["events"].as_array().unwrap();
        assert!(events.len() <= EVENT_PAGE_SIZE);
        sequences.extend(
            events
                .iter()
                .map(|event| event["sequence"].as_i64().unwrap()),
        );
        cursor = page["next_after_sequence"].as_i64().unwrap();
        if !page["more"].as_bool().unwrap() {
            break;
        }
    }
    assert!(pages > 1, "fixture must exceed one page");
    assert!(sequences.windows(2).all(|pair| pair[0] < pair[1]));
    let expected: Vec<i64> = api
        .store
        .session_events_after("task-1", "session-1", 0, 1024)
        .unwrap()
        .iter()
        .map(|event| event.sequence)
        .collect();
    assert_eq!(sequences, expected);
    assert_eq!(cursor, *expected.last().unwrap());

    let latest = api.store.latest_event_sequence().unwrap();
    let at_head = api
        .dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": latest}),
        )
        .unwrap();
    assert_eq!(at_head["events"], json!([]));
    assert_eq!(at_head["next_after_sequence"], latest);
    assert_eq!(
        api.dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": latest + 1}),
        ),
        Err(RpcError::ReplayGap)
    );
    assert_eq!(
        api.dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": -1}),
        ),
        Err(RpcError::InvalidParams)
    );

    let epoch = at_head["epoch"].as_str().unwrap().to_owned();
    assert_eq!(api.store.store_epoch().unwrap(), epoch);
    assert_eq!(api.journal_epoch().unwrap(), Some(epoch.clone()));
    assert!(api
        .dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": 0, "epoch": epoch}),
        )
        .is_ok());
    assert_eq!(
        api.dispatch(
            "sessions.events",
            json!({"task_id": "task-1", "session_id": "session-1", "after_sequence": 0, "epoch": "0".repeat(32)}),
        ),
        Err(RpcError::EpochMismatch)
    );
}

fn api_with_memory_sink() -> (
    tempfile::TempDir,
    DaemonApi,
    orchestrator_diagnostics::Diagnostics,
) {
    let directory = tempfile::tempdir().unwrap();
    let diagnostics = orchestrator_diagnostics::Diagnostics::memory();
    let mut config = ExecutorConfig::for_data_dir(directory.path());
    config.diagnostics = diagnostics.clone();
    let api = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        Arc::new(crate::base_resolver::FakeBaseResolver::new()),
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    (directory, api, diagnostics)
}

#[test]
fn internal_error_causes_reach_the_injected_redacting_sink() {
    let (_directory, api, diagnostics) = api_with_memory_sink();
    let error = api.report_internal(|| {
        map_store_error(StoreError::Io(std::io::Error::other(
            "disk failed password=SECRETVALUE10",
        )))
    });
    assert_eq!(error, RpcError::Internal);
    let lines = diagnostics.lines().join("\n");
    assert!(lines.contains("\"event\":\"internal_error\""), "{lines}");
    assert!(lines.contains("\"source\":\"store\""), "{lines}");
    assert!(lines.contains("disk failed"), "{lines}");
    assert!(!lines.contains("SECRETVALUE10"), "{lines}");
}

#[test]
fn internal_causes_do_not_leak_into_the_next_request() {
    let (_directory, api, diagnostics) = api_with_memory_sink();
    // Queued outside any request, for example by a mapper called elsewhere.
    let _ = map_store_error(StoreError::WorkerStopped);
    let value = api.report_internal(|| 7);
    assert_eq!(value, 7);
    assert!(diagnostics.lines().is_empty(), "{:?}", diagnostics.lines());
    let _ = api.report_internal(|| map_store_error(StoreError::WorkerStopped));
    assert_eq!(diagnostics.lines().len(), 1);
}

#[test]
fn idempotency_store_failures_report_their_cause_too() {
    let (_directory, api, diagnostics) = api_with_memory_sink();
    let error = api.report_internal(|| idempotency::map_store_error(StoreError::WorkerStopped));
    assert_eq!(error, RpcError::Internal);
    assert!(diagnostics
        .lines()
        .join("\n")
        .contains("\"source\":\"idempotency\""));
    assert_eq!(
        idempotency::map_store_error(StoreError::IdempotencyConflict),
        RpcError::IdempotencyConflict
    );
}

#[test]
fn agent_commands_carry_the_whole_objective_and_windows_refuses_a_65000_character_one() {
    let (_directory, api) = new_api();
    let objective = "z".repeat(65_000);
    for agent in ["codex", "claude-code"] {
        let status_dir = crate::executor::placeholder_status_dir(&api.config);
        let (program, args) = agent_command(
            &api.config,
            agent,
            &objective,
            None,
            Default::default(),
            None,
            crate::executor::submit_channel(&status_dir, crate::executor::ChannelSupport::ALL),
            &CliGuardProjection::default(),
            Default::default(),
            &[],
        )
        .unwrap();
        assert!(
            args.contains(&objective),
            "{agent}: the objective is passed whole"
        );
        let error = orchestrator_runtime::command_line::check_windows(&program, &args)
            .expect_err("65,000 characters plus flags exceed the 32,767 limit");
        assert_eq!(error.limit, 32_767);
    }
    let status_dir = crate::executor::placeholder_status_dir(&api.config);
    assert!(agent_command(
        &api.config,
        "pi",
        &objective,
        None,
        Default::default(),
        None,
        crate::executor::submit_channel(&status_dir, crate::executor::ChannelSupport::ALL),
        &CliGuardProjection::default(),
        Default::default(),
        &[],
    )
    .is_none());
}

// The objective passes contract validation (at most 64 KiB) and only the
// Windows command-line limit rejects it, so this cannot be reached elsewhere.
#[cfg(windows)]
#[test]
fn windows_submit_refuses_an_objective_that_cannot_be_passed_to_the_agent() {
    let (_directory, api, diagnostics) = api_with_memory_sink();
    register_project(&api);
    let result = api.dispatch(
        "tasks.submit",
        submit_params("too-long", &"z".repeat(65_000)),
    );
    assert!(matches!(
        result,
        Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("command line")
    ));
    let lines = diagnostics.lines().join("\n");
    assert!(
        lines.contains("task_submit_command_line_too_long"),
        "{lines}"
    );
    assert!(lines.contains("Shorten the task objective"), "{lines}");
}

#[test]
fn tasks_message_while_running_queues_message_and_interrupt_without_executor_conflicts() {
    let (_directory, api) = new_api();
    register_project(&api);
    create_running_task(&api, "task-running-msg");

    let queued = api
        .dispatch(
            "tasks.message",
            json!({
                "task_id": "task-running-msg",
                "text": "follow up while running",
                "idempotency_key": "msg-run-1"
            }),
        )
        .unwrap();
    assert_eq!(queued["task_id"], "task-running-msg");
    assert_eq!(queued["queued"], true);
    assert!(api
        .store
        .has_undelivered_task_messages("task-running-msg")
        .unwrap());

    let interrupt_err = api.dispatch(
        "tasks.interrupt",
        json!({
            "task_id": "task-running-msg",
            "idempotency_key": "int-run-1"
        }),
    );
    assert_eq!(interrupt_err, Err(RpcError::Conflict));

    let steer_err = api.dispatch(
        "tasks.steer",
        json!({
            "task_id": "task-running-msg",
            "text": "steer without runner",
            "idempotency_key": "steer-run-1"
        }),
    );
    assert_eq!(steer_err, Err(RpcError::Conflict));
}

#[test]
fn a_submission_without_a_profile_is_refused_and_writes_nothing() {
    let (_directory, api) = new_api();
    register_project(&api);
    let mut params = submit_params("no-profile-1", "Add a parser test.");
    params["contract"]
        .as_object_mut()
        .unwrap()
        .remove("profile");
    assert!(matches!(
        api.dispatch("tasks.submit", params),
        Err(RpcError::InvalidParamsDetail(_))
    ));
    assert_eq!(api.dispatch("tasks.list", Value::Null).unwrap(), json!([]));
}

#[test]
fn a_submission_with_an_unknown_profile_is_refused() {
    let (_directory, api) = new_api();
    register_project(&api);
    let mut params = submit_params("unknown-profile-1", "Add a parser test.");
    params["contract"]["profile"] = json!("gold-plated");
    assert!(matches!(
        api.dispatch("tasks.submit", params),
        Err(RpcError::InvalidParams)
    ));
}

#[test]
fn a_submission_whose_base_cannot_be_resolved_is_refused_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::with_config(
        directory.path(),
        ExecutorConfig::for_data_dir(directory.path()),
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        Arc::new(crate::base_resolver::GitBaseResolver),
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    register_project(&api);
    assert_eq!(
        api.dispatch(
            "tasks.submit",
            submit_params("no-base-1", "Add a parser test.")
        ),
        Err(RpcError::InvalidParamsDetail(
            crate::base_resolver::BASE_UNSELECTABLE.to_owned()
        ))
    );
    assert_eq!(api.dispatch("tasks.list", Value::Null).unwrap(), json!([]));
}

#[test]
fn every_profile_is_admitted_as_a_provisional_decision_on_the_base() {
    let (_directory, api) = new_api();
    register_project(&api);
    for profile in ["docs-only", "small", "standard", "high-risk"] {
        let mut params = submit_params(&format!("profile-{profile}"), "Add a parser test.");
        params["contract"]["profile"] = json!(profile);
        let accepted = api.dispatch("tasks.submit", params).unwrap();
        assert_eq!(accepted["assignment"]["profile"], profile);
        assert_eq!(accepted["assignment"]["stage"], "provisional");
        assert_eq!(
            accepted["assignment"]["policy_version"],
            "assignment-profile-policy-v1"
        );
        assert_eq!(
            accepted["assignment"]["base_commit"],
            crate::base_resolver::FAKE_BASE_COMMIT
        );
    }
}

#[test]
fn tasks_list_returns_newest_created_tasks_first() {
    let (_directory, api) = new_api();
    register_project(&api);
    // Submit in an order whose generated ids are not ordered by creation time.
    let first = api
        .dispatch("tasks.submit", submit_params("order-first", "First task"))
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = api
        .dispatch("tasks.submit", submit_params("order-second", "Second task"))
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let third = api
        .dispatch("tasks.submit", submit_params("order-third", "Third task"))
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let listed: Vec<String> = api
        .dispatch("tasks.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["contract"]["id"].as_str().unwrap().to_owned())
        .collect();

    assert_eq!(listed, vec![third, second, first]);
}

#[cfg(unix)]
fn running_task_with_live_owner(api: &DaemonApi, task_id: &str) -> TestChild {
    running_task_recording(api, task_id, true, |identity| identity)
}

#[cfg(unix)]
fn running_task_recording(
    api: &DaemonApi,
    task_id: &str,
    mark_test_process: bool,
    recorded: impl FnOnce(
        orchestrator_core::identity::ProcessIdentity,
    ) -> orchestrator_core::identity::ProcessIdentity,
) -> TestChild {
    use orchestrator_runtime::process_tree::RunMarker;
    use orchestrator_store::CancellationOwner;

    create_running_task(api, task_id);
    let marker = RunMarker::new_unique();
    let (child, identity) =
        TestChild::spawn_marked_process_group(mark_test_process.then_some(&marker));
    api.store
        .record_session_identity_with_marker(
            task_id,
            "session-1",
            &recorded(identity),
            Some(marker.as_str()),
        )
        .unwrap();
    let owner = CancellationOwner::new(
        task_id.into(),
        "attempt-1".into(),
        "session-1".into(),
        "0123456789abcdef0123456789abcdef".into(),
    )
    .unwrap()
    .with_exact_process_identity(
        orchestrator_runtime::reconcile::capture_exact_process_identity(child.0.id()).unwrap(),
    );
    api.store.register_cancellation_owner(&owner).unwrap();
    child
}

fn force_stop_kinds(api: &DaemonApi) -> Vec<String> {
    api.store
        .stream_events_after(0, 100)
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .filter(|kind| kind.starts_with("task.force_stop"))
        .collect()
}

#[cfg(unix)]
#[test]
fn force_stop_kills_the_recorded_process_and_leaves_settling_to_the_run_owner() {
    use orchestrator_core::task::TaskState;

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "force-stop-live";
    let mut child = running_task_with_live_owner(&api, task_id);

    let answer = api
        .dispatch(
            "tasks.force_stop",
            json!({"task_id": task_id, "idempotency_key": "force-stop-live"}),
        )
        .unwrap();

    assert_eq!(
        answer["outcome"],
        json!({"proof": "unconfirmed", "reason": "local_stop_unverified"})
    );
    assert_eq!(answer["task"]["state"], "Running");
    assert!(!child.is_running());
    assert_eq!(api.store.get(task_id).unwrap().state, TaskState::Running);
    assert_eq!(
        force_stop_kinds(&api),
        ["task.force_stop_requested", "task.force_stop_unconfirmed"]
    );
}

#[cfg(unix)]
#[test]
fn force_stop_replays_the_first_answer_without_signalling_again() {
    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "force-stop-replay";
    let _child = running_task_with_live_owner(&api, task_id);
    let params = json!({"task_id": task_id, "idempotency_key": "force-stop-replay"});

    let first = api.dispatch("tasks.force_stop", params.clone()).unwrap();
    let second = api.dispatch("tasks.force_stop", params).unwrap();

    assert_eq!(first, second);
    assert_eq!(force_stop_kinds(&api).len(), 2);
}

#[cfg(unix)]
#[test]
fn force_stop_never_signals_a_process_whose_identity_no_longer_matches() {
    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "force-stop-reused-pid";
    let mut child = running_task_recording(&api, task_id, false, |mut identity| {
        identity.start_time_micros = Some(1);
        identity
    });

    let answer = api
        .dispatch(
            "tasks.force_stop",
            json!({"task_id": task_id, "idempotency_key": "force-stop-reused-pid"}),
        )
        .unwrap();

    assert_eq!(answer["outcome"]["proof"], "unconfirmed");
    assert_eq!(answer["outcome"]["reason"], "identity_unverifiable");
    assert!(child.is_running());
    assert_eq!(
        force_stop_kinds(&api),
        ["task.force_stop_requested", "task.force_stop_unconfirmed"]
    );
}

#[cfg(unix)]
#[test]
fn force_stop_without_a_live_owner_is_unconfirmed_and_signals_nothing() {
    use orchestrator_core::task::TaskState;

    let (_directory, api) = new_api();
    register_project(&api);
    let task_id = "force-stop-no-owner";
    create_running_task(&api, task_id);
    let (mut child, identity) = TestChild::spawn_process_group();
    api.store
        .record_session_identity(task_id, "session-1", &identity)
        .unwrap();

    let answer = api
        .dispatch(
            "tasks.force_stop",
            json!({"task_id": task_id, "idempotency_key": "force-stop-no-owner"}),
        )
        .unwrap();

    assert_eq!(answer["outcome"]["proof"], "unconfirmed");
    assert_eq!(answer["outcome"]["reason"], "owner_not_live");
    assert!(child.is_running());
    assert_eq!(api.store.get(task_id).unwrap().state, TaskState::Running);
}

#[test]
fn force_stop_of_a_task_that_is_not_running_conflicts_and_journals_nothing() {
    let (_directory, api) = new_api();
    register_project(&api);
    let queued = api
        .dispatch("tasks.submit", submit_params("force-stop-queued", "Queued"))
        .unwrap()["contract"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let result = api.dispatch(
        "tasks.force_stop",
        json!({"task_id": queued, "idempotency_key": "force-stop-queued"}),
    );

    assert!(matches!(result, Err(RpcError::Conflict)), "{result:?}");
    assert!(force_stop_kinds(&api).is_empty());
}

#[cfg(unix)]
#[test]
fn force_stop_does_not_signal_when_its_intent_cannot_be_journaled() {
    use sqlx::Connection;

    let (directory, api) = new_api();
    register_project(&api);
    let task_id = "force-stop-intent-refused";
    let mut child = running_task_with_live_owner(&api, task_id);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(directory.path().join("store.sqlite"));
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse_force_stop_intent BEFORE INSERT ON durable_events \
             WHEN NEW.kind = 'task.force_stop_requested' \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&mut connection)
        .await
        .unwrap();
    });

    let result = api.dispatch(
        "tasks.force_stop",
        json!({"task_id": task_id, "idempotency_key": "force-stop-intent-refused"}),
    );

    assert!(result.is_err(), "{result:?}");
    assert!(child.is_running());
    assert!(force_stop_kinds(&api).is_empty());
}
