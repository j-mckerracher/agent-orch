//! Retention and storage (DPES-1220, migration 0087): what each prune removes and what it keeps,
//! the database cap, the preview, the usage report, and a finished task's pruned record.
//!
//! Ages are simulated against the database's own clock, which stamps `created_at`. A cutoff of
//! N days past now makes every row written "now" N days old.

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_core::knowledge::{DocumentKind, KnowledgeOwner};
use orchestrator_core::memory::{MemoryKind, MemoryScope};
use orchestrator_core::retention::{RetentionSettings, DAY_MS};
use orchestrator_core::workstream::Workstream;
use orchestrator_core::Project;
use orchestrator_store::{
    ConversationTarget, DecisionRecord, DocumentInput, DocumentWriter, MemoryWriter, MessageAuthor,
    NewAttachment, SessionHandoff, SettingsPatch, SqliteStore, StoreError, TurnOutcome,
    TurnTrigger, WaitError,
};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Runs one statement on a second connection and reports whether the database took it.
fn try_sql(path: &Path, sql: &str) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options).await?;
        // Test-only helper: every statement passed in is written in this file.
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(&mut connection)
            .await?;
        Ok::<(), sqlx::Error>(())
    })
}

/// Runs the statements in order on one connection, in one transaction.
fn execute_all(path: &Path, statements: &[String]) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query("BEGIN").execute(&mut connection).await.unwrap();
        for statement in statements {
            // Test-only helper: every statement is built in this file.
            sqlx::query(sqlx::AssertSqlSafe(statement.clone()))
                .execute(&mut connection)
                .await
                .unwrap();
        }
        sqlx::query("COMMIT")
            .execute(&mut connection)
            .await
            .unwrap();
    });
}

fn scalar(path: &Path, statement: &str) -> i64 {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(statement.to_owned()))
            .fetch_one(&mut connection)
            .await
            .unwrap()
    })
}

fn strings(path: &Path, statement: &str) -> Vec<String> {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(statement.to_owned()))
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

/// The database's own clock in milliseconds. Its timestamps are read against this clock.
fn db_now_ms(path: &Path) -> u64 {
    let seconds = scalar(path, "SELECT CAST(strftime('%s', 'now') AS INTEGER)");
    u64::try_from(seconds).unwrap() * 1000
}

fn store_with_project(directory: &Path) -> (SqliteStore, PathBuf) {
    let path = directory.join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    store
        .register_project(&Project {
            id: "p1".to_owned(),
            root_path: "/work/p1".to_owned(),
            settings: serde_json::json!({}),
        })
        .unwrap();
    (store, path)
}

fn retention(change: impl FnOnce(&mut RetentionSettings)) -> SettingsPatch {
    let mut settings = RetentionSettings::default();
    change(&mut settings);
    SettingsPatch {
        retention: Some(settings),
        ..SettingsPatch::default()
    }
}

/// One completed exchange in the global conversation: a message, a reply and the completion.
fn exchange(store: &SqliteStore, turn: &str, question: &str, answer: &str) {
    let global = ConversationTarget::Global;
    store
        .begin_conversation_turn(&global, turn, question, "runtime", "1.0.0")
        .unwrap();
    store.append_reply_chunk(turn, answer).unwrap();
    store
        .finish_conversation_turn(turn, &TurnOutcome::Completed)
        .unwrap();
}

/// Raw rows of `count` completed exchanges in the global conversation, which must exist already.
fn raw_exchanges(count: usize, reply: &str) -> Vec<String> {
    let mut statements = Vec::new();
    for n in 0..count {
        let turn = format!("u{n:03}");
        statements.push(format!(
            "INSERT INTO conversation_turns (id, conversation_id, state, runtime_name, runtime_version) \
             VALUES ('{turn}', 'conversation:global', 'completed', 'runtime', '1.0.0')"
        ));
        statements.push(format!(
            "INSERT INTO conversation_entries (id, conversation_id, turn_id, kind, author, body) \
             VALUES ('{turn}:user', 'conversation:global', '{turn}', 'user_message', 'user', 'Question.')"
        ));
        statements.push(format!(
            "INSERT INTO conversation_entries (id, conversation_id, turn_id, kind, author, body) \
             VALUES ('{turn}:reply', 'conversation:global', '{turn}', 'reply_chunk', 'orchestrator', '{reply}')"
        ));
        statements.push(format!(
            "INSERT INTO conversation_entries (id, conversation_id, turn_id, kind, author, body) \
             VALUES ('{turn}:done', 'conversation:global', '{turn}', 'turn_completed', 'system', '')"
        ));
    }
    statements
}

