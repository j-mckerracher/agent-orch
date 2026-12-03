//! Workstream knowledge (DPES-1108, migration 0130): documents, the index, the instructions
//! document, the archive, restores, archived workstreams, and the database's own refusals.
//!
//! The store's public API does the reads and writes. A second raw connection tries the writes the
//! database itself must refuse, and plants the rows a refused write could never reach.

use std::path::{Path, PathBuf};

use orchestrator_core::knowledge::{
    DocumentKind, KnowledgeField, KnowledgeRefusal, MAX_BODY_BYTES, MAX_DOCUMENTS,
    MAX_INSTRUCTIONS_BODY_BYTES,
};
use orchestrator_core::memory::OverBudget;
use orchestrator_core::workstream::{Workstream, WorkstreamState};
use orchestrator_store::{
    ArchiveReason, ConfirmOutcome, DocumentInput, DocumentWriteOutcome, DocumentWriter,
    RemoveOutcome, RestoreOutcome, SqliteStore, StoreError, KNOWLEDGE_ARCHIVE_LISTED,
};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::Connection;

const WORKSTREAM_BUDGET_BYTES: usize = 256 * 1024;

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

fn database(directory: &tempfile::TempDir) -> PathBuf {
    directory.path().join("store.sqlite")
}

/// A store with workstream `w1`, which holds no documents yet.
fn open() -> (tempfile::TempDir, SqliteStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&database(&directory)).unwrap();
    store
        .create_workstream(&Workstream::new("w1", "Release", "").unwrap(), "user")
        .unwrap();
    (directory, store)
}

fn document(key: &str, kind: DocumentKind, body: &str) -> DocumentInput {
    DocumentInput {
        key: key.to_owned(),
        kind,
        title: format!("Title of {key}"),
        summary: format!("Summary of {key}"),
        body: body.to_owned(),
    }
}

fn write(
    store: &SqliteStore,
    workstream: &str,
    input: DocumentInput,
    by: DocumentWriter,
    now_ms: u64,
) -> DocumentWriteOutcome {
    store
        .set_workstream_document(workstream, input, by, now_ms)
        .unwrap()
}

/// Text of exactly `bytes` bytes, made of short words so no run reads as a token.
fn prose(bytes: usize) -> String {
    "word ".repeat(bytes / 5 + 1)[..bytes].to_owned()
}

fn is_unknown_workstream<T>(result: Result<T, StoreError>) -> bool {
    matches!(
        result,
        Err(StoreError::RecordNotFound {
            entity: "workstream",
            ..
        })
    )
}

#[test]
fn a_write_creates_confirms_then_replaces_and_archives_the_old_version() {
    let (_directory, store) = open();
    assert_eq!(
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Reference, "First version."),
            DocumentWriter::User,
            10
        ),
        DocumentWriteOutcome::Created
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Reference, "First version."),
            DocumentWriter::User,
            20
        ),
        DocumentWriteOutcome::Confirmed
    );
    let confirmed = store.workstream_document("w1", "notes").unwrap().unwrap();
    assert_eq!(
        (confirmed.created_at_ms, confirmed.confirmed_at_ms),
        (10, 20)
    );
    assert!(store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived
        .is_empty());

    assert_eq!(
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Reference, "Second version."),
            DocumentWriter::Orchestrator,
            30
        ),
        DocumentWriteOutcome::Updated
    );
    let updated = store.workstream_document("w1", "notes").unwrap().unwrap();
    assert_eq!(updated.body, "Second version.");
    assert_eq!(updated.written_by, DocumentWriter::Orchestrator);
    assert_eq!((updated.created_at_ms, updated.confirmed_at_ms), (10, 30));

    let archive = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived;
    assert_eq!(archive.len(), 1);
    assert_eq!(archive[0].key, "notes");
    assert_eq!(archive[0].reason, ArchiveReason::Replaced);
    assert_eq!(archive[0].written_by, DocumentWriter::User);
    assert_eq!(archive[0].archived_by, DocumentWriter::Orchestrator);
    assert_eq!(archive[0].bytes, 49);
    assert!(!archive[0].restored);
    assert_eq!(store.workstream_document_index("w1").unwrap()[0].bytes, 50);
}

