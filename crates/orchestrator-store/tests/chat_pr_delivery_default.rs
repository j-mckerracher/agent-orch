//! Chat delivery and automatic pull request defaults.
//!
//! Migration 0081 turns the switch on for every install, including one the user switched off. The
//! store's public API does the reads and writes. A raw connection runs the migration up to a given
//! version, so the upgrade can be checked against the real SQL.

use std::path::Path;

use orchestrator_store::{SettingsPatch, SqliteStore};
use sqlx::sqlite::{SqliteConnectOptions, SqliteRow};
use sqlx::{Column, Connection, Row};

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

async fn connect(path: &Path) -> sqlx::SqliteConnection {
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true);
    sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap()
}

/// Runs one statement on a second connection and reports whether the database took it.
fn try_sql(path: &Path, sql: &'static str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query(sql).execute(&mut connection).await?;
        Ok::<(), sqlx::Error>(())
    })
}

/// The switch as the column stores it, read on a second connection.
fn column(path: &Path) -> String {
    runtime().block_on(async {
        let mut connection = connect(path).await;
        sqlx::query_scalar::<_, String>(
            "SELECT CAST(chat_pr_delivery AS TEXT) FROM orchestrator_settings WHERE id = 1",
        )
        .fetch_one(&mut connection)
        .await
        .unwrap()
    })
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

#[test]
fn automatic_pr_upgrade_respects_a_recorded_opt_out() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    migrate_to(&path, 166);
    try_sql(
        &path,
        r#"INSERT INTO process_audit (kind, payload)
           VALUES ('settings.changed', '{"setting":"auto_create_pull_requests","new_value":false}')"#,
    )
    .unwrap();
    let settings = SqliteStore::new(&path)
        .unwrap()
        .orchestrator_settings()
        .unwrap();
    assert!(!settings.auto_create_pull_requests);
    assert!(settings.chat_pr_delivery);
}

#[test]
fn automatic_pr_upgrade_does_not_publish_a_backlog() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    migrate_to(&path, 166);
    try_sql(
        &path,
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/repo', '{}')",
    )
    .unwrap();
    try_sql(
        &path,
        r#"INSERT INTO tasks (id, project_id, state, contract_json, version)
           VALUES ('t1', 'p1', '"Succeeded"', '{"delivery":"PullRequest"}', 1)"#,
    )
    .unwrap();
    let store = SqliteStore::new(&path).unwrap();
    assert!(
        !store
            .orchestrator_settings()
            .unwrap()
            .auto_create_pull_requests
    );
    assert_eq!(
        store.local_pull_request_task_page(0, 10).unwrap(),
        [(1, "t1".to_owned())]
    );
}

/// Gives every other setting a value other than its default, and the switch the value an
/// explicit "off" leaves behind, so the upgrade has something to keep.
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
                chat_pr_delivery = 0,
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

/// Every column of the settings row as `name=value`, except the switch the migration changes.
fn settings_row_without_chat_pr(path: &Path) -> Vec<String> {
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
                    .filter(|(_, column)| column.name() != "chat_pr_delivery")
                    .map(|(index, column)| format!("{}={}", column.name(), cell(row, index)))
            })
            .collect()
    })
}

fn chat_pr(enabled: bool) -> SettingsPatch {
    SettingsPatch {
        chat_pr_delivery: Some(enabled),
        ..SettingsPatch::default()
    }
}

#[test]
fn chat_pr_delivery_is_on_for_a_fresh_install_and_the_column_keeps_zero_or_one() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    assert!(store.orchestrator_settings().unwrap().chat_pr_delivery);
    assert_eq!(column(&path), "1");
    assert!(try_sql(
        &path,
        "UPDATE orchestrator_settings SET chat_pr_delivery = 2"
    )
    .is_err());
    assert_eq!(column(&path), "1");
}

#[test]
fn the_migration_turns_an_off_setting_on_and_changes_no_other_column() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    migrate_to(&path, 80);
    set_non_default_settings(&path);
    assert_eq!(column(&path), "0");
    let before = settings_row_without_chat_pr(&path);
    assert!(before.contains(&"wake_cursor=Some(7)".to_owned()));
    assert!(before.contains(&"autonomous_actions=Some(0)".to_owned()));
    assert!(before.contains(&"mcp_server_enabled=Some(0)".to_owned()));

    migrate_to(&path, 81);

    assert_eq!(column(&path), "1");
    assert_eq!(settings_row_without_chat_pr(&path), before);
    assert!(
        SqliteStore::new(&path)
            .unwrap()
            .orchestrator_settings()
            .unwrap()
            .chat_pr_delivery
    );
}

#[test]
fn a_disable_persists_across_a_restart_and_later_patches() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store.update_orchestrator_settings(&chat_pr(false)).unwrap();
    drop(store);

    let store = SqliteStore::new(&path).unwrap();
    assert!(!store.orchestrator_settings().unwrap().chat_pr_delivery);
    assert_eq!(column(&path), "0");
    store
        .update_orchestrator_settings(&SettingsPatch {
            autonomous_actions: Some(false),
            ..SettingsPatch::default()
        })
        .unwrap();
    drop(store);

    let store = SqliteStore::new(&path).unwrap();
    assert!(!store.orchestrator_settings().unwrap().chat_pr_delivery);
    assert_eq!(column(&path), "0");
}