fn decision(id: &str, task: Option<&str>, workstream: Option<&str>, at: u64) -> DecisionRecord {
    DecisionRecord {
        id: id.to_owned(),
        scope_kind: "global".to_owned(),
        scope_id: None,
        task_id: task.map(str::to_owned),
        workstream_id: workstream.map(str::to_owned),
        actor: "orchestrator".to_owned(),
        decision: "task.archive".to_owned(),
        reason: Some("Archived.".to_owned()),
        created_at_ms: at,
    }
}

fn handoff(id: &str, scope: (&str, Option<&str>), at: u64) -> SessionHandoff {
    SessionHandoff {
        id: id.to_owned(),
        scope_kind: scope.0.to_owned(),
        scope_id: scope.1.map(str::to_owned),
        agent: "codex".to_owned(),
        model: None,
        reason: "idle".to_owned(),
        summary: "Finished the parser.".to_owned(),
        created_at_ms: at,
    }
}

#[test]
fn dbstat_is_compiled_into_the_bundled_sqlite() {
    let directory = tempfile::tempdir().unwrap();
    let (_store, path) = store_with_project(directory.path());
    assert!(scalar(&path, "SELECT COUNT(*) FROM dbstat") >= 1);
}

#[test]
fn usage_names_each_kind_and_orchestrator_from_the_rows_that_are_there() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    exchange(&store, "t1", "hello there", "hi");
    store.append_session_thinking("s1", "pondering").unwrap();
    store
        .record_decision(&decision("d1", None, None, 1))
        .unwrap();
    let now = db_now_ms(&path);
    store
        .record_worktree_use("/work/p1/slot-1", "p1", now)
        .unwrap();

    let usage = store.storage_usage(now, &[]).unwrap();
    let kind = |name: &str| usage.by_kind.iter().find(|k| k.kind == name).unwrap();
    assert_eq!(kind("conversation_entries").rows, 3);
    assert!(kind("conversation_entries").bytes > 0);
    assert_eq!(kind("session_activity").rows, 1);
    assert_eq!(kind("decision_log").rows, 1);
    assert_eq!(
        usage
            .by_kind
            .iter()
            .map(|k| k.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "conversation_entries",
            "session_activity",
            "decision_log",
            "session_handoffs",
            "memory",
            "tasks",
            "other",
        ]
    );
    assert!(usage.database_bytes > 0);
    let global = usage
        .by_orchestrator
        .iter()
        .find(|o| o.target_kind == "global")
        .unwrap();
    assert_eq!((global.entries, global.target_id.as_deref()), (3, None));
    assert_eq!(usage.cap_mb, Some(250));
    assert!(!usage.cap_exceeded_protected_only);
    assert_eq!(usage.worktrees_by_repo.len(), 1);
    assert_eq!(usage.worktrees_by_repo[0].project_name, "p1");
    assert_eq!(usage.worktrees_by_repo[0].slot_count, 1);
}

#[test]
fn transcripts_older_than_the_cutoff_go_but_the_newest_user_exchanges_stay_and_a_second_pass_changes_nothing(
) {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    for n in 0..25 {
        exchange(&store, &format!("u{n:02}"), "Question.", "Answer.");
    }
    let now = db_now_ms(&path);

    // Ten days old is inside the 90-day cutoff: nothing goes.
    assert_eq!(
        store
            .storage_cleanup(now + 10 * DAY_MS, &[])
            .unwrap()
            .transcript_rows_removed,
        0
    );

    // A hundred days on, every exchange is past the cutoff. The newest twenty user messages are
    // protected, so the five oldest exchanges go: three rows each.
    let report = store.storage_cleanup(now + 100 * DAY_MS, &[]).unwrap();
    assert_eq!(report.transcript_rows_removed, 15);
    let remaining = strings(
        &path,
        "SELECT turn_id FROM conversation_entries WHERE kind = 'user_message' ORDER BY sequence",
    );
    assert_eq!(remaining.len(), 20);
    assert_eq!(remaining[0], "u05");
    let marker = store
        .conversation_retention_status(&ConversationTarget::Global)
        .unwrap()
        .unwrap();
    assert_eq!((marker.pruned_count, marker.retention_days), (15, Some(90)));

    // A second pass finds nothing new and changes no marker.
    assert_eq!(
        store
            .storage_cleanup(now + 100 * DAY_MS, &[])
            .unwrap()
            .transcript_rows_removed,
        0
    );
    assert_eq!(
        store
            .conversation_retention_status(&ConversationTarget::Global)
            .unwrap()
            .unwrap()
            .pruned_count,
        15
    );
}

