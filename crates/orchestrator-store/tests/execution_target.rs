//! Where a task runs (DPES-882): the bounded cloud counts and keyset pages, the explicit target
//! refusal at create, the run id a cloud start journals, the target a legacy row reads as after
//! migration 0096, the admit payload, and the request uuid and attempts that survive a restart.
//! A temporary SQLite file only; no network.

use std::fs;
use std::path::Path;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, ContractError, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskContract,
    TaskKind, VerificationPolicy,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::Project;
use orchestrator_core::task::{TaskEvent, TaskState};
use orchestrator_store::{
    QuestionError, QuestionRaiser, SqliteStore, Store, StoreError, WaitError,
};
use serde_json::json;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const PROJECT: &str = "project-cloud";
const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn cloud_contract(id: &str, target: Option<ExecutionTarget>) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.to_owned(),
        project_id: PROJECT.to_owned(),
        parent_id: None,
        objective: "Add a unit test.".to_owned(),
        kind: TaskKind::Implement,
        agent: "pi".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: Some(ModelSelection {
            model: Some("gemini-3.8-flash".to_owned()),
            effort: Some("low".to_owned()),
        }),
        permission: PermissionLevel::Restricted,
        work_item: None,
        execution_target: target,
        title: None,
    }
}

fn store_with_project(path: &Path) -> SqliteStore {
    let store = SqliteStore::new(path).unwrap();
    store
        .register_project(&Project {
            id: PROJECT.to_owned(),
            root_path: "/work/project".to_owned(),
            settings: json!({}),
        })
        .unwrap();
    store
}

fn admit(store: &SqliteStore, contract: &TaskContract) {
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, contract).unwrap();
    store.create(contract, &assignment).unwrap();
    store.transition(&contract.id, TaskEvent::Admit).unwrap();
}

fn scalars(path: &Path, statement: &'static str) -> Vec<String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(statement)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

fn try_sql(path: &Path, sql: &str) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        // Test-only helper: every statement passed in is a literal written in this file.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await
            .unwrap();
    });
}

#[test]
fn a_cloud_count_stops_at_its_cap_plus_one_however_many_tasks_exist() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    for number in 0..40 {
        let contract = cloud_contract(&format!("cloud-{number:02}"), Some(ExecutionTarget::Cloud));
        admit(&store, &contract);
    }
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 5).unwrap(), 6);
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 100).unwrap(), 40);
    assert_eq!(store.count_cloud_tasks(TaskState::Running, 5).unwrap(), 0);
}

#[test]
fn a_local_task_is_never_counted_as_cloud() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("local-1", Some(ExecutionTarget::Local)),
    );
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 1);
    let queued: Vec<String> = store
        .cloud_task_page(TaskState::Queued, 0, 10)
        .unwrap()
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(queued, ["cloud-1"]);
}

#[test]
fn a_cloud_start_journals_the_target_and_the_run_id() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("cloud-1", "uuid-first").unwrap();
    store.start_cloud_run("cloud-1", RUN_ID).unwrap();
    let payloads = scalars(
        &path,
        "SELECT payload FROM durable_events WHERE kind = 'task.transition' ORDER BY sequence",
    );
    let admitted: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    assert_eq!(admitted["execution_target"], "cloud");
    let started: serde_json::Value = serde_json::from_str(&payloads[1]).unwrap();
    assert_eq!(started["execution_target"], "cloud");
    assert_eq!(started["run_id"], RUN_ID);
}

#[test]
fn a_cloud_admit_journals_the_guard_verdict_beside_the_target() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    let contract = cloud_contract("cloud-1", Some(ExecutionTarget::Cloud));
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    store.create(&contract, &assignment).unwrap();
    store.admit_cloud_task("cloud-1", "admitted").unwrap();
    let payloads = scalars(
        &path,
        "SELECT payload FROM durable_events WHERE kind = 'task.transition' ORDER BY sequence",
    );
    let admitted: serde_json::Value = serde_json::from_str(&payloads[0]).unwrap();
    assert_eq!(admitted["execution_target"], "cloud");
    assert_eq!(admitted["guard"], "admitted");
}

