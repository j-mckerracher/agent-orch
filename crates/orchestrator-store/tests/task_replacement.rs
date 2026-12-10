use std::path::Path;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{TaskEvent, TaskState};
use orchestrator_core::workstream::Workstream;
use orchestrator_store::{
    LineageRelation, ReplaceError, ReplacementTask, SqliteStore, Store, StoreError,
    TaskReplacement, WorkstreamStoreError,
};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{Connection, SqliteConnection};

const SOURCE: &str = "source";
const REPLACEMENT: &str = "replacement";
const WORKSTREAM: &str = "w1";
const NOTE: &str = "execution policy changed";

fn contract(id: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: "p1".into(),
        parent_id: None,
        objective: format!("work for {id}"),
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

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn store_with_queued_source() -> (tempfile::TempDir, SqliteStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    store
        .register_project(&Project {
            id: "p1".into(),
            root_path: "/work/p1".into(),
            settings: json!({}),
        })
        .unwrap();
    store
        .create_workstream(
            &Workstream::new(WORKSTREAM, "Initiative", "").unwrap(),
            "user",
        )
        .unwrap();
    store
        .create(&contract(SOURCE), &assignment_for(&contract(SOURCE)))
        .unwrap();
    store.transition(SOURCE, TaskEvent::Admit).unwrap();
    store.link_task(WORKSTREAM, SOURCE, None).unwrap();
    (directory, store)
}

fn policy_replace() -> TaskReplacement {
    TaskReplacement {
        workstream_id: WORKSTREAM.into(),
        objective_id: None,
        cancel: vec![SOURCE.into()],
        replacements: vec![ReplacementTask {
            assignment: assignment_for(&contract(REPLACEMENT)),
            contract: contract(REPLACEMENT),
            source_task_id: SOURCE.into(),
            note: NOTE.into(),
            routed_request: None,
        }],
        orchestrator_proposed: false,
        journal_policy_change: true,
        cloud_queue_limit: 100,
    }
}

fn state_of(store: &SqliteStore, task_id: &str) -> TaskState {
    store.get(task_id).unwrap().state
}

fn linked_tasks(store: &SqliteStore) -> Vec<String> {
    store
        .list_workstream_tasks(WORKSTREAM)
        .unwrap()
        .into_iter()
        .map(|link| link.task_id)
        .collect()
}

fn fail_policy_journal_writes(path: &Path) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .foreign_keys(true);
            let mut connection = SqliteConnection::connect_with(&options).await.unwrap();
            sqlx::query(
                "CREATE TRIGGER fail_policy_journal BEFORE INSERT ON durable_events \
                 WHEN NEW.kind = 'policy.changed' \
                 BEGIN SELECT RAISE(ABORT, 'policy journal unavailable'); END",
            )
            .execute(&mut connection)
            .await
            .unwrap();
        });
}

#[test]
fn policy_replace_commits_cancel_replacement_link_lineage_and_policy_change_together() {
    let (_directory, store) = store_with_queued_source();
    let created = store.replace_tasks(policy_replace()).expect("replace");
    assert_eq!(created, vec![REPLACEMENT.to_owned()]);
    assert_eq!(state_of(&store, SOURCE), TaskState::Cancelled);
    assert_eq!(state_of(&store, REPLACEMENT), TaskState::Queued);
    let lineage = store
        .task_lineage(REPLACEMENT)
        .expect("read lineage")
        .expect("lineage row");
    assert_eq!(lineage.parent_task_id, SOURCE);
    assert_eq!(lineage.relation, LineageRelation::RevisedFrom);
    assert_eq!(lineage.added_intent.as_deref(), Some(NOTE));
    assert!(linked_tasks(&store).contains(&REPLACEMENT.to_owned()));
    let journal = store
        .task_events_after(SOURCE, 0, 100)
        .expect("source journal");
    let change = journal.last().expect("policy change row");
    assert_eq!(change.kind, "policy.changed");
    assert_eq!(change.payload, json!({"replacement_task_id": REPLACEMENT}));
}

#[test]
fn failed_policy_change_journal_write_rolls_back_the_whole_replace() {
    let (directory, store) = store_with_queued_source();
    let journal_before = store
        .task_events_after(SOURCE, 0, 100)
        .expect("source journal")
        .len();
    fail_policy_journal_writes(&directory.path().join("store.sqlite"));
    let error = store
        .replace_tasks(policy_replace())
        .expect_err("journal write is refused");
    assert!(matches!(error, ReplaceError::Store(_)));
    assert_eq!(state_of(&store, SOURCE), TaskState::Queued);
    assert_eq!(
        store
            .task_events_after(SOURCE, 0, 100)
            .expect("source journal")
            .len(),
        journal_before
    );
    assert!(matches!(
        store.get(REPLACEMENT),
        Err(StoreError::NotFound(_))
    ));
    assert!(store
        .task_lineage(REPLACEMENT)
        .expect("read lineage")
        .is_none());
    assert!(!linked_tasks(&store).contains(&REPLACEMENT.to_owned()));
}

#[test]
fn unknown_workstream_rolls_back_the_cancel_and_the_replacement() {
    let (_directory, store) = store_with_queued_source();
    let mut request = policy_replace();
    request.workstream_id = "missing".into();
    let error = store
        .replace_tasks(request)
        .expect_err("workstream is unknown");
    assert!(matches!(
        error,
        ReplaceError::Workstream(WorkstreamStoreError::NotFound { .. })
    ));
    assert_eq!(state_of(&store, SOURCE), TaskState::Queued);
    assert!(matches!(
        store.get(REPLACEMENT),
        Err(StoreError::NotFound(_))
    ));
    assert!(store
        .task_lineage(REPLACEMENT)
        .expect("read lineage")
        .is_none());
}

#[test]
fn replace_refuses_a_source_that_started_before_the_transaction() {
    let (_directory, store) = store_with_queued_source();
    store
        .transition(SOURCE, TaskEvent::ExecutionStarted)
        .expect("start source");
    let error = store
        .replace_tasks(policy_replace())
        .expect_err("started source is refused");
    assert!(matches!(&error, ReplaceError::SourceStarted(task_id) if task_id == SOURCE));
    assert_eq!(state_of(&store, SOURCE), TaskState::Running);
    assert!(matches!(
        store.get(REPLACEMENT),
        Err(StoreError::NotFound(_))
    ));
}

#[test]
fn a_replacement_batch_larger_than_the_cloud_queue_is_refused_permanently_and_rolls_back() {
    let (_directory, store) = store_with_queued_source();
    let cloud = |id: &str| {
        let mut contract = contract(id);
        contract.execution_target = Some(orchestrator_core::contract::ExecutionTarget::Cloud);
        ReplacementTask {
            assignment: assignment_for(&contract),
            contract,
            source_task_id: SOURCE.into(),
            note: NOTE.into(),
            routed_request: None,
        }
    };
    let mut batch = policy_replace();
    batch.replacements = vec![cloud("batch-1"), cloud("batch-2")];
    batch.cloud_queue_limit = 1;
    assert!(matches!(
        store.replace_tasks(batch),
        Err(ReplaceError::Cloud(
            orchestrator_core::execution_guard::CloudRefusal::BatchTooLarge { limit: 1 }
        ))
    ));
    // The source's cancel ran first in the same transaction, so the refusal leaves it queued.
    assert_eq!(state_of(&store, SOURCE), TaskState::Queued);
    assert!(store.get("batch-1").is_err());
    assert_eq!(linked_tasks(&store), vec![SOURCE.to_owned()]);
}
