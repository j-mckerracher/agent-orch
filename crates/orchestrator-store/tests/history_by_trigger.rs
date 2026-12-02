//! The per-trigger history read (DPES-1220): wake turns cannot push an older user turn out of the
//! window a prompt is built from.

use orchestrator_store::{ConversationTarget, SqliteStore, TurnOutcome, TurnTrigger};

#[test]
fn three_hundred_wake_turns_do_not_hide_an_older_user_turn_from_the_history() {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
    let global = ConversationTarget::Global;

    store
        .begin_conversation_turn(&global, "u1", "Plan the release.", "runtime", "1.0.0")
        .unwrap();
    store.append_reply_chunk("u1", "Here is the plan.").unwrap();
    store
        .finish_conversation_turn("u1", &TurnOutcome::Completed)
        .unwrap();
    for n in 0..300 {
        let turn = format!("w{n:03}");
        store
            .begin_conversation_turn_as(
                &global,
                &turn,
                "[automatic update] status",
                "runtime",
                "1.0.0",
                TurnTrigger::Wake,
                Vec::new(),
            )
            .unwrap();
        for piece in ["Checking ", "the queue ", "again."] {
            store.append_reply_chunk(&turn, piece).unwrap();
        }
        store
            .finish_conversation_turn(&turn, &TurnOutcome::Completed)
            .unwrap();
    }

    // The raw window of the last 400 entries holds wake replies only: the user turn is out of it.
    let raw = store.conversation_history_entries(&global, 400).unwrap();
    assert!(raw.iter().all(|entry| entry.turn_id != "u1"));

    // The per-trigger read still reaches the user turn, with its reply, oldest first.
    let user = store
        .conversation_history_by_trigger(&global, TurnTrigger::User, 6)
        .unwrap();
    assert_eq!(
        user.iter()
            .map(|entry| (entry.turn_id.as_str(), entry.kind.as_str()))
            .collect::<Vec<_>>(),
        [
            ("u1", "user_message"),
            ("u1", "reply_chunk"),
            ("u1", "turn_completed"),
        ]
    );

    // The wake read is bounded by turns: the newest six, each with its replies.
    let wake = store
        .conversation_history_by_trigger(&global, TurnTrigger::Wake, 6)
        .unwrap();
    let turns: Vec<&str> = wake
        .iter()
        .filter(|entry| entry.kind == "user_message")
        .map(|entry| entry.turn_id.as_str())
        .collect();
    assert_eq!(turns, ["w294", "w295", "w296", "w297", "w298", "w299"]);
    assert_eq!(
        wake.iter()
            .filter(|entry| entry.kind == "reply_chunk")
            .count(),
        18
    );
}
