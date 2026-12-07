//! Sub-workstreams, step I1 (migration 0137): the parent link, the depth and breadth caps, the
//! repository subset, the archive and suspension rules, the cap-hit record, and `transfer_work`.
//!
//! The store's public API does the writes. A raw second connection tries the writes the
//! database itself must refuse, as another process would.

use std::path::{Path, PathBuf};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent, TaskState};
use orchestrator_core::workstream::{
    AcceptanceGate, CapKind, GateState, Objective, Workstream, WorkstreamRuleError,
    WorkstreamState, MAX_CHILD_WORKSTREAMS,
};
use orchestrator_store::{
    CapHitCounts, CoordinatorError, CoordinatorTarget, SqliteStore, Store, TransferOutcome,
    TransferRefusal, WorkstreamCapHit, WorkstreamStoreError,
};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const GLOBAL: &str = "conversation:global";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn try_sql(path: &Path, sql: &str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        // Test-only helper: every statement passed in is a literal written in this file.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await?;
        Ok::<(), sqlx::Error>(())
    })
}

fn refused_with(result: Result<(), sqlx::Error>, message: &str) {
    let error = result.expect_err("the database must refuse this write");
    assert!(
        error.to_string().contains(message),
        "expected {message:?}, got {error}"
    );
}

struct Fixture {
    _directory: tempfile::TempDir,
    path: PathBuf,
    store: SqliteStore,
}

/// A store with the registered projects p1, p2 and p3.
fn fixture() -> Fixture {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    for id in ["p1", "p2", "p3"] {
        store
            .register_project(&Project {
                id: id.into(),
                root_path: format!("/work/{id}"),
                settings: json!({}),
            })
            .unwrap();
    }
    Fixture {
        _directory: directory,
        path,
        store,
    }
}

fn top(store: &SqliteStore, id: &str, repositories: &[&str]) -> Workstream {
    store
        .create_workstream(
            &Workstream::new(id, format!("Title {id}"), "")
                .unwrap()
                .with_repositories(repositories.iter().map(|r| (*r).to_owned()).collect())
                .unwrap(),
            "user",
        )
        .unwrap()
}

fn try_child(
    store: &SqliteStore,
    id: &str,
    parent: &str,
    repositories: &[&str],
) -> Result<Workstream, WorkstreamStoreError> {
    store.create_workstream(
        &Workstream::new(id, format!("Title {id}"), "")
            .unwrap()
            .with_parent(parent)
            .unwrap()
            .with_repositories(repositories.iter().map(|r| (*r).to_owned()).collect())
            .unwrap(),
        "user",
    )
}

fn child(store: &SqliteStore, id: &str, parent: &str, repositories: &[&str]) -> Workstream {
    try_child(store, id, parent, repositories).unwrap()
}

fn rule(error: WorkstreamStoreError) -> WorkstreamRuleError {
    match error {
        WorkstreamStoreError::Rule(rule) => rule,
        other => panic!("expected a rule refusal, got {other}"),
    }
}

fn state_of(store: &SqliteStore, id: &str, state: WorkstreamState) {
    let current = store.get_workstream(id).unwrap();
    store
        .update_workstream(id, current.revision, None, None, Some(state), "user")
        .unwrap();
}

fn assignment_for(contract: &TaskContract) -> TaskAssignment {
    TaskAssignment::provisional(
        AssignmentProfile::Standard,
        contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment")
}

/// A `Created` task of `project`.
fn task(store: &SqliteStore, id: &str, project: &str) {
    let contract = TaskContract {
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
    };
    store.create(&contract, &assignment_for(&contract)).unwrap();
}

fn queued_task(store: &SqliteStore, id: &str, project: &str) {
    task(store, id, project);
    store.transition(id, TaskEvent::Admit).unwrap();
}

fn objective(store: &SqliteStore, id: &str, workstream: &str) -> Objective {
    store
        .add_objective(
            &Objective::new(
                id,
                workstream,
                format!("Outcome {id}"),
                "",
                vec![AcceptanceGate {
                    id: "g1".into(),
                    description: "it works".into(),
                    state: GateState::Pending,
                    evidence_task_id: None,
                }],
            )
            .unwrap(),
            "user",
        )
        .unwrap()
}

fn cap_hits(store: &SqliteStore, workstream: &str) -> CapHitCounts {
    store.workstream_cap_hit_counts(workstream).unwrap()
}

#[test]
fn a_child_hangs_under_a_top_level_workstream_and_a_grandchild_hits_the_depth_cap() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    let created = child(&f.store, "c1", "w1", &[]);
    assert_eq!(created.parent_id.as_deref(), Some("w1"));
    assert_eq!(
        f.store.get_workstream("c1").unwrap().parent_id.as_deref(),
        Some("w1")
    );
    let listed: Vec<_> = f
        .store
        .list_workstreams(None)
        .unwrap()
        .into_iter()
        .map(|w| (w.id, w.parent_id))
        .collect();
    assert_eq!(
        listed,
        vec![
            ("w1".to_owned(), None),
            ("c1".to_owned(), Some("w1".to_owned()))
        ]
    );
    let children = f.store.list_child_workstreams("w1").unwrap();
    assert_eq!(
        children.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["c1"]
    );
    assert!(f.store.list_child_workstreams("c1").unwrap().is_empty());

    let refused = rule(try_child(&f.store, "g1", "c1", &[]).unwrap_err());
    assert_eq!(
        refused,
        WorkstreamRuleError::DepthCapReached {
            attempted: 4,
            max: 3
        }
    );
    assert_eq!(refused.code(), Some("depth_cap_reached"));
    assert!(matches!(
        f.store.get_workstream("g1"),
        Err(WorkstreamStoreError::NotFound { .. })
    ));
    let hits = cap_hits(&f.store, "c1");
    assert_eq!((hits.depth, hits.breadth), (1, 0));
    assert!(hits.last_hit_at_ms.is_some_and(|at| at > 0));
    assert_eq!(cap_hits(&f.store, "w1"), CapHitCounts::default());
}

