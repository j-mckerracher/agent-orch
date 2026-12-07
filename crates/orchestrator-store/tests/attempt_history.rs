use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};
use orchestrator_store::{SqliteStore, Store, StoreError};

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn contract() -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: "task-1".into(),
        project_id: "project".into(),
        parent_id: None,
        objective: "run task".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::Commands {
            commands: vec![vec!["true".into()]],
        },
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 1,
        max_repairs: 1,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    }
}

fn prepare_task(store: &SqliteStore) {
    store
        .register_project(&Project {
            id: "project".into(),
            root_path: "/repo".into(),
            settings: serde_json::json!({}),
        })
        .unwrap();
    store
        .create(&contract(), &assignment_for(&contract()))
        .unwrap();
    store.transition("task-1", TaskEvent::Admit).unwrap();
}

fn attempt(id: &str, attempt_number: u32, state: AttemptState) -> Attempt {
    Attempt {
        id: id.into(),
        task_id: "task-1".into(),
        attempt_number,
        state,
        failure_reason: None,
        summary: None,
        changed_files: None,
    }
}

#[test]
fn retry_appends_attempt_and_preserves_failure_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("attempts.sqlite");
    {
        let store = SqliteStore::new(&database_path).unwrap();
        prepare_task(&store);
        assert_eq!(
            store.attempts_for_task("task-1").unwrap(),
            Vec::<Attempt>::new()
        );
        store
            .add_attempt("task-1", &attempt("attempt-1", 1, AttemptState::Pending))
            .unwrap();
        store
            .update_attempt_state("task-1", "attempt-1", AttemptState::Running)
            .unwrap();
        store
            .transition("task-1", TaskEvent::ExecutionStarted)
            .unwrap();
        store
            .update_attempt_state("task-1", "attempt-1", AttemptState::Failed)
            .unwrap();
        store
            .transition("task-1", TaskEvent::ExecutionFailed)
            .unwrap();
        store
            .transition("task-1", TaskEvent::RetryRequested)
            .unwrap();
        store
            .add_attempt("task-1", &attempt("attempt-2", 2, AttemptState::Pending))
            .unwrap();
    }

    let store = SqliteStore::new(&database_path).unwrap();
    let history = store.attempts_for_task("task-1").unwrap();
    assert_eq!(
        history,
        vec![
            attempt("attempt-1", 1, AttemptState::Failed),
            attempt("attempt-2", 2, AttemptState::Pending),
        ]
    );
}

#[test]
fn attempt_history_rejects_unknown_task() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("attempts.sqlite")).unwrap();
    prepare_task(&store);
    assert!(matches!(
        store.attempts_for_task("missing"),
        Err(StoreError::NotFound(task_id)) if task_id == "missing"
    ));
}

#[test]
fn attempt_summary_and_changed_files_round_trip_and_clear() {
    let directory = tempfile::tempdir().unwrap();
    let database_path = directory.path().join("attempts.sqlite");
    {
        let store = SqliteStore::new(&database_path).unwrap();
        prepare_task(&store);
        store
            .add_attempt("task-1", &attempt("attempt-1", 1, AttemptState::Pending))
            .unwrap();
        store
            .update_attempt_state("task-1", "attempt-1", AttemptState::Running)
            .unwrap();
        store
            .record_attempt_summary("task-1", "attempt-1", Some("Changed the parser."), Some(3))
            .unwrap();
    }

    let store = SqliteStore::new(&database_path).unwrap();
    let recorded = Attempt {
        id: "attempt-1".into(),
        task_id: "task-1".into(),
        attempt_number: 1,
        state: AttemptState::Running,
        failure_reason: None,
        summary: Some("Changed the parser.".into()),
        changed_files: Some(3),
    };
    assert_eq!(
        store.attempts_for_task("task-1").unwrap(),
        vec![recorded.clone()]
    );
    assert_eq!(store.get("task-1").unwrap().attempts, vec![recorded]);

    // Recording None clears both values.
    store
        .record_attempt_summary("task-1", "attempt-1", None, None)
        .unwrap();
    let cleared = store.attempts_for_task("task-1").unwrap();
    assert_eq!(
        (cleared[0].summary.clone(), cleared[0].changed_files),
        (None, None)
    );

    assert!(matches!(
        store.record_attempt_summary("task-1", "missing", Some("text"), None),
        Err(StoreError::NoAttempt { .. })
    ));
}