#[test]
fn a_pruned_message_takes_its_images_and_the_preview_and_usage_count_them() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let global = ConversationTarget::Global;
    // The oldest exchange and the newest each carry a 1000-byte image.
    for n in 0..25 {
        let turn = format!("u{n:02}");
        let images = if n == 0 || n == 24 {
            vec![NewAttachment {
                mime_type: "image/png".to_owned(),
                bytes: vec![7; 1000],
            }]
        } else {
            Vec::new()
        };
        store
            .begin_conversation_turn_as(
                &global,
                &turn,
                "Question.",
                "runtime",
                "1.0.0",
                TurnTrigger::User,
                images,
            )
            .unwrap();
        store.append_reply_chunk(&turn, "Answer.").unwrap();
        store
            .finish_conversation_turn(&turn, &TurnOutcome::Completed)
            .unwrap();
    }
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM conversation_attachments"),
        2
    );
    let now = db_now_ms(&path) + 100 * DAY_MS;
    let text_bytes = scalar(
        &path,
        "SELECT COALESCE(SUM(LENGTH(CAST(body AS BLOB))), 0) FROM conversation_entries",
    );
    let pruned_text_bytes = scalar(
        &path,
        "SELECT COALESCE(SUM(LENGTH(CAST(body AS BLOB))), 0) FROM conversation_entries \
         WHERE turn_id IN ('u00', 'u01', 'u02', 'u03', 'u04')",
    );

    // The preview counts the five pruned exchanges and the image of the oldest.
    let preview = store
        .preview_retention(&RetentionSettings::default(), now, &[])
        .unwrap();
    let estimated = preview
        .items
        .iter()
        .find(|item| item.kind == "conversation_entries")
        .unwrap()
        .estimated_bytes;
    assert_eq!(estimated, u64::try_from(pruned_text_bytes + 1000).unwrap());

    // The usage report counts both images with the conversation they belong to.
    let usage = store.storage_usage(now, &[]).unwrap();
    let global_usage = usage
        .by_orchestrator
        .iter()
        .find(|o| o.target_kind == "global")
        .unwrap();
    assert_eq!(
        global_usage.bytes,
        u64::try_from(text_bytes + 2000).unwrap()
    );

    // The cleanup removes the five oldest exchanges with the oldest image. The newest image is
    // protected with its exchange.
    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.transcript_rows_removed, 15);
    assert_eq!(
        strings(&path, "SELECT turn_id FROM conversation_attachments"),
        vec!["u24"]
    );
}

#[test]
fn agent_activity_older_than_its_cutoff_goes_except_for_active_sessions() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    store
        .append_session_thinking("s-done", "old thought")
        .unwrap();
    store
        .append_session_tool_started("s-done", "tool-1", "Read", "file")
        .unwrap();
    store
        .append_session_thinking("s-live", "current thought")
        .unwrap();
    let now = db_now_ms(&path);

    // Inside the 14-day window nothing goes.
    assert_eq!(
        store
            .storage_cleanup(now + 10 * DAY_MS, &[])
            .unwrap()
            .activity_rows_removed,
        0
    );
    // Past it, the finished session's rows go and the active session keeps its one row.
    let report = store
        .storage_cleanup(now + 30 * DAY_MS, &["s-live".to_owned()])
        .unwrap();
    assert_eq!(report.activity_rows_removed, 2);
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM session_activity WHERE session_id = 's-live'"
        ),
        1
    );
}

