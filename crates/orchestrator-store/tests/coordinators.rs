//! Migrations 0070, 0071 and 0103 apply to an older database and keep every row it holds.
//!
//! Each test builds a database as it was before the migration, seeds it with raw SQL, and opens
//! it with the store. A raw second connection tries the writes the database must refuse.

use std::fs;
use std::path::Path;

use orchestrator_store::SqliteStore;
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn try_sql(path: &Path, sql: &str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        // Test-only helper: every statement passed in is a literal written in this file.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await?;
        Ok::<(), sqlx::Error>(())
    })
}

fn scalars(path: &Path, statement: &'static str) -> Vec<String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(statement)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

#[test]
fn migrations_0070_and_0071_apply_to_a_0069_style_database_and_keep_every_row() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 70 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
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
        connection.close().await.unwrap();
    });
    for statement in [
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
         VALUES ('t1', 'p1', NULL, '\"Queued\"', '{}', 1)",
        "INSERT INTO coordinator_scopes (project_id, removed) VALUES ('p1', 0)",
        "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
        "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
         VALUES ('turn-1', 'conversation:global', 'completed', 'test-runtime', '1.0.0')",
        "INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, subject) \
         VALUES ('pr1', 'conversation:global', 'turn-1', 0, 'task.message', '{}', \
                 '0000000000000000000000000000000000000000000000000000000000000001', 's')",
        "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
         needs_model, state) VALUES ('w1', 'conversation:global', 'worker_blocked', 't1', \
         'wait:t1:1', 'Task t1 waits.', 1, 'pending')",
        "INSERT INTO decision_holds (id, subject_kind, subject_id, set_by, question, options_json) \
         VALUES ('q1', 'question', 't1', 'worker', 'Which?', '[]')",
    ] {
        try_sql(&path, statement).unwrap();
    }
    let dump = |path: &Path| -> Vec<Vec<String>> {
        [
            "SELECT json_array(rowid, id, kind, state, grant_tried) FROM action_proposals \
             ORDER BY rowid",
            "SELECT json_array(rowid, id, event_kind, state, notice) FROM wake_records \
             ORDER BY rowid",
            "SELECT json_array(rowid, id, subject_kind, state) FROM decision_holds ORDER BY rowid",
            "SELECT json_array(rowid, id, state) FROM tasks ORDER BY rowid",
        ]
        .into_iter()
        .map(|statement| scalars(path, statement))
        .collect()
    };
    let before = dump(&path);
    let new_kind = "INSERT INTO action_proposals \
         (id, scope, turn_id, idx, kind, params_json, digest, subject) \
         VALUES ('pr2', 'conversation:global', 'turn-1', 1, 'coordinator.route', '{}', \
                 '0000000000000000000000000000000000000000000000000000000000000002', 's')";
    let new_wake = "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, \
         notice, needs_model, state) VALUES ('w2', 'conversation:global', \
         'coordinator_report', 'rep-1', 'coordinator_report:rep-1', 'A report.', 1, 'pending')";
    assert!(try_sql(&path, new_kind).is_err());
    assert!(try_sql(&path, new_wake).is_err());

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(dump(&path), before);
    // Migration 0142 retires the coordinator the database held.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(project_id, removed) FROM coordinator_scopes"
        ),
        [r#"["p1",1]"#]
    );
    try_sql(&path, new_kind).unwrap();
    try_sql(&path, new_wake).unwrap();
    // The old rules came back with the rebuilt tables.
    assert!(try_sql(&path, "DELETE FROM action_proposals WHERE id = 'pr1'").is_err());
    assert!(try_sql(&path, "UPDATE action_proposals SET kind = 'task.retry'").is_err());
    assert!(try_sql(&path, "DELETE FROM wake_records").is_err());
    assert!(try_sql(&path, "UPDATE wake_records SET event_kind = 'task_failed'").is_err());
    assert!(try_sql(
        &path,
        "INSERT INTO decision_holds (id, subject_kind, subject_id, until_date, until_ms, set_by) \
         VALUES ('h2', 'proposal', 'missing', '2026-11-18', 1795046399999, 'user')"
    )
    .is_err());
    // An existing task has no owner, and the coordinator row has no scope sentence.
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(coordinator_project_id, routed_request_id) FROM tasks"
        ),
        ["[null,null]"]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(scope_sentence) FROM coordinator_scopes"
        ),
        ["[null]"]
    );
}

#[test]
fn migration_0103_preserves_seeded_project_requests_and_reports() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let legacy_dir = directory.path().join("pre-0103-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version < 103 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
        }
    }
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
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
        connection.close().await.unwrap();
    });
    for statement in [
        "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
        "INSERT INTO coordinator_scopes (project_id, removed) VALUES ('p1', 0)",
        "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
        "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
         VALUES ('turn-1', 'conversation:global', 'completed', 'test-runtime', '1.0.0')",
        "INSERT INTO action_proposals (id, scope, turn_id, idx, kind, params_json, digest, subject, state) \
         VALUES ('pr-route', 'conversation:global', 'turn-1', 0, 'coordinator.route', '{}', \
                 '0000000000000000000000000000000000000000000000000000000000000010', 's1', 'executed')",
        "INSERT INTO routed_requests (id, project_id, work, origin_proposal_id, woken) \
         VALUES ('r-legacy', 'p1', 'Ship the legacy fix.', 'pr-route', 1)",
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, coordinator_project_id, routed_request_id) \
         VALUES ('t-legacy', 'p1', NULL, '\"Queued\"', '{}', 1, 'p1', 'r-legacy')",
        "INSERT INTO coordinator_reports (id, project_id, author, verb, request_id, task_id, woken) \
         VALUES ('rep-legacy', 'p1', 'daemon', 'task_ready', 'r-legacy', 't-legacy', 1)",
    ] {
        try_sql(&path, statement).unwrap();
    }
    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, project_id, work) FROM routed_requests ORDER BY id"
        ),
        [r#"["r-legacy","p1","Ship the legacy fix."]"#]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(id, project_id, author, verb, request_id, task_id) \
             FROM coordinator_reports ORDER BY id"
        ),
        [r#"["rep-legacy","p1","daemon","task_ready","r-legacy","t-legacy"]"#]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT json_array(coordinator_project_id, routed_request_id) FROM tasks \
             WHERE id = 't-legacy'"
        ),
        [r#"["p1","r-legacy"]"#]
    );
}
