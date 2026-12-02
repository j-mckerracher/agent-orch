//! The reason a card shows (DPES-1105): stored beside its proposal, and kept out of the
//! parameters the digest binds, so approval is the same with or without it.

use std::path::Path;

use orchestrator_core::orchestrator_action::{parse_block, ActionBlock, BlockScope};
use orchestrator_store::{ConversationTarget, SqliteStore, TurnBlock};

const CANCEL: &str = r#"{"kind": "task.cancel", "task_id": "task-aaaa0001"}"#;
const EXPLAINED_CANCEL: &str =
    r#"{"kind": "task.cancel", "task_id": "task-aaaa0001", "why": "Stops the stale attempt."}"#;

fn open(directory: &Path) -> SqliteStore {
    SqliteStore::new(&directory.join("store.sqlite")).unwrap()
}

/// A block parsed from the fenced text a reply would carry.
fn parsed_block(action: &str) -> ActionBlock {
    let held = format!("```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{action}]}}\n```");
    parse_block(&held, BlockScope::Global).unwrap()
}

/// Records one turn whose block holds `action`, and returns the id of the proposal it made.
fn proposal_from(store: &SqliteStore, action: &str) -> String {
    store
        .begin_conversation_turn(
            &ConversationTarget::Global,
            "t1",
            "hi",
            "test-runtime",
            "1.0.0",
        )
        .unwrap();
    store
        .complete_conversation_turn("t1", TurnBlock::Accepted(parsed_block(action)))
        .unwrap()
        .unwrap()
        .remove(0)
}

#[test]
fn a_proposal_keeps_the_reason_its_block_gave() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = proposal_from(&store, EXPLAINED_CANCEL);

    let stored = store.action_proposal(&id).unwrap().unwrap();
    assert_eq!(stored.why.as_deref(), Some("Stops the stale attempt."));
}

#[test]
fn a_proposal_whose_block_gave_no_reason_reads_none() {
    let directory = tempfile::tempdir().unwrap();
    let store = open(directory.path());
    let id = proposal_from(&store, CANCEL);

    assert_eq!(store.action_proposal(&id).unwrap().unwrap().why, None);
}

#[test]
fn a_reason_is_not_part_of_the_parameters_or_the_digest() {
    let explained_dir = tempfile::tempdir().unwrap();
    let plain_dir = tempfile::tempdir().unwrap();
    let explained_store = open(explained_dir.path());
    let plain_store = open(plain_dir.path());
    let explained = explained_store
        .action_proposal(&proposal_from(&explained_store, EXPLAINED_CANCEL))
        .unwrap()
        .unwrap();
    let plain = plain_store
        .action_proposal(&proposal_from(&plain_store, CANCEL))
        .unwrap()
        .unwrap();

    assert_eq!(explained.params_json, plain.params_json);
    assert_eq!(explained.digest, plain.digest);
    assert_eq!(explained.subject, plain.subject);
}
