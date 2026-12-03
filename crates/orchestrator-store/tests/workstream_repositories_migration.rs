//! Migration 0129 rebuilds `action_proposals` to allow the repository action kinds. The rebuild
//! must keep every row, including the two columns added after the last rebuild.

use std::fs;
use std::path::Path;

use orchestrator_store::SqliteStore;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const REBUILD: i64 = 129;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Builds the database as the migration before 0129 left it, with two proposals that carry the
/// optional `why` and `error_detail` columns.
fn database_before_rebuild(directory: &Path) {
    let legacy_dir = directory.join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: i64 = name.split('_').next().unwrap().parse().unwrap();
        if version < REBUILD {
            fs::copy(&entry, legacy_dir.join(&name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(directory.join("store.sqlite"))
            .create_if_missing(true)
            .foreign_keys(false);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        Migrator::new(legacy_dir.as_path())
            .await
            .unwrap()
            .run(&mut connection)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
            "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
             VALUES ('t1', 'conversation:global', 'completed', 'test-runtime', '1.0.0')",
            "INSERT INTO action_proposals \
             (rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, state, why) \
             VALUES (7, 'proposal-why', 'conversation:global', 't1', 0, 'task.propose', '{}', \
                     '0000000000000000000000000000000000000000000000000000000000000001', 'x', \
                     'pending', 'Because the build needs it')",
            "INSERT INTO action_proposals \
             (rowid, id, scope, turn_id, idx, kind, params_json, digest, subject, state, \
              error_code, error_detail) \
             VALUES (14, 'proposal-failed', 'conversation:global', 't1', 1, 'workstream.update', \
                     '{}', '0000000000000000000000000000000000000000000000000000000000000002', \
                     'x', 'failed', 'invalid', 'The revision was stale')",
        ] {
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        }
        connection.close().await.unwrap();
    });
}

fn rows(path: &Path, sql: &'static str) -> Vec<(String, Option<String>, i64)> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_as(sql)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

fn insert_kind(path: &Path, kind: &'static str, index: i64) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        sqlx::query(
            "INSERT INTO action_proposals \
             (id, scope, turn_id, idx, kind, params_json, digest, subject) \
             VALUES (?, 'conversation:global', 't1', ?, ?, '{}', ?, 'x')",
        )
        .bind(format!("new-{index}"))
        .bind(index)
        .bind(kind)
        .bind(format!("{:064x}", index + 100))
        .execute(&mut connection)
        .await?;
        Ok(())
    })
}

#[test]
fn rebuild_keeps_every_proposal_with_its_reason_and_failure_detail() {
    let directory = tempfile::tempdir().unwrap();
    database_before_rebuild(directory.path());
    let path = directory.path().join("store.sqlite");
    drop(SqliteStore::new(&path).unwrap());

    let kept = rows(
        &path,
        "SELECT id, COALESCE(why, error_detail), rowid FROM action_proposals ORDER BY rowid",
    );
    assert_eq!(
        kept,
        [
            (
                "proposal-why".to_owned(),
                Some("Because the build needs it".to_owned()),
                7
            ),
            (
                "proposal-failed".to_owned(),
                Some("The revision was stale".to_owned()),
                14
            ),
        ]
    );
}

#[test]
fn rebuilt_table_accepts_the_repository_kinds_and_still_refuses_unknown_ones() {
    let directory = tempfile::tempdir().unwrap();
    database_before_rebuild(directory.path());
    let path = directory.path().join("store.sqlite");
    drop(SqliteStore::new(&path).unwrap());

    insert_kind(&path, "workstream.add_repository", 2).unwrap();
    insert_kind(&path, "workstream.remove_repository", 3).unwrap();
    assert!(insert_kind(&path, "workstream.add_project", 4).is_err());
}
