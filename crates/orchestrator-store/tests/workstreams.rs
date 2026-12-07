use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{TaskEvent, TaskState};
use orchestrator_core::workstream::{
    AcceptanceGate, GateState, Objective, Workstream, WorkstreamRuleError, WorkstreamState,
    MAX_REPOSITORIES,
};
use orchestrator_store::{RepositoryBackfillReport, SqliteStore, Store, WorkstreamStoreError};
use serde_json::json;

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

fn gate(id: &str) -> AcceptanceGate {
    AcceptanceGate {
        id: id.into(),
        description: format!("gate {id}"),
        state: GateState::Pending,
        evidence_task_id: None,
    }
}

fn contract(id: &str, project: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: project.into(),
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

fn new_store() -> (tempfile::TempDir, SqliteStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    for id in ["p1", "p2"] {
        store
            .register_project(&Project {
                id: id.into(),
                root_path: format!("/work/{id}"),
                settings: json!({}),
            })
            .unwrap();
    }
    store
        .create(
            &contract("t1", "p1"),
            &assignment_for(&contract("t1", "p1")),
        )
        .unwrap();
    store
        .create(
            &contract("t2", "p2"),
            &assignment_for(&contract("t2", "p2")),
        )
        .unwrap();
    (directory, store)
}

fn seeded() -> (tempfile::TempDir, SqliteStore) {
    let (directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
        .unwrap();
    store
        .add_objective(
            &Objective::new("o1", "w1", "Outcome", "", vec![gate("g1")]).unwrap(),
            "user",
        )
        .unwrap();
    (directory, store)
}

#[test]
fn create_get_and_list_round_trip_in_creation_order() {
    let (_directory, store) = new_store();
    for id in ["wb", "wa"] {
        store
            .create_workstream(
                &Workstream::new(id, format!("Title {id}"), "s").unwrap(),
                "user",
            )
            .unwrap();
    }
    let got = store.get_workstream("wa").unwrap();
    assert_eq!(got.title, "Title wa");
    assert_eq!(got.revision, 1);
    let ids: Vec<_> = store
        .list_workstreams(None)
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!(ids, ["wb", "wa"]);
    assert!(store
        .list_workstreams(Some(WorkstreamState::Archived))
        .unwrap()
        .is_empty());
}

fn listed_ids(store: &SqliteStore) -> Vec<String> {
    store
        .list_workstreams(None)
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect()
}

#[test]
fn prioritize_moves_a_workstream_to_the_top_and_new_ones_go_last() {
    let (_directory, store) = new_store();
    for id in ["wa", "wb", "wc"] {
        store
            .create_workstream(&Workstream::new(id, id, "").unwrap(), "user")
            .unwrap();
    }
    let moved = store.prioritize_workstream("wc").unwrap();
    assert_eq!((moved.id.as_str(), moved.revision), ("wc", 1));
    assert_eq!(listed_ids(&store), ["wc", "wa", "wb"]);

    // Already on top: nothing changes, so a retry is harmless.
    store.prioritize_workstream("wc").unwrap();
    assert_eq!(listed_ids(&store), ["wc", "wa", "wb"]);

    store
        .create_workstream(&Workstream::new("wd", "wd", "").unwrap(), "user")
        .unwrap();
    store.prioritize_workstream("wb").unwrap();
    assert_eq!(listed_ids(&store), ["wb", "wc", "wa", "wd"]);
    // Priority is list order, not workstream content: no revision is written.
    assert_eq!(store.get_workstream("wb").unwrap().revision, 1);
    assert_eq!(
        store
            .workstream_revisions("workstream", "wb")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn prioritize_refuses_archived_and_missing_workstreams() {
    let (_directory, store) = seeded();
    store
        .create_workstream(&Workstream::new("w2", "Second", "").unwrap(), "user")
        .unwrap();
    store
        .update_workstream("w2", 1, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap();
    assert!(matches!(
        store.prioritize_workstream("w2"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::WorkstreamArchived
        ))
    ));
    assert!(matches!(
        store.prioritize_workstream("nope"),
        Err(WorkstreamStoreError::NotFound {
            entity: "workstream",
            ..
        })
    ));
    assert_eq!(listed_ids(&store), ["w1", "w2"]);
}

#[test]
fn duplicate_and_missing_workstreams_are_typed_errors() {
    let (_directory, store) = seeded();
    assert!(matches!(
        store.create_workstream(&Workstream::new("w1", "Again", "").unwrap(), "user"),
        Err(WorkstreamStoreError::AlreadyExists {
            entity: "workstream",
            ..
        })
    ));
    assert!(matches!(
        store.get_workstream("nope"),
        Err(WorkstreamStoreError::NotFound {
            entity: "workstream",
            ..
        })
    ));
    assert!(matches!(
        store.add_objective(
            &Objective::new("o9", "nope", "t", "", vec![]).unwrap(),
            "user"
        ),
        Err(WorkstreamStoreError::NotFound {
            entity: "workstream",
            ..
        })
    ));
}

#[test]
fn update_rejects_stale_revision_and_writes_nothing() {
    let (_directory, store) = seeded();
    let updated = store
        .update_workstream("w1", 1, Some("Renamed"), None, None, "user")
        .unwrap();
    assert_eq!(updated.revision, 2);
    let stale = store.update_workstream("w1", 1, Some("Lost update"), None, None, "user");
    assert!(matches!(
        stale,
        Err(WorkstreamStoreError::Stale {
            expected: 1,
            actual: 2,
            ..
        })
    ));
    let stored = store.get_workstream("w1").unwrap();
    assert_eq!((stored.title.as_str(), stored.revision), ("Renamed", 2));
    assert_eq!(
        store
            .workstream_revisions("workstream", "w1")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn rule_violations_are_rejected_without_a_revision() {
    let (_directory, store) = seeded();
    assert!(matches!(
        store.update_workstream("w1", 1, Some("  "), None, None, "user"),
        Err(WorkstreamStoreError::Rule(WorkstreamRuleError::EmptyField(
            "title"
        )))
    ));
    assert!(matches!(
        store.update_workstream("w1", 1, None, None, Some(WorkstreamState::Active), "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::IllegalWorkstreamTransition { .. }
        ))
    ));
    assert_eq!(store.get_workstream("w1").unwrap().revision, 1);
}

#[test]
fn archived_workstream_is_terminal_and_refuses_new_work() {
    let (_directory, store) = seeded();
    store
        .update_workstream("w1", 1, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap();
    for result in [
        store
            .update_workstream("w1", 2, Some("x"), None, None, "user")
            .map(drop),
        store
            .add_objective(
                &Objective::new("o2", "w1", "t", "", vec![]).unwrap(),
                "user",
            )
            .map(drop),
        store
            .revise_objective("o1", 1, Some("x"), None, &[], "user")
            .map(drop),
        store.link_task("w1", "t1", None).map(drop),
    ] {
        assert!(matches!(
            result,
            Err(WorkstreamStoreError::Rule(
                WorkstreamRuleError::WorkstreamArchived
            ))
        ));
    }
}

#[test]
fn objectives_revise_append_only_with_stale_rejection() {
    let (_directory, store) = seeded();
    let revised = store
        .revise_objective("o1", 1, Some("Better"), Some("why"), &[gate("g2")], "user")
        .unwrap();
    assert_eq!(revised.revision, 2);
    assert_eq!(
        revised
            .gates
            .iter()
            .map(|g| g.id.as_str())
            .collect::<Vec<_>>(),
        ["g1", "g2"]
    );
    assert!(matches!(
        store.revise_objective("o1", 1, Some("Stale"), None, &[], "user"),
        Err(WorkstreamStoreError::Stale {
            entity: "objective",
            expected: 1,
            actual: 2,
            ..
        })
    ));
    assert!(matches!(
        store.revise_objective("o1", 2, None, None, &[gate("g1")], "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::DuplicateGateId(_)
        ))
    ));
    assert_eq!(store.get_objective("o1").unwrap(), revised);
    assert_eq!(store.list_objectives("w1").unwrap(), vec![revised]);
}

#[test]
fn gate_state_requires_a_task_linked_to_the_same_workstream() {
    let (_directory, store) = seeded();
    store
        .create_workstream(&Workstream::new("w2", "Other", "").unwrap(), "user")
        .unwrap();
    assert!(matches!(
        store.set_gate_state("o1", 1, "g1", GateState::Verified, Some("t1"), "user"),
        Err(WorkstreamStoreError::EvidenceNotLinked { .. })
    ));
    store.link_task("w2", "t1", None).unwrap();
    assert!(matches!(
        store.set_gate_state("o1", 1, "g1", GateState::Verified, Some("t1"), "user"),
        Err(WorkstreamStoreError::EvidenceNotLinked { .. })
    ));
    store.unlink_task("w2", "t1").unwrap();
    store.link_task("w1", "t1", Some("o1")).unwrap();
    let verified = store
        .set_gate_state("o1", 1, "g1", GateState::Verified, Some("t1"), "user")
        .unwrap();
    assert_eq!(verified.revision, 2);
    assert_eq!(verified.gates[0].state, GateState::Verified);
    assert!(matches!(
        store.set_gate_state("o1", 1, "g1", GateState::Pending, None, "user"),
        Err(WorkstreamStoreError::Stale { .. })
    ));
    assert!(matches!(
        store.unlink_task("w1", "t1"),
        Err(WorkstreamStoreError::TaskIsGateEvidence { .. })
    ));
    store
        .set_gate_state("o1", 2, "g1", GateState::Pending, None, "user")
        .unwrap();
    assert!(store.unlink_task("w1", "t1").unwrap());
}

#[test]
fn linking_derives_projects_and_leaves_the_task_untouched() {
    let (_directory, store) = seeded();
    let before = store.get("t1").unwrap();
    let link = store.link_task("w1", "t1", Some("o1")).unwrap();
    assert_eq!(link.project_id, "p1");
    store.link_task("w1", "t2", None).unwrap();
    assert_eq!(store.get("t1").unwrap(), before);
    let projects: Vec<_> = store
        .list_workstream_tasks("w1")
        .unwrap()
        .into_iter()
        .map(|task| (task.task_id, task.project_id))
        .collect();
    assert_eq!(
        projects,
        [
            ("t1".to_owned(), "p1".to_owned()),
            ("t2".to_owned(), "p2".to_owned())
        ]
    );
    assert_eq!(store.get_workstream("w1").unwrap().revision, 1);
    assert_eq!(
        store
            .workstream_task_link("t1")
            .unwrap()
            .unwrap()
            .objective_id
            .as_deref(),
        Some("o1")
    );
    assert_eq!(store.workstream_task_link("none").unwrap(), None);
}

#[test]
fn link_is_idempotent_exclusive_and_validated() {
    let (_directory, store) = seeded();
    store
        .create_workstream(&Workstream::new("w2", "Other", "").unwrap(), "user")
        .unwrap();
    store
        .add_objective(
            &Objective::new("o2", "w2", "t", "", vec![]).unwrap(),
            "user",
        )
        .unwrap();
    let first = store.link_task("w1", "t1", None).unwrap();
    assert_eq!(store.link_task("w1", "t1", None).unwrap(), first);
    for (workstream, objective) in [("w2", None), ("w1", Some("o1"))] {
        assert!(matches!(
            store.link_task(workstream, "t1", objective),
            Err(WorkstreamStoreError::TaskAlreadyLinked { .. })
        ));
    }
    assert!(matches!(
        store.link_task("w1", "t2", Some("o2")),
        Err(WorkstreamStoreError::ObjectiveMismatch { .. })
    ));
    assert!(matches!(
        store.link_task("w1", "t2", Some("missing")),
        Err(WorkstreamStoreError::NotFound {
            entity: "objective",
            ..
        })
    ));
    assert!(matches!(
        store.link_task("w1", "missing", None),
        Err(WorkstreamStoreError::NotFound { entity: "task", .. })
    ));
    assert!(store.unlink_task("w1", "t1").unwrap());
    assert!(!store.unlink_task("w1", "t1").unwrap());
    assert!(!store.unlink_task("w2", "t2").unwrap());
    assert_eq!(
        store.link_task("w2", "t1", None).unwrap().workstream_id,
        "w2"
    );
}

#[test]
fn every_accepted_change_appends_an_immutable_revision() {
    let (_directory, store) = seeded();
    store
        .revise_objective("o1", 1, Some("Better"), None, &[], "alice")
        .unwrap();
    let history = store.workstream_revisions("objective", "o1").unwrap();
    assert_eq!(
        history
            .iter()
            .map(|r| (r.revision, r.actor.as_str()))
            .collect::<Vec<_>>(),
        [(1, "user"), (2, "alice")]
    );
    assert_eq!(history[1].snapshot["title"], "Better");
    assert_eq!(history[0].snapshot["title"], "Outcome");
}

#[test]
fn state_survives_reopening_the_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    {
        let store = SqliteStore::new(&path).unwrap();
        store
            .register_project(&Project {
                id: "p1".into(),
                root_path: "/work/p1".into(),
                settings: json!({}),
            })
            .unwrap();
        store
            .create(
                &contract("t1", "p1"),
                &assignment_for(&contract("t1", "p1")),
            )
            .unwrap();
        store
            .create_workstream(&Workstream::new("w1", "Initiative", "s").unwrap(), "user")
            .unwrap();
        store
            .add_objective(
                &Objective::new("o1", "w1", "O", "", vec![gate("g1")]).unwrap(),
                "user",
            )
            .unwrap();
        store.link_task("w1", "t1", Some("o1")).unwrap();
    }
    let store = SqliteStore::new(&path).unwrap();
    assert_eq!(store.get_workstream("w1").unwrap().summary, "s");
    assert_eq!(
        store.list_objectives("w1").unwrap()[0].gates,
        vec![gate("g1")]
    );
    assert_eq!(store.list_workstream_tasks("w1").unwrap().len(), 1);
}

#[test]
fn concurrent_writers_cannot_both_win_the_same_revision() {
    let (directory, store) = seeded();
    let path = directory.path().join("store.sqlite");
    let other = SqliteStore::new(&path).unwrap();
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = [&store, &other]
            .into_iter()
            .enumerate()
            .map(|(index, handle)| {
                scope.spawn(move || {
                    handle.update_workstream(
                        "w1",
                        1,
                        Some(&format!("writer {index}")),
                        None,
                        None,
                        "user",
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert!(results
        .iter()
        .any(|r| matches!(r, Err(WorkstreamStoreError::Stale { .. }))));
    assert_eq!(store.get_workstream("w1").unwrap().revision, 2);
}

#[test]
fn workstream_task_overview_lists_open_tasks_first_then_newest_with_terminal_ones() {
    let (_directory, store) = seeded();
    for id in ["t3", "t4"] {
        store
            .create(&contract(id, "p1"), &assignment_for(&contract(id, "p1")))
            .unwrap();
    }
    store.link_task("w1", "t1", None).unwrap();
    store.link_task("w1", "t3", None).unwrap();
    store.link_task("w1", "t4", None).unwrap();
    // t2 stays unlinked. t3 finishes as cancelled: it must still show, after the open tasks.
    store.transition("t3", TaskEvent::CancelRequested).unwrap();

    let overview = store.workstream_task_overview("w1", 3).unwrap();
    assert_eq!(
        overview.counts,
        vec![(TaskState::Created, 2), (TaskState::Cancelled, 1)]
    );
    let ids: Vec<&str> = overview.newest.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["t4", "t1", "t3"]);
    assert_eq!(overview.newest[2].state, TaskState::Cancelled);
    assert!(overview
        .newest
        .iter()
        .all(|t| t.workstream_id.as_deref() == Some("w1")));
    assert_eq!(overview.newest[0].objective, "work for t4");

    let empty = store.workstream_task_overview("w-missing", 5).unwrap();
    assert!(empty.counts.is_empty() && empty.newest.is_empty());
}

#[test]
fn a_short_task_overview_lists_the_open_tasks_before_twelve_finished_ones() {
    let (_directory, store) = seeded();
    for index in 0..12 {
        let id = format!("done-{index}");
        store
            .create(&contract(&id, "p1"), &assignment_for(&contract(&id, "p1")))
            .unwrap();
        store.link_task("w1", &id, None).unwrap();
        store.transition(&id, TaskEvent::CancelRequested).unwrap();
    }
    for index in 0..3 {
        let id = format!("open-{index}");
        store
            .create(&contract(&id, "p1"), &assignment_for(&contract(&id, "p1")))
            .unwrap();
        store.link_task("w1", &id, None).unwrap();
    }

    let overview = store.workstream_task_overview("w1", 10).unwrap();
    let ids: Vec<&str> = overview.newest.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids.len(), 10);
    assert_eq!(ids[..3].to_vec(), ["open-2", "open-1", "open-0"]);
    assert!(overview.newest[3..]
        .iter()
        .all(|t| t.state == TaskState::Cancelled));
}

fn register(store: &SqliteStore, id: &str) {
    store
        .register_project(&Project {
            id: id.into(),
            root_path: format!("/work/{id}"),
            settings: json!({}),
        })
        .unwrap();
}

fn declared(store: &SqliteStore, id: &str) -> Vec<String> {
    store.get_workstream(id).unwrap().repositories
}

#[test]
fn create_with_repositories_stores_them_sorted_and_snapshots_the_list() {
    let (_directory, store) = new_store();
    let workstream = Workstream::new("w1", "Initiative", "")
        .unwrap()
        .with_repositories(vec!["p2".into(), "p1".into()])
        .unwrap();
    let created = store.create_workstream(&workstream, "user").unwrap();
    assert_eq!(
        (created.revision, created.repositories),
        (1, vec!["p1".to_owned(), "p2".to_owned()])
    );
    assert_eq!(declared(&store, "w1"), ["p1", "p2"]);
    let history = store.workstream_revisions("workstream", "w1").unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].snapshot["repositories"], json!(["p1", "p2"]));
}

#[test]
fn list_gives_each_workstream_only_its_own_repositories() {
    let (_directory, store) = new_store();
    for (id, repositories) in [("wa", vec!["p2"]), ("wb", vec![]), ("wc", vec!["p1", "p2"])] {
        let workstream = Workstream::new(id, id, "")
            .unwrap()
            .with_repositories(repositories.into_iter().map(str::to_owned).collect())
            .unwrap();
        store.create_workstream(&workstream, "user").unwrap();
    }
    let listed: Vec<(String, Vec<String>)> = store
        .list_workstreams(None)
        .unwrap()
        .into_iter()
        .map(|w| (w.id, w.repositories))
        .collect();
    assert_eq!(
        listed,
        [
            ("wa".to_owned(), vec!["p2".to_owned()]),
            ("wb".to_owned(), vec![]),
            ("wc".to_owned(), vec!["p1".to_owned(), "p2".to_owned()]),
        ]
    );
}

#[test]
fn create_refuses_an_unknown_or_removed_project_and_creates_nothing() {
    let (_directory, store) = new_store();
    register(&store, "p3");
    store.archive_project("p3").unwrap();
    for bad in ["nope", "p3"] {
        let workstream = Workstream::new("w1", "Initiative", "")
            .unwrap()
            .with_repositories(vec!["p1".into(), bad.into()])
            .unwrap();
        assert!(matches!(
            store.create_workstream(&workstream, "user"),
            Err(WorkstreamStoreError::NotFound {
                entity: "project",
                ..
            })
        ));
        assert!(matches!(
            store.get_workstream("w1"),
            Err(WorkstreamStoreError::NotFound {
                entity: "workstream",
                ..
            })
        ));
    }
    assert!(store
        .workstream_revisions("workstream", "w1")
        .unwrap()
        .is_empty());
}

#[test]
fn each_repository_change_bumps_the_revision_and_snapshots_the_sorted_list() {
    let (_directory, store) = seeded();
    let added = store
        .add_workstream_repository("w1", 1, "p2", "user")
        .unwrap();
    assert_eq!(
        (added.revision, added.repositories),
        (2, vec!["p2".to_owned()])
    );
    store
        .add_workstream_repository("w1", 2, "p1", "alice")
        .unwrap();
    let removed = store
        .remove_workstream_repository("w1", 3, "p2", "bob")
        .unwrap();
    assert_eq!(
        (removed.revision, removed.repositories),
        (4, vec!["p1".to_owned()])
    );
    assert_eq!(declared(&store, "w1"), ["p1"]);

    let history = store.workstream_revisions("workstream", "w1").unwrap();
    assert_eq!(
        history
            .iter()
            .map(|r| (
                r.revision,
                r.actor.as_str(),
                r.snapshot["repositories"].clone()
            ))
            .collect::<Vec<_>>(),
        [
            (1, "user", json!([])),
            (2, "user", json!(["p2"])),
            (3, "alice", json!(["p1", "p2"])),
            (4, "bob", json!(["p1"])),
        ]
    );
}

#[test]
fn a_stale_repository_change_is_refused_and_writes_nothing() {
    let (_directory, store) = seeded();
    store
        .add_workstream_repository("w1", 1, "p1", "user")
        .unwrap();
    for stale in [
        store.add_workstream_repository("w1", 1, "p2", "user"),
        store.remove_workstream_repository("w1", 1, "p1", "user"),
    ] {
        assert!(matches!(
            stale,
            Err(WorkstreamStoreError::Stale {
                expected: 1,
                actual: 2,
                ..
            })
        ));
    }
    assert_eq!(declared(&store, "w1"), ["p1"]);
    assert_eq!(store.get_workstream("w1").unwrap().revision, 2);
    assert_eq!(
        store
            .workstream_revisions("workstream", "w1")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn repeat_add_and_missing_remove_are_refused_without_a_revision_bump() {
    let (_directory, store) = seeded();
    store
        .add_workstream_repository("w1", 1, "p1", "user")
        .unwrap();
    assert!(matches!(
        store.add_workstream_repository("w1", 2, "p1", "user"),
        Err(WorkstreamStoreError::Rule(WorkstreamRuleError::RepositoryAlreadyDeclared(id))) if id == "p1"
    ));
    assert!(matches!(
        store.remove_workstream_repository("w1", 2, "p2", "user"),
        Err(WorkstreamStoreError::Rule(WorkstreamRuleError::RepositoryNotDeclared(id))) if id == "p2"
    ));
    assert_eq!(store.get_workstream("w1").unwrap().revision, 2);
    assert_eq!(
        store
            .workstream_revisions("workstream", "w1")
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn an_unknown_project_is_refused_on_add_and_writes_nothing() {
    let (_directory, store) = seeded();
    assert!(matches!(
        store.add_workstream_repository("w1", 1, "nope", "user"),
        Err(WorkstreamStoreError::NotFound {
            entity: "project",
            ..
        })
    ));
    assert!(matches!(
        store.add_workstream_repository("missing", 1, "p1", "user"),
        Err(WorkstreamStoreError::NotFound {
            entity: "workstream",
            ..
        })
    ));
    assert!(declared(&store, "w1").is_empty());
    assert_eq!(store.get_workstream("w1").unwrap().revision, 1);
}

#[test]
fn an_archived_workstream_refuses_repository_changes() {
    let (_directory, store) = seeded();
    store
        .add_workstream_repository("w1", 1, "p1", "user")
        .unwrap();
    store
        .update_workstream("w1", 2, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap();
    assert!(matches!(
        store.add_workstream_repository("w1", 3, "p2", "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::WorkstreamArchived
        ))
    ));
    assert!(matches!(
        store.remove_workstream_repository("w1", 3, "p1", "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::WorkstreamArchived
        ))
    ));
    assert_eq!(declared(&store, "w1"), ["p1"]);
    assert_eq!(store.get_workstream("w1").unwrap().revision, 3);
}

#[test]
fn the_repository_list_stops_at_the_cap_without_a_revision_bump() {
    let (_directory, store) = seeded();
    let ids: Vec<String> = (0..=MAX_REPOSITORIES)
        .map(|i| format!("cap-{i:02}"))
        .collect();
    for id in &ids {
        register(&store, id);
    }
    for (index, id) in ids[..MAX_REPOSITORIES].iter().enumerate() {
        let revision = i64::try_from(index).unwrap() + 1;
        store
            .add_workstream_repository("w1", revision, id, "user")
            .unwrap();
    }
    let at_cap = i64::try_from(MAX_REPOSITORIES).unwrap() + 1;
    assert!(matches!(
        store.add_workstream_repository("w1", at_cap, &ids[MAX_REPOSITORIES], "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::TooManyRepositories {
                max: MAX_REPOSITORIES
            }
        ))
    ));
    assert_eq!(declared(&store, "w1").len(), MAX_REPOSITORIES);
    assert_eq!(store.get_workstream("w1").unwrap().revision, at_cap);
}

#[test]
fn removing_a_registered_project_keeps_its_declaration_and_it_can_still_be_undeclared() {
    let (_directory, store) = seeded();
    register(&store, "p3");
    store
        .add_workstream_repository("w1", 1, "p3", "user")
        .unwrap();
    assert!(store.archive_project("p3").unwrap());
    assert_eq!(declared(&store, "w1"), ["p3"]);
    assert_eq!(
        store.list_workstreams(None).unwrap()[0].repositories,
        ["p3"]
    );
    assert!(matches!(
        store.add_workstream_repository("w1", 2, "p3", "user"),
        Err(WorkstreamStoreError::Rule(
            WorkstreamRuleError::RepositoryAlreadyDeclared(_)
        ))
    ));
    store
        .remove_workstream_repository("w1", 2, "p3", "user")
        .unwrap();
    assert!(declared(&store, "w1").is_empty());
    assert!(matches!(
        store.add_workstream_repository("w1", 3, "p3", "user"),
        Err(WorkstreamStoreError::NotFound {
            entity: "project",
            ..
        })
    ));
}

#[test]
fn touched_projects_are_each_workstreams_distinct_live_linked_projects_sorted() {
    let (_directory, store) = new_store();
    register(&store, "p3");
    for (id, project) in [
        ("t3", "p2"),
        ("t4", "p1"),
        ("t5", "p1"),
        ("t6", "p3"),
        ("t7", "p3"),
    ] {
        store
            .create(
                &contract(id, project),
                &assignment_for(&contract(id, project)),
            )
            .unwrap();
    }
    for id in ["w1", "w2"] {
        store
            .create_workstream(&Workstream::new(id, id, "").unwrap(), "user")
            .unwrap();
    }
    store.link_task("w1", "t3", None).unwrap();
    store.link_task("w1", "t4", None).unwrap();
    store.link_task("w1", "t5", None).unwrap();
    store.link_task("w1", "t6", None).unwrap();
    store.link_task("w2", "t7", None).unwrap();
    store.link_task("w2", "t2", None).unwrap();
    // t6 is the only w1 task in p3, so archiving it leaves p3 out of w1 while w2 keeps it.
    store.transition("t6", TaskEvent::CancelRequested).unwrap();
    store.archive_tasks(&["t6".to_owned()]).unwrap();

    let touched = store.workstream_touched_projects(None).unwrap();
    assert_eq!(touched.len(), 2, "{touched:?}");
    assert_eq!(touched["w1"], ["p1", "p2"]);
    assert_eq!(touched["w2"], ["p2", "p3"]);
    let only_w1 = store.workstream_touched_projects(Some("w1")).unwrap();
    assert_eq!(only_w1.len(), 1, "{only_w1:?}");
    assert_eq!(only_w1["w1"], ["p1", "p2"]);
    assert!(store
        .workstream_touched_projects(Some("w-missing"))
        .unwrap()
        .is_empty());
}

#[test]
fn backfill_declares_each_linked_repository_once_with_a_revision_and_snapshot_per_declaration() {
    let (_directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
        .unwrap();
    store.link_task("w1", "t2", None).unwrap();
    store.link_task("w1", "t1", None).unwrap();

    let report = store.backfill_workstream_repositories("migration").unwrap();

    assert_eq!(
        report,
        RepositoryBackfillReport {
            workstreams: 1,
            repositories: 2,
        }
    );
    assert_eq!(declared(&store, "w1"), ["p1", "p2"]);
    let history = store.workstream_revisions("workstream", "w1").unwrap();
    let actors: Vec<(i64, &str)> = history
        .iter()
        .map(|row| (row.revision, row.actor.as_str()))
        .collect();
    assert_eq!(actors, [(1, "user"), (2, "migration"), (3, "migration")]);
    assert_eq!(history[1].snapshot["repositories"], json!(["p1"]));
    assert_eq!(history[2].snapshot["repositories"], json!(["p1", "p2"]));
}

#[test]
fn a_second_backfill_changes_nothing() {
    let (_directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
        .unwrap();
    store.link_task("w1", "t1", None).unwrap();
    store.link_task("w1", "t2", None).unwrap();
    store.backfill_workstream_repositories("migration").unwrap();

    let again = store.backfill_workstream_repositories("migration").unwrap();

    assert_eq!(again, RepositoryBackfillReport::default());
    assert_eq!(store.get_workstream("w1").unwrap().revision, 3);
    assert_eq!(
        store
            .workstream_revisions("workstream", "w1")
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn a_repository_removed_after_the_backfill_is_not_declared_again() {
    let (_directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
        .unwrap();
    store.link_task("w1", "t1", None).unwrap();
    store.link_task("w1", "t2", None).unwrap();
    store.backfill_workstream_repositories("migration").unwrap();
    store
        .remove_workstream_repository("w1", 3, "p2", "user")
        .unwrap();

    let again = store.backfill_workstream_repositories("migration").unwrap();

    assert_eq!(again, RepositoryBackfillReport::default());
    assert_eq!(declared(&store, "w1"), ["p1"]);
}

#[test]
fn archived_workstreams_and_links_to_removed_projects_are_left_alone() {
    let (_directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w2", "Old", "").unwrap(), "user")
        .unwrap();
    store.link_task("w2", "t2", None).unwrap();
    store
        .update_workstream("w2", 1, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap();
    register(&store, "p3");
    let removed = contract("t3", "p3");
    store.create(&removed, &assignment_for(&removed)).unwrap();
    store
        .create_workstream(&Workstream::new("w3", "Removed", "").unwrap(), "user")
        .unwrap();
    store.link_task("w3", "t3", None).unwrap();
    store.transition("t3", TaskEvent::CancelRequested).unwrap();
    store.archive_project("p3").unwrap();

    let report = store.backfill_workstream_repositories("migration").unwrap();

    assert_eq!(report, RepositoryBackfillReport::default());
    assert!(declared(&store, "w2").is_empty());
    assert_eq!(store.get_workstream("w2").unwrap().revision, 2);
    assert!(declared(&store, "w3").is_empty());
    assert_eq!(store.get_workstream("w3").unwrap().revision, 1);
}

#[test]
fn the_backfill_stops_declaring_at_the_cap_and_still_completes() {
    let (_directory, store) = new_store();
    store
        .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
        .unwrap();
    for index in 0..=MAX_REPOSITORIES {
        let project = format!("q{index:02}");
        register(&store, &project);
        let task = format!("task-{index:02}");
        let task_contract = contract(&task, &project);
        store
            .create(&task_contract, &assignment_for(&task_contract))
            .unwrap();
        store.link_task("w1", &task, None).unwrap();
    }

    let report = store.backfill_workstream_repositories("migration").unwrap();

    assert_eq!(
        report,
        RepositoryBackfillReport {
            workstreams: 1,
            repositories: MAX_REPOSITORIES,
        }
    );
    let declared_now = declared(&store, "w1");
    assert_eq!(declared_now.len(), MAX_REPOSITORIES);
    assert_eq!(declared_now[0], "q00");
    assert_eq!(declared_now.last().map(String::as_str), Some("q49"));
}
