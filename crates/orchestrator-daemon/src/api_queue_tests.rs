use super::*;
use crate::executor::local_scheduler_records;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::scheduler::StartGate;
use orchestrator_core::task::{Attempt, TaskEvent};
use orchestrator_store::Store;
use serde_json::json;

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    (directory, api)
}

fn register(api: &DaemonApi, project_id: &str) {
    api.store
        .register_project(&Project {
            id: project_id.into(),
            root_path: format!("/private/{project_id}"),
            settings: json!({}),
        })
        .unwrap();
}

fn create_with_target(
    api: &DaemonApi,
    task_id: &str,
    project_id: &str,
    dependencies: &[&str],
    target: ExecutionTarget,
) {
    let contract = TaskContract {
        cloud_overflow: None,
        id: task_id.into(),
        project_id: project_id.into(),
        parent_id: None,
        objective: "Exercise the queue snapshot".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: dependencies.iter().map(|id| (*id).into()).collect(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(target),
        title: None,
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
}

fn create(api: &DaemonApi, task_id: &str, project_id: &str, dependencies: &[&str]) {
    create_with_target(
        api,
        task_id,
        project_id,
        dependencies,
        ExecutionTarget::Local,
    );
}

fn queue(api: &DaemonApi, task_id: &str, project_id: &str, dependencies: &[&str]) {
    create(api, task_id, project_id, dependencies);
    api.store.transition(task_id, TaskEvent::Admit).unwrap();
}

fn queue_cloud(api: &DaemonApi, task_id: &str, project_id: &str, dependencies: &[&str]) {
    create_with_target(
        api,
        task_id,
        project_id,
        dependencies,
        ExecutionTarget::Cloud,
    );
    api.store.transition(task_id, TaskEvent::Admit).unwrap();
}

fn run(api: &DaemonApi, task_id: &str, project_id: &str) {
    queue(api, task_id, project_id, &[]);
    start(api, task_id);
}

fn cloud_run(api: &DaemonApi, task_id: &str, project_id: &str) {
    queue_cloud(api, task_id, project_id, &[]);
    start(api, task_id);
}

fn succeed_cloud(api: &DaemonApi, task_id: &str, project_id: &str) {
    cloud_run(api, task_id, project_id);
    api.store
        .transition(task_id, TaskEvent::CandidateReady)
        .unwrap();
    api.store
        .transition(task_id, TaskEvent::VerificationOutcome { passed: true })
        .unwrap();
}

fn start(api: &DaemonApi, task_id: &str) {
    api.store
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
        .unwrap();
    api.store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .unwrap();
}

fn snapshot(api: &DaemonApi) -> Value {
    api.dispatch("queue.snapshot", Value::Null).unwrap()
}

fn ids(entries: &Value) -> Vec<&str> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["task_id"].as_str().unwrap())
        .collect()
}

fn entry<'a>(snapshot: &'a Value, task_id: &str) -> &'a Value {
    snapshot["queued"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task_id)
        .unwrap_or_else(|| panic!("{task_id} is queued"))
}

#[test]
fn empty_daemon_reports_limits_and_nothing_else() {
    let (_directory, api) = new_api();

    let result = snapshot(&api);

    assert_eq!(result["limits"]["max_concurrent_workers"], 10);
    assert_eq!(result["limits"]["max_workers_per_project"], 10);
    assert_eq!(result["running"], json!([]));
    assert_eq!(result["queued"], json!([]));
    assert_eq!(result["dispatch_blocked"], false);
    assert_eq!(
        result["as_of_sequence"],
        api.store.latest_event_sequence().unwrap()
    );
    assert_eq!(result["epoch"], api.store.store_epoch().unwrap());
}

#[test]
fn queue_snapshot_rejects_params() {
    let (_directory, api) = new_api();

    assert!(matches!(
        api.dispatch("queue.snapshot", json!({"extra": 1})),
        Err(RpcError::InvalidParams)
    ));
    assert!(api.dispatch("queue.snapshot", json!({})).is_ok());
}

#[test]
fn queue_snapshot_is_advertised_as_a_capability() {
    let (_directory, api) = new_api();

    assert!(api.capabilities().contains(&Capability::Queue));
}

#[test]
fn global_cap_blocks_queued_tasks_behind_a_full_worker_pool() {
    let (_directory, api) = new_api();
    api.config
        .limits
        .set(SchedulerLimits::new(Some(2), Some(5)).unwrap());
    register(&api, "a");
    register(&api, "b");
    run(&api, "run-1", "a");
    run(&api, "run-2", "b");
    queue(&api, "wait-1", "a", &[]);

    let result = snapshot(&api);

    assert_eq!(ids(&result["running"]), ["run-1", "run-2"]);
    let waiting = entry(&result, "wait-1");
    assert_eq!(waiting["waiting_reason"], "global_cap");
    assert_eq!(waiting["position"], 1);
    assert_eq!(waiting["waiting_on"], Value::Null);
}