#[test]
fn the_index_lists_instructions_first_then_the_most_recently_confirmed_and_carries_no_body() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes-a", DocumentKind::Reference, "A body."),
        DocumentWriter::User,
        30,
    );
    write(
        &store,
        "w1",
        document("notes-b", DocumentKind::Reference, "B body."),
        DocumentWriter::User,
        20,
    );
    write(
        &store,
        "w1",
        document(
            "standing",
            DocumentKind::Instructions,
            "Always run the tests.",
        ),
        DocumentWriter::User,
        10,
    );
    write(
        &store,
        "w1",
        document("notes-c", DocumentKind::Reference, "C body."),
        DocumentWriter::Orchestrator,
        40,
    );

    let keys: Vec<String> = store
        .workstream_document_index("w1")
        .unwrap()
        .into_iter()
        .map(|entry| entry.key)
        .collect();
    assert_eq!(keys, ["standing", "notes-c", "notes-a", "notes-b"]);

    let knowledge = store.workstream_knowledge("w1").unwrap();
    let instructions = knowledge.instructions.unwrap();
    assert_eq!(instructions.key, "standing");
    assert_eq!(instructions.kind, DocumentKind::Instructions);
    assert_eq!(instructions.body, "Always run the tests.");
    let index_keys: Vec<&str> = knowledge
        .index
        .iter()
        .map(|entry| entry.key.as_str())
        .collect();
    assert_eq!(index_keys, ["standing", "notes-c", "notes-a", "notes-b"]);
    assert_eq!(knowledge.index[0].kind, DocumentKind::Instructions);
    assert_eq!(knowledge.index[0].bytes, 65);
    assert_eq!(knowledge.index[1].written_by, DocumentWriter::Orchestrator);
}

#[test]
fn a_workstream_holds_one_instructions_document_and_the_database_refuses_a_second() {
    let (directory, store) = open();
    assert_eq!(
        write(
            &store,
            "w1",
            document("standing", DocumentKind::Instructions, "Rule one."),
            DocumentWriter::User,
            1
        ),
        DocumentWriteOutcome::Created
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("other", DocumentKind::Instructions, "Rule two."),
            DocumentWriter::User,
            2
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::InstructionsExists)
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("standing", DocumentKind::Instructions, "Rule one, revised."),
            DocumentWriter::User,
            3
        ),
        DocumentWriteOutcome::Updated
    );
    assert!(store.workstream_document("w1", "other").unwrap().is_none());
    assert!(try_sql(
        &database(&directory),
        "INSERT INTO workstream_documents (workstream_id, key, kind, title, summary, body, \
         written_by, created_at_ms, confirmed_at_ms) VALUES ('w1', 'second', 'instructions', \
         'T', 'S', 'B', 'user', 1, 1)"
    )
    .is_err());
    let instructions_entries = store
        .workstream_document_index("w1")
        .unwrap()
        .iter()
        .filter(|entry| entry.kind == DocumentKind::Instructions)
        .count();
    assert_eq!(instructions_entries, 1);
}

#[test]
fn instructions_belong_to_one_workstream_each() {
    let (_directory, store) = open();
    store
        .create_workstream(&Workstream::new("w2", "Other", "").unwrap(), "user")
        .unwrap();
    assert_eq!(
        write(
            &store,
            "w1",
            document("standing", DocumentKind::Instructions, "W1 rule."),
            DocumentWriter::User,
            1
        ),
        DocumentWriteOutcome::Created
    );
    assert_eq!(
        write(
            &store,
            "w2",
            document("standing", DocumentKind::Instructions, "W2 rule."),
            DocumentWriter::User,
            1
        ),
        DocumentWriteOutcome::Created
    );
    assert_eq!(
        store
            .workstream_knowledge("w2")
            .unwrap()
            .instructions
            .unwrap()
            .body,
        "W2 rule."
    );
    assert_eq!(store.workstream_document_index("w1").unwrap().len(), 1);
}