#[test]
fn old_decisions_go_unless_their_task_or_workstream_is_still_open() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    execute_all(
        &path,
        &[
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) VALUES ('t-open', 'p1', NULL, '\"Queued\"', '{}', 1)".to_owned(),
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, archived_at) VALUES ('t-done', 'p1', NULL, '\"Succeeded\"', '{}', 1, CURRENT_TIMESTAMP)".to_owned(),
            "INSERT INTO workstreams (id, title, summary, state, revision) VALUES ('ws-open', 'Open', '', 'active', 1), ('ws-closed', 'Closed', '', 'archived', 1)".to_owned(),
        ],
    );
    let now = db_now_ms(&path);
    let old = now - 200 * DAY_MS;
    store
        .record_decision(&decision("d-task-open", Some("t-open"), None, old))
        .unwrap();
    store
        .record_decision(&decision("d-task-done", Some("t-done"), None, old))
        .unwrap();
    store
        .record_decision(&decision("d-ws-open", None, Some("ws-open"), old))
        .unwrap();
    store
        .record_decision(&decision("d-ws-closed", None, Some("ws-closed"), old))
        .unwrap();
    store
        .record_decision(&decision("d-none", None, None, old))
        .unwrap();
    store
        .record_decision(&decision("d-recent", Some("t-open"), None, now))
        .unwrap();

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.decision_rows_removed, 3);
    assert_eq!(
        strings(&path, "SELECT id FROM decision_log ORDER BY id"),
        ["d-recent", "d-task-open", "d-ws-open"]
    );
    assert_eq!(
        store
            .storage_cleanup(now, &[])
            .unwrap()
            .decision_rows_removed,
        0
    );
}

#[test]
fn session_handoffs_keep_the_newest_per_scope_and_never_zero() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _path) = store_with_project(directory.path());
    for n in 1..=7 {
        store
            .record_session_handoff(&handoff(&format!("g{n}"), ("global", None), n))
            .unwrap();
    }
    for n in 1..=2 {
        store
            .record_session_handoff(&handoff(&format!("w{n}"), ("workstream", Some("ws-1")), n))
            .unwrap();
    }
    store
        .update_orchestrator_settings(&retention(|s| s.session_handoffs_keep = 1))
        .unwrap();

    // The newest of each scope stays: six global handoffs and one workstream handoff go.
    let report = store.storage_cleanup(10, &[]).unwrap();
    assert_eq!(report.handoffs_removed, 7);
    assert_eq!(
        store
            .latest_session_handoff("global", None)
            .unwrap()
            .unwrap()
            .id,
        "g7"
    );
    assert_eq!(
        store
            .session_handoffs("workstream", Some("ws-1"))
            .unwrap()
            .iter()
            .map(|h| h.id.as_str())
            .collect::<Vec<_>>(),
        ["w2"]
    );
    assert_eq!(store.storage_cleanup(10, &[]).unwrap().handoffs_removed, 0);

    let refused = store
        .update_orchestrator_settings(&retention(|s| s.session_handoffs_keep = 0))
        .unwrap_err();
    assert!(matches!(
        &refused,
        StoreError::Io(cause) if cause.kind() == std::io::ErrorKind::InvalidInput
    ));
}

#[test]
fn brief_versions_beyond_the_newest_go_and_preference_versions_never_do() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let global = MemoryScope::Global;
    for version in 1..=5 {
        store
            .set_memory_entry(
                MemoryKind::StandingBrief,
                &global,
                "brief",
                &format!("Brief version {version}."),
                MemoryWriter::Orchestrator,
                version,
            )
            .unwrap();
    }
    for version in 1..=3 {
        store
            .set_memory_entry(
                MemoryKind::Preference,
                &global,
                "pr-size",
                &format!("Preference {version}."),
                MemoryWriter::User,
                version,
            )
            .unwrap();
    }
    store
        .update_orchestrator_settings(&retention(|s| s.brief_versions_keep = 1))
        .unwrap();

    let now = db_now_ms(&path);
    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.brief_versions_removed, 3);
    let kept = store
        .memory_archive(MemoryKind::StandingBrief, &global)
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].text, "Brief version 4.");
    assert_eq!(
        store
            .memory_entries(MemoryKind::StandingBrief, &global)
            .unwrap()[0]
            .text,
        "Brief version 5."
    );
    assert_eq!(
        store
            .memory_archive(MemoryKind::Preference, &global)
            .unwrap()
            .len(),
        2
    );
    assert!(try_sql(
        &path,
        "DELETE FROM memory_archive WHERE kind = 'preference'"
    )
    .is_err());
    assert_eq!(
        store
            .storage_cleanup(now, &[])
            .unwrap()
            .brief_versions_removed,
        0
    );
}

