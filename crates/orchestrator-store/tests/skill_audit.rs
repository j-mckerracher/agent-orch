//! The skill audit (DPES-940, migration 0132): history reads newest first, the newest row of a path
//! is the one that counts, and the database refuses to change or remove a row.

use std::path::Path;

use orchestrator_store::{SkillAuditRow, SqliteStore};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;
use tempfile::TempDir;

fn open_store() -> (TempDir, SqliteStore) {
    let directory = tempfile::tempdir().expect("temporary SQLite directory");
    let store =
        SqliteStore::new(&directory.path().join("store.sqlite")).expect("open SQLite store");
    (directory, store)
}

fn row(event: &str, path: &str, at_ms: i64) -> SkillAuditRow {
    SkillAuditRow {
        sequence: 0,
        event: event.to_owned(),
        name: "ship".to_owned(),
        root_id: "user:agents".to_owned(),
        path: path.to_owned(),
        source_kind: "folder".to_owned(),
        source: "/skills/ship".to_owned(),
        commit: None,
        digest: "a".repeat(64),
        replaced: false,
        root_created: false,
        at_ms,
    }
}

/// Runs one statement on a second connection, as another process would, and reports whether the
/// database took it.
fn try_sql(path: &Path, sql: &'static str) -> Result<(), sqlx::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let options = SqliteConnectOptions::new().filename(path);
            let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
            sqlx::query(sql).execute(&mut connection).await?;
            Ok::<(), sqlx::Error>(())
        })
}

#[test]
fn history_reads_the_newest_rows_first_and_the_newest_row_counts_per_path() {
    let (_directory, store) = open_store();
    store
        .append_skill_audit(&row("install", "/root/ship", 1))
        .unwrap();
    store
        .append_skill_audit(&row("install", "/root/other", 2))
        .unwrap();
    store
        .append_skill_audit(&row("uninstall", "/root/ship", 3))
        .unwrap();

    let history: Vec<(String, i64)> = store
        .skill_audit_history(10)
        .unwrap()
        .into_iter()
        .map(|row| (row.path, row.at_ms))
        .collect();
    assert_eq!(
        history,
        [
            ("/root/ship".to_owned(), 3),
            ("/root/other".to_owned(), 2),
            ("/root/ship".to_owned(), 1),
        ]
    );
    assert_eq!(store.skill_audit_history(2).unwrap().len(), 2);

    let latest = store
        .latest_skill_audit_for_path("/root/ship")
        .unwrap()
        .expect("a row for the path");
    assert_eq!(latest.event, "uninstall");
    assert!(store
        .latest_skill_audit_for_path("/root/missing")
        .unwrap()
        .is_none());

    let mut per_path: Vec<(String, String)> = store
        .latest_skill_audit_by_path()
        .unwrap()
        .into_iter()
        .map(|row| (row.path, row.event))
        .collect();
    per_path.sort();
    assert_eq!(
        per_path,
        [
            ("/root/other".to_owned(), "install".to_owned()),
            ("/root/ship".to_owned(), "uninstall".to_owned()),
        ]
    );
}

#[test]
fn the_database_refuses_to_change_or_remove_a_skill_audit_row() {
    let (directory, store) = open_store();
    store
        .append_skill_audit(&row("install", "/root/ship", 1))
        .unwrap();
    let database = directory.path().join("store.sqlite");

    assert!(try_sql(&database, "UPDATE skill_audit SET name = 'renamed'").is_err());
    assert!(try_sql(&database, "DELETE FROM skill_audit").is_err());
    let kept = store.skill_audit_history(10).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].name, "ship");
}

#[test]
fn a_batch_is_recorded_whole_or_not_at_all() {
    let (_directory, store) = open_store();
    let mut refused = row("install", "/root/other", 2);
    refused.source_kind = "bogus".to_owned();
    let batch = [row("install", "/root/ship", 1), refused];
    assert!(store.append_skill_audits(&batch).is_err());
    assert!(store.skill_audit_history(10).unwrap().is_empty());

    store
        .append_skill_audits(&[
            row("install", "/root/ship", 3),
            row("install", "/root/other", 4),
        ])
        .unwrap();
    let paths: Vec<String> = store
        .skill_audit_history(10)
        .unwrap()
        .into_iter()
        .map(|row| row.path)
        .collect();
    assert_eq!(paths, ["/root/other", "/root/ship"]);
}
