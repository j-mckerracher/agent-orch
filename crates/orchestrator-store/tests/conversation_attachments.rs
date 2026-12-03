//! Images in a conversation message (DPES-1250, migration 0118): what a turn stores with its
//! message, what reads back, what refuses a change, and what a message of images alone may do.
//! The history clear and retention deletes are tested with their own suites.

use std::path::{Path, PathBuf};

use orchestrator_core::Project;
use orchestrator_store::{
    ConversationError, ConversationTarget, NewAttachment, OriginKind, SqliteStore, TurnOutcome,
    TurnTrigger,
};
use sha2::{Digest, Sha256};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

fn open(directory: &Path) -> (SqliteStore, PathBuf) {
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

/// An image whose bytes are `bytes`, so a test can tell the images apart.
fn image(mime_type: &str, bytes: &str) -> NewAttachment {
    NewAttachment {
        mime_type: mime_type.to_owned(),
        bytes: bytes.as_bytes().to_vec(),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Runs one statement on a second connection and reports whether the database took it.
fn accepted(path: &Path, statement: &'static str) -> bool {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(statement)
            .execute(&mut connection)
            .await
            .is_ok()
    })
}

/// One integer read on a second connection.
fn count(path: &Path, statement: &'static str) -> i64 {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new().filename(path);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query_scalar::<_, i64>(statement)
            .fetch_one(&mut connection)
            .await
            .unwrap()
    })
}

/// Adds a queued task to project p1 on a second connection.
fn add_task(path: &Path, id: &str) {
    runtime().block_on(async {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
             VALUES (?, 'p1', NULL, '\"Queued\"', '{}', 1)",
        )
        .bind(id)
        .execute(&mut connection)
        .await
        .unwrap();
    });
}

#[test]
fn a_turn_stores_its_images_with_its_message_and_reads_them_back_with_their_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = open(directory.path());
    let begun = store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Look at these.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![image("image/png", "first"), image("image/jpeg", "second")],
        )
        .unwrap();
    let entry = begun.user_entry.id.clone();

    // Metadata only, in position order. An id is the turn and the position, hashed.
    let metas = store
        .conversation_attachments_for_entries(std::slice::from_ref(&entry))
        .unwrap();
    assert_eq!(metas.len(), 2);
    assert_eq!(
        metas[0].id,
        format!("conversation-attachment-{:x}", Sha256::digest("t1:0"))
    );
    assert_eq!(
        metas[1].id,
        format!("conversation-attachment-{:x}", Sha256::digest("t1:1"))
    );
    assert_eq!(metas[0].entry_id, entry);
    assert_eq!(
        (
            metas[0].ordinal,
            metas[0].mime_type.as_str(),
            metas[0].byte_size
        ),
        (0, "image/png", 5)
    );
    assert_eq!(
        (
            metas[1].ordinal,
            metas[1].mime_type.as_str(),
            metas[1].byte_size
        ),
        (1, "image/jpeg", 6)
    );

    let first = store
        .conversation_attachment(&metas[0].id)
        .unwrap()
        .unwrap();
    assert_eq!(first.id, metas[0].id);
    assert_eq!(first.mime_type, "image/png");
    assert_eq!(first.bytes, b"first".to_vec());
    assert_eq!(
        store
            .conversation_attachment(&metas[1].id)
            .unwrap()
            .unwrap()
            .bytes,
        b"second".to_vec()
    );
    assert!(store
        .conversation_attachment("conversation-attachment-none")
        .unwrap()
        .is_none());

    // A replayed turn returns what it stored and stores nothing more.
    let replay = store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Look at these.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![image("image/gif", "third")],
        )
        .unwrap();
    assert!(!replay.created);
    assert_eq!(
        store
            .conversation_attachments_for_entries(&[entry])
            .unwrap(),
        metas
    );
}

