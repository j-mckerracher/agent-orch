//! The failure detail a proposal keeps (DPES-1106): stored once, redacted, bounded to the
//! column, and carried through an idempotent replay.

use std::path::{Path, PathBuf};

use orchestrator_core::orchestrator_action::{parse_block, ActionBlock, BlockScope};
use orchestrator_core::task_envelope::Denial;
use orchestrator_store::{
    ActionOutcome, ConversationTarget, ProposalState, ResolveError, SqliteStore, TurnBlock,
};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

const DIGEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PROPOSE_TASK: &str = r#"{"kind": "task.propose", "execution_target": "local", "project": "p-3fa9c1d2", "objective": "Add unit tests for the retry module.", "agent": "codex"}"#;
const COLUMN_LIMIT: usize = 1024;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn open(directory: &Path) -> SqliteStore {
    SqliteStore::new(&directory.join("store.sqlite")).unwrap()
}

fn store_path(directory: &Path) -> PathBuf {
    directory.join("store.sqlite")
}

fn connect_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .foreign_keys(true)
}

/// Runs one statement on a second connection, as another process would, and reports whether
/// the database took it.
fn try_sql(path: &Path, sql: &'static str, binds: &[&str]) -> Result<(), sqlx::Error> {
    runtime().block_on(async {
        let mut connection = sqlx::SqliteConnection::connect_with(&connect_options(path)).await?;
        let mut query = sqlx::query(sql);
        for value in binds {
            query = query.bind(*value);
        }
        query.execute(&mut connection).await?;
        Ok::<(), sqlx::Error>(())
    })
}

/// The first column of every row `sql` returns, read on a second connection.
fn scalars(path: &Path, sql: &'static str) -> Vec<String> {
    runtime().block_on(async {
        let mut connection = sqlx::SqliteConnection::connect_with(&connect_options(path))
            .await
            .unwrap();
        sqlx::query_scalar::<_, String>(sql)
            .fetch_all(&mut connection)
            .await
            .unwrap()
    })
}

/// Migrates an existing database only as far as `target`, the way the store does on open.
fn migrate_to(path: &Path, target: i64) {
    runtime().block_on(async {
        let mut connection = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut connection)
            .await
            .unwrap();
        MIGRATOR.run_to(target, &mut connection).await.unwrap();
    });
}

/// Two proposals as migration 0107 left them, written before the detail column existed.
fn insert_proposals_before_the_detail_column(path: &Path) {
    runtime().block_on(async {
        let mut connection =
            sqlx::SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path))
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO conversations (id, target_kind) VALUES ('conversation:global', 'global')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO conversation_turns \
             (id, conversation_id, state, runtime_name, runtime_version) \
             VALUES ('t1', 'conversation:global', 'completed', 'codex', '0.1')",
        )
        .execute(&mut connection)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO action_proposals \
             (id, scope, turn_id, idx, kind, params_json, digest, subject, state, error_code) \
             VALUES ('legacy-failed', 'conversation:global', 't1', 0, 'task.propose', '{}', ?, \
                     'subject-a', 'failed', 'invalid'), \
                    ('legacy-pending', 'conversation:global', 't1', 1, 'task.cancel', '{}', ?, \
                     'subject-b', 'pending', NULL)",
        )
        .bind(DIGEST)
        .bind(DIGEST)
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

