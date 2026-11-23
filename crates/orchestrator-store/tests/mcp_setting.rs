//! The read-only MCP server setting (DPES-1105 phase 6b, migrations 0049 and 0077).
//!
//! The store's public API does the reads and writes. A second raw connection reads the column
//! back and tries the write the database itself must refuse.

use std::path::Path;

use orchestrator_store::{LoadPatch, McpPatch, SettingsPatch, SqliteStore};
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{Column, Connection, Row};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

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

async fn connect(path: &Path) -> sqlx::SqliteConnection {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap()
}

/// Migrates the way the store does on open, but stops after `target`, so an older schema can be kept.
fn migrate_to(path: &Path, target: i64) {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut connection)
            .await
            .unwrap();
        MIGRATOR.run_to(target, &mut connection).await.unwrap();
    });
}

/// Gives every column a value other than its default. A default would hide a value the rebuild
/// reset; the row comparison catches a column the rebuild dropped, by name.
fn set_non_default_settings(path: &Path) {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query(
            r#"UPDATE orchestrator_settings SET
                updated_at = '2026-01-02 03:04:05',
                load_cpu_percent = 70,
                load_memory_percent = 60,
                load_disk_percent = 75,
                monitoring_mode = 'quiet',
                base_interval_secs = 900,
                min_interval_secs = 30,
                wake_hourly_cap = 9,
                wake_daily_cap = 99,
                wake_daily_token_budget = 5000,
                attempt_wall_minutes = 90,
                wake_cursor = 7,
                chat_pr_delivery = 1,
                away_since_ms = 1000,
                brief_from_ms = 2000,
                brief_to_ms = 3000,
                mcp_server_enabled = 0,
                home_directory = '/opt/orchestrator/home',
                dispatch_defaults = '{"default_agent":"codex","providers":{}}',
                autonomous_actions = 0
               WHERE id = 1"#,
        )
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

/// A cell as text, whether it holds an integer, text or NULL.
fn cell(row: &SqliteRow, index: usize) -> String {
    match row.try_get::<Option<i64>, _>(index) {
        Ok(value) => format!("{value:?}"),
        Err(_) => format!("{:?}", row.try_get::<Option<String>, _>(index).unwrap()),
    }
}

/// Every column of the settings row as `name=value`, except the MCP switch the migration changes.
fn settings_row_without_mcp(path: &Path) -> Vec<String> {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        let rows = sqlx::query("SELECT * FROM orchestrator_settings")
            .fetch_all(&mut connection)
            .await
            .unwrap();
        rows.iter()
            .flat_map(|row| {
                row.columns()
                    .iter()
                    .enumerate()
                    .filter(|(_, column)| column.name() != "mcp_server_enabled")
                    .map(|(index, column)| format!("{}={}", column.name(), cell(row, index)))
            })
            .collect()
    })
}

#[test]
fn the_migration_turns_an_off_row_on_and_keeps_every_other_setting() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    migrate_to(&path, 76);
    assert_eq!(default_of(&path), "0");
    set_non_default_settings(&path);
    assert_eq!(column(&path), "0");
    let before = settings_row_without_mcp(&path);
    assert!(before.contains(&"wake_cursor=Some(7)".to_owned()));
    assert!(before.contains(&"autonomous_actions=Some(0)".to_owned()));

    migrate_to(&path, 77);

    assert_eq!(column(&path), "1");
    assert_eq!(default_of(&path), "1");
    assert_eq!(settings_row_without_mcp(&path), before);
    for sql in [
        "UPDATE orchestrator_settings SET load_cpu_percent = 49 WHERE id = 1",
        "UPDATE orchestrator_settings SET load_memory_percent = 101 WHERE id = 1",
        "UPDATE orchestrator_settings SET load_disk_percent = 10 WHERE id = 1",
        "UPDATE orchestrator_settings SET monitoring_mode = 'sleeping' WHERE id = 1",
        "UPDATE orchestrator_settings SET base_interval_secs = 59 WHERE id = 1",
        "UPDATE orchestrator_settings SET min_interval_secs = 9 WHERE id = 1",
        "UPDATE orchestrator_settings SET wake_hourly_cap = 0 WHERE id = 1",
        "UPDATE orchestrator_settings SET wake_daily_cap = 10001 WHERE id = 1",
        "UPDATE orchestrator_settings SET wake_daily_token_budget = 0 WHERE id = 1",
        "UPDATE orchestrator_settings SET attempt_wall_minutes = 4 WHERE id = 1",
        "UPDATE orchestrator_settings SET wake_cursor = -1 WHERE id = 1",
        "UPDATE orchestrator_settings SET chat_pr_delivery = 2 WHERE id = 1",
        "UPDATE orchestrator_settings SET autonomous_actions = 2 WHERE id = 1",
        "UPDATE orchestrator_settings SET away_since_ms = -1 WHERE id = 1",
        "UPDATE orchestrator_settings SET brief_from_ms = -1 WHERE id = 1",
        "UPDATE orchestrator_settings SET brief_to_ms = -1 WHERE id = 1",
        "UPDATE orchestrator_settings SET home_directory = '' WHERE id = 1",
        "UPDATE orchestrator_settings SET id = 2 WHERE id = 1",
    ] {
        let Err(error) = try_sql(&path, sql) else {
            panic!("`{sql}` must be refused by the rebuilt table");
        };
        assert!(
            error.to_string().contains("CHECK constraint failed"),
            "`{sql}` must fail its CHECK constraint, got: {error}"
        );
    }
    assert!(try_sql(&path, "DELETE FROM orchestrator_settings").is_err());
    assert!(
        SqliteStore::new(&path)
            .unwrap()
            .orchestrator_settings()
            .unwrap()
            .mcp
            .enabled
    );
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