#[test]
fn a_message_without_images_stores_no_image_rows() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = open(directory.path());
    let begun = store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Just text.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            Vec::new(),
        )
        .unwrap();
    assert!(store
        .conversation_attachments_for_entries(&[begun.user_entry.id])
        .unwrap()
        .is_empty());
    assert_eq!(
        count(&path, "SELECT COUNT(*) FROM conversation_attachments"),
        0
    );
}

#[test]
fn a_message_may_have_no_text_only_when_it_carries_images() {
    let directory = tempfile::tempdir().unwrap();
    let (store, _) = open(directory.path());
    let image_only = store.begin_conversation_turn_as(
        &ConversationTarget::Global,
        "t1",
        "",
        "runtime",
        "1.0.0",
        TurnTrigger::User,
        vec![image("image/png", "only")],
    );
    assert!(image_only.is_ok());
    let blank = store.begin_conversation_turn_as(
        &ConversationTarget::Global,
        "t2",
        "  ",
        "runtime",
        "1.0.0",
        TurnTrigger::User,
        Vec::new(),
    );
    assert!(matches!(
        blank,
        Err(ConversationError::InvalidInput("message"))
    ));
}

#[test]
fn a_refused_image_stores_nothing_of_its_message() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = open(directory.path());
    // An unlisted mime type and an empty image each fail a CHECK on the table.
    for bad in [image("image/bmp", "bmp"), image("image/png", "")] {
        let result = store.begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Hi.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![bad],
        );
        assert!(matches!(result, Err(ConversationError::Store(_))));
    }
    assert_eq!(
        count(&path, "SELECT COUNT(*) FROM conversation_attachments"),
        0
    );
    // The message and its turn rolled back with the image, so the turn id is free.
    let begun = store
        .begin_conversation_turn(&ConversationTarget::Global, "t1", "Hi.", "runtime", "1.0.0")
        .unwrap();
    assert!(begun.created);
}

#[test]
fn an_image_never_changes_and_is_deleted_only_by_a_clear_or_retention() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = open(directory.path());
    store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Look.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![image("image/png", "kept")],
        )
        .unwrap();
    drop(store);

    // Each statement satisfies the table's CHECKs, so only the triggers can refuse it.
    assert!(!accepted(
        &path,
        "UPDATE conversation_attachments SET mime_type = 'image/gif'"
    ));
    assert!(!accepted(&path, "DELETE FROM conversation_attachments"));
    assert_eq!(
        count(&path, "SELECT COUNT(*) FROM conversation_attachments"),
        1
    );
}

#[test]
fn an_image_is_read_back_with_its_bytes_after_the_store_is_reopened() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = open(directory.path());
    let begun = store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "t1",
            "Look.",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![image("image/png", "kept")],
        )
        .unwrap();
    let entry = begun.user_entry.id.clone();
    drop(store);

    // A restart: the same file, opened by a new store that holds nothing from the old one.
    let reopened = SqliteStore::new(&path).unwrap();
    let metas = reopened
        .conversation_attachments_for_entries(std::slice::from_ref(&entry))
        .unwrap();
    assert_eq!(metas.len(), 1);
    let stored = reopened
        .conversation_attachment(&metas[0].id)
        .unwrap()
        .expect("the image survives the restart");
    assert_eq!(stored.mime_type, "image/png");
    assert_eq!(stored.bytes, b"kept");
}

#[test]
fn an_image_only_message_can_start_a_task_and_its_origin_keeps_no_request_text() {
    let directory = tempfile::tempdir().unwrap();
    let (store, path) = open(directory.path());
    add_task(&path, "t1");
    store
        .begin_conversation_turn_as(
            &ConversationTarget::Global,
            "user-turn",
            "",
            "runtime",
            "1.0.0",
            TurnTrigger::User,
            vec![image("image/png", "screenshot")],
        )
        .unwrap();
    store
        .finish_conversation_turn("user-turn", &TurnOutcome::Completed)
        .unwrap();

    let origin = store.record_task_origin("t1", "user-turn", "p-1").unwrap();
    assert_eq!(origin.kind, OriginKind::UserTurn);
    assert_eq!(origin.request_text, None);
}