#[test]
fn a_ninth_active_child_hits_the_breadth_cap_and_archiving_one_frees_a_slot() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    for index in 1..=MAX_CHILD_WORKSTREAMS {
        child(&f.store, &format!("c{index}"), "w1", &[]);
    }
    let refused = rule(try_child(&f.store, "c9", "w1", &[]).unwrap_err());
    assert_eq!(
        refused,
        WorkstreamRuleError::ChildCapReached {
            observed: 8,
            max: 8
        }
    );
    assert_eq!(refused.code(), Some("breadth_cap_reached"));
    assert!(matches!(
        f.store.get_workstream("c9"),
        Err(WorkstreamStoreError::NotFound { .. })
    ));
    assert_eq!(cap_hits(&f.store, "w1").breadth, 1);

    state_of(&f.store, "c1", WorkstreamState::Archived);
    child(&f.store, "c9", "w1", &[]);
    assert_eq!(f.store.list_child_workstreams("w1").unwrap().len(), 9);
    let refused_again = try_child(&f.store, "c10", "w1", &[]).unwrap_err();
    assert!(matches!(
        rule(refused_again),
        WorkstreamRuleError::ChildCapReached { .. }
    ));
    assert_eq!(cap_hits(&f.store, "w1").breadth, 2);
}

#[test]
fn a_suspended_child_still_takes_a_slot() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    for index in 1..=MAX_CHILD_WORKSTREAMS {
        child(&f.store, &format!("c{index}"), "w1", &[]);
    }
    state_of(&f.store, "c1", WorkstreamState::Suspended);
    assert!(try_child(&f.store, "c9", "w1", &[]).is_err());
}

#[test]
fn the_parent_must_exist_and_be_unarchived_and_not_be_the_workstream_itself() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    let missing = rule(try_child(&f.store, "c1", "nope", &[]).unwrap_err());
    assert_eq!(
        missing,
        WorkstreamRuleError::ParentUnavailable("nope".into())
    );
    assert_eq!(missing.code(), Some("parent_archived_or_missing"));

    state_of(&f.store, "w1", WorkstreamState::Archived);
    assert_eq!(
        rule(try_child(&f.store, "c1", "w1", &[]).unwrap_err()),
        WorkstreamRuleError::ParentUnavailable("w1".into())
    );
    assert!(f.store.list_child_workstreams("w1").unwrap().is_empty());

    let own = Workstream::new("w2", "t", "").unwrap().with_parent("w2");
    assert_eq!(own, Err(WorkstreamRuleError::SelfParent));
    assert_eq!(WorkstreamRuleError::SelfParent.code(), Some("self_parent"));
    refused_with(
        try_sql(
            &f.path,
            "INSERT INTO workstreams (id, title, summary, state, revision, parent_id) \
             VALUES ('w2', 't', '', 'active', 1, 'w2')",
        ),
        "own parent",
    );
}

#[test]
fn the_database_alone_holds_the_depth_and_breadth_caps_and_the_parent_rules() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    for index in 1..=MAX_CHILD_WORKSTREAMS {
        child(&f.store, &format!("c{index}"), "w1", &[]);
    }
    let insert = |id: &str, parent: &str| {
        try_sql(
            &f.path,
            &format!(
                "INSERT INTO workstreams (id, title, summary, state, revision, parent_id) \
                 VALUES ('{id}', 't', '', 'active', 1, '{parent}')"
            ),
        )
    };
    refused_with(insert("x1", "c1"), "depth cap");
    refused_with(insert("x2", "w1"), "child cap");
    refused_with(insert("x3", "ghost"), "active or suspended");
    state_of(&f.store, "c2", WorkstreamState::Archived);
    refused_with(insert("x4", "c2"), "active or suspended");
    insert("x5", "w1").expect("an archived child frees its slot in SQL too");
}