#[test]
fn an_attempt_records_the_worker_template_it_launched_with() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("attempts.sqlite")).unwrap();
    prepare_task(&store);
    store
        .add_attempt("task-1", &attempt("attempt-1", 1, AttemptState::Pending))
        .unwrap();
    assert_eq!(
        store
            .attempt_worker_template("task-1", "attempt-1")
            .unwrap(),
        None
    );
    store
        .record_attempt_worker_template("task-1", "attempt-1", "lightweight")
        .unwrap();
    assert_eq!(
        store
            .attempt_worker_template("task-1", "attempt-1")
            .unwrap()
            .as_deref(),
        Some("lightweight")
    );
    assert!(matches!(
        store.attempt_worker_template("task-1", "missing"),
        Err(StoreError::NoAttempt { .. })
    ));
    assert!(matches!(
        store.record_attempt_worker_template("task-1", "missing", "full"),
        Err(StoreError::NoAttempt { .. })
    ));
}

#[test]
fn an_attempt_records_the_bytes_its_workstream_added_to_the_brief() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("attempts.sqlite")).unwrap();
    prepare_task(&store);
    store
        .add_attempt("task-1", &attempt("attempt-1", 1, AttemptState::Pending))
        .unwrap();
    store
        .add_attempt("task-1", &attempt("attempt-2", 2, AttemptState::Pending))
        .unwrap();
    assert!(store
        .workstream_bytes_by_attempt("task-1")
        .unwrap()
        .is_empty());
    store
        .record_attempt_workstream_bytes("task-1", "attempt-1", 0)
        .unwrap();
    store
        .record_attempt_workstream_bytes("task-1", "attempt-1", 5_432)
        .unwrap();
    assert_eq!(
        store
            .workstream_bytes_by_attempt("task-1")
            .unwrap()
            .into_iter()
            .collect::<Vec<_>>(),
        [("attempt-1".to_owned(), 5_432)],
        "an attempt never measured has no entry, not a zero"
    );
    assert!(matches!(
        store.record_attempt_workstream_bytes("task-1", "missing", 1),
        Err(StoreError::NoAttempt { .. })
    ));
}

#[test]
fn correlation_ids_are_read_per_task_when_attempt_ids_repeat_across_tasks() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("attempts.sqlite")).unwrap();
    prepare_task(&store);
    let second = TaskContract {
        id: "task-2".into(),
        ..contract()
    };
    store.create(&second, &assignment_for(&second)).unwrap();
    store.transition("task-2", TaskEvent::Admit).unwrap();
    store
        .add_attempt("task-1", &attempt("attempt-1", 1, AttemptState::Pending))
        .unwrap();
    store
        .add_attempt(
            "task-2",
            &Attempt {
                task_id: "task-2".into(),
                ..attempt("attempt-1", 1, AttemptState::Pending)
            },
        )
        .unwrap();
    let first = store
        .ensure_attempt_correlation_id("task-1", "attempt-1")
        .unwrap();
    let other = store
        .ensure_attempt_correlation_id("task-2", "attempt-1")
        .unwrap();
    let ids = store
        .correlation_ids_by_attempt(&["task-1".to_owned(), "task-2".to_owned()])
        .unwrap();
    assert_ne!(first, other);
    assert_eq!(ids["task-1"]["attempt-1"], first);
    assert_eq!(ids["task-2"]["attempt-1"], other);
}
