//! Migrations 0040 and 0041 (DPES-1105 phase 3) applied to a database that already holds data.
//!
//! The database is built the way 0039 left it, with data present, and the store then opens it
//! and applies both migrations.

use std::fs;
use std::path::Path;

use orchestrator_core::supervision::{MonitoringMode, WakeLimits};
use orchestrator_store::{
    NewWakeRecord, Settle, SqliteStore, TurnTrigger, WakeKind, WakeOutcome, WakeState,
};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const PROPOSAL_DUMP: &str = "SELECT json_array(rowid, id, scope, turn_id, idx, kind, params_json, \
    digest, subject, depends_on, state, result_ref, error_code, created_at, updated_at) \
    FROM action_proposals ORDER BY rowid";

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn scalars(path: &Path, sql: &'static str) -> Vec<String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(sql)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

/// Builds the database as 0039 left it: only migrations up to 0039 applied, a changed load
/// limit, two proposals and three durable events. Returns the proposals as dumped.
fn database_at_0039(directory: &Path) -> Vec<String> {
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
        if version <= 39 {
            fs::copy(&entry, legacy_dir.join(entry.file_name().unwrap())).unwrap();
        }
    }
    runtime().block_on(async {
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
        assert_eq!(newest, 39);
        for sql in [
            "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
            "INSERT INTO tasks (id, project_id, state, contract_json, version) \
             VALUES ('task-a', 'p1', 'Queued', '{}', 1), ('task-b', 'p1', 'Queued', '{}', 1)",
            "UPDATE orchestrator_settings SET load_cpu_percent = 70",
            "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
            "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
             VALUES ('t1', 'conversation:global', 'completed', 'test-runtime', '1.0.0')",
            "INSERT INTO durable_events (task_id, kind, payload) VALUES ('task-a', 'task.transition', '{}')",
            "INSERT INTO durable_events (task_id, kind, payload) VALUES ('task-a', 'task.transition', '{}')",
            "INSERT INTO durable_events (task_id, kind, payload) VALUES ('task-b', 'task.transition', '{}')",
        ] {
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        }
        for (idx, id) in ["proposal-a", "proposal-b"].iter().enumerate() {
            sqlx::query(
                "INSERT INTO action_proposals \
                 (id, scope, turn_id, idx, kind, params_json, digest, subject) \
                 VALUES (?, 'conversation:global', 't1', ?, 'workstream.create', ?, ?, ?)",
            )
            .bind(*id)
            .bind(i64::try_from(idx).unwrap())
            .bind(format!(r#"{{"kind":"workstream.create","title":"{id}"}}"#))
            .bind(format!("{:064x}", idx + 1))
            .bind(format!("Create {id}"))
            .execute(&mut connection)
            .await
            .unwrap();
        }
        let proposals = sqlx::query_scalar::<_, String>(PROPOSAL_DUMP)
            .fetch_all(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        proposals
    })
}

#[test]
fn migrations_0040_and_0041_apply_on_a_copy_of_the_0039_schema() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let proposals = database_at_0039(directory.path());
    assert!(scalars(
        &path,
        "SELECT name FROM sqlite_master WHERE name = 'wake_records'"
    )
    .is_empty());

    let store = SqliteStore::new(&path).unwrap();
    assert_eq!(
        scalars(
            &path,
            "SELECT CAST(version AS TEXT) || ':' || CAST(success AS TEXT) \
             FROM _sqlx_migrations WHERE version IN (40, 41) ORDER BY version"
        ),
        vec!["40:1", "41:1"]
    );

    // The load limit and the proposals keep their values; the new columns hold defaults.
    let settings = store.orchestrator_settings().unwrap();
    assert_eq!(
        (settings.load.cpu, settings.load.memory, settings.load.disk),
        (70, 85, 90)
    );
    assert_eq!(settings.mode, MonitoringMode::On);
    assert_eq!(
        (
            settings.supervision.base_interval_secs,
            settings.supervision.min_interval_secs,
            settings.supervision.attempt_wall_minutes
        ),
        (600, 60, 120)
    );
    assert_eq!(settings.wake_limits, WakeLimits::default());
    assert_eq!(
        scalars(
            &path,
            "SELECT CAST(COUNT(*) AS TEXT) FROM orchestrator_settings"
        ),
        vec!["1"]
    );
    assert_eq!(scalars(&path, PROPOSAL_DUMP), proposals);

    // The cursor starts at the newest event, so history is never replayed.
    assert_eq!(store.wake_cursor().unwrap(), 3);
    assert_eq!(
        scalars(
            &path,
            "SELECT CAST(MAX(sequence) AS TEXT) FROM durable_events"
        ),
        vec!["3"]
    );

    // A turn from before the migration reads as a user turn.
    let turn = store.conversation_turn("t1").unwrap().unwrap();
    assert_eq!(turn.trigger, TurnTrigger::User);
}

#[test]
fn migration_0115_rebuilds_wake_records_preserving_rows_indexes_and_triggers() {
    let directory = tempfile::tempdir().unwrap();
    let legacy_dir = directory.path().join("legacy-migrations-0114");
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
        if version <= 114 {
            fs::copy(&entry, legacy_dir.join(entry.file_name().unwrap())).unwrap();
        }
    }
    let path = directory.path().join("store.sqlite");
    let dump_sql = "SELECT json_array(rowid, id, scope, event_kind, subject, dedupe_key, notice, \
        needs_model, state, outcome, skip_reason, batch_id, turn_id, attempts, anchor_sequence, \
        notify_reply, seen, task_id) FROM wake_records ORDER BY rowid";
    let before = runtime().block_on(async {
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
        for sql in [
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, task_id) VALUES \
             ('w-pend', 'conversation:global', 'work_check', 'work', 'k-pend', 'Pending check', 1, 'pending', 'task-1')",
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, batch_id, turn_id, attempts, task_id) VALUES \
             ('w-run', 'conversation:global', 'task_failed', 't2', 'k-run', 'Running check', 1, 'running', 'b-1', 'turn-1', 1, 'task-2')",
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, outcome, task_id) VALUES \
             ('w-done', 'conversation:global', 'work_check', 'work', 'k-done', 'Done check', 1, 'handled', 'replied', NULL)",
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, skip_reason, task_id) VALUES \
             ('w-skip', 'conversation:global', 'work_check', 'work', 'k-skip', 'Skipped check', 1, 'skipped', 'mode_off', 'task-3')",
        ] {
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        }
        sqlx::query_scalar::<_, String>(dump_sql)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    });

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(scalars(&path, dump_sql), before);
    assert_eq!(
        scalars(
            &path,
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'wake_records' \
             AND name NOT LIKE 'sqlite_autoindex_%' ORDER BY name"
        ),
        vec![
            "wake_records_by_batch",
            "wake_records_by_scope",
            "wake_records_by_state",
        ]
    );
    assert_eq!(
        scalars(
            &path,
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'wake_records' \
             ORDER BY name"
        ),
        vec![
            "wake_records_fixed_fields",
            "wake_records_gated_delete",
            "wake_records_notice_fixed",
            "wake_records_state_transitions",
        ]
    );
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, skip_reason) VALUES \
             ('w-unavail', 'conversation:global', 'work_check', 'work', 'k-unavail', 'Unavailable', 1, 'skipped', 'agent_unavailable')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        let invalid = sqlx::query(
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state, skip_reason) VALUES \
             ('w-bad', 'conversation:global', 'work_check', 'work', 'k-bad', 'Bad', 1, 'skipped', 'bogus_reason')",
        )
        .execute(&mut connection)
        .await;
        assert!(invalid.is_err());
    });
}