#[test]
fn a_parent_never_changes_after_creation() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    top(&f.store, "w2", &[]);
    child(&f.store, "c1", "w1", &[]);
    for sql in [
        "UPDATE workstreams SET parent_id = 'w2' WHERE id = 'c1'",
        "UPDATE workstreams SET parent_id = NULL WHERE id = 'c1'",
        "UPDATE workstreams SET parent_id = 'w1' WHERE id = 'w2'",
    ] {
        refused_with(try_sql(&f.path, sql), "parent cannot be changed");
    }
    assert_eq!(
        f.store.get_workstream("c1").unwrap().parent_id.as_deref(),
        Some("w1")
    );
    assert_eq!(f.store.get_workstream("w2").unwrap().parent_id, None);
    try_sql(
        &f.path,
        "UPDATE workstreams SET parent_id = 'w1' WHERE id = 'c1'",
    )
    .expect("writing the same parent is not a change");
}

#[test]
fn a_parent_with_an_active_or_suspended_child_cannot_archive() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    child(&f.store, "c1", "w1", &[]);
    let archive = |store: &SqliteStore| {
        let revision = store.get_workstream("w1").unwrap().revision;
        store.update_workstream(
            "w1",
            revision,
            None,
            None,
            Some(WorkstreamState::Archived),
            "user",
        )
    };
    let refused = |store: &SqliteStore| match archive(store) {
        Err(WorkstreamStoreError::Store(error)) => {
            assert_eq!(
                CoordinatorError::of(&error),
                Some(CoordinatorError::OpenWork)
            );
        }
        other => panic!("expected the open-work refusal, got {other:?}"),
    };
    refused(&f.store);
    state_of(&f.store, "c1", WorkstreamState::Suspended);
    refused(&f.store);
    let w1 = f.store.get_workstream("w1").unwrap();
    assert_eq!((w1.state, w1.revision), (WorkstreamState::Active, 1));
    refused_with(
        try_sql(
            &f.path,
            "UPDATE workstreams SET state = 'archived' WHERE id = 'w1'",
        ),
        "open work",
    );

    state_of(&f.store, "c1", WorkstreamState::Archived);
    assert_eq!(archive(&f.store).unwrap().state, WorkstreamState::Archived);
}

#[test]
fn suspending_a_parent_pauses_its_childs_tasks_without_touching_the_childs_state() {
    let f = fixture();
    top(&f.store, "w1", &["p1"]);
    top(&f.store, "w2", &["p1"]);
    child(&f.store, "c1", "w1", &["p1"]);
    queued_task(&f.store, "t-child", "p1");
    queued_task(&f.store, "t-parent", "p1");
    queued_task(&f.store, "t-other", "p1");
    f.store.link_task("c1", "t-child", None).unwrap();
    f.store.link_task("w1", "t-parent", None).unwrap();
    f.store.link_task("w2", "t-other", None).unwrap();
    let paused = |store: &SqliteStore| -> Vec<String> {
        store
            .tasks_in_suspended_workstreams()
            .unwrap()
            .into_iter()
            .collect()
    };
    assert!(paused(&f.store).is_empty());
    assert!(!f.store.task_in_suspended_workstream("t-child").unwrap());

    state_of(&f.store, "w1", WorkstreamState::Suspended);
    assert_eq!(paused(&f.store), ["t-child", "t-parent"]);
    assert!(f.store.task_in_suspended_workstream("t-child").unwrap());
    assert!(!f.store.task_in_suspended_workstream("t-other").unwrap());
    assert_eq!(
        f.store.get_workstream("c1").unwrap().state,
        WorkstreamState::Active
    );

    state_of(&f.store, "w1", WorkstreamState::Active);
    assert!(paused(&f.store).is_empty());
    assert!(!f.store.task_in_suspended_workstream("t-child").unwrap());
}

#[test]
fn a_childs_repositories_are_a_subset_of_its_parents() {
    let f = fixture();
    top(&f.store, "w1", &["p1", "p2"]);
    let created = child(&f.store, "c1", "w1", &["p1"]);
    assert_eq!(created.repositories, ["p1"]);

    let outside = rule(try_child(&f.store, "c2", "w1", &["p1", "p3"]).unwrap_err());
    assert_eq!(
        outside,
        WorkstreamRuleError::RepositoryNotInParent("p3".into())
    );
    assert_eq!(outside.code(), Some("repository_not_in_parent"));
    assert!(matches!(
        f.store.get_workstream("c2"),
        Err(WorkstreamStoreError::NotFound { .. })
    ));
    assert_eq!(cap_hits(&f.store, "w1"), CapHitCounts::default());

    let widened = f
        .store
        .add_workstream_repository("c1", 1, "p2", "user")
        .unwrap();
    assert_eq!(widened.repositories, ["p1", "p2"]);
    let refused = rule(
        f.store
            .add_workstream_repository("c1", 2, "p3", "user")
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        WorkstreamRuleError::RepositoryNotInParent("p3".into())
    );
    let c1 = f.store.get_workstream("c1").unwrap();
    assert_eq!(c1.revision, 2);
    assert_eq!(c1.repositories, ["p1", "p2"]);

    refused_with(
        try_sql(
            &f.path,
            "INSERT INTO workstream_repositories (workstream_id, project_id) VALUES ('c1', 'p3')",
        ),
        "declared on parent",
    );
}

