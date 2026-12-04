//! Daily activity rollups read from a store's journal (DPES-745). Event days are placed through
//! the journal's own timestamp columns, the way another connection would see them.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_store::{RollupError, SqliteStore, Store, StoreError, StreamEvent};
use serde_json::json;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const HOME_ID: &str = "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Sets one journal row's append instant (`observed_at`, `None` for NULL) and, when given, its
/// whole-second `created_at`, from a second connection as another process would.
fn stamp(path: &Path, sequence: i64, observed_at: Option<&str>, created_at: Option<&str>) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE durable_events SET observed_at = ?, created_at = COALESCE(?, created_at) \
             WHERE sequence = ?",
        )
        .bind(observed_at)
        .bind(created_at)
        .bind(sequence)
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

fn contract(id: &str) -> TaskContract {
    TaskContract {
        id: id.into(),
        project_id: "p1".into(),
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

/// A store with project p1 and one task per id.
fn seeded(directory: &Path, tasks: &[&str]) -> (SqliteStore, PathBuf) {
    let path = directory.join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .register_project(&Project {
            id: "p1".into(),
            root_path: "/work/p1".into(),
            settings: json!({}),
        })
        .unwrap();
    for id in tasks {
        let contract = contract(id);
        let assignment = TaskAssignment::provisional(
            AssignmentProfile::Standard,
            &contract,
            "1111111111111111111111111111111111111111",
        )
        .expect("provisional standard assignment");
        store.create(&contract, &assignment).unwrap();
    }
    (store, path)
}

/// Every journal row, in sequence order. The store's page limit is 1024 events; these tests
/// write far fewer.
fn journal(store: &SqliteStore) -> Vec<StreamEvent> {
    store.stream_events_after(0, 1024).unwrap()
}

#[test]
fn a_day_without_a_pull_request_still_yields_a_rollup() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1"]);
    let events = journal(&store);
    for event in &events {
        stamp(
            &path,
            event.sequence,
            Some("2026-01-05T12:00:00.000Z"),
            None,
        );
    }

    let rollups = store.journal_daily_rollups(HOME_ID, "Octo-Cat").unwrap();

    assert_eq!(rollups.len(), 1);
    let day = &rollups[0];
    assert_eq!(day.home_id, HOME_ID);
    assert_eq!(day.human, "octo-cat");
    assert_eq!(day.rollup.day, "2026-01-05");
    assert_eq!(day.rollup.event_count, events.len() as u64);
    assert_eq!(day.rollup.pr_event_count, 0);
    let tasks: BTreeSet<&str> = events.iter().map(|event| event.task_id.as_str()).collect();
    assert_eq!(day.rollup.task_count, tasks.len() as u64);
}

#[test]
fn each_utc_day_with_activity_gets_one_row_oldest_first_and_midnight_starts_the_new_day() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1", "t2"]);
    let events = journal(&store);
    let (last, earlier) = events.split_last().unwrap();
    for event in earlier {
        stamp(
            &path,
            event.sequence,
            Some("2026-01-07T00:00:00.000Z"),
            None,
        );
    }
    stamp(&path, last.sequence, Some("2026-01-06T23:59:59.999Z"), None);

    let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

    let days: Vec<(&str, u64)> = rollups
        .iter()
        .map(|day| (day.rollup.day.as_str(), day.rollup.event_count))
        .collect();
    assert_eq!(
        days,
        [("2026-01-06", 1), ("2026-01-07", earlier.len() as u64)]
    );
}

#[test]
fn the_append_instant_sets_the_day_and_a_row_without_one_falls_back_to_created_at() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1", "t2"]);
    let events = journal(&store);
    let (first, rest) = events.split_first().unwrap();
    let (legacy, later) = rest.split_first().unwrap();
    // The append instant is 23:59:59 on the 5th; the whole-second write time is after midnight.
    stamp(
        &path,
        first.sequence,
        Some("2026-01-05T23:59:59.999Z"),
        Some("2026-01-06 00:00:00"),
    );
    // A row written before migration 0091 has no append instant, so its created_at sets its day.
    stamp(&path, legacy.sequence, None, Some("2026-01-06 00:00:00"));
    for event in later {
        stamp(
            &path,
            event.sequence,
            Some("2026-01-06T12:00:00.000Z"),
            None,
        );
    }

    let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

    let days: Vec<(&str, u64)> = rollups
        .iter()
        .map(|day| (day.rollup.day.as_str(), day.rollup.event_count))
        .collect();
    assert_eq!(
        days,
        [("2026-01-05", 1), ("2026-01-06", later.len() as u64 + 1)]
    );
}

#[test]
fn an_unparsable_journal_timestamp_fails_the_whole_read() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1"]);
    let first = journal(&store)[0].sequence;
    stamp(&path, first, Some("yesterday"), None);

    let error = store
        .journal_daily_rollups(HOME_ID, "octo-cat")
        .unwrap_err();

    assert!(
        matches!(
            error,
            StoreError::Rollup(RollupError::InvalidTimestamp { .. })
        ),
        "{error:?}"
    );
}

#[test]
fn a_malformed_login_is_refused_before_the_journal_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = seeded(dir.path(), &["t1"]);

    for login in ["", "octo cat", "octo.cat", "octo-cat[bot]"] {
        let result = store.journal_daily_rollups(HOME_ID, login);
        assert!(
            matches!(result, Err(StoreError::Rollup(RollupError::InvalidLogin))),
            "{login:?}"
        );
    }
}