#[test]
fn a_refused_write_stores_nothing_and_names_its_refusal() {
    let (_directory, store) = open();
    let cases = [
        (
            DocumentInput {
                key: "Bad Key".to_owned(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::BadKey,
        ),
        (
            DocumentInput {
                title: "   ".to_owned(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::EmptyTitle,
        ),
        (
            DocumentInput {
                title: "two\nlines".to_owned(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::ControlCharacter(KnowledgeField::Title),
        ),
        (
            DocumentInput {
                title: "word ".repeat(41),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::TitleTooLong,
        ),
        (
            DocumentInput {
                title: "token ghp_abcdefghijklmnop".to_owned(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::LooksSensitive(KnowledgeField::Title),
        ),
        (
            DocumentInput {
                summary: String::new(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::EmptySummary,
        ),
        (
            DocumentInput {
                summary: "a".repeat(201),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            KnowledgeRefusal::SummaryTooLong,
        ),
        (
            document("notes", DocumentKind::Reference, " \n\t "),
            KnowledgeRefusal::EmptyBody,
        ),
        (
            document("notes", DocumentKind::Reference, &prose(MAX_BODY_BYTES + 1)),
            KnowledgeRefusal::BodyTooLong,
        ),
        (
            document(
                "notes",
                DocumentKind::Reference,
                "Intro line\nkey sk-abcdefghijkl",
            ),
            KnowledgeRefusal::LooksSensitive(KnowledgeField::Body),
        ),
        (
            document("notes", DocumentKind::Reference, "bell\u{7}"),
            KnowledgeRefusal::ControlCharacter(KnowledgeField::Body),
        ),
        (
            document(
                "standing",
                DocumentKind::Instructions,
                &prose(MAX_INSTRUCTIONS_BODY_BYTES + 1),
            ),
            KnowledgeRefusal::InstructionsTooLong,
        ),
    ];
    for (input, expected) in cases {
        let outcome = write(&store, "w1", input, DocumentWriter::User, 1);
        assert_eq!(
            outcome,
            DocumentWriteOutcome::Refused(expected),
            "{expected:?}"
        );
    }
    assert!(store.workstream_document_index("w1").unwrap().is_empty());
    assert!(store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived
        .is_empty());
}

#[test]
fn a_secret_hidden_behind_a_zero_width_character_is_refused_in_every_field() {
    let (_directory, store) = open();
    let split = format!("ghp_{}\u{200b}{}", "a".repeat(10), "a".repeat(26));
    let refusals = [
        write(
            &store,
            "w1",
            DocumentInput {
                title: format!("token {split}"),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            DocumentWriter::User,
            1,
        ),
        write(
            &store,
            "w1",
            DocumentInput {
                summary: split.clone(),
                ..document("notes", DocumentKind::Reference, "Body.")
            },
            DocumentWriter::User,
            1,
        ),
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Reference, &format!("Notes\n{split}")),
            DocumentWriter::User,
            1,
        ),
    ];
    for outcome in refusals {
        assert!(
            matches!(
                outcome,
                DocumentWriteOutcome::Refused(KnowledgeRefusal::ControlCharacter(_))
                    | DocumentWriteOutcome::Refused(KnowledgeRefusal::LooksSensitive(_))
            ),
            "{outcome:?}"
        );
    }
    assert!(store.workstream_document_index("w1").unwrap().is_empty());
}

#[test]
fn a_key_keeps_its_kind_and_a_write_that_names_the_other_kind_is_refused() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Notes."),
        DocumentWriter::User,
        1,
    );
    write(
        &store,
        "w1",
        document("standing", DocumentKind::Instructions, "Rule."),
        DocumentWriter::User,
        2,
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Instructions, "Rule."),
            DocumentWriter::User,
            3
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::KeyInUse)
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("standing", DocumentKind::Reference, "Notes."),
            DocumentWriter::Orchestrator,
            4
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::KeyInUse)
    );
    assert_eq!(
        store
            .workstream_document("w1", "notes")
            .unwrap()
            .unwrap()
            .kind,
        DocumentKind::Reference
    );
    assert_eq!(
        store
            .workstream_document("w1", "standing")
            .unwrap()
            .unwrap()
            .kind,
        DocumentKind::Instructions
    );
}

#[test]
fn a_write_past_the_workstream_budget_is_refused_with_the_size_it_would_have_had() {
    let (_directory, store) = open();
    for n in 1..=7 {
        write(
            &store,
            "w1",
            document(
                &format!("d{n}"),
                DocumentKind::Reference,
                &prose(MAX_BODY_BYTES),
            ),
            DocumentWriter::User,
            n,
        );
    }
    assert_eq!(
        write(
            &store,
            "w1",
            document("d8", DocumentKind::Reference, &prose(MAX_BODY_BYTES)),
            DocumentWriter::User,
            8
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::OverBudget(OverBudget {
            bytes: 262_352,
            budget: WORKSTREAM_BUDGET_BYTES,
        }))
    );
    assert_eq!(store.workstream_document_index("w1").unwrap().len(), 7);
}

#[test]
fn an_over_budget_workstream_can_be_edited_down_but_not_grown() {
    let (directory, store) = open();
    store
        .create_workstream(&Workstream::new("w2", "Other", "").unwrap(), "user")
        .unwrap();
    let body = prose(MAX_BODY_BYTES);
    for n in 1..=9 {
        try_sql(
            &database(&directory),
            &format!(
                "INSERT INTO workstream_documents (workstream_id, key, kind, title, summary, body, \
                 written_by, created_at_ms, confirmed_at_ms) VALUES ('w2', 'o{n}', 'reference', \
                 'Title of o{n}', 'Summary of o{n}', '{body}', 'user', 1, 1)"
            ),
        )
        .unwrap();
    }
    assert_eq!(
        write(
            &store,
            "w2",
            document("o1", DocumentKind::Reference, &prose(100)),
            DocumentWriter::User,
            2
        ),
        DocumentWriteOutcome::Updated
    );
    let grown = DocumentInput {
        title: prose(200),
        ..document("o3", DocumentKind::Reference, &body)
    };
    assert_eq!(
        store
            .set_workstream_document("w2", grown, DocumentWriter::User, 3)
            .unwrap(),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::OverBudget(OverBudget {
            bytes: 262_667,
            budget: WORKSTREAM_BUDGET_BYTES,
        }))
    );
}

#[test]
fn a_new_key_past_the_document_cap_is_refused_and_an_existing_key_is_not() {
    let (_directory, store) = open();
    for n in 0..MAX_DOCUMENTS {
        write(
            &store,
            "w1",
            document(&format!("d-{n}"), DocumentKind::Reference, "Body text."),
            DocumentWriter::User,
            1,
        );
    }
    assert_eq!(
        write(
            &store,
            "w1",
            document("fresh", DocumentKind::Reference, "Fresh text."),
            DocumentWriter::User,
            2
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::TooManyDocuments)
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("d-0", DocumentKind::Reference, "Changed text."),
            DocumentWriter::User,
            3
        ),
        DocumentWriteOutcome::Updated
    );
}

#[test]
fn a_removed_document_is_archived_and_a_restore_brings_it_back_once() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Kept text."),
        DocumentWriter::User,
        5,
    );
    assert_eq!(
        store
            .remove_workstream_document("w1", "notes", DocumentWriter::Orchestrator, 6)
            .unwrap(),
        RemoveOutcome::Removed
    );
    assert!(store.workstream_document("w1", "notes").unwrap().is_none());
    assert!(store.workstream_document_index("w1").unwrap().is_empty());
    let archive = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived;
    assert_eq!(archive.len(), 1);
    assert_eq!(
        (
            archive[0].reason,
            archive[0].archived_by,
            archive[0].written_by
        ),
        (
            ArchiveReason::Removed,
            DocumentWriter::Orchestrator,
            DocumentWriter::User
        )
    );
    assert_eq!(archive[0].bytes, 45);
    assert!(!archive[0].restored);
    let id = archive[0].id;

    assert_eq!(
        store
            .remove_workstream_document("w1", "notes", DocumentWriter::User, 7)
            .unwrap(),
        RemoveOutcome::NotFound
    );
    assert_eq!(
        store.restore_workstream_document(id, 8).unwrap(),
        (RestoreOutcome::Restored, Some("w1".to_owned()))
    );
    let restored = store.workstream_document("w1", "notes").unwrap().unwrap();
    assert_eq!(restored.body, "Kept text.");
    assert_eq!(restored.written_by, DocumentWriter::User);
    assert_eq!((restored.created_at_ms, restored.confirmed_at_ms), (5, 8));
    assert!(
        store
            .workstream_document_archive("w1", None)
            .unwrap()
            .archived[0]
            .restored
    );
    assert_eq!(
        store.restore_workstream_document(id, 9).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::AlreadyRestored),
            Some("w1".to_owned())
        )
    );
    assert_eq!(
        store.restore_workstream_document(9_999, 9).unwrap(),
        (RestoreOutcome::NotFound, None)
    );
}

