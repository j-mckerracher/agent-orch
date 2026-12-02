//! Orchestrator record lifecycle (DPES-1220, migrations 0086 and 0087): the memory kinds a
//! standing brief and a commitment add, the migration that keeps every existing memory row,
//! decisions, session handoffs, worktree slots, and a task origin that keeps the user's request
//! after its transcript is cleared.
//!
//! The store's API does the writes; a second raw connection tries the writes the database itself
//! must refuse.

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_core::memory::{MemoryKind, MemoryScope};
use orchestrator_core::Project;
use orchestrator_store::{
    ConversationTarget, DecisionRecord, MemoryWriteOutcome, MemoryWriter, SessionHandoff,
    SqliteStore, TurnOutcome, TurnTrigger, WorktreeSlot,
};
use sqlx::migrate::Migrator;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const USER: MemoryWriter = MemoryWriter::User;
const AGENT: MemoryWriter = MemoryWriter::Orchestrator;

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

/// The first column of every row `statement` returns, read on a second connection.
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

/// A store with the project `p1`. Returns the database path with it.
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

/// A queued task `id` in project `p1`.
fn add_task(path: &Path, id: &str) {
    try_sql(
        path,
        &format!(
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
             VALUES ('{id}', 'p1', NULL, '\"Queued\"', '{{}}', 1)"
        ),
    )
    .unwrap();
}

/// Builds the database as migration 0085 left it, with one memory row of each shape to carry over.
fn database_at_0085(directory: &Path) {
    let legacy_dir = directory.join("legacy-migrations");
    fs::create_dir(&legacy_dir).unwrap();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    for entry in fs::read_dir(&source).unwrap() {
        let entry = entry.unwrap().path();
        let name = entry.file_name().unwrap().to_str().unwrap().to_owned();
        let version: u32 = name.split('_').next().unwrap().parse().unwrap();
        if version <= 85 {
            fs::copy(&entry, legacy_dir.join(name)).unwrap();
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
        for sql in [
            "INSERT INTO memory_entries (kind, scope, key, text, written_by, created_at_ms, confirmed_at_ms) \
             VALUES ('preference', 'global', 'pr-size', 'Small pull requests.', 'user', 10, 20), \
                    ('learning', 'project:p1', 'branch-prefix', 'Branches use mcao/.', 'orchestrator', 30, 40)",
            "INSERT INTO memory_archive (kind, scope, key, text, written_by, created_at_ms, \
             confirmed_at_ms, archived_at_ms, reason, archived_by, restored_at_ms) \
             VALUES ('preference', 'global', 'old-pref', 'Old text.', 'user', 1, 2, 3, 'replaced', 'user', NULL), \
                    ('learning', 'project:p1', 'old-note', 'Old note.', 'orchestrator', 4, 5, 6, 'removed', 'orchestrator', 7)",
        ] {
            sqlx::query(sql).execute(&mut connection).await.unwrap();
        }
        connection.close().await.unwrap();
    });
}