#[test]
fn migration_0116_admits_wake_origins_and_actors_and_keeps_the_event_rows() {
    let directory = tempfile::tempdir().unwrap();
    let legacy_dir = directory.path().join("legacy-migrations-0115");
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
        if version <= 115 {
            fs::copy(&entry, legacy_dir.join(entry.file_name().unwrap())).unwrap();
        }
    }
    let path = directory.path().join("store.sqlite");
    let digest = "a".repeat(64);
    let events_dump =
        "SELECT json_array(sequence, proposal_id, scope, from_state, to_state, actor, \
        digest) FROM action_proposal_events ORDER BY sequence";
    let before = runtime().block_on(async {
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
        sqlx::query(
            "INSERT INTO action_proposal_events (proposal_id, scope, from_state, to_state, actor, \
             digest) VALUES ('p-1', 'conversation:global', 'pending', 'approved', 'agent', ?)",
        )
        .bind(&digest)
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query_scalar::<_, String>(events_dump)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    });

    let _store = SqliteStore::new(&path).unwrap();
    assert_eq!(scalars(&path, events_dump), before);
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(&path)
            .foreign_keys(false);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO action_proposal_events (proposal_id, scope, from_state, to_state, actor, \
             digest) VALUES ('p-2', 'conversation:global', 'pending', 'approved', 'wake', ?)",
        )
        .bind(&digest)
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO task_origins (task_id, origin_kind, origin_ref, proposal_id) \
             VALUES ('t-1', 'wake_turn', 'wake-1', 'p-2')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        assert!(
            sqlx::query("UPDATE action_proposal_events SET actor = 'user'")
                .execute(&mut connection)
                .await
                .is_err()
        );
        assert!(sqlx::query(
            "INSERT INTO task_origins (task_id, origin_kind, origin_ref, proposal_id) \
             VALUES ('t-2', 'bogus', 'x', 'p-2')"
        )
        .execute(&mut connection)
        .await
        .is_err());
    });
    assert_eq!(
        scalars(
            &path,
            "SELECT name FROM sqlite_master WHERE type = 'trigger' AND tbl_name = 'action_proposal_events' \
             ORDER BY name"
        ),
        vec![
            "action_proposal_events_no_delete",
            "action_proposal_events_no_update",
        ]
    );
}