#[test]
fn a_parent_cannot_stop_declaring_a_repository_a_live_child_still_declares() {
    let f = fixture();
    top(&f.store, "w1", &["p1", "p2"]);
    child(&f.store, "c1", "w1", &["p1"]);

    let refused = rule(
        f.store
            .remove_workstream_repository("w1", 1, "p1", "user")
            .unwrap_err(),
    );
    assert_eq!(
        refused,
        WorkstreamRuleError::RepositoryInUseByChild {
            repository: "p1".into(),
            children: vec!["c1".into()]
        }
    );
    assert_eq!(refused.code(), Some("repository_in_use_by_child"));
    assert_eq!(f.store.get_workstream("w1").unwrap().revision, 1);
    refused_with(
        try_sql(
            &f.path,
            "DELETE FROM workstream_repositories WHERE workstream_id = 'w1' AND project_id = 'p1'",
        ),
        "declared by a sub-workstream",
    );

    let after_other = f
        .store
        .remove_workstream_repository("w1", 1, "p2", "user")
        .unwrap();
    assert_eq!(after_other.repositories, ["p1"]);

    state_of(&f.store, "c1", WorkstreamState::Suspended);
    assert!(matches!(
        rule(
            f.store
                .remove_workstream_repository("w1", 2, "p1", "user")
                .unwrap_err()
        ),
        WorkstreamRuleError::RepositoryInUseByChild { .. }
    ));

    state_of(&f.store, "c1", WorkstreamState::Archived);
    let emptied = f
        .store
        .remove_workstream_repository("w1", 2, "p1", "user")
        .unwrap();
    assert!(emptied.repositories.is_empty());
}

#[test]
fn the_cap_hit_record_takes_no_update_and_no_delete() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    for kind in [CapKind::Depth, CapKind::Breadth, CapKind::Breadth] {
        f.store
            .record_workstream_cap_hit(&WorkstreamCapHit {
                kind,
                workstream_id: "w1".into(),
                observed: 4,
                limit: 3,
                turn_id: Some("turn-1".into()),
            })
            .unwrap();
    }
    let hits = cap_hits(&f.store, "w1");
    assert_eq!((hits.depth, hits.breadth), (1, 2));

    refused_with(
        try_sql(&f.path, "UPDATE workstream_cap_hits SET observed_value = 0"),
        "append-only",
    );
    refused_with(
        try_sql(&f.path, "DELETE FROM workstream_cap_hits"),
        "append-only",
    );
    assert_eq!(cap_hits(&f.store, "w1"), hits);
}

#[test]
fn snapshots_carry_the_parent_only_for_a_sub_workstream() {
    let f = fixture();
    top(&f.store, "w1", &[]);
    child(&f.store, "c1", "w1", &[]);
    let snapshot = |id: &str| {
        f.store
            .workstream_revisions("workstream", id)
            .unwrap()
            .remove(0)
            .snapshot
    };
    assert_eq!(snapshot("c1")["parent_id"], "w1");
    assert!(snapshot("w1").get("parent_id").is_none());
}

/// A parent `w1` declaring p1 and p2, its child `c1` declaring p1, and objective `o1` on the
/// parent with one pending gate.
fn transfer_fixture() -> Fixture {
    let f = fixture();
    top(&f.store, "w1", &["p1", "p2"]);
    child(&f.store, "c1", "w1", &["p1"]);
    objective(&f.store, "o1", "w1");
    f
}

/// Everything a transfer could write, as one comparable string.
fn world(store: &SqliteStore) -> String {
    let mut out = String::new();
    for id in ["w1", "c1", "w2"] {
        let Ok(workstream) = store.get_workstream(id) else {
            continue;
        };
        out += &format!(
            "{workstream:?}\n{:?}\n{:?}\n{:?}\n",
            store.list_objectives(id).unwrap(),
            store.list_workstream_tasks(id).unwrap(),
            store.workstream_revisions("workstream", id).unwrap(),
        );
    }
    for id in ["o1", "o2"] {
        if store.get_objective(id).is_ok() {
            out += &format!(
                "{:?}\n",
                store.workstream_revisions("objective", id).unwrap()
            );
        }
    }
    out
}