#[test]
fn the_migrations_keep_every_memory_row_and_take_the_two_new_kinds() {
    let directory = tempfile::tempdir().unwrap();
    database_at_0085(directory.path());
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let path = directory.path().join("store.sqlite");
    let global = MemoryScope::Global;
    let project = MemoryScope::Project("p1".to_owned());

    let shared = store
        .memory_entries(MemoryKind::Preference, &global)
        .unwrap();
    assert_eq!(
        (
            shared[0].key.as_str(),
            shared[0].text.as_str(),
            shared[0].confirmed_at_ms
        ),
        ("pr-size", "Small pull requests.", 20)
    );
    let learnings = store
        .memory_entries(MemoryKind::Learning, &project)
        .unwrap();
    assert_eq!(learnings[0].key, "branch-prefix");
    let archived = store
        .memory_archive(MemoryKind::Preference, &global)
        .unwrap();
    assert_eq!(
        (
            archived[0].id,
            archived[0].key.as_str(),
            archived[0].restored
        ),
        (1, "old-pref", false)
    );
    let archived = store
        .memory_archive(MemoryKind::Learning, &project)
        .unwrap();
    assert_eq!((archived[0].id, archived[0].restored), (2, true));

    // A standing brief: its replaced version is archived with the next id, so the counter carried
    // over and id 1 and 2 are not reused.
    assert_eq!(
        store
            .set_memory_entry(
                MemoryKind::StandingBrief,
                &global,
                "brief",
                "Ship small PRs.",
                AGENT,
                50
            )
            .unwrap(),
        MemoryWriteOutcome::Created
    );
    assert_eq!(
        store
            .set_memory_entry(
                MemoryKind::StandingBrief,
                &global,
                "brief",
                "Ship small, reviewed PRs.",
                AGENT,
                51
            )
            .unwrap(),
        MemoryWriteOutcome::Updated
    );
    let versions = store
        .memory_archive(MemoryKind::StandingBrief, &global)
        .unwrap();
    assert_eq!(
        (versions.len(), versions[0].id, versions[0].text.as_str()),
        (1, 3, "Ship small PRs.")
    );

    // A commitment is open while its entry is live, and closed once it is removed: the archive
    // keeps it as `removed`.
    let workstream = MemoryScope::Workstream("ws-1".to_owned());
    store
        .set_memory_entry(
            MemoryKind::Commitment,
            &workstream,
            "ship-release",
            "Release notes go out Friday.",
            USER,
            60,
        )
        .unwrap();
    assert!(store
        .remove_memory_entry(
            MemoryKind::Commitment,
            &workstream,
            "ship-release",
            USER,
            70
        )
        .unwrap());
    assert!(store
        .memory_entries(MemoryKind::Commitment, &workstream)
        .unwrap()
        .is_empty());
    let closed = store
        .memory_archive(MemoryKind::Commitment, &workstream)
        .unwrap();
    assert_eq!(
        (closed[0].reason.as_str(), closed[0].restored),
        ("removed", false)
    );

    // The database refuses an unknown kind, and an archived preference or brief is not deleted
    // outside retention.
    assert!(try_sql(
        &path,
        "INSERT INTO memory_entries (kind, scope, key, text, written_by, created_at_ms, \
         confirmed_at_ms) VALUES ('note', 'global', 'k', 'x', 'user', 1, 1)"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "DELETE FROM memory_archive WHERE kind = 'preference'"
    )
    .is_err());
    assert!(try_sql(&path, "DELETE FROM memory_archive WHERE kind = 'brief'").is_err());
    assert_eq!(
        strings(
            &path,
            "SELECT key FROM memory_archive WHERE kind = 'preference' ORDER BY id"
        ),
        ["old-pref"]
    );
}

fn decision(id: &str, scope: (&str, Option<&str>), task: Option<&str>, at: u64) -> DecisionRecord {
    DecisionRecord {
        id: id.to_owned(),
        scope_kind: scope.0.to_owned(),
        scope_id: scope.1.map(str::to_owned),
        task_id: task.map(str::to_owned),
        workstream_id: None,
        actor: "orchestrator".to_owned(),
        decision: "task.cancel".to_owned(),
        reason: Some("Superseded.".to_owned()),
        created_at_ms: at,
    }
}

#[test]
fn a_decision_is_listed_newest_first_and_only_its_task_link_may_change() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    add_task(&path, "t1");
    store
        .record_decision(&decision(
            "d1",
            ("workstream", Some("ws-1")),
            Some("t1"),
            10,
        ))
        .unwrap();
    store
        .record_decision(&decision("d2", ("workstream", Some("ws-1")), None, 20))
        .unwrap();
    store
        .record_decision(&decision("d3", ("global", None), None, 30))
        .unwrap();

    let listed = store
        .recent_decisions("workstream", Some("ws-1"), 10)
        .unwrap();
    assert_eq!(
        listed.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        ["d2", "d1"]
    );
    assert_eq!(
        store.recent_decisions("global", None, 10).unwrap()[0].id,
        "d3"
    );
    assert_eq!(
        store
            .recent_decisions("workstream", Some("ws-1"), 1)
            .unwrap()
            .len(),
        1
    );

    // A decision never changes. Its task link may be cleared when pruned, or set once from NULL
    // (when an approved `task.propose` finishes creating the task), never overwritten in place.
    assert!(try_sql(
        &path,
        "UPDATE decision_log SET reason = 'changed' WHERE id = 'd1'"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "UPDATE decision_log SET task_id = 't2' WHERE id = 'd1'"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "UPDATE decision_log SET task_id = NULL WHERE id = 'd1'"
    )
    .is_ok());
    assert!(store.attach_decision_task("d2", "t1").is_ok());
    assert_eq!(
        store
            .recent_decisions("workstream", Some("ws-1"), 1)
            .unwrap()[0]
            .task_id
            .as_deref(),
        Some("t1")
    );
    assert!(try_sql(&path, "DELETE FROM decision_log").is_err());
    assert_eq!(
        strings(
            &path,
            "SELECT id FROM decision_log WHERE task_id IS NULL ORDER BY id"
        ),
        ["d1", "d3"]
    );
}