#[test]
fn migration_0153_adds_defer_until_preserving_existing_wake_records() {
    let directory = tempfile::tempdir().unwrap();
    let legacy_dir = directory.path().join("legacy-migrations-0152");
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
        if version <= 152 {
            fs::copy(&entry, legacy_dir.join(entry.file_name().unwrap())).unwrap();
        }
    }
    let path = directory.path().join("store.sqlite");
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
        sqlx::query(
            "INSERT INTO wake_records (id, scope, event_kind, subject, dedupe_key, notice, \
             needs_model, state) VALUES \
             ('w-existing', 'conversation:global', 'task_failed', 't1', 'k-existing', 'Task t1 failed.', 1, 'pending')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        connection.close().await.unwrap();
    });

    let store = SqliteStore::new(&path).unwrap();
    assert_eq!(
        scalars(
            &path,
            "SELECT CAST(version AS TEXT) || ':' || CAST(success AS TEXT) \
             FROM _sqlx_migrations WHERE version = 153"
        ),
        vec!["153:1"]
    );
    let pending = store.pending_wake_records().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "w-existing");
    assert_eq!(pending[0].defer_until, None);
}

#[test]
fn eligible_pending_wake_records_excludes_deferred_records_until_due() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let recorded = store
        .record_wake_events(
            &[
                NewWakeRecord {
                    scope: "conversation:global".to_owned(),
                    kind: WakeKind::TaskFailed,
                    subject: "t-1".to_owned(),
                    dedupe_key: "failed:t-1:1".to_owned(),
                    notice: "Task t-1 failed.".to_owned(),
                    needs_model: true,
                    stalled_task_id: None,
                    task_id: Some("t-1".to_owned()),
                },
                NewWakeRecord {
                    scope: "conversation:global".to_owned(),
                    kind: WakeKind::TaskFailed,
                    subject: "t-2".to_owned(),
                    dedupe_key: "failed:t-2:1".to_owned(),
                    notice: "Task t-2 failed.".to_owned(),
                    needs_model: true,
                    stalled_task_id: None,
                    task_id: Some("t-2".to_owned()),
                },
            ],
            MonitoringMode::On,
            0,
        )
        .unwrap();
    assert_eq!(recorded.len(), 2);
    let deferred_id = recorded[0].id.clone();
    let immediate_id = recorded[1].id.clone();

    let claimed = store
        .claim_wake_batch(
            "conversation:global",
            std::slice::from_ref(&deferred_id),
            "batch-defer",
            "turn-defer",
            true,
            1_000,
        )
        .unwrap();
    assert_eq!(claimed.len(), 1);

    let defer_until = "2026-12-07T23:10:00.000Z".to_owned();
    let changed = store
        .settle_wake_batch(
            "batch-defer",
            Settle::Requeue {
                count_attempt: false,
                defer_until: Some(defer_until.clone()),
            },
        )
        .unwrap();
    assert_eq!(changed, 1);

    // Before defer_until: pending_wake_records still includes it as pending,
    // while eligible_pending_wake_records excludes it.
    let all_pending = store.pending_wake_records().unwrap();
    assert_eq!(all_pending.len(), 2);
    let deferred_row = all_pending.iter().find(|r| r.id == deferred_id).unwrap();
    assert_eq!(deferred_row.state, WakeState::Pending);
    assert_eq!(
        deferred_row.defer_until.as_deref(),
        Some(defer_until.as_str())
    );

    let before = store
        .eligible_pending_wake_records("2026-12-07T23:09:59.999Z")
        .unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].id, immediate_id);

    // At/after defer_until: eligible_pending_wake_records includes both.
    let at_due = store
        .eligible_pending_wake_records("2026-12-07T23:10:00.000Z")
        .unwrap();
    assert_eq!(at_due.len(), 2);
    assert!(at_due.iter().any(|r| r.id == deferred_id));

    // Settling Handled keeps defer_until as is.
    store
        .claim_wake_batch(
            "conversation:global",
            std::slice::from_ref(&deferred_id),
            "batch-defer-2",
            "turn-defer-2",
            true,
            2_000,
        )
        .unwrap();
    store
        .settle_wake_batch("batch-defer-2", Settle::Handled(WakeOutcome::Replied))
        .unwrap();
    let (page, _) = store.wake_records_page("conversation:global", 10).unwrap();
    let handled = page.iter().find(|r| r.id == deferred_id).unwrap();
    assert_eq!(handled.state, WakeState::Handled);
    assert_eq!(handled.defer_until.as_deref(), Some(defer_until.as_str()));
}