#[test]
fn project_cap_blocks_only_the_full_project() {
    let (_directory, api) = new_api();
    api.config
        .limits
        .set(SchedulerLimits::new(Some(4), Some(1)).unwrap());
    register(&api, "a");
    register(&api, "b");
    run(&api, "run-a", "a");
    queue(&api, "wait-a", "a", &[]);
    queue(&api, "wait-b", "b", &[]);

    let result = snapshot(&api);

    assert_eq!(entry(&result, "wait-a")["waiting_reason"], "project_cap");
    let free = entry(&result, "wait-b");
    assert_eq!(free["waiting_reason"], "other");
    assert_eq!(free["waiting_detail"], "dispatch_pending");
    assert_eq!(free["position"], 1);
    assert_eq!(entry(&result, "wait-a")["position"], 2);
    assert_eq!(ids(&result["queued"]), ["wait-b", "wait-a"]);
}

#[test]
fn dependency_blocked_task_names_its_dependency_and_has_no_position() {
    let (_directory, api) = new_api();
    register(&api, "a");
    queue(&api, "parent", "a", &[]);
    queue(&api, "child", "a", &["parent"]);

    let result = snapshot(&api);

    let child = entry(&result, "child");
    assert_eq!(child["waiting_reason"], "dependency");
    assert_eq!(child["waiting_on"], "parent");
    assert_eq!(child["position"], Value::Null);
    assert_eq!(entry(&result, "parent")["position"], 1);
    assert_eq!(ids(&result["queued"]), ["parent", "child"]);
}

#[test]
fn withheld_start_authorization_waits_for_approval() {
    let (_directory, api) = new_api();
    register(&api, "a");
    queue(&api, "ok", "a", &[]);
    queue(&api, "held", "a", &[]);
    let reading = api.consistent_reading().unwrap();
    let deny_held = |_: &str, task_id: &str| task_id != "held";

    let result = serde_json::to_value(
        super::queue::build_snapshot(
            &reading,
            "epoch".into(),
            SchedulerLimits::default(),
            None,
            false,
            None,
            StartGate::Open,
            &deny_held,
        )
        .unwrap(),
    )
    .unwrap();

    let blocked = entry(&result, "held");
    assert_eq!(blocked["waiting_reason"], "approval");
    assert_eq!(blocked["position"], Value::Null);
    assert_eq!(entry(&result, "ok")["position"], 1);
}

#[test]
fn restart_gate_marks_startable_tasks_as_blocked() {
    let (_directory, api) = new_api();
    register(&api, "a");
    queue(&api, "gated", "a", &[]);
    let reading = api.consistent_reading().unwrap();

    let result = serde_json::to_value(
        super::queue::build_snapshot(
            &reading,
            "epoch".into(),
            SchedulerLimits::default(),
            None,
            true,
            None,
            StartGate::Open,
            &|_: &str, _: &str| true,
        )
        .unwrap(),
    )
    .unwrap();

    assert_eq!(result["dispatch_blocked"], true);
    let gated = entry(&result, "gated");
    assert_eq!(gated["waiting_reason"], "other");
    assert_eq!(gated["waiting_detail"], "dispatch_blocked");
}

#[test]
fn a_queued_task_waiting_on_load_is_listed_with_the_meter_and_percentages() {
    let (_directory, api) = new_api();
    register(&api, "a");
    register(&api, "b");
    queue(&api, "a1", "a", &[]);
    queue(&api, "a2", "a", &[]);
    queue(&api, "b1", "b", &[]);
    let open = snapshot(&api);
    crate::api::load::tests::close_gate(&api.config.load);

    let closed = snapshot(&api);

    for id in ["a1", "a2", "b1"] {
        let waiting = entry(&closed, id);
        assert_eq!(waiting["waiting_reason"], "load", "{id}");
        assert_eq!(
            waiting["load"],
            json!({"meter": "cpu", "mean_percent": 95, "limit_percent": 80, "reopen_percent": 70})
        );
        // Positions stay the fair order while the gate is closed.
        assert_eq!(waiting["position"], entry(&open, id)["position"], "{id}");
        assert_eq!(entry(&open, id).get("load"), None, "{id}");
    }
    assert_eq!(ids(&closed["queued"]), ["a1", "b1", "a2"]);
    assert!(!closed.to_string().contains("/private"));
}

