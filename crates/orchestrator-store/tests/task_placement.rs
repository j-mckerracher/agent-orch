//! Cloud overflow placement (DPES-1296): the compare-and-set that places a queued local task on the cloud, the
//! refusal of a local start for a placed task, the un-placement that stops at a cloud request row, the journal rows
//! that commit with each change, and a store upgraded from before the placement migration. A temporary SQLite file
//! only; no network.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};
use std::thread;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, CloudOverflowConsent, DeliveryPolicy, ExecutionTarget, ModelSelection,
    TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::Project;
use orchestrator_core::task::{TaskEvent, TaskState};
use orchestrator_store::{
    CloudPlacement, PlacementRevert, ProjectDefaultsRow, QuestionError, QuestionRaiser,
    SqliteStore, Store, StoreError, WaitError,
};
use serde_json::{json, Value};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const PROJECT: &str = "project-overflow";
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const REASON: &str = r#"{"reason_code":"load_cpu","observed":91,"limit":80}"#;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn contract(id: &str, target: ExecutionTarget, consent: bool) -> TaskContract {
    TaskContract {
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
        execution_target: Some(target),
        title: None,
        cloud_overflow: consent.then(CloudOverflowConsent::standing),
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

/// Sets the project's cloud grant and its overflow consent. A grant needs a pull-request mode.
fn project_grant(store: &SqliteStore, cloud_execution: bool, overflow: bool) {
    let mut row = ProjectDefaultsRow::local(PROJECT);
    row.mode = "direct-pr".to_owned();
    row.cloud_execution = cloud_execution;
    store.set_project_defaults(&row).unwrap();
    store.set_cloud_overflow(PROJECT, overflow).unwrap();
}

fn admit(store: &SqliteStore, contract: &TaskContract) {
    let assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, contract).unwrap();
    store.create(contract, &assignment).unwrap();
    store.transition(&contract.id, TaskEvent::Admit).unwrap();
}

fn placement() -> CloudPlacement {
    CloudPlacement {
        base_commit: BASE.to_owned(),
        reason_json: REASON.to_owned(),
    }
}

fn local_queue(store: &SqliteStore) -> Vec<String> {
    store
        .list_local_tasks()
        .unwrap()
        .into_iter()
        .map(|record| record.contract.id)
        .collect()
}

async fn connect(path: &Path) -> sqlx::SqliteConnection {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true);
    sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap()
}

/// Runs statements written in this file on a second connection to the store file.
fn write_sql(path: &Path, sql: &str) {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        // Test-only helper: every statement passed in is a literal or a format of literals written in this file.
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await
            .unwrap();
    });
}

fn read_count(path: &Path, sql: &'static str) -> i64 {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(&mut connection)
            .await
            .unwrap()
    })
}

/// The payloads of the journal rows of one kind, oldest first.
fn journal(path: &Path, kind: &'static str) -> Vec<Value> {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query_scalar::<_, String>(
            "SELECT payload FROM durable_events WHERE kind = ? ORDER BY sequence",
        )
        .bind(kind)
        .fetch_all(&mut connection)
        .await
        .unwrap()
        .iter()
        .map(|payload| serde_json::from_str(payload).unwrap())
        .collect()
    })
}

#[test]
fn a_placed_task_counts_and_pages_as_cloud_and_leaves_the_local_queue() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    admit(&store, &contract("placed-1", ExecutionTarget::Local, true));
    assert_eq!(local_queue(&store), ["placed-1"]);
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 0);

    assert!(store.place_on_cloud("placed-1", &placement()).unwrap());

    assert!(local_queue(&store).is_empty());
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 1);
    let page = store.cloud_task_page(TaskState::Queued, 0, 10).unwrap();
    let ids: Vec<&str> = page.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids, ["placed-1"]);
    let placed = journal(&path, "placement.overflowed");
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0]["execution_target"], "cloud");
    assert_eq!(placed[0]["base_commit"], BASE);
    assert_eq!(placed[0]["reason"], REASON);
}

#[test]
fn cloud_first_can_place_an_unsaved_repository_but_not_after_it_opts_out() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            cloud_first: Some(true),
            ..Default::default()
        })
        .unwrap();
    for id in ["first", "after-opt-out"] {
        let task = contract(id, ExecutionTarget::Local, false);
        let assignment =
            TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &task).unwrap();
        store.create_from_orchestrator(&task, &assignment).unwrap();
        store.transition(id, TaskEvent::Admit).unwrap();
    }
    let place = CloudPlacement::cloud_first(BASE.to_owned());
    assert_eq!(
        store.cloud_first_candidates().unwrap(),
        ["first", "after-opt-out"]
    );
    assert!(store.place_on_cloud("first", &place).unwrap());
    project_grant(&store, false, true);
    assert!(store.cloud_first_candidates().unwrap().is_empty());
    assert!(!store.place_on_cloud("after-opt-out", &place).unwrap());
}