fn handoff(id: &str, scope: (&str, Option<&str>), at: u64) -> SessionHandoff {
    SessionHandoff {
        id: id.to_owned(),
        scope_kind: scope.0.to_owned(),
        scope_id: scope.1.map(str::to_owned),
        agent: "codex".to_owned(),
        model: Some("gpt-5".to_owned()),
        reason: "idle".to_owned(),
        summary: "Finished the parser.".to_owned(),
        created_at_ms: at,
    }
}

#[test]
fn a_session_handoff_is_listed_newest_first_within_its_scope() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    store
        .record_session_handoff(&handoff("h1", ("project", Some("p1")), 1))
        .unwrap();
    store
        .record_session_handoff(&handoff("h2", ("project", Some("p1")), 2))
        .unwrap();
    store
        .record_session_handoff(&handoff("h3", ("global", None), 3))
        .unwrap();

    assert_eq!(
        store
            .latest_session_handoff("project", Some("p1"))
            .unwrap()
            .unwrap()
            .id,
        "h2"
    );
    let listed = store.session_handoffs("project", Some("p1")).unwrap();
    assert_eq!(
        listed.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(),
        ["h2", "h1"]
    );
    assert!(store
        .latest_session_handoff("workstream", Some("ws-1"))
        .unwrap()
        .is_none());
    assert!(try_sql(&path, "UPDATE session_handoffs SET summary = 'x'").is_err());
}

#[test]
fn worktree_slots_record_use_release_and_dependency_cleaning() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = store_with_project(directory.path());
    store.record_worktree_use("/slots/a", "p1", 10).unwrap();
    assert_eq!(
        store.worktree_slots("p1").unwrap(),
        [WorktreeSlot {
            slot_path: "/slots/a".to_owned(),
            project_id: "p1".to_owned(),
            last_used_at_ms: 10,
            deps_cleaned_at_ms: None,
            released_at_ms: None,
        }]
    );
    assert!(store.mark_worktree_released("/slots/a", 20).unwrap());
    assert!(store.mark_worktree_deps_cleaned("/slots/a", 25).unwrap());
    let slot = &store.worktree_slots("p1").unwrap()[0];
    assert_eq!(
        (slot.released_at_ms, slot.deps_cleaned_at_ms),
        (Some(20), Some(25))
    );

    // A slot used again leaves the pool, and its dependencies come back with the next run.
    store.record_worktree_use("/slots/a", "p1", 30).unwrap();
    let slot = &store.worktree_slots("p1").unwrap()[0];
    assert_eq!(
        (
            slot.last_used_at_ms,
            slot.released_at_ms,
            slot.deps_cleaned_at_ms
        ),
        (30, None, None)
    );
    assert!(!store.mark_worktree_released("/slots/missing", 40).unwrap());
    assert!(store.forget_worktree_slot("/slots/a").unwrap());
    assert!(store.worktree_slots("p1").unwrap().is_empty());
}

#[test]
fn a_task_origin_keeps_the_users_request_after_the_transcript_is_cleared() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = store_with_project(directory.path());
    add_task(&path, "t1");
    store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "user-turn",
            "Add retry to the uploader.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            Vec::new(),
        )
        .unwrap();
    store
        .finish_conversation_turn("user-turn", &TurnOutcome::Completed)
        .unwrap();

    let origin = store.record_task_origin("t1", "user-turn", "p-1").unwrap();
    assert_eq!(
        origin.request_text.as_deref(),
        Some("Add retry to the uploader.")
    );

    store
        .clear_conversation_history(&ConversationTarget::Global)
        .unwrap();
    assert!(store
        .conversation_history_entries(&ConversationTarget::Global, 10)
        .unwrap()
        .is_empty());
    let kept = store.task_origin("t1").unwrap().unwrap();
    assert_eq!(
        kept.request_text.as_deref(),
        Some("Add retry to the uploader.")
    );
}