#[test]
fn created_tasks_are_not_part_of_the_queue() {
    let (_directory, api) = new_api();
    register(&api, "a");
    create(&api, "draft", "a", &[]);

    let result = snapshot(&api);

    assert_eq!(result["queued"], json!([]));
    assert_eq!(result["running"], json!([]));
}

#[test]
fn up_next_order_round_robins_across_projects() {
    let (_directory, api) = new_api();
    register(&api, "a");
    register(&api, "b");
    queue(&api, "a1", "a", &[]);
    queue(&api, "a2", "a", &[]);
    queue(&api, "b1", "b", &[]);

    let result = snapshot(&api);

    assert_eq!(ids(&result["queued"]), ["a1", "b1", "a2"]);
    assert_eq!(entry(&result, "b1")["position"], 2);
    assert_eq!(entry(&result, "a2")["position"], 3);
}

#[test]
fn snapshot_agrees_with_tasks_list_at_its_sequence() {
    let (_directory, api) = new_api();
    register(&api, "a");
    run(&api, "run-1", "a");
    queue(&api, "wait-1", "a", &[]);
    queue(&api, "wait-2", "a", &[]);

    let result = snapshot(&api);
    let tasks = api.dispatch("tasks.list", Value::Null).unwrap();

    assert_eq!(
        result["as_of_sequence"],
        api.store.latest_event_sequence().unwrap()
    );
    let in_state = |state: &str| {
        let mut found: Vec<&str> = tasks
            .as_array()
            .unwrap()
            .iter()
            .filter(|task| task["state"] == state)
            .map(|task| task["contract"]["id"].as_str().unwrap())
            .collect();
        found.sort_unstable();
        found
    };
    assert_eq!(ids(&result["running"]), in_state("Running"));
    let mut queued = ids(&result["queued"]);
    queued.sort_unstable();
    assert_eq!(queued, in_state("Queued"));
}

fn build(reading: &super::queue::Reading, cursor: Option<&str>, dispatch_blocked: bool) -> Value {
    serde_json::to_value(
        super::queue::build_snapshot(
            reading,
            "epoch".into(),
            SchedulerLimits::default(),
            cursor,
            dispatch_blocked,
            None,
            StartGate::Open,
            &|_: &str, _: &str| true,
        )
        .unwrap(),
    )
    .unwrap()
}

fn add_workspace(api: &DaemonApi, id: &str, task_id: &str, path: &str) {
    api.store
        .add_workspace(&Workspace {
            id: id.into(),
            task_id: task_id.into(),
            path: path.into(),
            branch: format!("branch-{id}"),
            base_commit: "0".repeat(40),
        })
        .unwrap();
}

#[test]
fn limits_are_reported_in_their_own_wire_fields() {
    let (_directory, api) = new_api();
    api.config
        .limits
        .set(SchedulerLimits::new(Some(3), Some(1)).unwrap());

    let result = snapshot(&api);

    assert_eq!(
        result["limits"],
        json!({"max_concurrent_workers": 3, "max_workers_per_project": 1})
    );
}

#[test]
fn fairness_cursor_moves_the_up_next_order_past_the_last_started_project() {
    let (_directory, api) = new_api();
    register(&api, "a");
    register(&api, "b");
    queue(&api, "a1", "a", &[]);
    queue(&api, "a2", "a", &[]);
    queue(&api, "b1", "b", &[]);
    let reading = api.consistent_reading().unwrap();

    let fresh = build(&reading, None, false);
    let after_a = build(&reading, Some("a"), false);

    assert_eq!(ids(&fresh["queued"]), ["a1", "b1", "a2"]);
    assert_eq!(ids(&after_a["queued"]), ["b1", "a1", "a2"]);
    assert_eq!(entry(&after_a, "b1")["position"], 1);
    assert_eq!(entry(&after_a, "a1")["position"], 2);
}

#[test]
fn running_and_queued_are_sorted_whatever_order_the_records_arrive_in() {
    let (_directory, api) = new_api();
    register(&api, "a");
    run(&api, "run-a", "a");
    run(&api, "run-b", "a");
    queue(&api, "q-a", "a", &[]);
    queue(&api, "q-b", "a", &[]);
    queue(&api, "child-a", "a", &["q-a"]);
    queue(&api, "child-z", "a", &["q-a"]);
    let mut reading = api.consistent_reading().unwrap();
    reading.tasks.reverse();

    let result = build(&reading, None, false);

    assert_eq!(ids(&result["running"]), ["run-a", "run-b"]);
    assert_eq!(ids(&result["queued"]), ["q-a", "q-b", "child-a", "child-z"]);
}