#[test]
fn placement_needs_the_contract_consent_the_cloud_grant_and_the_project_consent() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    admit(
        &store,
        &contract("no-consent", ExecutionTarget::Local, false),
    );
    admit(
        &store,
        &contract("consenting", ExecutionTarget::Local, true),
    );

    project_grant(&store, true, true);
    assert!(!store.place_on_cloud("no-consent", &placement()).unwrap());

    project_grant(&store, false, true);
    assert!(!store.place_on_cloud("consenting", &placement()).unwrap());

    project_grant(&store, true, false);
    assert!(!store.place_on_cloud("consenting", &placement()).unwrap());

    project_grant(&store, true, true);
    assert!(store.place_on_cloud("consenting", &placement()).unwrap());
    assert!(
        !store.place_on_cloud("consenting", &placement()).unwrap(),
        "a placed task is placed once"
    );
}

#[test]
fn a_local_start_and_a_placement_of_one_task_cannot_both_win() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = Arc::new(store_with_project(&path));
    project_grant(&store, true, true);

    admit(
        &store,
        &contract("started-first", ExecutionTarget::Local, true),
    );
    store
        .transition("started-first", TaskEvent::ExecutionStarted)
        .unwrap();
    assert!(!store.place_on_cloud("started-first", &placement()).unwrap());

    admit(
        &store,
        &contract("placed-first", ExecutionTarget::Local, true),
    );
    assert!(store.place_on_cloud("placed-first", &placement()).unwrap());
    let refused = store
        .transition("placed-first", TaskEvent::ExecutionStarted)
        .unwrap_err();
    assert!(
        matches!(&refused, StoreError::PlacedOnCloud { task_id } if task_id == "placed-first"),
        "{refused:?}"
    );

    let other_store = Arc::new(SqliteStore::new(&path).unwrap());
    for round in 0..40 {
        let id = format!("race-{round:02}");
        admit(&store, &contract(&id, ExecutionTarget::Local, true));
        let barrier = Arc::new(Barrier::new(2));
        let placer = {
            let (store, barrier, id) = (Arc::clone(&store), Arc::clone(&barrier), id.clone());
            thread::spawn(move || {
                barrier.wait();
                store.place_on_cloud(&id, &placement()).unwrap()
            })
        };
        let starter = {
            let (other_store, barrier, id) =
                (Arc::clone(&other_store), Arc::clone(&barrier), id.clone());
            thread::spawn(move || {
                barrier.wait();
                match other_store.transition(&id, TaskEvent::ExecutionStarted) {
                    Ok(_) => true,
                    Err(StoreError::PlacedOnCloud { task_id }) if task_id == id => false,
                    Err(other) => panic!("{id}: unexpected start error: {other:?}"),
                }
            })
        };
        let placed = placer.join().unwrap();
        let started = starter.join().unwrap();
        assert!(placed ^ started, "{id}: placed {placed}, started {started}");
    }
}

#[test]
fn unplacing_is_refused_once_a_cloud_request_exists_and_journals_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(
        &store,
        &contract("requested-1", ExecutionTarget::Local, true),
    );
    assert!(store.place_on_cloud("requested-1", &placement()).unwrap());
    store
        .ensure_cloud_request("requested-1", "request-uuid-1")
        .unwrap();

    assert!(!store
        .unplace_from_cloud("requested-1", &PlacementRevert::PressureCleared)
        .unwrap());
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 1);
    assert!(journal(&path, "placement.reverted").is_empty());
}