/// A block parsed from the fenced text a reply would carry.
fn parsed_block(actions: &str) -> ActionBlock {
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{actions}]}}\n```");
    parse_block(&held, BlockScope::Global).unwrap()
}

fn accepted_block(actions: &str) -> TurnBlock {
    TurnBlock::Accepted(parsed_block(actions))
}

/// One pending `task.cancel` for `task`, in its own turn, so each proposal can be resolved on
/// its own.
fn pending_cancel(store: &SqliteStore, turn: &str, task: &str) -> String {
    store
        .begin_conversation_turn(
            &ConversationTarget::Global,
            turn,
            "hi",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    let request = format!(r#"{{"kind": "task.cancel", "task_id": "{task}"}}"#);
    store
        .complete_conversation_turn(turn, accepted_block(&request))
        .unwrap()
        .unwrap()
        .remove(0)
}

fn approved_cancel(store: &SqliteStore, turn: &str) -> String {
    let id = pending_cancel(store, turn, "task-aaaa0001");
    store.approve_action_proposal(&id, "user").unwrap();
    id
}

fn detail_of(store: &SqliteStore, id: &str) -> Option<String> {
    store.action_proposal(id).unwrap().unwrap().error_detail
}

fn failed_with(detail: Option<&str>) -> ActionOutcome<'_> {
    ActionOutcome::Failed {
        error_code: "invalid",
        error_detail: detail,
    }
}

/// `step ` repeated, cut to exactly `length` characters. The spaces keep the text clear of the
/// redactor's long-word shapes, so a length test measures the column and not the redactor.
fn text_of_length(length: usize) -> String {
    "step "
        .repeat(length / 5 + 1)
        .chars()
        .take(length)
        .collect()
}

#[test]
fn migration_0110_keeps_every_proposal_and_leaves_its_detail_null() {
    let directory = tempfile::tempdir().unwrap();
    let path = store_path(directory.path());
    migrate_to(&path, 109);
    insert_proposals_before_the_detail_column(&path);

    let _store = open(directory.path());

    assert_eq!(
        scalars(
            &path,
            "SELECT id || '|' || state || '|' || COALESCE(error_code, 'null') || '|' || \
             COALESCE(error_detail, 'null') FROM action_proposals ORDER BY idx"
        ),
        vec![
            "legacy-failed|failed|invalid|null".to_owned(),
            "legacy-pending|pending|null|null".to_owned(),
        ]
    );
}

#[test]
fn a_failure_detail_longer_than_the_column_is_cut_to_the_column_limit() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = approved_cancel(&store, "t1");
    let long = text_of_length(COLUMN_LIMIT + 1);

    store
        .record_action_outcome(&id, failed_with(Some(&long)), "user")
        .unwrap();

    let stored = detail_of(&store, &id).unwrap();
    assert_eq!(stored.chars().count(), COLUMN_LIMIT);
    assert!(stored.ends_with('…'));
    assert!(long.starts_with(stored.trim_end_matches('…')));
}

#[test]
fn the_column_refuses_a_raw_detail_longer_than_the_limit_and_takes_one_at_the_limit() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = approved_cancel(&store, "t1");
    store
        .record_action_outcome(&id, failed_with(Some("first")), "user")
        .unwrap();
    let path = store_path(directory.path());
    let too_long = text_of_length(COLUMN_LIMIT + 1);
    let at_limit = text_of_length(COLUMN_LIMIT);

    let refused = try_sql(
        &path,
        "UPDATE action_proposals SET error_detail = ? WHERE id = ?",
        &[too_long.as_str(), id.as_str()],
    );
    let accepted = try_sql(
        &path,
        "UPDATE action_proposals SET error_detail = ? WHERE id = ?",
        &[at_limit.as_str(), id.as_str()],
    );

    assert!(refused.is_err());
    assert!(accepted.is_ok());
}

#[test]
fn a_token_in_a_failure_detail_is_stored_as_redacted() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = approved_cancel(&store, "t1");
    let token = format!("{}_{}", "ghp", "0123456789abcdefghijABCDEFGHIJ");
    let bearer = "abcdef0123456789";
    let detail = format!("push refused with {token} and Bearer {bearer}");

    store
        .record_action_outcome(&id, failed_with(Some(&detail)), "user")
        .unwrap();

    let stored = detail_of(&store, &id).unwrap();
    assert!(stored.contains("[REDACTED]"));
    assert!(!stored.contains(&token));
    assert!(!stored.contains(bearer));
}

#[test]
fn an_empty_or_absent_failure_detail_is_stored_as_no_detail() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let empty_id = approved_cancel(&store, "t1");
    let absent_id = approved_cancel(&store, "t2");

    store
        .record_action_outcome(&empty_id, failed_with(Some("")), "user")
        .unwrap();
    store
        .record_action_outcome(&absent_id, failed_with(None), "user")
        .unwrap();

    assert_eq!(detail_of(&store, &empty_id), None);
    assert_eq!(detail_of(&store, &absent_id), None);
}

#[test]
fn a_failure_detail_at_the_column_limit_is_stored_whole() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = approved_cancel(&store, "t1");
    let at_limit = text_of_length(COLUMN_LIMIT);

    store
        .record_action_outcome(&id, failed_with(Some(&at_limit)), "user")
        .unwrap();

    assert_eq!(detail_of(&store, &id).unwrap(), at_limit);
}

#[test]
fn a_replayed_failure_keeps_its_detail_and_a_different_detail_is_refused() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = approved_cancel(&store, "t1");
    let first = store
        .record_action_outcome(&id, failed_with(Some("step one")), "user")
        .unwrap();
    let events_before = store.action_proposal_events(&id).unwrap().len();

    let replayed = store
        .record_action_outcome(&id, failed_with(Some("step one")), "user")
        .unwrap();

    assert_eq!(replayed, first);
    assert_eq!(
        store.action_proposal_events(&id).unwrap().len(),
        events_before
    );
    assert!(matches!(
        store.record_action_outcome(&id, failed_with(Some("step two")), "user"),
        Err(ResolveError::NotPending(ProposalState::Failed))
    ));
    assert!(matches!(
        store.record_action_outcome(&id, failed_with(None), "user"),
        Err(ResolveError::NotPending(ProposalState::Failed))
    ));
}

#[test]
fn a_card_time_denial_stores_its_detail_beside_its_key() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    store
        .begin_conversation_turn(
            &ConversationTarget::Global,
            "t1",
            "hi",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    let detail = "Project caf-platform (p-dff49909) has no repository at its root.";
    let block = parsed_block(PROPOSE_TASK)
        .checked_with(|_| Some(Denial::ProjectUnavailable))
        .with_denial_details(|_| Some(detail.to_owned()));

    let id = store
        .complete_conversation_turn("t1", TurnBlock::Accepted(block))
        .unwrap()
        .unwrap()
        .remove(0);

    let stored = store.action_proposal(&id).unwrap().unwrap();
    assert_eq!(stored.state, ProposalState::Failed);
    assert_eq!(stored.denial.as_deref(), Some("project_unavailable"));
    assert_eq!(stored.error_detail.as_deref(), Some(detail));
}

#[test]
fn a_denial_stores_the_detail_that_names_the_refused_project() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = pending_cancel(&store, "t1", "task-aaaa0001");
    let detail = "Project caf-platform (p-dff49909) has no repository at its root.";

    let denied = store
        .deny_action_proposal(&id, "project_unavailable", Some(detail), "user")
        .unwrap();

    assert_eq!(denied.state, ProposalState::Failed);
    assert_eq!(denied.denial.as_deref(), Some("project_unavailable"));
    assert_eq!(denied.error_detail.as_deref(), Some(detail));
}
