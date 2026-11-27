//! Audit hash chain over `durable_events` (DPES-738). The store's public API appends the
//! events; a second raw connection edits them the way an out-of-process editor would.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use orchestrator_core::Project;
use orchestrator_store::{AuditChainBreak, AuditChainReport, SqliteStore, StoreError};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::Connection;

static MIGRATIONS: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Runs one statement on a second connection. Every statement passed in is written in this file.
fn edit(path: &Path, statement: &str) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        // Test-only helper: every statement passed in is a literal written in this file.
        let query = sqlx::query(sqlx::AssertSqlSafe(statement.to_owned()));
        query.execute(&mut connection).await.unwrap();
    });
}

/// One integer read on a second connection.
fn read_i64(path: &Path, statement: &'static str) -> i64 {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, i64>(statement)
            .fetch_one(&mut connection)
            .await
            .unwrap()
    })
}

/// A store with project `p1` and one finished task per id. Archiving a task appends one
/// `task.archived` durable event, so each archived task fills the next sequence.
fn store_with_tasks(directory: &Path, ids: &[&str]) -> (SqliteStore, PathBuf) {
    let path = directory.join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .register_project(&Project {
            id: "p1".to_owned(),
            root_path: "/work/p1".to_owned(),
            settings: serde_json::json!({}),
        })
        .unwrap();
    for id in ids {
        edit(
            &path,
            &format!(
                "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
                 VALUES ('{id}', 'p1', NULL, '\"Succeeded\"', '{{}}', 1)"
            ),
        );
    }
    (store, path)
}

fn archive(store: &SqliteStore, ids: &[&str]) {
    let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    store.archive_tasks(&ids).unwrap();
}

fn break_of(result: Result<AuditChainReport, StoreError>) -> AuditChainBreak {
    match result {
        Err(StoreError::AuditChain(found)) => found,
        other => panic!("expected an audit chain break, got {other:?}"),
    }
}

#[test]
fn empty_journal_verifies_with_nothing_chained() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = store_with_tasks(dir.path(), &[]);
    assert_eq!(
        store.verify_audit_chain().unwrap(),
        AuditChainReport {
            anchor_sequence: 0,
            head_sequence: 0,
        }
    );
}

#[test]
fn archived_records_form_a_verifiable_chain() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    assert_eq!(
        store.verify_audit_chain().unwrap(),
        AuditChainReport {
            anchor_sequence: 0,
            head_sequence: 3,
        }
    );
    assert_eq!(
        read_i64(
            &path,
            "SELECT COUNT(*) FROM durable_events WHERE prev_hash IS NULL"
        ),
        1,
        "only the first record starts the chain"
    );
    assert_eq!(
        read_i64(
            &path,
            "SELECT COUNT(*) FROM durable_events later JOIN durable_events earlier \
             ON earlier.sequence = later.sequence - 1 WHERE later.prev_hash = earlier.record_hash",
        ),
        2,
        "each record names its predecessor's hash"
    );
}

#[test]
fn edited_payload_is_detected_at_the_edited_record() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    edit(
        &path,
        "UPDATE durable_events SET payload = '{\"forged\":true}' WHERE sequence = 2",
    );

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Hash { sequence: 2 }
    );
}

#[test]
fn backdated_created_at_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2"]);
    archive(&store, &["t1", "t2"]);

    edit(
        &path,
        "UPDATE durable_events SET created_at = '2000-01-01 00:00:00' WHERE sequence = 1",
    );

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Hash { sequence: 1 }
    );
}

#[test]
fn edited_event_id_is_detected_at_the_edited_record() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    edit(
        &path,
        "UPDATE durable_events SET event_id = '00000000-0000-7000-8000-000000000000' \
         WHERE sequence = 2",
    );

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Hash { sequence: 2 }
    );
}

#[test]
fn backdated_observed_at_is_detected() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2"]);
    archive(&store, &["t1", "t2"]);

    edit(
        &path,
        "UPDATE durable_events SET observed_at = '2000-01-01T00:00:00.000Z' WHERE sequence = 1",
    );

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Hash { sequence: 1 }
    );
}

