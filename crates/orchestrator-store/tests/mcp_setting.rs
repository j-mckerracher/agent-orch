//! The read-only MCP server setting (DPES-1105 phase 6b, migration 0049).
//!
//! The store's public API does the reads and writes. A second raw connection reads the column
//! back and tries the write the database itself must refuse.

use std::path::Path;

use orchestrator_store::{LoadPatch, McpPatch, SettingsPatch, SqliteStore};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Runs one statement on a second connection and reports whether the database took it.
fn try_sql(path: &Path, sql: &'static str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        sqlx::query(sql).execute(&mut connection).await?;
        Ok::<(), sqlx::Error>(())
    })
}

fn column(path: &Path) -> String {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(
            "SELECT CAST(mcp_server_enabled AS TEXT) FROM orchestrator_settings WHERE id = 1",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap()
    })
}

fn mcp(enabled: bool) -> SettingsPatch {
    SettingsPatch {
        mcp: McpPatch {
            enabled: Some(enabled),
        },
        ..SettingsPatch::default()
    }
}

#[test]
fn mcp_setting_is_on_by_default_for_a_fresh_install_and_the_database_keeps_it_zero_or_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    assert!(store.orchestrator_settings().unwrap().mcp.enabled);
    assert_eq!(column(&path), "1");
    assert!(try_sql(
        &path,
        "UPDATE orchestrator_settings SET mcp_server_enabled = 2"
    )
    .is_err());
    assert_eq!(column(&path), "1");
}

/// The column's default, as the table now declares it.
fn default_of(path: &Path) -> String {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(
            "SELECT dflt_value FROM pragma_table_info('orchestrator_settings') WHERE name = 'mcp_server_enabled'",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap()
    })
}

/// Runs the migration file on a store that already has the old values, as an upgrade does.
fn run_migration_0077(path: &Path) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/0077_mcp_server_on_by_default.sql"
        ))
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

#[test]
fn the_migration_turns_an_off_row_on_and_keeps_every_other_setting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .update_orchestrator_settings(&SettingsPatch {
            load: LoadPatch {
                cpu: Some(70),
                ..LoadPatch::default()
            },
            chat_pr_delivery: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    store.update_orchestrator_settings(&mcp(false)).unwrap();
    let before = store.orchestrator_settings().unwrap();
    assert!(!before.mcp.enabled);
    drop(store);

    run_migration_0077(&path);

    assert_eq!(column(&path), "1");
    assert_eq!(default_of(&path), "1");
    assert!(try_sql(&path, "DELETE FROM orchestrator_settings").is_err());
    let after = SqliteStore::new(&path)
        .unwrap()
        .orchestrator_settings()
        .unwrap();
    let mut expected = before.clone();
    expected.mcp.enabled = true;
    assert_eq!(after, expected);
}

#[test]
fn a_disable_persists_across_a_restart_and_later_patches() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store.update_orchestrator_settings(&mcp(false)).unwrap();
    drop(store);

    // A restart runs the migrations again. Only 0077 would turn the switch back on, and it has
    // already run, so the disable stays.
    let store = SqliteStore::new(&path).unwrap();
    assert!(!store.orchestrator_settings().unwrap().mcp.enabled);
    store
        .update_orchestrator_settings(&SettingsPatch {
            chat_pr_delivery: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert!(!store.orchestrator_settings().unwrap().mcp.enabled);
    drop(store);

    let store = SqliteStore::new(&path).unwrap();
    assert!(!store.orchestrator_settings().unwrap().mcp.enabled);
    assert_eq!(column(&path), "0");
}

#[test]
fn mcp_setting_changes_only_by_a_patch_that_names_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();

    // A change to a load limit leaves the setting on.
    store
        .update_orchestrator_settings(&SettingsPatch {
            load: LoadPatch {
                cpu: Some(70),
                ..LoadPatch::default()
            },
            ..SettingsPatch::default()
        })
        .unwrap();
    let after_load = store.orchestrator_settings().unwrap();
    assert!(after_load.mcp.enabled);

    // Naming it changes that field and nothing else.
    let after_off = store.update_orchestrator_settings(&mcp(false)).unwrap();
    let mut expected = after_load.clone();
    expected.mcp.enabled = false;
    assert_eq!(after_off, expected);
    assert_eq!(column(&path), "0");

    // A later change to another group keeps it off; naming it again turns it on.
    store
        .update_orchestrator_settings(&SettingsPatch {
            chat_pr_delivery: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert!(!store.orchestrator_settings().unwrap().mcp.enabled);
    assert!(
        store
            .update_orchestrator_settings(&mcp(true))
            .unwrap()
            .mcp
            .enabled
    );
    assert_eq!(column(&path), "1");
}