#[test]
fn a_retried_task_is_judged_by_its_newest_workspace() {
    let (_directory, api) = new_api();
    register(&api, "a");
    run(&api, "owner", "a");
    add_workspace(&api, "owner-w1", "owner", "/worktrees/shared");
    queue(&api, "retry", "a", &[]);
    add_workspace(&api, "retry-w1", "retry", "/worktrees/old");
    add_workspace(&api, "retry-w2", "retry", "/worktrees/shared");

    let result = snapshot(&api);

    let retry = entry(&result, "retry");
    assert_eq!(retry["waiting_reason"], "other");
    assert_eq!(retry["waiting_detail"], "worktree_owned");
    assert_eq!(retry["waiting_on"], "owner");
    assert_eq!(retry["position"], Value::Null);
}

#[test]
fn verifying_tasks_are_in_neither_list_and_hold_no_capacity() {
    let (_directory, api) = new_api();
    api.config
        .limits
        .set(SchedulerLimits::new(Some(1), Some(1)).unwrap());
    register(&api, "a");
    run(&api, "verifying-1", "a");
    api.store
        .update_attempt_state(
            "verifying-1",
            "verifying-1-attempt-1",
            AttemptState::Running,
        )
        .unwrap();
    api.store
        .update_attempt_state(
            "verifying-1",
            "verifying-1-attempt-1",
            AttemptState::CandidateReady,
        )
        .unwrap();
    api.store
        .transition("verifying-1", TaskEvent::CandidateReady)
        .unwrap();
    queue(&api, "next", "a", &[]);

    let result = snapshot(&api);

    assert_eq!(
        api.store.get("verifying-1").unwrap().state,
        TaskState::Verifying
    );
    assert_eq!(result["running"], json!([]));
    assert_eq!(ids(&result["queued"]), ["next"]);
    let next = entry(&result, "next");
    assert_eq!(next["position"], 1);
    assert_eq!(next["waiting_detail"], "dispatch_pending");
}

#[test]
fn consistent_reading_retries_a_moving_journal_and_keeps_the_settled_reading() {
    let mut sequences = [1, 2, 2, 2].into_iter();
    let mut reads = 0;

    let reading = super::queue::settle(
        4,
        || Ok(sequences.next().unwrap()),
        |sequence| {
            reads += 1;
            Ok(sequence)
        },
    )
    .unwrap();

    assert_eq!((reading, reads), (2, 2));
}

#[test]
fn consistent_reading_gives_up_after_its_attempts_with_the_last_reading() {
    let mut sequence = 0;
    let mut reads = 0;

    let reading = super::queue::settle(
        4,
        || {
            sequence += 1;
            Ok(sequence)
        },
        |before| {
            reads += 1;
            Ok(before)
        },
    )
    .unwrap();

    // Calls alternate before/after, so the fourth attempt started at 7.
    assert_eq!((reading, reads), (7, 4));
}