#[test]
fn each_claim_of_a_wake_record_takes_a_new_claim_generation() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let recorded = store
        .record_wake_events(
            &[NewWakeRecord {
                scope: "conversation:global".to_owned(),
                kind: WakeKind::TaskFailed,
                subject: "t-1".to_owned(),
                dedupe_key: "failed:t-1:1".to_owned(),
                notice: "Task t-1 failed.".to_owned(),
                needs_model: true,
                stalled_task_id: None,
                task_id: Some("t-1".to_owned()),
            }],
            MonitoringMode::On,
            0,
        )
        .unwrap();
    let id = recorded[0].id.clone();
    assert_eq!(recorded[0].claims, 0);

    store
        .claim_wake_batch(
            "conversation:global",
            std::slice::from_ref(&id),
            "batch-1",
            "turn-1",
            true,
            1_000,
        )
        .unwrap();
    assert_eq!(store.running_wake_records().unwrap()[0].claims, 1);

    store
        .settle_wake_batch(
            "batch-1",
            Settle::Requeue {
                count_attempt: false,
                defer_until: None,
            },
        )
        .unwrap();
    store
        .claim_wake_batch(
            "conversation:global",
            std::slice::from_ref(&id),
            "batch-2",
            "turn-2",
            true,
            2_000,
        )
        .unwrap();
    assert_eq!(store.running_wake_records().unwrap()[0].claims, 2);
}