#[test]
fn a_finished_archived_task_loses_its_activity_and_notes_but_keeps_its_row_and_audit_and_refuses_a_follow_up(
) {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let long_ago = "strftime('%Y-%m-%d %H:%M:%S', 'now', '-200 days')";
    let statements = [
        // The finished task: archived long ago, with a session, activity, notes and audit rows.
        format!("INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, archived_at) VALUES ('t-old', 'p1', NULL, '\"Succeeded\"', '{{}}', 1, {long_ago})"),
        "INSERT INTO attempts (id, task_id, attempt_number, state, changed_files) VALUES ('a-old', 't-old', 1, '\"Succeeded\"', 0)".to_owned(),
        "INSERT INTO sessions (id, task_id, attempt_id, adapter, state) VALUES ('t-old-session-1', 't-old', 'a-old', 'codex', '\"Succeeded\"')".to_owned(),
        "INSERT INTO task_status_events (task_id, attempt_id, session_id, line_no, verb, status_key, note) VALUES ('t-old', 'a-old', 't-old-session-1', 1, 'working', NULL, 'reading the parser')".to_owned(),
        "INSERT INTO durable_events (task_id, kind, payload) VALUES ('t-old', 'task.archived', '{}')".to_owned(),
        "INSERT INTO task_origins (task_id, origin_kind, origin_ref, proposal_id) VALUES ('t-old', 'user_turn', 'turn-old', 'p-old')".to_owned(),
        // Kept: committed work that has not landed, a finished task an open commitment names, and a live task.
        format!("INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, archived_at) VALUES ('t-unlanded', 'p1', NULL, '\"Succeeded\"', '{{}}', 1, {long_ago})"),
        "INSERT INTO attempts (id, task_id, attempt_number, state, changed_files) VALUES ('a-unlanded', 't-unlanded', 1, '\"Succeeded\"', 3)".to_owned(),
        format!("INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, archived_at) VALUES ('t-commit', 'p1', NULL, '\"Succeeded\"', '{{}}', 1, {long_ago})"),
        "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) VALUES ('t-live', 'p1', NULL, '\"Queued\"', '{}', 1)".to_owned(),
    ];
    execute_all(&path, &statements);
    store
        .append_session_thinking("t-old-session-1", "a long thought")
        .unwrap();
    let now = db_now_ms(&path);
    store
        .record_decision(&decision("d-old", Some("t-old"), None, now))
        .unwrap();
    store
        .set_memory_entry(
            MemoryKind::Commitment,
            &MemoryScope::Global,
            "follow-up",
            "Ask about t-commit before Friday.",
            MemoryWriter::User,
            1,
        )
        .unwrap();

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.tasks_pruned, 1);
    assert_eq!(report.activity_rows_removed, 1);
    assert!(report.freed_task_status_bytes > 0);
    assert_eq!(report.transcript_rows_removed, 0);

    // The row, the events and the origin stay. The activity and the notes are gone, and the
    // decision that named the task keeps itself with no task link.
    assert!(store.task_pruned_at_ms("t-old").unwrap().is_some());
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM tasks WHERE id = 't-old'"),
        1
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM session_activity WHERE session_id = 't-old-session-1'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM task_status_events WHERE task_id = 't-old'"
        ),
        0
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM durable_events WHERE task_id = 't-old'"
        ),
        1
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM task_origins WHERE task_id = 't-old'"
        ),
        1
    );
    assert_eq!(
        strings(&path, "SELECT id FROM decision_log WHERE task_id IS NULL"),
        ["d-old"]
    );

    // Protected tasks keep their records; the live one is not even a candidate.
    for kept in ["t-unlanded", "t-commit", "t-live"] {
        assert_eq!(store.task_pruned_at_ms(kept).unwrap(), None, "{kept}");
    }

    // A follow-up to the pruned task is refused, and the record stays as it was.
    let refusal = store
        .queue_task_message("t-old", "k1", "Please add a test.", MessageAuthor::User)
        .unwrap_err();
    assert_eq!(WaitError::of(&refusal), Some(WaitError::TaskPruned));
    assert_eq!(store.storage_cleanup(now, &[]).unwrap().tasks_pruned, 0);
}