#[test]
fn restoring_a_key_that_is_taken_again_is_refused_as_key_in_use() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "First."),
        DocumentWriter::User,
        1,
    );
    store
        .remove_workstream_document("w1", "notes", DocumentWriter::User, 2)
        .unwrap();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Second."),
        DocumentWriter::User,
        3,
    );
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    assert_eq!(
        store.restore_workstream_document(id, 4).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::KeyInUse),
            Some("w1".to_owned())
        )
    );
    assert_eq!(
        store
            .workstream_document("w1", "notes")
            .unwrap()
            .unwrap()
            .body,
        "Second."
    );
    assert!(
        !store
            .workstream_document_archive("w1", None)
            .unwrap()
            .archived[0]
            .restored
    );
}

#[test]
fn restoring_an_instructions_version_while_another_one_exists_is_refused() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("standing", DocumentKind::Instructions, "Old rule."),
        DocumentWriter::User,
        1,
    );
    store
        .remove_workstream_document("w1", "standing", DocumentWriter::User, 2)
        .unwrap();
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    write(
        &store,
        "w1",
        document("other", DocumentKind::Instructions, "New rule."),
        DocumentWriter::User,
        3,
    );
    assert_eq!(
        store.restore_workstream_document(id, 4).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::InstructionsExists),
            Some("w1".to_owned())
        )
    );
    store
        .remove_workstream_document("w1", "other", DocumentWriter::User, 5)
        .unwrap();
    assert_eq!(
        store.restore_workstream_document(id, 6).unwrap(),
        (RestoreOutcome::Restored, Some("w1".to_owned()))
    );
    assert_eq!(
        store
            .workstream_knowledge("w1")
            .unwrap()
            .instructions
            .unwrap()
            .key,
        "standing"
    );
}