#[test]
fn an_unplaced_task_returns_to_the_local_queue_and_journals_its_cause() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(
        &store,
        &contract("pressure-1", ExecutionTarget::Local, true),
    );

    assert!(store.place_on_cloud("pressure-1", &placement()).unwrap());
    assert!(store
        .unplace_from_cloud("pressure-1", &PlacementRevert::PressureCleared)
        .unwrap());
    assert_eq!(local_queue(&store), ["pressure-1"]);
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 0);
    let reverted = journal(&path, "placement.reverted");
    assert_eq!(reverted.len(), 1);
    assert_eq!(reverted[0]["cause"], "pressure_cleared");
    assert_eq!(reverted[0]["execution_target"], "local");
    assert!(reverted[0].get("refusal").is_none());
    assert_eq!(
        read_count(
            &path,
            "SELECT overflow_ineligible FROM tasks WHERE id = 'pressure-1'"
        ),
        0
    );
    assert!(
        store.place_on_cloud("pressure-1", &placement()).unwrap(),
        "a task reverted for pressure may overflow again"
    );

    let refused = PlacementRevert::Refused {
        refusal: "origin_repository".to_owned(),
    };
    assert!(store.unplace_from_cloud("pressure-1", &refused).unwrap());
    assert_eq!(
        read_count(
            &path,
            "SELECT overflow_ineligible FROM tasks WHERE id = 'pressure-1'"
        ),
        1
    );
    assert!(
        !store.place_on_cloud("pressure-1", &placement()).unwrap(),
        "a task the cloud refused is never offered overflow again"
    );
    let reverted = journal(&path, "placement.reverted");
    assert_eq!(reverted.len(), 2);
    assert_eq!(reverted[1]["cause"], "refused");
    assert_eq!(reverted[1]["refusal"], "origin_repository");
}

#[test]
fn placement_generation_survives_rotation_and_changes_after_replacement() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(
        &store,
        &contract("generation-1", ExecutionTarget::Local, true),
    );

    assert!(store.place_on_cloud("generation-1", &placement()).unwrap());
    let first = store
        .cloud_placement_generation("generation-1")
        .unwrap()
        .unwrap();
    assert_eq!(
        store.rotate_audit_chain(first).unwrap().anchor_sequence,
        first
    );
    assert!(
        journal(&path, "placement.overflowed").is_empty(),
        "the placement event was rotated away"
    );
    assert_eq!(
        store.cloud_placement_generation("generation-1").unwrap(),
        Some(first)
    );

    assert!(store
        .unplace_from_cloud("generation-1", &PlacementRevert::PressureCleared)
        .unwrap());
    assert_eq!(
        store.cloud_placement_generation("generation-1").unwrap(),
        None
    );
    assert_eq!(
        read_count(
            &path,
            "SELECT placement_generation FROM tasks WHERE id = 'generation-1'"
        ),
        first
    );
    assert!(store.place_on_cloud("generation-1", &placement()).unwrap());
    let replacement = store
        .cloud_placement_generation("generation-1")
        .unwrap()
        .unwrap();
    assert!(replacement > first);
    assert_eq!(
        read_count(
            &path,
            "SELECT placement_generation FROM tasks WHERE id = 'generation-1'"
        ),
        replacement
    );
}

#[test]
fn a_placement_and_its_journal_row_commit_together_or_not_at_all() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("atomic-1", ExecutionTarget::Local, true));

    write_sql(
        &path,
        "CREATE TRIGGER refuse_placed_journal BEFORE INSERT ON durable_events \
         WHEN NEW.kind = 'placement.overflowed' BEGIN SELECT RAISE(ABORT, 'journal refused'); END;",
    );
    assert!(store.place_on_cloud("atomic-1", &placement()).is_err());
    assert_eq!(store.cloud_placement_generation("atomic-1").unwrap(), None);
    assert_eq!(
        read_count(
            &path,
            "SELECT COUNT(*) FROM tasks WHERE placement IS NOT NULL"
        ),
        0,
        "a placement whose journal row failed must not stick"
    );
    write_sql(&path, "DROP TRIGGER refuse_placed_journal;");

    assert!(store.place_on_cloud("atomic-1", &placement()).unwrap());
    let generation = store
        .cloud_placement_generation("atomic-1")
        .unwrap()
        .unwrap();
    write_sql(
        &path,
        "CREATE TRIGGER refuse_reverted_journal BEFORE INSERT ON durable_events \
         WHEN NEW.kind = 'placement.reverted' BEGIN SELECT RAISE(ABORT, 'journal refused'); END;",
    );
    assert!(store
        .unplace_from_cloud("atomic-1", &PlacementRevert::PressureCleared)
        .is_err());
    assert_eq!(
        read_count(
            &path,
            "SELECT COUNT(*) FROM tasks WHERE placement = 'cloud'"
        ),
        1,
        "an un-placement whose journal row failed must not stick"
    );
    assert_eq!(
        store.cloud_placement_generation("atomic-1").unwrap(),
        Some(generation)
    );
    write_sql(&path, "DROP TRIGGER refuse_reverted_journal;");
    assert!(store
        .unplace_from_cloud("atomic-1", &PlacementRevert::PressureCleared)
        .unwrap());
    assert_eq!(store.cloud_placement_generation("atomic-1").unwrap(), None);
}