#[test]
fn consistent_reading_reads_once_when_the_journal_is_still() {
    let mut reads = 0;

    super::queue::settle(
        4,
        || Ok(9),
        |_| {
            reads += 1;
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(reads, 1);
}

#[test]
fn a_running_cloud_task_takes_no_local_capacity() {
    let (_directory, mut api) = new_api();
    api.config.cloud_caps.max_concurrent = 37;
    api.config
        .limits
        .set(SchedulerLimits::new(Some(2), Some(5)).unwrap());
    register(&api, "a");
    run(&api, "local-run", "a");
    cloud_run(&api, "cloud-run", "a");
    queue(&api, "local-wait", "a", &[]);

    let result = snapshot(&api);

    assert_eq!(ids(&result["running"]), ["local-run"]);
    let waiting = entry(&result, "local-wait");
    assert_eq!(waiting["position"], 1);
    assert_ne!(waiting["waiting_reason"], "global_cap");
    assert_eq!(
        result["cloud"],
        json!({"running": 1, "queued": 0, "max_concurrent_runs": 37})
    );
}

#[test]
fn a_queued_cloud_task_has_no_local_position_and_is_counted_apart() {
    let (_directory, api) = new_api();
    register(&api, "a");
    queue(&api, "local-1", "a", &[]);
    queue_cloud(&api, "cloud-1", "a", &[]);

    let result = snapshot(&api);

    assert_eq!(ids(&result["queued"]), ["local-1"]);
    assert_eq!(entry(&result, "local-1")["position"], 1);
    assert_eq!(result["cloud"]["running"], 0);
    assert_eq!(result["cloud"]["queued"], 1);
}

#[test]
fn local_scheduling_reads_only_the_cloud_tasks_a_local_task_depends_on() {
    let (_directory, api) = new_api();
    register(&api, "a");
    for index in 0..20 {
        queue_cloud(&api, &format!("bulk-{index}"), "a", &[]);
    }
    queue_cloud(&api, "pending", "a", &[]);
    succeed_cloud(&api, "done", "a");
    queue(&api, "ready", "a", &["done"]);
    queue(&api, "blocked", "a", &["pending"]);

    let records = local_scheduler_records(&api.store).unwrap();
    let read: Vec<&str> = records
        .iter()
        .map(|task| task.contract.id.as_str())
        .collect();
    assert_eq!(read, ["blocked", "done", "pending", "ready"]);

    let result = snapshot(&api);
    assert_eq!(entry(&result, "ready")["position"], 1);
    assert_eq!(entry(&result, "blocked")["waiting_reason"], "dependency");
    assert_eq!(result["cloud"]["queued"], 21);
}

#[test]
fn queue_snapshot_succeeds_with_concurrent_running_in_place_tasks() {
    let (_directory, api) = new_api();
    api.store
        .register_project(&Project {
            id: "/home/code".into(),
            root_path: "/home/code".into(),
            settings: json!({ "in_place": true }),
        })
        .unwrap();
    for task_id in ["home-1", "home-2"] {
        run(&api, task_id, "/home/code");
        api.store
            .add_workspace(&orchestrator_core::Workspace::in_place(
                format!("{task_id}-workspace-1"),
                task_id.into(),
                "/home/code".into(),
            ))
            .unwrap();
    }
    queue(&api, "home-3", "/home/code", &[]);

    let result = snapshot(&api);

    assert_eq!(ids(&result["running"]), ["home-1", "home-2"]);
    assert_eq!(ids(&result["queued"]), ["home-3"]);
    assert_eq!(entry(&result, "home-3")["position"], 1);
}

#[test]
fn queue_snapshot_uses_tenth_workspace_after_nine_retries() {
    let (_directory, api) = new_api();
    register(&api, "p");
    run(&api, "retry", "p");
    for attempt in 1..=9 {
        api.store
            .add_workspace(&orchestrator_core::Workspace {
                id: format!("retry-workspace-{attempt}"),
                task_id: "retry".into(),
                path: format!("/work/slot-{attempt}"),
                branch: format!("branch-{attempt}"),
                base_commit: "a".repeat(40),
            })
            .unwrap();
    }
    api.store
        .add_workspace(&orchestrator_core::Workspace {
            id: "retry-workspace-10".into(),
            task_id: "retry".into(),
            path: "/work/slot-10".into(),
            branch: "branch-10".into(),
            base_commit: "a".repeat(40),
        })
        .unwrap();
    // Another running task now occupies the slot that attempt 9 previously used.
    run(&api, "other", "p");
    api.store
        .add_workspace(&orchestrator_core::Workspace {
            id: "other-workspace-1".into(),
            task_id: "other".into(),
            path: "/work/slot-9".into(),
            branch: "branch-other".into(),
            base_commit: "b".repeat(40),
        })
        .unwrap();

    let result = snapshot(&api);

    assert_eq!(ids(&result["running"]), ["other", "retry"]);
}

#[test]
fn validate_scheduler_uses_latest_workspace_for_retried_running_dependency() {
    let (_directory, api) = new_api();
    register(&api, "p");
    run(&api, "dep-a", "p");
    api.store
        .add_workspace(&orchestrator_core::Workspace {
            id: "dep-a-workspace-1".into(),
            task_id: "dep-a".into(),
            path: "/work/slot-1".into(),
            branch: "branch-a1".into(),
            base_commit: "a".repeat(40),
        })
        .unwrap();
    api.store
        .add_workspace(&orchestrator_core::Workspace {
            id: "dep-a-workspace-2".into(),
            task_id: "dep-a".into(),
            path: "/work/slot-2".into(),
            branch: "branch-a2".into(),
            base_commit: "a".repeat(40),
        })
        .unwrap();
    run(&api, "dep-b", "p");
    api.store
        .add_workspace(&orchestrator_core::Workspace {
            id: "dep-b-workspace-1".into(),
            task_id: "dep-b".into(),
            path: "/work/slot-1".into(),
            branch: "branch-b1".into(),
            base_commit: "b".repeat(40),
        })
        .unwrap();

    let candidate = TaskContract {
        cloud_overflow: None,
        id: "child".into(),
        project_id: "p".into(),
        parent_id: None,
        objective: "Depend on both running tasks".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: vec!["dep-a".into(), "dep-b".into()],
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    };

    assert!(api.validate_scheduler(&candidate).is_ok());
}
