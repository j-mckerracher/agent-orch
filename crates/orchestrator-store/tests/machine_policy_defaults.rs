//! The machine-wide task policy (DPES-692, migration 0090): a mode and its checks in the
//! settings row, the bottom layer under a project's row and a task's own choice.

use std::fs;
use std::io;
use std::path::Path;

use orchestrator_core::policy_layers::PolicyDefaults;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_store::{SettingsPatch, SqliteStore, StoreError};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn open(directory: &Path) -> SqliteStore {
    SqliteStore::new(&directory.join("store.sqlite")).unwrap()
}

fn commands() -> Vec<Vec<String>> {
    vec![vec!["cargo".to_owned(), "test".to_owned()]]
}

/// Builds the database as 0089 left it: the migrations up to 0089 applied, and no others.
fn database_at_0089(directory: &Path) {
    let legacy_dir = directory.join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let version: u32 = entry
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .split('_')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        if version <= 89 {
            fs::copy(&entry, legacy_dir.join(entry.file_name().unwrap())).unwrap();
        }
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let options = SqliteConnectOptions::new()
                .filename(directory.join("store.sqlite"))
                .create_if_missing(true)
                .foreign_keys(true);
            let mut connection = sqlx::SqliteConnection::connect_with(&options)
                .await
                .unwrap();
            Migrator::new(legacy_dir.as_path())
                .await
                .unwrap()
                .run(&mut connection)
                .await
                .unwrap();
            let newest: i64 = sqlx::query_scalar("SELECT MAX(version) FROM _sqlx_migrations")
                .fetch_one(&mut connection)
                .await
                .unwrap();
            assert_eq!(newest, 89);
            connection.close().await.unwrap();
        });
}

#[test]
fn a_legacy_database_without_machine_policy_gets_direct_pr_delivery() {
    let directory = tempfile::tempdir().unwrap();
    database_at_0089(directory.path());
    let store = open(directory.path());
    assert_eq!(
        store.orchestrator_settings().unwrap().policy_defaults,
        PolicyDefaults {
            mode: ProjectMode::DirectPr,
            checks: Vec::new(),
        }
    );
}

#[test]
fn the_machine_policy_round_trips_and_a_patch_for_another_group_keeps_it() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let policy = PolicyDefaults {
        mode: ProjectMode::NoMistakes,
        checks: commands(),
    };
    let stored = store
        .update_orchestrator_settings(&SettingsPatch {
            policy_defaults: Some(policy.clone()),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(stored.policy_defaults, policy);
    store
        .update_orchestrator_settings(&SettingsPatch {
            chat_pr_delivery: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    drop(store);
    let reopened = open(directory.path());
    assert_eq!(
        reopened.orchestrator_settings().unwrap().policy_defaults,
        policy
    );
}

#[test]
fn a_no_mistakes_machine_policy_without_checks_is_refused_and_nothing_is_written() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let refused = store.update_orchestrator_settings(&SettingsPatch {
        policy_defaults: Some(PolicyDefaults {
            mode: ProjectMode::NoMistakes,
            checks: Vec::new(),
        }),
        ..SettingsPatch::default()
    });
    assert!(matches!(
        refused,
        Err(StoreError::Io(ref error)) if error.kind() == io::ErrorKind::InvalidInput
    ));
    assert_eq!(
        store.orchestrator_settings().unwrap().policy_defaults,
        PolicyDefaults {
            mode: ProjectMode::DirectPr,
            checks: Vec::new(),
        }
    );
}
