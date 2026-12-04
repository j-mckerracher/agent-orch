//! Migration 0137 adds `workstreams.parent_id` and its guards to a store that already holds
//! workstreams. Every workstream that exists before it must read as top-level, keep its
//! repositories and old revision snapshots, and take a sub-workstream like a new one.

use std::fs;
use std::path::Path;

use orchestrator_core::workstream::{Workstream, WorkstreamState};
use orchestrator_store::SqliteStore;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const SUB_WORKSTREAMS: i64 = 137;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// The database as the migration before 0137 left it, with one workstream that declares a
/// repository and carries a revision snapshot written before `parent_id` existed.
fn database_before_sub_workstreams(directory: &Path) {
    let legacy_dir = directory.join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: i64 = name.split('_').next().unwrap().parse().unwrap();
        if version < SUB_WORKSTREAMS {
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
            "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
            "INSERT INTO workstreams (id, title, summary, state, revision) \
             VALUES ('w1', 'Legacy', 'kept', 'active', 1)",
            "INSERT INTO workstream_repositories (workstream_id, project_id) VALUES ('w1', 'p1')",
            "INSERT INTO workstream_revisions (entity_kind, entity_id, revision, snapshot_json, actor) \
             VALUES ('workstream', 'w1', 1, \
             '{\"id\":\"w1\",\"title\":\"Legacy\",\"summary\":\"kept\",\"state\":\"active\",\"revision\":1,\"repositories\":[\"p1\"]}', \
             'user')",
        ] {
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        }
        connection.close().await.unwrap();
    });
}

#[test]
fn a_workstream_that_predates_the_migration_reads_as_top_level_and_takes_a_child() {
    let directory = tempfile::tempdir().unwrap();
    database_before_sub_workstreams(directory.path());
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();

    let legacy = store.get_workstream("w1").unwrap();
    assert_eq!(legacy.parent_id, None);
    assert_eq!(legacy.repositories, ["p1"]);
    assert_eq!(legacy.summary, "kept");

    let snapshot = store
        .workstream_revisions("workstream", "w1")
        .unwrap()
        .remove(0);
    let reloaded: Workstream = serde_json::from_value(snapshot.snapshot).unwrap();
    assert_eq!(reloaded, legacy);

    let child = store
        .create_workstream(
            &Workstream::new("c1", "Child", "")
                .unwrap()
                .with_parent("w1")
                .unwrap()
                .with_repositories(vec!["p1".into()])
                .unwrap(),
            "user",
        )
        .unwrap();
    assert_eq!(child.parent_id.as_deref(), Some("w1"));
    assert_eq!(store.list_child_workstreams("w1").unwrap(), [child]);

    let archived = store
        .update_workstream("w1", 1, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap_err();
    assert!(
        matches!(archived, orchestrator_store::WorkstreamStoreError::Store(_)),
        "a legacy parent with a live child cannot archive: {archived}"
    );
}