#[test]
fn over_the_cap_the_oldest_unprotected_rows_go_first_and_vacuum_gives_the_file_back() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    // The first exchange creates the global conversation; the raw rows follow it.
    exchange(&store, "seed", "Question.", "Answer.");
    execute_all(&path, &raw_exchanges(400, &"x".repeat(4 * 1024)));
    store
        .update_orchestrator_settings(&retention(|s| s.database_cap_mb = Some(2)))
        .unwrap();

    try_sql(&path, "PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    let before = fs::metadata(&path).unwrap().len();
    let now = db_now_ms(&path);
    let report = store.storage_cleanup(now, &[]).unwrap();
    assert!(report.transcript_rows_removed > 0);
    assert!(report.vacuumed);
    let after = fs::metadata(&path).unwrap().len();
    assert!(after < before, "{after} < {before}");
    assert!(after <= 2 * 1024 * 1024, "{after}");

    // The newest exchange stays, the oldest is gone, and the cap is met without protected rows.
    let remaining = strings(
        &path,
        "SELECT turn_id FROM conversation_entries WHERE kind = 'user_message' ORDER BY sequence",
    );
    assert_eq!(remaining.last().map(String::as_str), Some("u399"));
    assert!(!remaining.iter().any(|turn| turn == "u000"));
    assert!(
        !store
            .storage_usage(now, &[])
            .unwrap()
            .cap_exceeded_protected_only
    );
}

#[test]
fn when_only_protected_rows_are_over_the_cap_the_cleanup_says_so_and_no_decision_goes() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    execute_all(
        &path,
        &["INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) VALUES ('t-open', 'p1', NULL, '\"Queued\"', '{}', 1)".to_owned()],
    );
    let now = db_now_ms(&path);
    let reason = "r".repeat(4000);
    let mut statements = Vec::new();
    for n in 0..700 {
        // Older than the 180-day decision cutoff, but its task is still open: protected.
        statements.push(format!(
            "INSERT INTO decision_log (id, scope_kind, scope_id, task_id, actor, decision, reason, created_at_ms) \
             VALUES ('d{n:03}', 'global', NULL, 't-open', 'orchestrator', 'task.cancel', '{reason}', {})",
            now - 400 * DAY_MS
        ));
    }
    execute_all(&path, &statements);
    store
        .update_orchestrator_settings(&retention(|s| s.database_cap_mb = Some(2)))
        .unwrap();

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.decision_rows_removed, 0);
    assert!(
        store
            .storage_usage(now, &[])
            .unwrap()
            .cap_exceeded_protected_only
    );
    assert_eq!(scalar(&path, "SELECT COUNT(*) FROM decision_log"), 700);
}

#[test]
fn the_preview_counts_what_cleanup_removes_and_writes_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    for n in 0..25 {
        exchange(&store, &format!("u{n:02}"), "Question.", "Answer.");
    }
    store
        .append_session_thinking("s-old", "old thought")
        .unwrap();
    let now = db_now_ms(&path) + 100 * DAY_MS;

    let preview = store
        .preview_retention(&RetentionSettings::default(), now, &[])
        .unwrap();
    let item = |kind: &str| preview.items.iter().find(|i| i.kind == kind).unwrap();
    assert_eq!(item("conversation_entries").rows_to_remove, 15);
    assert!(item("conversation_entries").summary.contains("messages"));
    assert_eq!(item("session_activity").rows_to_remove, 1);
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM conversation_entries"),
        75
    );

    // The cleanup removes exactly what the preview counted.
    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.transcript_rows_removed, 15);
    assert_eq!(report.activity_rows_removed, 1);
}

