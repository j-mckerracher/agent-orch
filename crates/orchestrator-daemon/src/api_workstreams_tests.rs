use super::workstreams::CreateParams;
use super::*;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::TaskEvent;
use orchestrator_core::workstream::Workstream;
use orchestrator_store::Store;
use serde_json::json;

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    (directory, api)
}

fn register_project(api: &DaemonApi, id: &str) {
    api.store
        .register_project(&Project {
            id: id.into(),
            root_path: format!("/private/{id}"),
            settings: json!({}),
        })
        .unwrap();
}

fn create_task(api: &DaemonApi, project: &str, id: &str) {
    create_task_with(
        api,
        project,
        id,
        TaskKind::Implement,
        DeliveryPolicy::ReportOnly,
    );
}

fn create_task_with(
    api: &DaemonApi,
    project: &str,
    id: &str,
    kind: TaskKind,
    delivery: DeliveryPolicy,
) {
    let contract = TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: project.into(),
        parent_id: None,
        objective: "Workstream-linked task".into(),
        kind,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery,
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
}

fn call(api: &DaemonApi, method: &str, params: Value) -> Result<Value, RpcError> {
    api.dispatch(method, params)
}

fn create_workstream(api: &DaemonApi, key: &str) -> Value {
    call(
        api,
        "workstreams.create",
        json!({"title": "Ship M7", "summary": "goal", "idempotency_key": key}),
    )
    .unwrap()
}

fn add_objective(api: &DaemonApi, workstream_id: &str, key: &str, gates: Value) -> Value {
    call(
        api,
        "workstreams.add_objective",
        json!({
            "workstream_id": workstream_id,
            "title": "Objective",
            "gates": gates,
            "idempotency_key": key
        }),
    )
    .unwrap()
}

#[test]
fn capability_is_advertised() {
    let (_dir, api) = new_api();
    assert!(api.capabilities().contains(&Capability::Workstreams));
}

#[test]
fn create_get_list_and_update_round_trip() {
    let (_dir, api) = new_api();
    let created = create_workstream(&api, "k1");
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["state"], "active");
    assert_eq!(created["revision"], 1);

    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"], created);
    assert_eq!(got["objectives"], json!([]));
    assert_eq!(got["tasks"], json!([]));
    assert_eq!(got["project_ids"], json!([]));

    let updated = call(
        &api,
        "workstreams.update",
        json!({
            "workstream_id": id,
            "expected_revision": 1,
            "title": "Renamed",
            "state": "suspended",
            "idempotency_key": "k2"
        }),
    )
    .unwrap();
    assert_eq!(updated["title"], "Renamed");
    assert_eq!(updated["state"], "suspended");
    assert_eq!(updated["revision"], 2);

    let listed = call(&api, "workstreams.list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let active = call(&api, "workstreams.list", json!({"state": "active"})).unwrap();
    assert_eq!(active, json!([]));
}

#[test]
fn a_queued_task_of_a_suspended_workstream_waits_until_the_workstream_is_active() {
    use super::actions_task_tests::{submit_queued, ALPHA};
    let (_dir, api) = new_api();
    super::actions_task_tests::register_project(&api, ALPHA);
    let task = submit_queued(&api, "s-1", "Held work.");
    let id = create_workstream(&api, "k1")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    call(
        &api,
        "workstreams.link_task",
        json!({"workstream_id": id, "task_id": task, "idempotency_key": "k2"}),
    )
    .unwrap();
    let set_state = |state: &str, key: &str| {
        let revision = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap()
            ["workstream"]["revision"]
            .clone();
        call(
            &api,
            "workstreams.update",
            json!({"workstream_id": id, "expected_revision": revision, "state": state, "idempotency_key": key}),
        )
        .unwrap();
    };
    let entry = || {
        call(&api, "queue.snapshot", Value::Null).unwrap()["queued"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == task.as_str())
            .cloned()
            .unwrap()
    };

    set_state("suspended", "k3");
    let held = entry();
    assert_eq!(held["waiting_reason"], "other", "{held}");
    assert_eq!(held["waiting_detail"], "workstream_suspended", "{held}");
    assert_eq!(held["position"], Value::Null, "{held}");

    set_state("active", "k4");
    let free = entry();
    assert_ne!(free["waiting_detail"], "workstream_suspended", "{free}");
}