#[test]
fn restoring_past_the_document_cap_is_refused() {
    let (_directory, store) = open();
    for n in 0..MAX_DOCUMENTS {
        write(
            &store,
            "w1",
            document(&format!("d-{n}"), DocumentKind::Reference, "Body text."),
            DocumentWriter::User,
            1,
        );
    }
    store
        .remove_workstream_document("w1", "d-0", DocumentWriter::User, 2)
        .unwrap();
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    write(
        &store,
        "w1",
        document("fresh", DocumentKind::Reference, "Fresh text."),
        DocumentWriter::User,
        3,
    );
    assert_eq!(
        store.restore_workstream_document(id, 4).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::TooManyDocuments),
            Some("w1".to_owned())
        )
    );
}

#[test]
fn restoring_past_the_workstream_budget_is_refused_with_the_size_it_would_have_had() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("large", DocumentKind::Reference, &prose(MAX_BODY_BYTES)),
        DocumentWriter::User,
        1,
    );
    store
        .remove_workstream_document("w1", "large", DocumentWriter::User, 2)
        .unwrap();
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    for n in 1..=7 {
        write(
            &store,
            "w1",
            document(
                &format!("d{n}"),
                DocumentKind::Reference,
                &prose(MAX_BODY_BYTES),
            ),
            DocumentWriter::User,
            n + 2,
        );
    }
    assert_eq!(
        store.restore_workstream_document(id, 20).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::OverBudget(OverBudget {
                bytes: 262_361,
                budget: WORKSTREAM_BUDGET_BYTES,
            })),
            Some("w1".to_owned())
        )
    );
    store
        .remove_workstream_document("w1", "d1", DocumentWriter::User, 21)
        .unwrap();
    assert_eq!(
        store.restore_workstream_document(id, 22).unwrap(),
        (RestoreOutcome::Restored, Some("w1".to_owned()))
    );
}

#[test]
fn a_restore_checks_the_rules_again_and_refuses_a_secret_planted_in_the_archive() {
    let (directory, store) = open();
    try_sql(
        &database(&directory),
        "INSERT INTO workstream_document_archive (workstream_id, key, kind, title, summary, body, \
         written_by, created_at_ms, confirmed_at_ms, archived_at_ms, reason, archived_by) \
         VALUES ('w1', 'leak', 'reference', 'Title', 'Summary', 'token ghp_abcdefghijklmnop', \
         'user', 1, 1, 2, 'removed', 'user')",
    )
    .unwrap();
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    assert_eq!(
        store.restore_workstream_document(id, 3).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body)),
            Some("w1".to_owned())
        )
    );
    assert!(store.workstream_document("w1", "leak").unwrap().is_none());
}