#[test]
fn idle_worktree_slots_and_their_dependencies_are_listed_for_the_git_layer() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let now = db_now_ms(&path);
    let forty_days = now - 40 * DAY_MS;
    let two_days = now - 2 * DAY_MS;
    store
        .record_worktree_use("/slots/old", "p1", forty_days)
        .unwrap();
    store
        .mark_worktree_released("/slots/old", forty_days)
        .unwrap();
    store
        .record_worktree_use("/slots/busy", "p1", forty_days)
        .unwrap();
    store
        .record_worktree_use("/slots/fresh", "p1", two_days)
        .unwrap();
    store
        .mark_worktree_released("/slots/fresh", two_days)
        .unwrap();

    let candidates = store.worktree_cleanup_candidates(now).unwrap();
    assert_eq!(candidates.slots, ["/slots/old"]);
    assert_eq!(candidates.deps, ["/slots/old"]);

    store.mark_worktree_deps_cleaned("/slots/old", now).unwrap();
    assert!(store
        .worktree_cleanup_candidates(now)
        .unwrap()
        .deps
        .is_empty());
}

#[test]
fn retention_settings_are_saved_read_back_and_bad_values_are_refused() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _path) = store_with_project(directory.path());
    assert_eq!(
        store.orchestrator_settings().unwrap().retention,
        RetentionSettings::default()
    );
    let custom = RetentionSettings {
        transcript_days: None,
        activity_days: 7,
        database_cap_mb: None,
        ..RetentionSettings::default()
    };
    let saved = store
        .update_orchestrator_settings(&retention(|s| *s = custom))
        .unwrap();
    assert_eq!(saved.retention, custom);
    assert_eq!(store.orchestrator_settings().unwrap().retention, custom);

    let refused = store
        .update_orchestrator_settings(&retention(|s| s.transcript_days = Some(45)))
        .unwrap_err();
    assert!(matches!(
        &refused,
        StoreError::Io(cause) if cause.kind() == std::io::ErrorKind::InvalidInput
    ));
    assert_eq!(store.orchestrator_settings().unwrap().retention, custom);
}

fn write_knowledge(store: &SqliteStore, key: &str, body: &str, now_ms: u64) {
    store
        .set_workstream_document(
            "w1",
            DocumentInput {
                key: key.to_owned(),
                kind: DocumentKind::Reference,
                title: format!("Title of {key}"),
                summary: format!("Summary of {key}"),
                body: body.to_owned(),
            },
            DocumentWriter::User,
            now_ms,
        )
        .unwrap();
}

#[test]
fn replaced_knowledge_versions_beyond_the_newest_ten_go_and_removed_documents_never_do() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    store
        .create_workstream(&Workstream::new("w1", "Release", "").unwrap(), "user")
        .unwrap();
    store
        .create_workstream(&Workstream::new("w2", "Other", "").unwrap(), "user")
        .unwrap();
    for version in 1..=14 {
        write_knowledge(&store, "notes", &format!("Version {version}."), version);
    }
    for version in 1..=11 {
        store
            .set_workstream_document(
                "w2",
                DocumentInput {
                    key: "notes".to_owned(),
                    kind: DocumentKind::Reference,
                    title: "Title".to_owned(),
                    summary: "Summary".to_owned(),
                    body: format!("Other {version}."),
                },
                DocumentWriter::User,
                version,
            )
            .unwrap();
    }
    for number in 0..12 {
        let key = format!("scratch-{number}");
        write_knowledge(&store, &key, "Scratch.", number + 1);
        store
            .remove_workstream_document("w1", &key, DocumentWriter::User, number + 1)
            .unwrap();
    }

    let now = db_now_ms(&path);
    let preview = store
        .preview_retention(&RetentionSettings::default(), now, &[])
        .unwrap();
    let memory = preview.items.iter().find(|i| i.kind == "memory").unwrap();
    assert_eq!(memory.rows_to_remove, 3);

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.knowledge_versions_removed, 3);
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM workstream_document_archive \
             WHERE workstream_id = 'w1' AND key = 'notes' AND reason = 'replaced'"
        ),
        10
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM workstream_document_archive \
             WHERE workstream_id = 'w2' AND key = 'notes' AND reason = 'replaced'"
        ),
        10
    );
    assert_eq!(
        strings(
            &path,
            "SELECT body FROM workstream_document_archive \
             WHERE workstream_id = 'w1' AND reason = 'replaced' ORDER BY id"
        ),
        (4..=13)
            .map(|version| format!("Version {version}."))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM workstream_document_archive WHERE reason = 'removed'"
        ),
        12
    );
    assert!(try_sql(
        &path,
        "DELETE FROM workstream_document_archive WHERE reason = 'removed'"
    )
    .is_err());
    assert_eq!(
        store
            .storage_cleanup(now, &[])
            .unwrap()
            .knowledge_versions_removed,
        0
    );
}