#[test]
fn a_legacy_task_without_a_target_reads_as_local_and_its_assignment_is_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 96 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
    });
    let legacy = cloud_contract("legacy-1", None);
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &legacy).unwrap();
    let contract_json = serde_json::to_string(&legacy).unwrap();
    let assignment_json = serde_json::to_string(&assignment).unwrap();
    try_sql(&path, "INSERT INTO projects (id, root_path, settings) VALUES ('project-cloud', '/work/project', '{}')");
    try_sql(
        &path,
        &format!(
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, assignment_json) \
             VALUES ('legacy-1', 'project-cloud', NULL, '\"Queued\"', '{contract_json}', 1, '{assignment_json}')"
        ),
    );
    let mut null_target = serde_json::to_value(&legacy).unwrap();
    null_target["execution_target"] = serde_json::Value::Null;
    try_sql(
        &path,
        &format!(
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, assignment_json) \
             VALUES ('legacy-null', 'project-cloud', NULL, '\"Queued\"', '{null_target}', 1, '{assignment_json}')"
        ),
    );
    let store = SqliteStore::new(&path).unwrap();
    let record = store.get("legacy-1").unwrap();
    assert_eq!(
        record.contract.execution_target,
        Some(ExecutionTarget::Local)
    );
    assert_eq!(
        store.get("legacy-null").unwrap().contract.execution_target,
        Some(ExecutionTarget::Local)
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT assignment_json FROM tasks WHERE id = 'legacy-1'"
        ),
        [assignment_json]
    );
    assert_eq!(
        record.assignment.unwrap().reference("legacy-1"),
        assignment.reference("legacy-1")
    );
}

#[test]
fn a_task_without_an_execution_target_is_refused_at_create() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    let contract = cloud_contract("unset-1", None);
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    let refusal = store.create(&contract, &assignment).err();
    assert!(
        matches!(
            refusal,
            Some(StoreError::InvalidContract(
                ContractError::ExecutionTargetRequired
            ))
        ),
        "an absent target must be refused with a typed error, got {refusal:?}"
    );
    assert!(scalars(&path, "SELECT id FROM tasks").is_empty());
}

#[test]
fn a_queue_of_5000_cloud_tasks_is_counted_and_paged_in_bounded_windows() {
    const WINDOW: usize = 256;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    let contract = cloud_contract("template", Some(ExecutionTarget::Cloud));
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    let contract_json = serde_json::to_string(&contract).unwrap();
    let assignment_json = serde_json::to_string(&assignment).unwrap();
    try_sql(
        &path,
        &format!(
            "WITH RECURSIVE numbers(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM numbers WHERE n < 5000) \
             INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, assignment_json) \
             SELECT 'cloud-' || n, 'project-cloud', NULL, '\"Queued\"', '{contract_json}', 1, '{assignment_json}' \
             FROM numbers"
        ),
    );
    assert_eq!(
        store.count_cloud_tasks(TaskState::Queued, WINDOW).unwrap(),
        WINDOW + 1
    );
    assert_eq!(
        store.count_cloud_tasks(TaskState::Queued, 10_000).unwrap(),
        5_000
    );
    let mut cursor = 0;
    let mut seen: Vec<(i64, String)> = Vec::new();
    loop {
        let page = store
            .cloud_task_page(TaskState::Queued, cursor, WINDOW)
            .unwrap();
        if page.is_empty() {
            break;
        }
        assert!(
            page.len() <= WINDOW,
            "a page read {} rows, past its window",
            page.len()
        );
        cursor = page.last().unwrap().0;
        seen.extend(page);
    }
    assert_eq!(seen.len(), 5_000);
    assert!(
        seen.windows(2).all(|pair| pair[0].0 < pair[1].0),
        "rowids must rise across windows"
    );
}

#[test]
fn a_cloud_request_uuid_and_attempt_count_survive_a_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    assert_eq!(
        store.ensure_cloud_request("cloud-1", "uuid-first").unwrap(),
        "uuid-first"
    );
    assert_eq!(
        store
            .ensure_cloud_request("cloud-1", "uuid-second")
            .unwrap(),
        "uuid-first"
    );
    assert_eq!(store.begin_cloud_attempt("cloud-1").unwrap(), 1);
    drop(store);
    let reopened = SqliteStore::new(&path).unwrap();
    assert_eq!(
        reopened.cloud_request_uuid("cloud-1").unwrap().as_deref(),
        Some("uuid-first")
    );
    assert_eq!(reopened.begin_cloud_attempt("cloud-1").unwrap(), 2);
}