#[test]
fn a_store_upgraded_past_the_placement_migration_keeps_its_tasks_local() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 146 {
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
    write_sql(
        &path,
        &format!(
            "INSERT INTO projects (id, root_path, settings) VALUES ('{PROJECT}', '/work/project', '{{}}'); \
             INSERT INTO project_defaults (project_id, mode, cloud_execution) \
                 VALUES ('{PROJECT}', 'direct-pr', 1);"
        ),
    );
    for row in [
        contract("legacy-local", ExecutionTarget::Local, false),
        contract("legacy-cloud", ExecutionTarget::Cloud, false),
    ] {
        let assignment =
            TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &row).unwrap();
        write_sql(
            &path,
            &format!(
                "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, assignment_json) \
                 VALUES ('{}', '{PROJECT}', NULL, '\"Queued\"', '{}', 1, '{}')",
                row.id,
                serde_json::to_string(&row).unwrap(),
                serde_json::to_string(&assignment).unwrap(),
            ),
        );
    }

    let store = SqliteStore::new(&path).unwrap();
    assert_eq!(local_queue(&store), ["legacy-local"]);
    assert_eq!(store.count_cloud_tasks(TaskState::Queued, 10).unwrap(), 1);
    assert_eq!(
        read_count(
            &path,
            "SELECT COUNT(*) FROM tasks WHERE placement IS NOT NULL OR overflow_ineligible <> 0"
        ),
        0
    );
    assert_eq!(
        read_count(
            &path,
            "SELECT cloud_overflow FROM project_defaults WHERE project_id = 'project-overflow'"
        ),
        1,
        "overflow consent defaults on for a project that has a row"
    );
    assert_eq!(
        read_count(
            &path,
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'tasks_by_effective_target_state'"
        ),
        1
    );
}

#[test]
fn placement_generation_migration_backfills_only_provable_legacy_placements() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 163 {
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

    write_sql(
        &path,
        &format!(
            "INSERT INTO projects (id, root_path, settings) VALUES ('{PROJECT}', '/work/project', '{{}}');"
        ),
    );
    for id in ["legacy-known", "legacy-unknown"] {
        let task = contract(id, ExecutionTarget::Local, false);
        let assignment =
            TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &task).unwrap();
        write_sql(
            &path,
            &format!(
                "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, assignment_json, \
                     placement, placement_base, placement_reason_json) \
                 VALUES ('{id}', '{PROJECT}', NULL, '\"Queued\"', '{}', 1, '{}', 'cloud', '{BASE}', '{}');",
                serde_json::to_string(&task).unwrap(),
                serde_json::to_string(&assignment).unwrap(),
                REASON,
            ),
        );
    }
    write_sql(
        &path,
        "INSERT INTO durable_events (task_id, kind, payload) \
         VALUES ('legacy-known', 'placement.overflowed', '{}');",
    );
    let expected_generation = read_count(
        &path,
        "SELECT sequence FROM durable_events WHERE task_id = 'legacy-known'",
    );

    let store = SqliteStore::new(&path).unwrap();
    assert_eq!(
        store.cloud_placement_generation("legacy-known").unwrap(),
        Some(expected_generation)
    );
    assert!(
        store.cloud_placement_generation("legacy-unknown").is_err(),
        "an active legacy placement without retained evidence must fail closed"
    );
}

#[test]
fn a_refused_placement_drops_its_request_row_and_stays_local() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("refused-1", ExecutionTarget::Local, true));
    assert!(store.place_on_cloud("refused-1", &placement()).unwrap());
    store
        .ensure_cloud_request("refused-1", "0190c4f0-0000-7000-8000-000000000001")
        .unwrap();

    assert!(store
        .revert_refused_placement("refused-1", "source_too_large")
        .unwrap());
    assert_eq!(local_queue(&store), ["refused-1"]);
    assert_eq!(store.cloud_request_uuid("refused-1").unwrap(), None);
    assert_eq!(
        read_count(
            &path,
            "SELECT overflow_ineligible FROM tasks WHERE id = 'refused-1'"
        ),
        1
    );
    let reverted = journal(&path, "placement.reverted");
    assert_eq!(reverted.last().unwrap()["refusal"], "source_too_large");
    assert!(
        !store.place_on_cloud("refused-1", &placement()).unwrap(),
        "a task the cloud refused is never offered overflow again"
    );
}

#[test]
fn a_task_kept_local_is_listed_and_never_placed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("kept-1", ExecutionTarget::Local, true));

    assert!(store
        .mark_overflow_ineligible("kept-1", "base_not_pushed")
        .unwrap());
    assert!(store
        .overflow_ineligible_tasks()
        .unwrap()
        .contains("kept-1"));
    assert!(!store.place_on_cloud("kept-1", &placement()).unwrap());
    assert!(!store
        .mark_overflow_ineligible("kept-1", "base_not_pushed")
        .unwrap());
}

