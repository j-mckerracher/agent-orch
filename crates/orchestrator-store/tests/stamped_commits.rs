//! The stamped commit records (DPES-741, migration 0134): a commit MCAO stamped is read back for its task only, the first
//! record of a commit is the one kept, a batch with an invalid row records none of it, and the database refuses to change
//! or remove a record by any statement. A temporary SQLite file only; no network.

use std::path::Path;

use orchestrator_store::{SqliteStore, StampedCommit};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const COMMIT: &str = "1111111111111111111111111111111111111111";
const OTHER: &str = "2222222222222222222222222222222222222222";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000001";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn record(commit: &str, requester: &str) -> StampedCommit {
    StampedCommit {
        commit: commit.to_owned(),
        requester: requester.to_owned(),
        correlation_id: CORRELATION.to_owned(),
    }
}

/// A SHA-256 object id: 64 hexadecimal digits.
fn sha256_commit() -> String {
    "4".repeat(64)
}

/// Runs one statement on a second connection. Test-only: every statement is a literal written in this file.
fn raw_exec(path: &Path, sql: &str) -> Result<(), String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    })
}

#[test]
fn a_recorded_commit_is_read_back_for_its_task_only() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();

    store
        .record_stamped_commits("task-a", &[record(COMMIT, "requester-login")])
        .unwrap();

    let mine = store.stamped_commits("task-a").unwrap();
    assert_eq!(mine.get(COMMIT), Some(&record(COMMIT, "requester-login")));
    assert!(!mine.contains_key(OTHER));
    assert!(store.stamped_commits("task-b").unwrap().is_empty());
}

#[test]
fn the_first_record_of_a_commit_is_the_one_kept() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    store
        .record_stamped_commits("task-a", &[record(COMMIT, "first-login")])
        .unwrap();

    store
        .record_stamped_commits("task-a", &[record(COMMIT, "second-login")])
        .unwrap();

    let stored = store.stamped_commits("task-a").unwrap();
    assert_eq!(stored.get(COMMIT).unwrap().requester, "first-login");
}

#[test]
fn the_database_refuses_to_change_or_remove_a_record() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .record_stamped_commits("task-a", &[record(COMMIT, "requester-login")])
        .unwrap();

    assert!(raw_exec(
        &path,
        "UPDATE stamped_commits SET requester = 'forged-login'"
    )
    .is_err());
    assert!(raw_exec(&path, "DELETE FROM stamped_commits").is_err());
    assert_eq!(
        store.stamped_commits("task-a").unwrap().get(COMMIT),
        Some(&record(COMMIT, "requester-login"))
    );
}

#[test]
fn a_replacement_insert_cannot_change_a_record() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .record_stamped_commits("task-a", &[record(COMMIT, "requester-login")])
        .unwrap();

    assert!(raw_exec(
        &path,
        &format!(
            "INSERT OR REPLACE INTO stamped_commits \
             (task_id, commit_sha, requester, correlation_id) \
             VALUES ('task-a', '{COMMIT}', 'forged-login', '{CORRELATION}')"
        ),
    )
    .is_err());
    assert_eq!(
        store.stamped_commits("task-a").unwrap().get(COMMIT),
        Some(&record(COMMIT, "requester-login"))
    );
}

#[test]
fn the_database_refuses_a_commit_id_that_is_not_a_full_lowercase_sha() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    SqliteStore::new(&path).unwrap();

    assert!(raw_exec(
        &path,
        "INSERT INTO stamped_commits (task_id, commit_sha, requester, correlation_id) \
         VALUES ('task-a', 'ABCDEF', 'requester-login', '0190d6e1-7c2a-7f00-8a00-000000000001')"
    )
    .is_err());
}

#[test]
fn a_commit_id_of_sha256_length_is_recorded() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let sha256 = sha256_commit();

    store
        .record_stamped_commits("task-a", &[record(&sha256, "requester-login")])
        .unwrap();

    assert_eq!(
        store.stamped_commits("task-a").unwrap().get(&sha256),
        Some(&record(&sha256, "requester-login"))
    );
}

#[test]
fn an_invalid_row_fails_the_batch_and_records_none_of_it() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();

    let result = store.record_stamped_commits(
        "task-a",
        &[
            record(COMMIT, "requester-login"),
            record("ABCDEF", "requester-login"),
        ],
    );

    assert!(result.is_err());
    assert!(store.stamped_commits("task-a").unwrap().is_empty());
}