#[test]
fn prioritize_moves_a_workstream_to_the_top_of_the_list() {
    let (_dir, api) = new_api();
    let ids: Vec<String> = ["k1", "k2", "k3"]
        .iter()
        .map(|key| {
            create_workstream(&api, key)["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let listed = |api: &DaemonApi| -> Vec<String> {
        call(api, "workstreams.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|workstream| workstream["id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(listed(&api), ids);

    let prioritize = |key: &str, id: &str| {
        call(
            &api,
            "workstreams.prioritize",
            json!({"workstream_id": id, "idempotency_key": key}),
        )
    };
    let moved = prioritize("p1", &ids[2]).unwrap();
    assert_eq!(moved["id"], ids[2].as_str());
    assert_eq!(moved["revision"], 1);
    assert_eq!(
        listed(&api),
        [ids[2].clone(), ids[0].clone(), ids[1].clone()]
    );
    // A replayed key returns the first answer and moves nothing again.
    prioritize("p2", &ids[1]).unwrap();
    assert_eq!(prioritize("p1", &ids[2]).unwrap(), moved);
    assert_eq!(
        listed(&api),
        [ids[1].clone(), ids[2].clone(), ids[0].clone()]
    );

    assert_eq!(prioritize("p3", "nope"), Err(RpcError::NotFound));
    call(
        &api,
        "workstreams.update",
        json!({
            "workstream_id": ids[0],
            "expected_revision": 1,
            "state": "archived",
            "idempotency_key": "k4"
        }),
    )
    .unwrap();
    assert_eq!(prioritize("p4", &ids[0]), Err(RpcError::Conflict));
    assert_eq!(
        call(
            &api,
            "workstreams.prioritize",
            json!({"workstream_id": ids[1]})
        ),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn stale_revision_is_a_conflict_and_writes_nothing() {
    let (_dir, api) = new_api();
    let id = create_workstream(&api, "k1")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let update = |key: &str, revision: i64| {
        call(
            &api,
            "workstreams.update",
            json!({
                "workstream_id": id,
                "expected_revision": revision,
                "title": format!("Title {key}"),
                "idempotency_key": key
            }),
        )
    };
    update("k2", 1).unwrap();
    assert_eq!(update("k3", 1), Err(RpcError::Conflict));
    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"]["title"], "Title k2");
    assert_eq!(got["workstream"]["revision"], 2);
}

#[test]
fn archived_is_terminal_and_illegal_transitions_conflict() {
    let (_dir, api) = new_api();
    let id = create_workstream(&api, "k1")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let set_state = |key: &str, revision: i64, state: &str| {
        call(
            &api,
            "workstreams.update",
            json!({
                "workstream_id": id,
                "expected_revision": revision,
                "state": state,
                "idempotency_key": key
            }),
        )
    };
    set_state("k2", 1, "archived").unwrap();
    assert_eq!(set_state("k3", 2, "active"), Err(RpcError::Conflict));
}

#[test]
fn archiving_a_workstream_with_open_work_says_why_while_a_stale_write_still_conflicts() {
    let (_dir, api) = new_api();
    let id = create_workstream(&api, "k1")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    api.store
        .create_workstream(
            &Workstream::new("kid", "Kid", "")
                .unwrap()
                .with_parent(&id)
                .unwrap(),
            "user",
        )
        .unwrap();
    let archive = |key: &str, revision: i64| {
        call(
            &api,
            "workstreams.update",
            json!({
                "workstream_id": id,
                "expected_revision": revision,
                "state": "archived",
                "idempotency_key": key
            }),
        )
    };
    let refused = archive("k2", 1).unwrap_err();
    let RpcError::InvalidParamsDetail(words) = refused else {
        panic!("expected archive refusal detail, got {refused:?}");
    };
    assert!(words.contains("archive the sub-workstream"), "{words}");
    assert_eq!(archive("k3", 9), Err(RpcError::Conflict));
    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"]["state"], "active");
}

#[test]
fn invalid_parameters_are_rejected() {
    let (_dir, api) = new_api();
    let invalid = [
        ("workstreams.create", json!({"title": "No key"})),
        (
            "workstreams.create",
            json!({"title": "x", "idempotency_key": "k", "extra": 1}),
        ),
        (
            "workstreams.create",
            json!({"title": "   ", "idempotency_key": "k"}),
        ),
        ("workstreams.get", json!({"workstream_id": 4})),
        ("workstreams.list", json!({"state": "bogus"})),
    ];
    for (method, params) in invalid {
        assert_eq!(
            call(&api, method, params),
            Err(RpcError::InvalidParams),
            "{method}"
        );
    }
    assert_eq!(
        call(&api, "workstreams.list", json!({})).unwrap(),
        json!([])
    );
}

#[test]
fn unknown_records_are_not_found() {
    let (_dir, api) = new_api();
    assert_eq!(
        call(&api, "workstreams.get", json!({"workstream_id": "missing"})),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        call(
            &api,
            "workstreams.add_objective",
            json!({"workstream_id": "missing", "title": "t", "idempotency_key": "k"})
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        call(
            &api,
            "workstreams.link_task",
            json!({"workstream_id": "missing", "task_id": "t", "idempotency_key": "k2"})
        ),
        Err(RpcError::NotFound)
    );
}

#[test]
fn idempotent_replay_returns_the_same_result() {
    let (_dir, api) = new_api();
    let params = json!({"title": "Once", "idempotency_key": "same"});
    let first = call(&api, "workstreams.create", params.clone()).unwrap();
    assert_eq!(call(&api, "workstreams.create", params).unwrap(), first);
    assert_eq!(
        call(&api, "workstreams.list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        call(
            &api,
            "workstreams.create",
            json!({"title": "Different", "idempotency_key": "same"})
        ),
        Err(RpcError::IdempotencyConflict)
    );
}

#[test]
fn objectives_gates_and_evidence_flow() {
    let (_dir, api) = new_api();
    register_project(&api, "project-1");
    create_task(&api, "project-1", "task-1");
    create_task(&api, "project-1", "task-2");
    let workstream_id = create_workstream(&api, "w")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let objective = add_objective(
        &api,
        &workstream_id,
        "o",
        json!([{"description": "first"}, {"description": "second"}]),
    );
    let objective_id = objective["id"].as_str().unwrap().to_owned();
    assert_eq!(objective["gates"][0]["id"], "gate-1");
    assert_eq!(objective["gates"][1]["id"], "gate-2");
    assert_eq!(objective["gates"][0]["state"], "pending");

    let revised = call(
        &api,
        "workstreams.revise_objective",
        json!({
            "objective_id": objective_id,
            "expected_revision": 1,
            "title": "Objective v2",
            "add_gates": [{"description": "third"}],
            "idempotency_key": "r"
        }),
    )
    .unwrap();
    assert_eq!(revised["revision"], 2);
    assert_eq!(revised["gates"][2]["id"], "gate-3");
    assert_eq!(
        call(
            &api,
            "workstreams.revise_objective",
            json!({
                "objective_id": objective_id,
                "expected_revision": 1,
                "title": "stale",
                "idempotency_key": "r-stale"
            })
        ),
        Err(RpcError::Conflict)
    );

    let gate = |key: &str, revision: i64, gate_id: &str, state: &str, evidence: Value| {
        call(
            &api,
            "workstreams.set_gate",
            json!({
                "objective_id": objective_id,
                "expected_revision": revision,
                "gate_id": gate_id,
                "state": state,
                "evidence_task_id": evidence,
                "idempotency_key": key
            }),
        )
    };
    // Evidence must be a task linked to the same workstream.
    assert_eq!(
        gate("g0", 2, "gate-1", "verified", json!("task-1")),
        Err(RpcError::InvalidParams)
    );
    call(
        &api,
        "workstreams.link_task",
        json!({
            "workstream_id": workstream_id,
            "task_id": "task-1",
            "objective_id": objective_id,
            "idempotency_key": "l1"
        }),
    )
    .unwrap();
    assert_eq!(
        gate("g-missing", 2, "gate-9", "verified", Value::Null),
        Err(RpcError::NotFound)
    );
    let verified = gate("g1", 2, "gate-1", "verified", json!("task-1")).unwrap();
    assert_eq!(verified["revision"], 3);
    assert_eq!(verified["gates"][0]["state"], "verified");
    assert_eq!(verified["gates"][0]["evidence_task_id"], "task-1");
    assert_eq!(
        gate("g2", 3, "gate-1", "failed", Value::Null),
        Err(RpcError::Conflict)
    );

    assert_eq!(
        call(
            &api,
            "workstreams.unlink_task",
            json!({
                "workstream_id": workstream_id,
                "task_id": "task-1",
                "idempotency_key": "u-evidence"
            })
        ),
        Err(RpcError::Conflict)
    );
}

#[test]
fn successful_report_and_requested_pull_request_do_not_complete_the_objective() {
    let (_dir, api) = new_api();
    register_project(&api, "project-1");
    create_task_with(
        &api,
        "project-1",
        "investigation",
        TaskKind::Investigate,
        DeliveryPolicy::ReportOnly,
    );
    create_task_with(
        &api,
        "project-1",
        "implementation",
        TaskKind::Implement,
        DeliveryPolicy::PullRequest,
    );
    let workstream_id = create_workstream(&api, "completion")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let objective = add_objective(
        &api,
        &workstream_id,
        "completion-objective",
        json!([
            {"description": "Code changes independently verified"},
            {"description": "Pull request merged"}
        ]),
    );
    let objective_id = objective["id"].as_str().unwrap();
    for (task_id, key) in [
        ("investigation", "link-investigation"),
        ("implementation", "link-implementation"),
    ] {
        call(
            &api,
            "workstreams.link_task",
            json!({
                "workstream_id": workstream_id,
                "task_id": task_id,
                "objective_id": objective_id,
                "idempotency_key": key
            }),
        )
        .unwrap();
    }

    for event in [
        TaskEvent::Admit,
        TaskEvent::ExecutionStarted,
        TaskEvent::CandidateReady,
        TaskEvent::VerificationNotRun,
    ] {
        api.store.transition("investigation", event).unwrap();
    }
    let report = api.store.get("investigation").unwrap();
    assert_eq!(report.state, orchestrator_core::task::TaskState::Succeeded);
    assert_eq!(
        report.events.last(),
        Some(&orchestrator_core::task::AuditEvent::VerificationNotRun)
    );

    let implementation = api.store.get("implementation").unwrap();
    assert_eq!(
        implementation.state,
        orchestrator_core::task::TaskState::Created,
        "requesting PR delivery does not mean work or delivery occurred"
    );
    assert!(api.store.pull_request("implementation").unwrap().is_none());

    let snapshot = call(
        &api,
        "workstreams.get",
        json!({"workstream_id": workstream_id}),
    )
    .unwrap();
    assert_eq!(snapshot["objectives"][0]["gates"][0]["state"], "pending");
    assert_eq!(snapshot["objectives"][0]["gates"][1]["state"], "pending");
    assert!(
        snapshot["objectives"][0]["gates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|gate| gate["evidence_task_id"].is_null()),
        "task completion and a requested delivery must not silently satisfy acceptance gates"
    );
}

#[test]
fn linking_leaves_tasks_untouched_and_spans_projects() {
    let (_dir, api) = new_api();
    register_project(&api, "project-1");
    register_project(&api, "project-2");
    create_task(&api, "project-1", "task-1");
    create_task(&api, "project-2", "task-2");
    let workstream_id = create_workstream(&api, "w")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other_id = create_workstream(&api, "w2")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = call(&api, "tasks.get", json!({"task_id": "task-1"})).unwrap();

    let link = |key: &str, workstream: &str, task: &str| {
        call(
            &api,
            "workstreams.link_task",
            json!({"workstream_id": workstream, "task_id": task, "idempotency_key": key}),
        )
    };
    let linked = link("l1", &workstream_id, "task-1").unwrap();
    assert_eq!(linked["task_id"], "task-1");
    assert_eq!(linked["project_id"], "project-1");
    link("l2", &workstream_id, "task-2").unwrap();
    assert_eq!(
        call(&api, "tasks.get", json!({"task_id": "task-1"})).unwrap(),
        before
    );

    let got = call(
        &api,
        "workstreams.get",
        json!({"workstream_id": workstream_id}),
    )
    .unwrap();
    assert_eq!(got["project_ids"], json!(["project-1", "project-2"]));
    assert_eq!(got["tasks"].as_array().unwrap().len(), 2);

    // A task serves one workstream; an unknown task cannot be linked.
    assert_eq!(link("l3", &other_id, "task-1"), Err(RpcError::Conflict));
    assert_eq!(
        link("l4", &workstream_id, "no-such-task"),
        Err(RpcError::NotFound)
    );

    let removed = call(
        &api,
        "workstreams.unlink_task",
        json!({
            "workstream_id": workstream_id,
            "task_id": "task-2",
            "idempotency_key": "u1"
        }),
    )
    .unwrap();
    assert_eq!(removed, json!({"removed": true}));
    let got = call(
        &api,
        "workstreams.get",
        json!({"workstream_id": workstream_id}),
    )
    .unwrap();
    assert_eq!(got["project_ids"], json!(["project-1"]));
}

#[test]
fn task_submission_is_unchanged_by_the_workstream_model() {
    let (_dir, api) = new_api();
    register_project(&api, "project-1");
    let params = json!({
        "idempotency_key": "submit",
        "contract": {
            "execution_target": "local",
            "project_id": "project-1",
            "parent_id": null,
            "objective": "Plain task",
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
    });
    let submitted = call(&api, "tasks.submit", params).unwrap();
    assert_eq!(submitted["contract"]["objective"], "Plain task");
    assert!(submitted.get("workstream_id").is_none());
}

fn repository_call(
    api: &DaemonApi,
    method: &str,
    id: &str,
    project: &str,
    revision: i64,
    key: &str,
) -> Result<Value, RpcError> {
    call(
        api,
        method,
        json!({
            "workstream_id": id,
            "project_id": project,
            "expected_revision": revision,
            "idempotency_key": key
        }),
    )
}

fn workstream_id(workstream: &Value) -> String {
    workstream["id"].as_str().unwrap().to_owned()
}

#[test]
fn create_with_repositories_is_returned_sorted_by_get_and_list() {
    let (_dir, api) = new_api();
    register_project(&api, "p1");
    register_project(&api, "p2");
    let created = call(
        &api,
        "workstreams.create",
        json!({"title": "Ship", "repositories": ["p2", "p1"], "idempotency_key": "k1"}),
    )
    .unwrap();
    assert_eq!(created["repositories"], json!(["p1", "p2"]));
    let id = workstream_id(&created);
    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"]["repositories"], json!(["p1", "p2"]));
    let listed = call(&api, "workstreams.list", json!({})).unwrap();
    assert_eq!(listed[0]["repositories"], json!(["p1", "p2"]));
    assert_eq!(
        create_workstream(&api, "k2")["repositories"],
        json!([]),
        "a workstream created without repositories declares none"
    );
}

#[test]
fn create_refuses_unknown_duplicate_and_too_many_repositories() {
    let (_dir, api) = new_api();
    register_project(&api, "p1");
    let create = |repositories: Value, key: &str| {
        call(
            &api,
            "workstreams.create",
            json!({"title": "Ship", "repositories": repositories, "idempotency_key": key}),
        )
    };
    assert_eq!(create(json!(["p1", "nope"]), "k1"), Err(RpcError::NotFound));
    assert_eq!(
        create(json!(["p1", "p1"]), "k2"),
        Err(RpcError::InvalidParams)
    );
    let many: Vec<String> = (0..=50).map(|i| format!("p{i}")).collect();
    assert_eq!(create(json!(many), "k3"), Err(RpcError::InvalidParams));
    assert_eq!(
        call(&api, "workstreams.list", json!({})).unwrap(),
        json!([])
    );
}

#[test]
fn add_and_remove_repository_bump_the_revision_and_show_undeclared_touched_projects() {
    let (_dir, api) = new_api();
    register_project(&api, "p1");
    register_project(&api, "p2");
    create_task(&api, "p2", "t-p2");
    let id = workstream_id(&create_workstream(&api, "k1"));
    let added = repository_call(&api, "workstreams.add_repository", &id, "p1", 1, "k2").unwrap();
    assert_eq!(
        (added["revision"].clone(), added["repositories"].clone()),
        (json!(2), json!(["p1"]))
    );
    call(
        &api,
        "workstreams.link_task",
        json!({"workstream_id": id, "task_id": "t-p2", "idempotency_key": "k3"}),
    )
    .unwrap();

    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"]["repositories"], json!(["p1"]));
    assert_eq!(got["project_ids"], json!(["p2"]));

    let removed =
        repository_call(&api, "workstreams.remove_repository", &id, "p1", 2, "k4").unwrap();
    assert_eq!(
        (removed["revision"].clone(), removed["repositories"].clone()),
        (json!(3), json!([]))
    );
}

#[test]
fn refused_repository_changes_map_to_stable_errors_and_write_nothing() {
    let (_dir, api) = new_api();
    register_project(&api, "p1");
    register_project(&api, "p2");
    let id = workstream_id(&create_workstream(&api, "k1"));
    repository_call(&api, "workstreams.add_repository", &id, "p1", 1, "k2").unwrap();

    let add = "workstreams.add_repository";
    let remove = "workstreams.remove_repository";
    assert_eq!(
        repository_call(&api, add, &id, "p2", 1, "k3"),
        Err(RpcError::Conflict),
        "stale"
    );
    assert_eq!(
        repository_call(&api, add, &id, "p1", 2, "k4"),
        Err(RpcError::Conflict),
        "already declared"
    );
    assert_eq!(
        repository_call(&api, remove, &id, "p2", 2, "k5"),
        Err(RpcError::Conflict),
        "not declared"
    );
    assert_eq!(
        repository_call(&api, add, &id, "nope", 2, "k6"),
        Err(RpcError::NotFound),
        "unknown project"
    );
    assert_eq!(
        repository_call(&api, add, "missing", "p2", 1, "k7"),
        Err(RpcError::NotFound),
        "unknown workstream"
    );
    let got = call(&api, "workstreams.get", json!({"workstream_id": id})).unwrap();
    assert_eq!(got["workstream"]["revision"], 2);

    call(
        &api,
        "workstreams.update",
        json!({"workstream_id": id, "expected_revision": 2, "state": "archived", "idempotency_key": "k8"}),
    )
    .unwrap();
    assert_eq!(
        repository_call(&api, add, &id, "p2", 3, "k9"),
        Err(RpcError::Conflict),
        "archived"
    );
    assert_eq!(
        repository_call(&api, remove, &id, "p1", 3, "k10"),
        Err(RpcError::Conflict),
        "archived"
    );
}

#[test]
fn repository_change_replays_once_per_idempotency_key() {
    let (_dir, api) = new_api();
    register_project(&api, "p1");
    register_project(&api, "p2");
    let id = workstream_id(&create_workstream(&api, "k1"));
    let first = repository_call(&api, "workstreams.add_repository", &id, "p1", 1, "same").unwrap();
    let replay = repository_call(&api, "workstreams.add_repository", &id, "p1", 1, "same").unwrap();
    assert_eq!(first, replay);
    assert_eq!(replay["revision"], 2);
    assert_eq!(
        repository_call(&api, "workstreams.add_repository", &id, "p2", 1, "same"),
        Err(RpcError::IdempotencyConflict)
    );
}

#[test]
fn a_create_without_repositories_keeps_its_stored_request_fingerprint() {
    let request = CreateParams {
        title: "Ship".into(),
        summary: String::new(),
        repositories: Vec::new(),
        parent_id: None,
        idempotency_key: "k".into(),
    };
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"title": "Ship", "summary": "", "idempotency_key": "k"})
    );
}

#[test]
fn get_and_list_show_the_parent_the_active_child_count_and_the_cap_hits() {
    use orchestrator_core::workstream::{CapKind, Workstream, WorkstreamState};
    use orchestrator_store::WorkstreamCapHit;

    let (_dir, api) = new_api();
    let top_id = workstream_id(&create_workstream(&api, "k1"));
    for id in ["c1", "c2"] {
        let child = Workstream::new(id, "Child", "")
            .unwrap()
            .with_parent(&top_id)
            .unwrap();
        api.store.create_workstream(&child, "test").unwrap();
    }
    api.store
        .update_workstream("c2", 1, None, None, Some(WorkstreamState::Archived), "test")
        .unwrap();
    api.store
        .record_workstream_cap_hit(&WorkstreamCapHit {
            kind: CapKind::Breadth,
            workstream_id: top_id.clone(),
            observed: 8,
            limit: 8,
            turn_id: None,
        })
        .unwrap();

    let listed = call(&api, "workstreams.list", json!({})).unwrap();
    let row = |id: &str| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&top_id)["active_children"], 1);
    assert!(row(&top_id).get("parent_id").is_none());
    assert_eq!(row("c1")["parent_id"], top_id.as_str());
    assert_eq!(row("c1")["active_children"], 0);

    let active = call(&api, "workstreams.list", json!({"state": "active"})).unwrap();
    let ids: Vec<_> = active
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [top_id.as_str(), "c1"]);
    assert_eq!(active[0]["active_children"], 1);

    let got = call(&api, "workstreams.get", json!({"workstream_id": top_id})).unwrap();
    assert_eq!(got["active_children"], 1);
    assert_eq!(got["cap_hits"]["depth"], 0);
    assert_eq!(got["cap_hits"]["breadth"], 1);
    assert!(got["cap_hits"]["last_hit_at_ms"].as_i64().unwrap() > 0);

    let child = call(&api, "workstreams.get", json!({"workstream_id": "c1"})).unwrap();
    assert_eq!(child["workstream"]["parent_id"], top_id.as_str());
    assert_eq!(child["active_children"], 0);
    assert_eq!(child["cap_hits"]["last_hit_at_ms"], Value::Null);
}