#[test]
fn the_pressure_page_lists_placed_tasks_without_a_request_row() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    for id in ["page-1", "page-2"] {
        admit(&store, &contract(id, ExecutionTarget::Local, true));
        assert!(store.place_on_cloud(id, &placement()).unwrap());
    }
    store
        .ensure_cloud_request("page-2", "0190c4f0-0000-7000-8000-000000000002")
        .unwrap();

    let page = store.unrequested_placed_page(0, 10).unwrap();
    let ids: Vec<&str> = page.iter().map(|(_, id)| id.as_str()).collect();
    assert_eq!(ids, ["page-1"]);
}

#[test]
fn a_placed_task_without_a_run_has_no_cloud_cancel_to_send() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("cancel-1", ExecutionTarget::Local, true));
    assert!(store.place_on_cloud("cancel-1", &placement()).unwrap());

    assert_eq!(store.request_placed_run_cancel("cancel-1").unwrap(), None);
    assert!(!store.cloud_cancel_requested("cancel-1").unwrap());
}

#[test]
fn placed_tasks_in_names_only_the_placed_tasks_in_the_asked_states_with_their_reason() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("placed-q", ExecutionTarget::Local, true));
    admit(&store, &contract("local-q", ExecutionTarget::Local, true));
    assert!(store.place_on_cloud("placed-q", &placement()).unwrap());

    let queued = store.placed_tasks_in(&[TaskState::Queued]).unwrap();
    let ids: Vec<&str> = queued
        .iter()
        .map(|placed| placed.record.contract.id.as_str())
        .collect();
    assert_eq!(ids, ["placed-q"]);
    assert_eq!(queued[0].reason_json.as_deref(), Some(REASON));
    assert!(store
        .placed_tasks_in(&[TaskState::Running])
        .unwrap()
        .is_empty());
    assert!(store.placed_tasks_in(&[]).unwrap().is_empty());
}

#[test]
fn overflow_cannot_bypass_a_reopened_local_decision() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("local-q", ExecutionTarget::Local, true));
    store
        .raise_question(
            "q",
            "local-q",
            "Which database?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    store.answer_question("q", "SQLite").unwrap();
    store.retract_question("q", 10).unwrap();
    assert!(!store.place_on_cloud("local-q", &placement()).unwrap());

    store.answer_question("q", "Postgres").unwrap();
    assert!(!store.place_on_cloud("local-q", &placement()).unwrap());
    assert_eq!(
        store.pending_replies("local-q").unwrap()[0].text,
        "Postgres"
    );

    // An older daemon could place the task before claiming the undelivered answer.
    write_sql(
        &path,
        "UPDATE tasks SET placement = 'cloud' WHERE id = 'local-q'",
    );
    let error = store
        .ensure_cloud_request("local-q", "request")
        .unwrap_err();
    assert_eq!(WaitError::of(&error), Some(WaitError::QuestionOpen));
    assert_eq!(store.cloud_request_uuid("local-q").unwrap(), None);
}

#[test]
fn an_overflowed_local_contract_has_no_answer_retraction() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_with_project(&directory.path().join("store.sqlite"));
    project_grant(&store, true, true);
    admit(&store, &contract("placed-q", ExecutionTarget::Local, true));
    assert!(store.place_on_cloud("placed-q", &placement()).unwrap());
    store
        .raise_question(
            "q",
            "placed-q",
            "Which database?",
            &[],
            None,
            QuestionRaiser::Orchestrator,
        )
        .unwrap();
    let answer = store.answer_question("q", "SQLite").unwrap();
    assert_eq!(
        QuestionError::of(&store.question_retraction_eligibility(&answer).unwrap_err()),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
    assert_eq!(
        QuestionError::of(&store.retract_question("q", 10).unwrap_err()),
        Some(QuestionError::AnswerDeliveryUnsupported)
    );
    assert_eq!(store.decision_question("q").unwrap(), Some(answer));
}

#[test]
fn placement_reasons_keys_every_placed_task_and_no_local_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = store_with_project(&path);
    project_grant(&store, true, true);
    admit(&store, &contract("placed-r", ExecutionTarget::Local, true));
    admit(&store, &contract("local-r", ExecutionTarget::Local, true));
    assert!(store.place_on_cloud("placed-r", &placement()).unwrap());

    let reasons = store.placement_reasons().unwrap();
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons.get("placed-r"), Some(&Some(REASON.to_owned())));
}
