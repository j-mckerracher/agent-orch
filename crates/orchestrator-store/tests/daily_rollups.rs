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
const SECOND_HOME_ID: &str = "0c8e3b5f-1a2d-4e6f-9b70-8192a3b4c5d6";
const DAY_ONE: &str = "2026-01-05T12:00:00.000Z";
const DAY_TWO: &str = "2026-01-06T12:00:00.000Z";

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
        cloud_overflow: None,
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

/// Stamps every journal row the store holds with one append instant and returns how many.
fn stamp_all(path: &Path, store: &SqliteStore, observed_at: &str) -> u64 {
    let events = journal(store);
    for event in &events {
        stamp(path, event.sequence, Some(observed_at), None);
    }
    events.len() as u64
}

/// Appends `(observed_at, kind, payload)` journal rows for `task_id` from a second connection, in
/// one transaction, as another process would.
fn append(path: &Path, task_id: &str, rows: &[(&str, &str, &str)]) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("BEGIN").execute(&mut connection).await.unwrap();
        for &(observed_at, kind, payload) in rows {
            sqlx::query(
                "INSERT INTO durable_events (task_id, kind, payload, observed_at) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(task_id)
            .bind(kind)
            .bind(payload)
            .bind(observed_at)
            .execute(&mut connection)
            .await
            .unwrap();
        }
        sqlx::query("COMMIT")
            .execute(&mut connection)
            .await
            .unwrap();
    });
}

/// The number of journal rows in the store file, counted from a second connection.
fn journal_len(path: &Path) -> i64 {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar("SELECT COUNT(*) FROM durable_events")
            .fetch_one(&mut connection)
            .await
            .unwrap()
    })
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

#[test]
fn two_homes_for_one_human_keep_their_own_rows_and_their_totals_are_not_summed() {
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let (first, first_path) = seeded(first_dir.path(), &["t1"]);
    let (second, second_path) = seeded(second_dir.path(), &["t2"]);
    let first_seeded = stamp_all(&first_path, &first, DAY_ONE);
    let second_seeded = stamp_all(&second_path, &second, DAY_ONE);
    append(
        &first_path,
        "t1",
        &[
            (DAY_ONE, "pr.changed", "{}"),
            (DAY_ONE, "tool.call_started", "{}"),
        ],
    );
    append(
        &second_path,
        "t2",
        &[
            (DAY_ONE, "pr.changed", "{}"),
            (DAY_ONE, "pr.changed", "{}"),
            (DAY_ONE, "tool.call_started", "{}"),
        ],
    );

    let first_rows = first.journal_daily_rollups(HOME_ID, "Octo-Cat").unwrap();
    let second_rows = second
        .journal_daily_rollups(SECOND_HOME_ID, "OCTO-CAT")
        .unwrap();

    assert_eq!(first_rows.len(), 1);
    assert_eq!(second_rows.len(), 1);
    let (a, b) = (&first_rows[0], &second_rows[0]);
    assert_eq!(a.home_id, HOME_ID);
    assert_eq!(b.home_id, SECOND_HOME_ID);
    assert_eq!(a.rollup.event_count, first_seeded + 2);
    assert_eq!(b.rollup.event_count, second_seeded + 3);
    assert_eq!(a.rollup.pr_event_count, 1);
    assert_eq!(b.rollup.pr_event_count, 2);
    // Both homes carry one join key, so a join on (human, day) meets each home's row once.
    assert_eq!(
        (a.human.as_str(), a.rollup.day.as_str()),
        ("octo-cat", "2026-01-05")
    );
    assert_eq!(
        (b.human.as_str(), b.rollup.day.as_str()),
        ("octo-cat", "2026-01-05")
    );
}

