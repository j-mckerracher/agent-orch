//! Review feedback of a watched pull request (DPES-852, migration 0094). The store keeps the
//! daemon's last read of each pull request as one row: a write replaces the row whole, each pull
//! request keeps its own row, and a stored value it cannot decode is an error, never an empty
//! view. Time is injected and no test sleeps.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::PrState;
use orchestrator_core::pr_feedback::{
    Comment, Feedback, FeedbackFault, FeedbackState, Review, ReviewState, Thread,
};
use orchestrator_core::records::Project;
use orchestrator_store::{PullRequestSeen, SqliteStore, Store};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const NOW: i64 = 1_794_901_798_000;

fn task_contract(id: &str, project: &str) -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: id.into(),
        project_id: project.into(),
        parent_id: None,
        objective: format!("ship {id}"),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::ApprovalRequired,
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

/// A store with project p1 and tasks t1 and t2 in it. Neither task has a pull request yet.
fn seeded(directory: &Path) -> (SqliteStore, PathBuf) {
    let path = directory.join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .register_project(&Project {
            id: "p1".into(),
            root_path: "/work/p1".into(),
            settings: json!({}),
        })
        .unwrap();
    for task in ["t1", "t2"] {
        let contract = task_contract(task, "p1");
        store.create(&contract, &assignment_for(&contract)).unwrap();
    }
    (store, path)
}

/// Records the first observation of `task`'s open pull request `number`, as the poller does.
fn observe(store: &SqliteStore, task: &str, number: u64) {
    store
        .observe_pull_request(
            &PullRequestSeen {
                task_id: task.into(),
                project_id: "p1".into(),
                number,
                branch: format!("moa/{task}"),
                base_branch: "main".into(),
                state: PrState::Open,
                head_sha: "a".repeat(40),
                mergeable: Some(true),
                checks: Vec::new(),
                title: format!("Ship {task}"),
                merged_at: None,
                closed_at: None,
            },
            NOW,
        )
        .unwrap();
}

fn comment(id: &str, author: &str) -> Comment {
    Comment {
        id: id.into(),
        author: Some(author.into()),
        body: format!("note {id}"),
        url: format!("https://github.com/acme/app/pull/7#issuecomment-{id}"),
        created_at: "2026-11-25T10:00:00Z".into(),
    }
}

/// A good read of a pull request: one change request, one comment and one open thread.
fn good_read(next_poll_at_ms: u64) -> FeedbackState {
    FeedbackState {
        fetched_at_ms: Some(1_000),
        next_poll_at_ms,
        observed_at_ms: Some(1_000),
        failures: 0,
        fault: None,
        feedback: Feedback {
            reviews: vec![Review {
                id: "r1".into(),
                reviewer: Some("alice".into()),
                state: ReviewState::ChangesRequested,
                body: "Rename this".into(),
                url: "https://github.com/acme/app/pull/7#pullrequestreview-r1".into(),
                submitted_at: Some("2026-11-25T09:00:00Z".into()),
            }],
            comments: vec![comment("c1", "bob")],
            threads: vec![Thread {
                id: "th1".into(),
                path: "src/lib.rs".into(),
                line: Some(12),
                is_outdated: false,
                url: "https://github.com/acme/app/pull/7#discussion_r1".into(),
                comments: vec![comment("tc1", "carol")],
            }],
            complete: true,
        },
        new_keys: BTreeSet::from(["comment:c1".to_owned()]),
        seen_keys: BTreeSet::from([
            "comment:c1".to_owned(),
            "review:r1".to_owned(),
            "thread:th1".to_owned(),
            "thread_comment:tc1".to_owned(),
        ]),
    }
}

/// Runs one statement on a second connection, as another process would.
fn try_sql(path: &Path, sql: &'static str) -> Result<u64, sqlx::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .foreign_keys(true);
            let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
            Ok(sqlx::query(sql)
                .execute(&mut connection)
                .await?
                .rows_affected())
        })
}

#[test]
fn feedback_is_none_until_the_first_read() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = seeded(directory.path());
    observe(&store, "t1", 7);

    assert_eq!(store.pull_request_feedback("t1").unwrap(), None);
}

#[test]
fn a_recorded_read_comes_back_whole() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = seeded(directory.path());
    observe(&store, "t1", 7);
    let read = good_read(301_000);

    store.record_pull_request_feedback("t1", &read).unwrap();

    assert_eq!(store.pull_request_feedback("t1").unwrap(), Some(read));
}

#[test]
fn a_later_write_replaces_every_field_including_a_cleared_fault() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = seeded(directory.path());
    observe(&store, "t1", 7);
    let rate_limited = FeedbackState {
        fetched_at_ms: Some(2_000),
        next_poll_at_ms: 1_900_000,
        failures: 2,
        fault: Some(FeedbackFault::RateLimited {
            reset_at_ms: Some(1_900_000),
        }),
        ..good_read(301_000)
    };
    let recovered = FeedbackState {
        fetched_at_ms: Some(3_000),
        next_poll_at_ms: 303_000,
        new_keys: BTreeSet::new(),
        ..good_read(303_000)
    };

    store
        .record_pull_request_feedback("t1", &rate_limited)
        .unwrap();
    assert_eq!(
        store.pull_request_feedback("t1").unwrap(),
        Some(rate_limited)
    );

    store
        .record_pull_request_feedback("t1", &recovered)
        .unwrap();
    assert_eq!(store.pull_request_feedback("t1").unwrap(), Some(recovered));
}

#[test]
fn each_pull_request_keeps_its_own_state() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = seeded(directory.path());
    observe(&store, "t1", 7);
    observe(&store, "t2", 8);
    let first = good_read(301_000);
    let second = FeedbackState {
        next_poll_at_ms: 9_000,
        failures: 3,
        fault: Some(FeedbackFault::Forbidden),
        ..FeedbackState::default()
    };

    store.record_pull_request_feedback("t1", &first).unwrap();
    assert_eq!(store.pull_request_feedback("t2").unwrap(), None);
    store.record_pull_request_feedback("t2", &second).unwrap();

    assert_eq!(store.pull_request_feedback("t1").unwrap(), Some(first));
    assert_eq!(store.pull_request_feedback("t2").unwrap(), Some(second));
}

#[test]
fn feedback_for_a_task_with_no_pull_request_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = seeded(directory.path());

    store
        .record_pull_request_feedback("t1", &good_read(301_000))
        .expect_err("feedback needs an observed pull request");

    assert_eq!(store.pull_request_feedback("t1").unwrap(), None);
}

#[test]
fn a_stored_read_that_does_not_decode_is_an_error_not_an_empty_view() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = seeded(directory.path());
    observe(&store, "t1", 7);
    store
        .record_pull_request_feedback("t1", &good_read(301_000))
        .unwrap();
    try_sql(
        &path,
        "UPDATE pull_request_feedback SET feedback = '{}' WHERE task_id = 't1'",
    )
    .unwrap();

    store
        .pull_request_feedback("t1")
        .expect_err("a row that does not decode must not read as an empty view");
}