#[test]
fn a_cloud_question_holds_reservation_and_its_answer_cannot_be_retracted() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store
        .raise_question(
            "q-cloud",
            "cloud-1",
            "Which database?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    let answer = store.answer_question("q-cloud", "SQLite").unwrap();
    assert_eq!(
        QuestionError::of(&store.question_retraction_eligibility(&answer).unwrap_err()),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
    assert_eq!(
        QuestionError::of(&store.retract_question("q-cloud", 10).unwrap_err()),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
    assert_eq!(store.decision_question("q-cloud").unwrap(), Some(answer));
    assert!(store.pending_replies("cloud-1").unwrap().is_empty());
    store
        .raise_question(
            "q-cloud-open",
            "cloud-1",
            "Which schema?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    let error = store
        .ensure_cloud_request("cloud-1", "request")
        .unwrap_err();
    assert_eq!(WaitError::of(&error), Some(WaitError::QuestionOpen));
    assert_eq!(store.cloud_request_uuid("cloud-1").unwrap(), None);

    store.answer_question("q-cloud-open", "Existing schema").unwrap();
    store.ensure_cloud_request("cloud-1", "request").unwrap();
    let error = store.retract_question("q-cloud", 20).unwrap_err();
    assert_eq!(
        QuestionError::of(&error),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
}

#[test]
fn a_cloud_answer_retracted_by_an_older_daemon_keeps_the_task_held() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store
        .raise_question(
            "q-cloud",
            "cloud-1",
            "Which database?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q-cloud", "SQLite").unwrap();
    try_sql(
        &path,
        "INSERT INTO decision_answers (hold_id, kind, recorded_by) \
         VALUES ('q-cloud', 'retract', 'user')",
    );
    try_sql(
        &path,
        "UPDATE decision_holds SET state = 'active', released_at = NULL, routing = 'user' \
         WHERE id = 'q-cloud'",
    );

    let error = store.answer_question("q-cloud", "Postgres").unwrap_err();
    assert_eq!(
        QuestionError::of(&error),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
    let error = store
        .ensure_cloud_request("cloud-1", "request")
        .unwrap_err();
    assert_eq!(WaitError::of(&error), Some(WaitError::QuestionOpen));
    assert_eq!(store.cloud_request_uuid("cloud-1").unwrap(), None);
}

#[test]
fn an_expired_request_uuid_rotates_once_and_a_stale_rotation_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("cloud-1", "uuid-first").unwrap();
    assert!(store
        .rotate_cloud_request_uuid("cloud-1", "uuid-first", "uuid-second")
        .unwrap());
    assert!(!store
        .rotate_cloud_request_uuid("cloud-1", "uuid-first", "uuid-third")
        .unwrap());
    assert_eq!(
        store.cloud_request_uuid("cloud-1").unwrap().as_deref(),
        Some("uuid-second")
    );
}

#[test]
fn a_finished_tasks_request_row_is_released_a_page_at_a_time_and_an_unfinished_one_is_kept() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    for id in ["done-1", "done-2", "done-3", "queued-1"] {
        admit(&store, &cloud_contract(id, Some(ExecutionTarget::Cloud)));
        store
            .ensure_cloud_request(id, &format!("uuid-{id}"))
            .unwrap();
    }
    // done-1 and done-3 record a run. done-2 is an unresolved submit, so its row stays when its task is cancelled.
    try_sql(
        &path,
        "UPDATE cloud_requests SET run_id = 'run-1' WHERE task_id IN ('done-1', 'done-3')",
    );
    for id in ["done-1", "done-2", "done-3"] {
        store.cancel_cloud_task(id, "test").unwrap();
    }

    // Rows sweep in rowid order, two per call: the first page holds done-1 and done-2, the second holds done-3 and
    // queued-1, and the third finds no row after queued-1, so it deletes nothing and the sweep starts over.
    assert_eq!(store.release_finished_cloud_requests(2).unwrap(), 1);
    assert_eq!(store.release_finished_cloud_requests(2).unwrap(), 1);
    assert_eq!(store.release_finished_cloud_requests(2).unwrap(), 0);
    assert_eq!(store.cloud_request_uuid("done-1").unwrap(), None);
    assert_eq!(
        store.cloud_request_uuid("done-2").unwrap().as_deref(),
        Some("uuid-done-2")
    );
    assert_eq!(store.cloud_request_uuid("done-3").unwrap(), None);
    assert_eq!(
        store.cloud_request_uuid("queued-1").unwrap().as_deref(),
        Some("uuid-queued-1")
    );
}

#[test]
fn a_retry_is_refused_for_a_recorded_run_and_keeps_an_interrupted_upload_id() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    for id in ["started-1", "interrupted-1"] {
        admit(&store, &cloud_contract(id, Some(ExecutionTarget::Cloud)));
        store
            .ensure_cloud_request(id, &format!("uuid-{id}"))
            .unwrap();
    }
    store.start_cloud_run("started-1", "run-one").unwrap();
    store
        .fail_cloud_task("started-1", "test", Some("uuid-started-1"))
        .unwrap();
    store
        .fail_cloud_task("interrupted-1", "test", Some("uuid-interrupted-1"))
        .unwrap();

    assert!(matches!(
        store.retry_cloud_task("started-1", "guard"),
        Err(StoreError::CloudRunRecorded { .. })
    ));
    store.retry_cloud_task("interrupted-1", "guard").unwrap();

    assert_eq!(
        store.cloud_request_uuid("started-1").unwrap().as_deref(),
        Some("uuid-started-1")
    );
    assert_eq!(
        store.cloud_run_id("started-1").unwrap().as_deref(),
        Some("run-one")
    );
    assert_eq!(
        store
            .cloud_request_uuid("interrupted-1")
            .unwrap()
            .as_deref(),
        Some("uuid-interrupted-1")
    );
}

#[test]
fn a_sweep_row_that_arrives_mid_pass_waits_for_the_next_pass() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    admit(
        &store,
        &cloud_contract("done-1", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("done-1", "uuid-done-1").unwrap();
    admit(
        &store,
        &cloud_contract("queued-1", Some(ExecutionTarget::Cloud)),
    );
    store
        .ensure_cloud_request("queued-1", "uuid-queued-1")
        .unwrap();
    try_sql(
        &path,
        "UPDATE cloud_requests SET run_id = 'run-1' WHERE task_id = 'done-1'",
    );
    store.cancel_cloud_task("done-1", "test").unwrap();

    // The pass covers rows 1 and 2, one row per call: it releases done-1, then finds queued-1 and ends.
    assert_eq!(store.release_finished_cloud_requests(1).unwrap(), 1);
    // done-2 arrives after the pass started, beyond its boundary, so the pass ends without it.
    admit(
        &store,
        &cloud_contract("done-2", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("done-2", "uuid-done-2").unwrap();
    try_sql(
        &path,
        "UPDATE cloud_requests SET run_id = 'run-2' WHERE task_id = 'done-2'",
    );
    store.cancel_cloud_task("done-2", "test").unwrap();
    assert_eq!(store.release_finished_cloud_requests(1).unwrap(), 0);
    assert_eq!(
        store.cloud_request_uuid("done-2").unwrap().as_deref(),
        Some("uuid-done-2")
    );

    // The next pass starts at the new boundary: queued-1 is unfinished, so that call releases nothing, and then
    // done-2 is released.
    assert_eq!(store.release_finished_cloud_requests(1).unwrap(), 0);
    assert_eq!(store.release_finished_cloud_requests(1).unwrap(), 1);
    assert_eq!(store.cloud_request_uuid("done-2").unwrap(), None);
    assert_eq!(
        store.cloud_request_uuid("queued-1").unwrap().as_deref(),
        Some("uuid-queued-1")
    );
}

const REQUEST_UUID: &str = "0190d6e1-7c2a-7f00-8a00-000000000004";

#[test]
fn an_attributed_cloud_start_binds_its_attempt_to_the_request_uuid() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("cloud-1", REQUEST_UUID).unwrap();
    store.start_attributed_cloud_run("cloud-1", RUN_ID).unwrap();
    assert_eq!(
        store.task_for_correlation_id(REQUEST_UUID).unwrap(),
        Some("cloud-1".to_owned())
    );
}

#[test]
fn a_plain_cloud_start_leaves_its_attempt_without_the_request_uuid() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("cloud-1", REQUEST_UUID).unwrap();
    store.start_cloud_run("cloud-1", RUN_ID).unwrap();
    assert_eq!(store.task_for_correlation_id(REQUEST_UUID).unwrap(), None);
}

#[test]
fn ensure_cloud_request_refuses_uuid_already_used_as_attempt_correlation_or_other_request() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &cloud_contract("cloud-1", Some(ExecutionTarget::Cloud)),
    );
    admit(
        &store,
        &cloud_contract("cloud-2", Some(ExecutionTarget::Cloud)),
    );
    store.ensure_cloud_request("cloud-1", REQUEST_UUID).unwrap();
    assert!(matches!(
        store.ensure_cloud_request("cloud-2", REQUEST_UUID),
        Err(StoreError::AlreadyExists(_))
    ));
    store.start_attributed_cloud_run("cloud-1", RUN_ID).unwrap();
    assert!(matches!(
        store.ensure_cloud_request("cloud-2", REQUEST_UUID),
        Err(StoreError::AlreadyExists(_))
    ));
}