#[test]
fn deleted_middle_record_is_a_sequence_gap() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    edit(&path, "DELETE FROM durable_events WHERE sequence = 2");

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Gap {
            expected: 2,
            found: 3,
        }
    );
}

#[test]
fn deleted_tail_record_is_caught_by_the_pinned_head() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    edit(&path, "DELETE FROM durable_events WHERE sequence = 3");

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Head {
            expected: 3,
            found: 2,
        }
    );
}

#[test]
fn rotation_moves_the_anchor_and_the_retained_chain_still_verifies() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    assert_eq!(
        store.rotate_audit_chain(2).unwrap(),
        AuditChainReport {
            anchor_sequence: 2,
            head_sequence: 3,
        }
    );
    assert_eq!(
        read_i64(&path, "SELECT COUNT(*) FROM durable_events"),
        1,
        "rotation removes records through the anchor"
    );
    assert_eq!(
        store.verify_audit_chain().unwrap(),
        AuditChainReport {
            anchor_sequence: 2,
            head_sequence: 3,
        }
    );

    edit(
        &path,
        "UPDATE durable_events SET payload = '{\"forged\":true}' WHERE sequence = 3",
    );
    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Hash { sequence: 3 }
    );
}

#[test]
fn removing_records_after_rotation_without_rotating_is_a_gap_at_the_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3", "t4"]);
    archive(&store, &["t1", "t2", "t3", "t4"]);
    store.rotate_audit_chain(1).unwrap();

    edit(&path, "DELETE FROM durable_events WHERE sequence = 2");

    assert_eq!(
        break_of(store.verify_audit_chain()),
        AuditChainBreak::Gap {
            expected: 2,
            found: 3,
        }
    );
}

#[test]
fn rotation_refuses_a_broken_chain_and_removes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (store, path) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    edit(
        &path,
        "UPDATE durable_events SET payload = '{\"forged\":true}' WHERE sequence = 1",
    );

    assert_eq!(
        break_of(store.rotate_audit_chain(2)),
        AuditChainBreak::Hash { sequence: 1 }
    );
    assert_eq!(read_i64(&path, "SELECT COUNT(*) FROM durable_events"), 3);
}

#[test]
fn rotation_rejects_boundaries_outside_the_chain() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = store_with_tasks(dir.path(), &["t1", "t2", "t3"]);
    archive(&store, &["t1", "t2", "t3"]);

    for through in [0, 4] {
        assert!(
            matches!(
                store.rotate_audit_chain(through),
                Err(StoreError::InvalidAuditRotation { through: t, .. }) if t == through
            ),
            "rotation through {through} must be refused"
        );
    }
    store.rotate_audit_chain(2).unwrap();
    assert!(
        matches!(
            store.rotate_audit_chain(2),
            Err(StoreError::InvalidAuditRotation {
                through: 2,
                anchor: 2,
                head: 3
            })
        ),
        "rotating to the anchor again must be refused"
    );
}

#[test]
fn records_written_before_the_chain_stay_outside_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.sqlite");
    let legacy = sqlx::migrate::Migrator {
        migrations: Cow::Owned(
            MIGRATIONS
                .iter()
                .filter(|m| m.version < 88)
                .cloned()
                .collect(),
        ),
        ..sqlx::migrate::Migrator::DEFAULT
    };
    runtime().block_on(async {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true)
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        legacy.run(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}');
             INSERT INTO tasks (id, project_id, state, contract_json, version)
                 VALUES ('t1', 'p1', '\"Succeeded\"', '{}', 1);
             INSERT INTO durable_events (task_id, kind, payload) VALUES ('t1', 'task.transition', '{}');
             INSERT INTO durable_events (task_id, kind, payload) VALUES ('t1', 'task.transition', '{}');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    });

    let store = SqliteStore::new(&path).unwrap();
    archive(&store, &["t1"]);

    assert_eq!(
        store.verify_audit_chain().unwrap(),
        AuditChainReport {
            anchor_sequence: 2,
            head_sequence: 3,
        }
    );
    assert_eq!(
        read_i64(
            &path,
            "SELECT COUNT(*) FROM durable_events WHERE record_hash IS NULL"
        ),
        2,
        "the unhashed legacy rows are outside the chain"
    );
}