#[test]
fn knowledge_documents_and_their_archived_versions_count_as_memory_in_the_storage_report() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    store
        .create_workstream(&Workstream::new("w1", "Release", "").unwrap(), "user")
        .unwrap();
    write_knowledge(&store, "notes", "First.", 1);
    write_knowledge(&store, "notes", "Second.", 2);
    let now = db_now_ms(&path);

    let usage = store.storage_usage(now, &[]).unwrap();
    let memory = usage.by_kind.iter().find(|k| k.kind == "memory").unwrap();
    assert_eq!(memory.rows, 2);
}

fn write_repository_knowledge(
    store: &SqliteStore,
    owner: &KnowledgeOwner,
    key: &str,
    body: &str,
    now_ms: u64,
) {
    store
        .set_document(
            owner,
            DocumentInput {
                key: key.to_owned(),
                kind: DocumentKind::Reference,
                title: format!("Title of {key}"),
                summary: format!("Summary of {key}"),
                body: body.to_owned(),
            },
            DocumentWriter::User,
            now_ms,
        )
        .unwrap();
}

#[test]
fn repository_document_versions_beyond_the_newest_ten_go_and_removed_documents_never_do() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let owner = KnowledgeOwner::Repository("p1".to_owned());
    for version in 1..=14 {
        write_repository_knowledge(
            &store,
            &owner,
            "notes",
            &format!("Version {version}."),
            version,
        );
    }
    for number in 0..12 {
        let key = format!("scratch-{number}");
        write_repository_knowledge(&store, &owner, &key, "Scratch.", number + 1);
        store
            .remove_document(&owner, &key, DocumentWriter::User, number + 1)
            .unwrap();
    }

    let now = db_now_ms(&path);
    let preview = store
        .preview_retention(&RetentionSettings::default(), now, &[])
        .unwrap();
    let memory = preview.items.iter().find(|i| i.kind == "memory").unwrap();
    assert_eq!(memory.rows_to_remove, 3);

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.knowledge_versions_removed, 3);
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM repository_document_archive \
             WHERE project_id = 'p1' AND key = 'notes' AND reason = 'replaced'"
        ),
        10
    );
    assert_eq!(
        strings(
            &path,
            "SELECT body FROM repository_document_archive \
             WHERE project_id = 'p1' AND key = 'notes' AND reason = 'replaced' ORDER BY id"
        ),
        (4..=13)
            .map(|version| format!("Version {version}."))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM repository_document_archive WHERE reason = 'removed'"
        ),
        12
    );
    assert!(try_sql(
        &path,
        "DELETE FROM repository_document_archive WHERE reason = 'removed'"
    )
    .is_err());
    assert_eq!(
        store
            .storage_cleanup(now, &[])
            .unwrap()
            .knowledge_versions_removed,
        0
    );
}

#[test]
fn a_pruned_task_takes_its_message_pictures_and_counts_their_bytes_as_freed() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    let long_ago = "strftime('%Y-%m-%d %H:%M:%S', 'now', '-200 days')";
    let statements = [
        format!("INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version, archived_at) VALUES ('t-old', 'p1', NULL, '\"Succeeded\"', '{{}}', 1, {long_ago})"),
        "INSERT INTO attempts (id, task_id, attempt_number, state, changed_files) VALUES ('a-old', 't-old', 1, '\"Succeeded\"', 0)".to_owned(),
        // A user's message with no text and one 1000-byte picture.
        "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author) VALUES ('t-old', 'a-old', 'message', '', 'k-picture', 'user')".to_owned(),
        "INSERT INTO task_message_images (message_id, position, mime_type, data) VALUES ((SELECT id FROM task_messages WHERE message_key = 'k-picture'), 1, 'image/png', zeroblob(1000))".to_owned(),
    ];
    execute_all(&path, &statements);
    let now = db_now_ms(&path);

    let report = store.storage_cleanup(now, &[]).unwrap();
    assert_eq!(report.tasks_pruned, 1);
    assert!(report.freed_task_status_bytes >= 1000);
    assert_eq!(scalar(&path, "SELECT COUNT(*) FROM task_message_images"), 0);
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM task_messages WHERE task_id = 't-old'"
        ),
        0
    );
}