/// A transfer that must be refused: returns the refusal and checks nothing was written.
fn refused_transfer(
    store: &SqliteStore,
    from: &str,
    to: &str,
    objectives: &[&str],
    tasks: &[&str],
) -> TransferRefusal {
    let before = world(store);
    let ids = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let error = store
        .transfer_work(from, to, &ids(objectives), &ids(tasks), "orchestrator")
        .expect_err("the transfer must be refused");
    assert_eq!(world(store), before, "a refused transfer wrote something");
    match error {
        WorkstreamStoreError::Transfer(refusal) => refusal,
        other => panic!("expected a transfer refusal, got {other}"),
    }
}

fn transfer(store: &SqliteStore, objectives: &[&str], tasks: &[&str]) -> TransferOutcome {
    store
        .transfer_work(
            "w1",
            "c1",
            &objectives
                .iter()
                .map(|v| (*v).to_owned())
                .collect::<Vec<_>>(),
            &tasks.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>(),
            "orchestrator",
        )
        .unwrap()
}

#[test]
fn transfer_moves_an_objective_with_its_gates_and_its_tasks_and_a_loose_unstarted_task() {
    let f = transfer_fixture();
    queued_task(&f.store, "t1", "p1");
    task(&f.store, "t2", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();
    f.store.link_task("w1", "t2", None).unwrap();
    let gates_before = f.store.get_objective("o1").unwrap().gates;

    let moved = transfer(&f.store, &["o1"], &["t2"]);
    assert_eq!(
        moved,
        TransferOutcome {
            objective_ids: vec!["o1".into()],
            task_ids: vec!["t1".into(), "t2".into()],
        }
    );

    let o1 = f.store.get_objective("o1").unwrap();
    assert_eq!((o1.workstream_id.as_str(), o1.revision), ("c1", 2));
    assert_eq!(o1.gates, gates_before);
    assert!(f.store.list_objectives("w1").unwrap().is_empty());
    assert!(f.store.list_workstream_tasks("w1").unwrap().is_empty());
    let links: Vec<_> = f
        .store
        .list_workstream_tasks("c1")
        .unwrap()
        .into_iter()
        .map(|link| (link.task_id, link.objective_id, link.task_state))
        .collect();
    assert_eq!(
        links,
        vec![
            ("t1".to_owned(), Some("o1".to_owned()), TaskState::Queued),
            ("t2".to_owned(), None, TaskState::Created),
        ]
    );

    for id in ["w1", "c1"] {
        let revisions = f.store.workstream_revisions("workstream", id).unwrap();
        let last = revisions.last().unwrap();
        assert_eq!(
            (revisions.len(), last.revision, last.actor.as_str()),
            (2, 2, "orchestrator")
        );
        assert_eq!(
            last.snapshot["transfer"],
            json!({
                "from": "w1",
                "to": "c1",
                "objective_ids": ["o1"],
                "task_ids": ["t1", "t2"]
            })
        );
    }
    let snapshots = f.store.workstream_revisions("objective", "o1").unwrap();
    assert_eq!(snapshots.len(), 2);
    assert_eq!(snapshots[1].snapshot["workstream_id"], "c1");
    assert_eq!(
        snapshots[1].snapshot["gates"],
        snapshots[0].snapshot["gates"]
    );

    // The moved objective works in its new workstream: a gate takes the moved task as evidence.
    let verified = f
        .store
        .set_gate_state("o1", 2, "g1", GateState::Verified, Some("t1"), "user")
        .unwrap();
    assert_eq!(verified.gates[0].evidence_task_id.as_deref(), Some("t1"));
}

#[test]
fn a_gate_keeps_its_evidence_task_through_a_move() {
    let f = transfer_fixture();
    task(&f.store, "t1", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();
    f.store
        .set_gate_state("o1", 1, "g1", GateState::Verified, Some("t1"), "user")
        .unwrap();

    transfer(&f.store, &["o1"], &[]);

    let gate = &f.store.get_objective("o1").unwrap().gates[0];
    assert_eq!(gate.state, GateState::Verified);
    assert_eq!(gate.evidence_task_id.as_deref(), Some("t1"));
    assert_eq!(
        f.store
            .workstream_task_link("t1")
            .unwrap()
            .unwrap()
            .workstream_id,
        "c1"
    );
}

#[test]
fn a_task_leaves_its_objective_behind_when_it_moves_alone() {
    let f = transfer_fixture();
    task(&f.store, "t1", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();

    transfer(&f.store, &[], &["t1"]);

    let link = f.store.workstream_task_link("t1").unwrap().unwrap();
    assert_eq!(
        (link.workstream_id.as_str(), link.objective_id),
        ("c1", None)
    );
    assert_eq!(f.store.get_objective("o1").unwrap().workstream_id, "w1");
}

#[test]
fn transfer_refuses_started_tasks_and_objectives_that_hold_them() {
    let f = transfer_fixture();
    task(&f.store, "t1", "p1");
    task(&f.store, "t2", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();
    f.store.link_task("w1", "t2", None).unwrap();
    try_sql(
        &f.path,
        "UPDATE tasks SET state = '\"Running\"' WHERE id = 't2'",
    )
    .unwrap();
    let refusal = refused_transfer(&f.store, "w1", "c1", &[], &["t2"]);
    assert_eq!(refusal, TransferRefusal::TaskNotUnstarted("t2".into()));
    assert_eq!(refusal.code(), "task_not_unstarted");

    try_sql(
        &f.path,
        "UPDATE tasks SET state = '\"Succeeded\"' WHERE id = 't1'",
    )
    .unwrap();
    let refusal = refused_transfer(&f.store, "w1", "c1", &["o1"], &[]);
    assert_eq!(
        refusal,
        TransferRefusal::ObjectiveHasStartedWork {
            objective_id: "o1".into(),
            task_id: "t1".into()
        }
    );
    assert_eq!(refusal.code(), "objective_has_started_work");
}

#[test]
fn transfer_refuses_a_retried_task_that_has_already_run() {
    let f = transfer_fixture();
    queued_task(&f.store, "t1", "p1");
    queued_task(&f.store, "t2", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();
    f.store.link_task("w1", "t2", None).unwrap();
    // A retried task is Queued again with its earlier attempt kept; an attempt row is what shows it ran.
    for id in ["t1", "t2"] {
        f.store
            .add_attempt(
                id,
                &Attempt {
                    id: format!("a-{id}"),
                    task_id: id.into(),
                    attempt_number: 1,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .unwrap();
    }
    assert_eq!(
        f.store
            .workstream_task_link("t2")
            .unwrap()
            .unwrap()
            .task_state,
        TaskState::Queued
    );
    assert_eq!(
        refused_transfer(&f.store, "w1", "c1", &[], &["t2"]),
        TransferRefusal::TaskNotUnstarted("t2".into())
    );
    assert_eq!(
        refused_transfer(&f.store, "w1", "c1", &["o1"], &[]),
        TransferRefusal::ObjectiveHasStartedWork {
            objective_id: "o1".into(),
            task_id: "t1".into()
        }
    );
}

/// An approved global `coordinator.route`, and the request it made for workstream `w1`.
fn route_to_w1(f: &Fixture, request: &str, proposal: &str, index: u32) {
    for statement in [
        "INSERT OR IGNORE INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')".to_owned(),
        "INSERT OR IGNORE INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
         VALUES ('turn-g', 'conversation:global', 'completed', 'test-runtime', '1.0.0')".to_owned(),
        format!(
            "INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, \
             subject, state) VALUES ('{proposal}', '{GLOBAL}', 'turn-g', {index}, \
             'coordinator.route', '{{}}', '{:064x}', 's-{proposal}', 'approved')",
            index + 1
        ),
    ] {
        try_sql(&f.path, &statement).unwrap();
    }
    f.store
        .create_routed_request_for_target(
            request,
            &CoordinatorTarget::Workstream("w1".into()),
            "Fix the nightly export.",
            proposal,
        )
        .unwrap();
}

#[test]
fn transfer_refuses_a_task_bound_to_a_routed_request_and_an_objective_holding_one() {
    let f = transfer_fixture();
    queued_task(&f.store, "t1", "p1");
    queued_task(&f.store, "t2", "p1");
    f.store.link_task("w1", "t1", Some("o1")).unwrap();
    f.store.link_task("w1", "t2", None).unwrap();
    route_to_w1(&f, "r-1", "pr-1", 0);
    f.store
        .set_task_workstream_request("t1", "w1", "r-1")
        .unwrap();
    f.store
        .set_task_workstream_request("t2", "w1", "r-1")
        .unwrap();

    let refusal = refused_transfer(&f.store, "w1", "c1", &[], &["t2"]);
    assert_eq!(
        refusal,
        TransferRefusal::TaskBoundToRoutedRequest("t2".into())
    );
    assert_eq!(refusal.code(), "task_bound_to_routed_request");
    assert_eq!(
        refused_transfer(&f.store, "w1", "c1", &["o1"], &[]),
        TransferRefusal::TaskBoundToRoutedRequest("t1".into())
    );
}

#[test]
fn transfer_never_splits_a_gate_from_its_evidence_task() {
    let f = transfer_fixture();
    task(&f.store, "t-stays", "p1");
    f.store.link_task("w1", "t-stays", None).unwrap();
    f.store
        .set_gate_state("o1", 1, "g1", GateState::Verified, Some("t-stays"), "user")
        .unwrap();
    let refusal = refused_transfer(&f.store, "w1", "c1", &["o1"], &[]);
    assert_eq!(
        refusal,
        TransferRefusal::GateEvidenceStaysInParent {
            objective_id: "o1".into(),
            task_id: "t-stays".into()
        }
    );
    assert_eq!(refusal.code(), "gate_evidence_stays_in_parent");

    let refusal = refused_transfer(&f.store, "w1", "c1", &[], &["t-stays"]);
    assert_eq!(
        refusal,
        TransferRefusal::GateEvidenceWouldMove {
            objective_id: "o1".into(),
            task_id: "t-stays".into()
        }
    );
    assert_eq!(refusal.code(), "gate_evidence_would_move");
}

#[test]
fn transfer_goes_only_to_a_direct_unarchived_child() {
    let f = transfer_fixture();
    top(&f.store, "w2", &["p1"]);
    task(&f.store, "t1", "p1");
    f.store.link_task("w1", "t1", None).unwrap();
    for (from, to) in [("w1", "w2"), ("c1", "w1"), ("w1", "w1")] {
        let refusal = refused_transfer(&f.store, from, to, &[], &["t1"]);
        assert_eq!(refusal, TransferRefusal::TargetNotDirectChild);
        assert_eq!(refusal.code(), "transfer_target_not_direct_child");
    }
    let missing = f
        .store
        .transfer_work("w1", "ghost", &[], &["t1".into()], "orchestrator")
        .unwrap_err();
    assert!(matches!(missing, WorkstreamStoreError::NotFound { .. }));

    state_of(&f.store, "c1", WorkstreamState::Archived);
    let before = world(&f.store);
    let archived = f
        .store
        .transfer_work("w1", "c1", &[], &["t1".into()], "orchestrator")
        .unwrap_err();
    assert!(matches!(
        archived,
        WorkstreamStoreError::Rule(WorkstreamRuleError::WorkstreamArchived)
    ));
    assert_eq!(world(&f.store), before);
}

#[test]
fn transfer_keeps_a_task_inside_the_childs_declared_repositories() {
    let f = transfer_fixture();
    task(&f.store, "t-p2", "p2");
    f.store.link_task("w1", "t-p2", None).unwrap();
    let refusal = refused_transfer(&f.store, "w1", "c1", &[], &["t-p2"]);
    assert_eq!(
        refusal,
        TransferRefusal::TaskRepositoryOutsideChild {
            task_id: "t-p2".into(),
            project_id: "p2".into()
        }
    );
    assert_eq!(refusal.code(), "task_repository_outside_child");

    task(&f.store, "t-in-o1", "p2");
    f.store.link_task("w1", "t-in-o1", Some("o1")).unwrap();
    assert_eq!(
        refused_transfer(&f.store, "w1", "c1", &["o1"], &[]),
        TransferRefusal::TaskRepositoryOutsideChild {
            task_id: "t-in-o1".into(),
            project_id: "p2".into()
        }
    );
}

#[test]
fn transfer_names_only_what_the_source_holds() {
    let f = transfer_fixture();
    top(&f.store, "w2", &["p1"]);
    objective(&f.store, "o2", "w2");
    task(&f.store, "t-elsewhere", "p1");
    f.store.link_task("w2", "t-elsewhere", None).unwrap();
    task(&f.store, "t-unlinked", "p1");

    for (objectives, tasks, expected) in [
        (&["o2"][..], &[][..], "objective_not_in_source"),
        (&["ghost"][..], &[][..], "objective_not_in_source"),
        (&[][..], &["t-elsewhere"][..], "task_not_in_source"),
        (&[][..], &["t-unlinked"][..], "task_not_in_source"),
        (&[][..], &[][..], "nothing_to_transfer"),
    ] {
        assert_eq!(
            refused_transfer(&f.store, "w1", "c1", objectives, tasks).code(),
            expected
        );
    }
}

#[test]
fn the_database_refuses_archive_while_a_routed_task_is_unfinished() {
    let f = fixture();
    top(&f.store, "w1", &["p1"]);
    queued_task(&f.store, "t1", "p1");
    f.store.link_task("w1", "t1", None).unwrap();
    route_to_w1(&f, "r-1", "pr-1", 0);
    f.store
        .set_task_workstream_request("t1", "w1", "r-1")
        .unwrap();
    refused_with(
        try_sql(
            &f.path,
            "UPDATE workstreams SET state = 'archived' WHERE id = 'w1'",
        ),
        "open work",
    );
}

/// An approved `coordinator.route` in the conversation `scope`: the global one, or a workstream's.
fn approved_route_in(f: &Fixture, scope: &str, proposal: &str, index: u32) {
    let (conversation, turn) = match scope.strip_prefix("conversation:workstream:") {
        Some(id) => (
            format!(
                "INSERT OR IGNORE INTO conversations (id, target_kind, workstream_id) \
                 VALUES ('{scope}', 'workstream', '{id}')"
            ),
            format!("turn-{id}"),
        ),
        None => (
            "INSERT OR IGNORE INTO conversations (id, target_kind) \
             VALUES ('conversation:global', 'global')"
                .to_owned(),
            "turn-g".to_owned(),
        ),
    };
    for statement in [
        conversation,
        format!(
            "INSERT OR IGNORE INTO conversation_turns (id, conversation_id, state, runtime_name, \
             runtime_version) VALUES ('{turn}', '{scope}', 'completed', 'test-runtime', '1.0.0')"
        ),
        format!(
            "INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, \
             subject, state) VALUES ('{proposal}', '{scope}', '{turn}', {index}, \
             'coordinator.route', '{{}}', '{:064x}', 's-{proposal}', 'approved')",
            index + 1
        ),
    ] {
        try_sql(&f.path, &statement).unwrap();
    }
}

#[test]
fn work_is_routed_to_a_sub_workstream_only_by_its_parent() {
    let f = fixture();
    top(&f.store, "w1", &["p1"]);
    top(&f.store, "w2", &["p1"]);
    child(&f.store, "c1", "w1", &["p1"]);
    let to_child = CoordinatorTarget::Workstream("c1".into());
    let to_top = CoordinatorTarget::Workstream("w2".into());
    let route = |request: &str, target: &CoordinatorTarget, origin: &str| {
        f.store
            .create_routed_request_for_target(request, target, "Fix the nightly export.", origin)
            .map_err(|error| CoordinatorError::of(&error))
    };

    // Global's route to a sub-workstream has a refusal of its own, and writes nothing.
    approved_route_in(&f, GLOBAL, "g-1", 0);
    assert_eq!(
        route("r-global", &to_child, "g-1"),
        Err(Some(CoordinatorError::SubWorkstreamDirectRoute))
    );
    // Another workstream's route is the wrong origin, and so is a parent's route to a workstream
    // that is not its child.
    approved_route_in(&f, "conversation:workstream:w2", "w2-1", 0);
    assert_eq!(
        route("r-sibling", &to_child, "w2-1"),
        Err(Some(CoordinatorError::WrongOrigin))
    );
    approved_route_in(&f, "conversation:workstream:w1", "w1-1", 0);
    assert_eq!(
        route("r-sideways", &to_top, "w1-1"),
        Err(Some(CoordinatorError::WrongOrigin))
    );
    for refused in ["r-global", "r-sibling", "r-sideways"] {
        assert_eq!(f.store.routed_request(refused).unwrap(), None, "{refused}");
    }

    // Its parent routes to it, and Global still routes to a top-level workstream.
    approved_route_in(&f, "conversation:workstream:w1", "w1-2", 1);
    let routed = route("r-parent", &to_child, "w1-2").unwrap();
    assert_eq!(routed.target, to_child);
    assert_eq!(routed.origin_proposal_id, "w1-2");
    assert_eq!(route("r-top", &to_top, "g-1").unwrap().target, to_top);
}

#[test]
fn an_active_child_listing_leaves_out_an_archived_child_and_its_repositories() {
    let f = fixture();
    top(&f.store, "w1", &["p1", "p2"]);
    child(&f.store, "c1", "w1", &["p1"]);
    child(&f.store, "c2", "w1", &["p2"]);
    state_of(&f.store, "c1", WorkstreamState::Archived);

    let every: Vec<String> = f
        .store
        .list_child_workstreams("w1")
        .unwrap()
        .into_iter()
        .map(|workstream| workstream.id)
        .collect();
    assert_eq!(every, ["c1", "c2"]);
    let active = f.store.list_active_child_workstreams("w1").unwrap();
    assert_eq!(
        active.iter().map(|w| w.id.as_str()).collect::<Vec<_>>(),
        ["c2"]
    );
    assert_eq!(active[0].repositories, ["p2"]);
    assert!(f
        .store
        .list_active_child_workstreams("c2")
        .unwrap()
        .is_empty());
    assert!(f.store.list_active_child_workstreams("w-missing").is_err());
}

#[test]
fn a_workstreams_task_counts_match_its_overview_by_state() {
    let f = fixture();
    top(&f.store, "w1", &["p1"]);
    queued_task(&f.store, "t1", "p1");
    queued_task(&f.store, "t2", "p1");
    task(&f.store, "t3", "p1");
    for id in ["t1", "t2", "t3"] {
        f.store.link_task("w1", id, None).unwrap();
    }
    f.store
        .transition("t2", TaskEvent::CancelRequested)
        .unwrap();

    let counts = f.store.workstream_task_counts("w1").unwrap();
    let overview = f.store.workstream_task_overview("w1", 10).unwrap();
    assert_eq!(counts, overview.counts);
    assert_eq!(
        counts,
        vec![
            (TaskState::Created, 1),
            (TaskState::Queued, 1),
            (TaskState::Cancelled, 1),
        ]
    );
    assert!(f
        .store
        .workstream_task_counts("w-missing")
        .unwrap()
        .is_empty());
}