#[test]
fn an_archived_workstream_refuses_writes_but_its_documents_stay_readable() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Kept."),
        DocumentWriter::User,
        1,
    );
    store
        .remove_workstream_document("w1", "notes", DocumentWriter::User, 2)
        .unwrap();
    let id = store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived[0]
        .id;
    write(
        &store,
        "w1",
        document("live", DocumentKind::Reference, "Live text."),
        DocumentWriter::User,
        3,
    );
    store
        .update_workstream("w1", 1, None, None, Some(WorkstreamState::Archived), "user")
        .unwrap();

    assert_eq!(
        write(
            &store,
            "w1",
            document("new", DocumentKind::Reference, "New."),
            DocumentWriter::User,
            4
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::WorkstreamArchived)
    );
    assert_eq!(
        write(
            &store,
            "w1",
            document("live", DocumentKind::Reference, "Changed."),
            DocumentWriter::User,
            4
        ),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::WorkstreamArchived)
    );
    assert_eq!(
        store.confirm_workstream_document("w1", "live", 5).unwrap(),
        ConfirmOutcome::Refused(KnowledgeRefusal::WorkstreamArchived)
    );
    assert_eq!(
        store
            .remove_workstream_document("w1", "live", DocumentWriter::User, 5)
            .unwrap(),
        RemoveOutcome::Refused(KnowledgeRefusal::WorkstreamArchived)
    );
    assert_eq!(
        store.restore_workstream_document(id, 5).unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::WorkstreamArchived),
            Some("w1".to_owned())
        )
    );
    assert_eq!(
        store
            .workstream_document("w1", "live")
            .unwrap()
            .unwrap()
            .body,
        "Live text."
    );
    assert_eq!(store.workstream_document_index("w1").unwrap().len(), 1);
    assert_eq!(
        store
            .workstream_document_archive("w1", None)
            .unwrap()
            .archived
            .len(),
        1
    );
}

#[test]
fn an_unknown_workstream_is_a_not_found_error_on_every_call() {
    let (_directory, store) = open();
    assert!(is_unknown_workstream(
        store.workstream_document_index("nope")
    ));
    assert!(is_unknown_workstream(
        store.workstream_document("nope", "notes")
    ));
    assert!(is_unknown_workstream(store.workstream_knowledge("nope")));
    assert!(is_unknown_workstream(
        store.workstream_document_archive("nope", None)
    ));
    assert!(is_unknown_workstream(
        store.confirm_workstream_document("nope", "notes", 1)
    ));
    assert!(is_unknown_workstream(store.remove_workstream_document(
        "nope",
        "notes",
        DocumentWriter::User,
        1
    )));
    assert!(is_unknown_workstream(store.set_workstream_document(
        "nope",
        document("notes", DocumentKind::Reference, "Body."),
        DocumentWriter::User,
        1
    )));
    assert_eq!(
        store.restore_workstream_document(42, 1).unwrap(),
        (RestoreOutcome::NotFound, None)
    );
}

#[test]
fn archive_rows_are_never_deleted_or_rewritten_outside_retention() {
    let (directory, store) = open();
    let path = database(&directory);
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "First."),
        DocumentWriter::User,
        1,
    );
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Second."),
        DocumentWriter::User,
        2,
    );
    store
        .remove_workstream_document("w1", "notes", DocumentWriter::User, 3)
        .unwrap();
    assert!(try_sql(&path, "DELETE FROM workstream_document_archive").is_err());
    assert!(try_sql(
        &path,
        "UPDATE workstream_document_archive SET body = 'planted'"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "UPDATE workstream_document_archive SET archived_at_ms = 1"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "UPDATE workstream_document_archive SET restored_at_ms = 1 WHERE reason = 'removed'"
    )
    .is_ok());
    assert!(try_sql(
        &path,
        "UPDATE workstream_document_archive SET restored_at_ms = 2 WHERE reason = 'removed'"
    )
    .is_err());
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM workstream_document_archive"),
        2
    );
}

