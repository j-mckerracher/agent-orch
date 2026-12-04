//! Migration 0133 (DPES-741): an attempt recorded before the migration takes the correlation id of its handoff
//! receipt, and an attempt with no receipt keeps none. The database is migrated only to 0132 first, so the rows
//! are the ones an existing store holds when the migration runs.

use std::path::Path;

use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

const ATTEMPTS_SQL: &str = "INSERT INTO attempts (id, task_id, attempt_number, state) VALUES \
    ('attempt-1', 'task-1', 1, 'succeeded'), ('attempt-2', 'task-1', 2, 'failed')";
// A receipt is written pending at version 1 (the store's insert trigger requires it); the backfill copies the id
// of any receipt that carries one, whatever its state.
const RECEIPT_SQL: &str = "INSERT INTO handoff_receipts \
    (task_id, run_id, attempt, base_sha, candidate_sha, branch, state, correlation_id) \
    VALUES ('task-1', 'run-1', 1, '0123456789abcdef0123456789abcdef01234567', \
    '0123456789abcdef0123456789abcdef01234567', 'moa/export', 'pending', \
    '0190d6e1-7c2a-7f00-8a00-000000000001')";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Migrates the database at `path` only as far as `target`, the way the store does on open.
fn migrate_to(path: &Path, target: i64) {
    runtime().block_on(async {
        let mut connection = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut connection)
            .await
            .unwrap();
        MIGRATOR.run_to(target, &mut connection).await.unwrap();
    });
}

/// Runs `sql` with foreign keys off, as `migrate_to` does, so the seeded rows need no task row of their own.
fn exec(path: &Path, sql: &'static str) {
    runtime().block_on(async {
        let mut connection =
            sqlx::SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                .await
                .unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut connection).await.unwrap();
    });
}

/// Each attempt of the task, by number, with the correlation id it holds.
fn correlation_ids(path: &Path) -> Vec<(i64, Option<String>)> {
    runtime().block_on(async {
        let mut connection =
            sqlx::SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                .await
                .unwrap();
        sqlx::query_as::<_, (i64, Option<String>)>(
            "SELECT attempt_number, correlation_id FROM attempts \
             WHERE task_id = 'task-1' ORDER BY attempt_number",
        )
        .fetch_all(&mut connection)
        .await
        .unwrap()
    })
}

#[test]
fn an_attempt_with_a_receipt_takes_its_correlation_id_and_an_attempt_without_one_keeps_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.db");
    migrate_to(&path, 132);
    exec(&path, ATTEMPTS_SQL);
    exec(&path, RECEIPT_SQL);

    migrate_to(&path, 133);

    assert_eq!(
        correlation_ids(&path),
        vec![
            (1, Some("0190d6e1-7c2a-7f00-8a00-000000000001".to_owned())),
            (2, None),
        ]
    );
}