#[test]
fn a_history_longer_than_one_store_page_is_folded_in_full() {
    // The store reads the journal 1024 rows a page. These totals run one row past a page, fill
    // two pages exactly, and run one row past two pages; the day changes inside the second page.
    const DAY_ONE_ROWS: usize = 1500;
    for total_rows in [1025_usize, 2048, 2049] {
        let dir = tempfile::tempdir().unwrap();
        let (store, path) = seeded(dir.path(), &["t1"]);
        let seeded_rows = stamp_all(&path, &store, DAY_ONE);
        let seeded_count = seeded_rows as usize;
        let appended = total_rows - seeded_count;
        let rows: Vec<(&str, &str, &str)> = (0..appended)
            .map(|index| {
                let observed_at = if seeded_count + index < DAY_ONE_ROWS {
                    DAY_ONE
                } else {
                    DAY_TWO
                };
                (observed_at, "tool.call_started", "{}")
            })
            .collect();
        append(&path, "t1", &rows);

        let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

        let day_one = total_rows.min(DAY_ONE_ROWS) as u64;
        let day_two = (total_rows - total_rows.min(DAY_ONE_ROWS)) as u64;
        let mut expected = vec![("2026-01-05", day_one)];
        if day_two > 0 {
            expected.push(("2026-01-06", day_two));
        }
        let days: Vec<(&str, u64)> = rollups
            .iter()
            .map(|day| (day.rollup.day.as_str(), day.rollup.event_count))
            .collect();
        assert_eq!(days, expected, "{total_rows} total rows");
    }
}

#[test]
fn pull_request_changes_count_on_their_own_day_and_a_day_without_one_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1"]);
    stamp_all(&path, &store, DAY_ONE);
    // sqlite_pull_requests appends `pr.changed` each time a pull request's state changes.
    append(
        &path,
        "t1",
        &[
            ("2026-01-05T09:00:00.000Z", "pr.changed", "{}"),
            ("2026-01-05T17:00:00.000Z", "pr.changed", "{}"),
            (DAY_TWO, "tool.call_started", "{}"),
        ],
    );

    let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

    assert_eq!(rollups.len(), 2);
    assert_eq!(rollups[0].rollup.day, "2026-01-05");
    assert_eq!(rollups[0].rollup.pr_event_count, 2);
    assert_eq!(rollups[1].rollup.day, "2026-01-06");
    assert_eq!(rollups[1].rollup.event_count, 1);
    assert_eq!(rollups[1].rollup.pr_event_count, 0);
}

#[test]
fn a_day_without_events_has_no_row_and_reading_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1"]);
    stamp_all(&path, &store, DAY_ONE);
    append(
        &path,
        "t1",
        &[("2026-01-07T12:00:00.000Z", "tool.call_started", "{}")],
    );
    let rows_before = journal_len(&path);

    let first = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();
    let second = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

    let days: Vec<&str> = first.iter().map(|row| row.rollup.day.as_str()).collect();
    assert_eq!(days, ["2026-01-05", "2026-01-07"]);
    assert_eq!(first, second);
    assert_eq!(journal_len(&path), rows_before);
}

#[test]
fn a_home_with_no_journal_rows_has_no_rollups() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = seeded(dir.path(), &[]);
    assert!(journal(&store).is_empty());

    let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();

    assert!(rollups.is_empty());
}

#[test]
fn a_rollup_carries_counts_and_kind_names_and_no_payload_text() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = seeded(dir.path(), &["t1"]);
    stamp_all(&path, &store, DAY_ONE);
    let payload = r#"{"prompt":"PROMPT-MARKER","path":"/Users/someone/PATH-MARKER.rs"}"#;
    append(&path, "t1", &[(DAY_ONE, "tool.call_started", payload)]);

    let rollups = store.journal_daily_rollups(HOME_ID, "octo-cat").unwrap();
    let text = serde_json::to_string(&rollups).unwrap();

    assert!(text.contains("tool.call_started"), "{text}");
    assert!(!text.contains("PROMPT-MARKER"), "{text}");
    assert!(!text.contains("PATH-MARKER"), "{text}");
    assert!(!text.contains("/Users/"), "{text}");
}