#[test]
fn a_write_and_the_archive_row_it_leaves_commit_together_or_not_at_all() {
    let (directory, store) = open();
    let path = database(&directory);
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Old."),
        DocumentWriter::User,
        1,
    );
    try_sql(
        &path,
        "CREATE TRIGGER refuse_archive BEFORE INSERT ON workstream_document_archive \
         BEGIN SELECT RAISE(ABORT, 'simulated archive failure'); END",
    )
    .unwrap();
    assert!(store
        .set_workstream_document(
            "w1",
            document("notes", DocumentKind::Reference, "New."),
            DocumentWriter::User,
            2
        )
        .is_err());
    assert!(store
        .remove_workstream_document("w1", "notes", DocumentWriter::User, 3)
        .is_err());
    assert_eq!(
        store
            .workstream_document("w1", "notes")
            .unwrap()
            .unwrap()
            .body,
        "Old."
    );
    try_sql(&path, "DROP TRIGGER refuse_archive").unwrap();
    assert_eq!(
        write(
            &store,
            "w1",
            document("notes", DocumentKind::Reference, "New."),
            DocumentWriter::User,
            4
        ),
        DocumentWriteOutcome::Updated
    );
    assert_eq!(
        store
            .workstream_document_archive("w1", None)
            .unwrap()
            .archived
            .len(),
        1
    );
}

#[test]
fn confirm_moves_only_the_confirmed_time_and_an_unknown_key_is_not_found() {
    let (_directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Kept."),
        DocumentWriter::User,
        10,
    );
    assert_eq!(
        store
            .confirm_workstream_document("w1", "notes", 50)
            .unwrap(),
        ConfirmOutcome::Confirmed
    );
    let stored = store.workstream_document("w1", "notes").unwrap().unwrap();
    assert_eq!(
        (
            stored.body.as_str(),
            stored.written_by,
            stored.created_at_ms,
            stored.confirmed_at_ms
        ),
        ("Kept.", DocumentWriter::User, 10, 50)
    );
    assert!(store
        .workstream_document_archive("w1", None)
        .unwrap()
        .archived
        .is_empty());
    assert_eq!(
        store
            .confirm_workstream_document("w1", "missing", 60)
            .unwrap(),
        ConfirmOutcome::NotFound
    );
}

#[test]
fn the_archive_lists_the_newest_first_and_at_most_fifty() {
    let (_directory, store) = open();
    let total = KNOWLEDGE_ARCHIVE_LISTED + 5;
    for n in 0..total {
        let key = format!("k-{n}");
        let now = u64::try_from(n).unwrap() + 1;
        write(
            &store,
            "w1",
            document(&key, DocumentKind::Reference, "Body."),
            DocumentWriter::User,
            now,
        );
        store
            .remove_workstream_document("w1", &key, DocumentWriter::User, now)
            .unwrap();
    }
    let page = store.workstream_document_archive("w1", None).unwrap();
    assert_eq!(page.archived.len(), 50);
    assert!(page.has_more);
    assert_eq!(page.archived[0].key, "k-54");
    assert_eq!(page.archived[49].key, "k-5");
}

#[test]
fn the_archive_pages_back_through_every_row_once_and_says_when_older_rows_remain() {
    let (_directory, store) = open();
    for n in 0..120_usize {
        let key = format!("k-{n}");
        let now = u64::try_from(n).unwrap() + 1;
        write(
            &store,
            "w1",
            document(&key, DocumentKind::Reference, "Body."),
            DocumentWriter::User,
            now,
        );
        store
            .remove_workstream_document("w1", &key, DocumentWriter::User, now)
            .unwrap();
    }
    let mut keys = Vec::new();
    let mut page_sizes = Vec::new();
    let mut before_id = None;
    loop {
        let page = store.workstream_document_archive("w1", before_id).unwrap();
        page_sizes.push(page.archived.len());
        keys.extend(page.archived.iter().map(|row| row.key.clone()));
        if !page.has_more {
            break;
        }
        before_id = page.archived.last().map(|row| row.id);
    }
    assert_eq!(page_sizes, [50, 50, 20]);
    let newest_first: Vec<String> = (0..120_usize).rev().map(|n| format!("k-{n}")).collect();
    assert_eq!(keys, newest_first);
}

#[test]
fn the_database_keeps_a_document_key_unique_within_its_workstream() {
    let (directory, store) = open();
    write(
        &store,
        "w1",
        document("notes", DocumentKind::Reference, "Kept."),
        DocumentWriter::User,
        1,
    );
    assert!(try_sql(
        &database(&directory),
        "INSERT INTO workstream_documents (workstream_id, key, kind, title, summary, body, \
         written_by, created_at_ms, confirmed_at_ms) VALUES ('w1', 'notes', 'reference', 'T', \
         'S', 'B', 'user', 1, 1)"
    )
    .is_err());
}
