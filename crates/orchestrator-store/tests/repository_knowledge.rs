//! Repository knowledge (DPES-1108, migration 0134): a repository's documents, their archive and
//! restores, the refusal of an instructions document, the archive's own refusals, an archived
//! project, and the migration of project memory into repository documents.
//!
//! The store's public API does the reads and writes. A second raw connection tries the writes the
//! database itself must refuse, and plants the memory rows the migration reads.

use std::path::{Path, PathBuf};

use orchestrator_core::knowledge::{
    DocumentKind, KnowledgeOwner, KnowledgeOwnerKind, KnowledgeRefusal,
};
use orchestrator_core::memory::MemoryKind;
use orchestrator_core::Project;
use orchestrator_store::{
    ArchiveReason, ConfirmOutcome, DocumentInput, DocumentWriteOutcome, DocumentWriter,
    RemoveOutcome, RestoreOutcome, SqliteStore, StoreError,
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

/// Runs one statement on a second connection, which the database must take.
fn execute(path: &Path, sql: &str) {
    try_sql(path, sql).unwrap();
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

fn register(store: &SqliteStore, id: &str) {
    store
        .register_project(&Project {
            id: id.to_owned(),
            root_path: format!("/work/{id}"),
            settings: serde_json::json!({}),
        })
        .unwrap();
}

/// A store with project `p1` registered, which holds no documents yet.
fn open() -> (tempfile::TempDir, PathBuf, SqliteStore) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("store.sqlite");
    let store = SqliteStore::new(&path).unwrap();
    register(&store, "p1");
    (directory, path, store)
}

fn repository(id: &str) -> KnowledgeOwner {
    KnowledgeOwner::Repository(id.to_owned())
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

#[test]
fn a_repository_document_is_written_replaced_removed_and_restored_once() {
    let (_directory, _path, store) = open();
    let owner = repository("p1");
    let reference = DocumentKind::Reference;
    assert_eq!(
        store
            .set_document(
                &owner,
                document("pr-size", reference, "Under 400 lines."),
                DocumentWriter::User,
                10
            )
            .unwrap(),
        DocumentWriteOutcome::Created
    );
    assert_eq!(
        store
            .set_document(
                &owner,
                document("pr-size", reference, "Under 300 lines."),
                DocumentWriter::Orchestrator,
                20
            )
            .unwrap(),
        DocumentWriteOutcome::Updated
    );
    assert_eq!(
        store
            .set_document(
                &owner,
                document("pr-size", reference, "Under 300 lines."),
                DocumentWriter::User,
                30
            )
            .unwrap(),
        DocumentWriteOutcome::Confirmed
    );
    let current = store
        .document(&owner, "pr-size")
        .unwrap()
        .expect("the document");
    assert_eq!(current.body, "Under 300 lines.");
    assert_eq!(current.written_by, DocumentWriter::Orchestrator);
    assert_eq!((current.created_at_ms, current.confirmed_at_ms), (10, 30));

    let archive = store.document_archive(&owner, None).unwrap();
    assert_eq!(archive.archived.len(), 1);
    assert_eq!(archive.archived[0].reason, ArchiveReason::Replaced);
    assert_eq!(
        archive.archived[0].archived_by,
        DocumentWriter::Orchestrator
    );
    assert_eq!(archive.archived[0].archived_at_ms, 20);

    assert_eq!(
        store
            .remove_document(&owner, "pr-size", DocumentWriter::User, 40)
            .unwrap(),
        RemoveOutcome::Removed
    );
    assert!(store.document(&owner, "pr-size").unwrap().is_none());
    let archive = store.document_archive(&owner, None).unwrap();
    assert_eq!(archive.archived.len(), 2);
    let removed = archive.archived[0].clone();
    let replaced = archive.archived[1].clone();
    assert_eq!(removed.reason, ArchiveReason::Removed);
    assert_eq!(removed.archived_by, DocumentWriter::User);

    assert_eq!(
        store
            .restore_document(KnowledgeOwnerKind::Repository, removed.id, 50)
            .unwrap(),
        (RestoreOutcome::Restored, Some("p1".to_owned()))
    );
    let restored = store
        .document(&owner, "pr-size")
        .unwrap()
        .expect("restored");
    assert_eq!(
        (restored.body.as_str(), restored.confirmed_at_ms),
        ("Under 300 lines.", 50)
    );
    assert_eq!(
        store
            .restore_document(KnowledgeOwnerKind::Repository, removed.id, 60)
            .unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::AlreadyRestored),
            Some("p1".to_owned())
        )
    );
    assert_eq!(
        store
            .restore_document(KnowledgeOwnerKind::Repository, replaced.id, 70)
            .unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::KeyInUse),
            Some("p1".to_owned())
        )
    );
}

#[test]
fn a_repository_refuses_an_instructions_document_and_stores_nothing() {
    let (_directory, path, store) = open();
    assert_eq!(
        store
            .set_document(
                &repository("p1"),
                document("standing", DocumentKind::Instructions, "Run the tests."),
                DocumentWriter::User,
                10
            )
            .unwrap(),
        DocumentWriteOutcome::Refused(KnowledgeRefusal::InstructionsNotAllowed)
    );
    assert!(store
        .document(&repository("p1"), "standing")
        .unwrap()
        .is_none());
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM repository_documents"),
        0
    );
}

#[test]
fn the_database_lets_a_repository_archive_change_only_through_retention_and_restores_once() {
    let (_directory, path, store) = open();
    let owner = repository("p1");
    let reference = DocumentKind::Reference;
    store
        .set_document(
            &owner,
            document("pr-size", reference, "Under 400 lines."),
            DocumentWriter::User,
            10,
        )
        .unwrap();
    store
        .set_document(
            &owner,
            document("pr-size", reference, "Under 300 lines."),
            DocumentWriter::User,
            20,
        )
        .unwrap();
    store
        .remove_document(&owner, "pr-size", DocumentWriter::User, 30)
        .unwrap();
    assert_eq!(
        scalar(&path, "SELECT COUNT(*) FROM repository_document_archive"),
        2
    );

    assert!(try_sql(
        &path,
        "DELETE FROM repository_document_archive WHERE reason = 'replaced'"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "DELETE FROM repository_document_archive WHERE reason = 'removed'"
    )
    .is_err());

    execute(
        &path,
        "UPDATE repository_document_archive SET restored_at_ms = 5 WHERE reason = 'removed'",
    );
    assert!(try_sql(
        &path,
        "UPDATE repository_document_archive SET restored_at_ms = 6 WHERE reason = 'removed'"
    )
    .is_err());
    assert!(try_sql(
        &path,
        "UPDATE repository_document_archive SET body = 'changed' WHERE reason = 'replaced'"
    )
    .is_err());
}

#[test]
fn an_archived_repository_keeps_its_documents_and_refuses_writes_until_it_is_registered_again() {
    let (_directory, _path, store) = open();
    let owner = repository("p1");
    let reference = DocumentKind::Reference;
    store
        .set_document(
            &owner,
            document("pr-size", reference, "Under 400 lines."),
            DocumentWriter::User,
            10,
        )
        .unwrap();
    store
        .set_document(
            &owner,
            document("pr-size", reference, "Under 300 lines."),
            DocumentWriter::User,
            20,
        )
        .unwrap();
    let replaced_id = store.document_archive(&owner, None).unwrap().archived[0].id;
    assert!(store.archive_project("p1").unwrap());

    assert_eq!(store.document_index(&owner).unwrap().len(), 1);
    assert_eq!(
        store
            .document(&owner, "pr-size")
            .unwrap()
            .expect("kept")
            .body,
        "Under 300 lines."
    );
    assert_eq!(
        store.document_archive(&owner, None).unwrap().archived.len(),
        1
    );

    let refused = DocumentWriteOutcome::Refused(KnowledgeRefusal::RepositoryArchived);
    assert_eq!(
        store
            .set_document(
                &owner,
                document("pr-size", reference, "Under 200 lines."),
                DocumentWriter::User,
                30
            )
            .unwrap(),
        refused
    );
    assert_eq!(
        store
            .set_document(
                &owner,
                document("fresh", reference, "New."),
                DocumentWriter::User,
                30
            )
            .unwrap(),
        refused
    );
    assert_eq!(
        store.confirm_document(&owner, "pr-size", 30).unwrap(),
        ConfirmOutcome::Refused(KnowledgeRefusal::RepositoryArchived)
    );
    assert_eq!(
        store
            .remove_document(&owner, "pr-size", DocumentWriter::User, 30)
            .unwrap(),
        RemoveOutcome::Refused(KnowledgeRefusal::RepositoryArchived)
    );
    assert_eq!(
        store
            .restore_document(KnowledgeOwnerKind::Repository, replaced_id, 30)
            .unwrap(),
        (
            RestoreOutcome::Refused(KnowledgeRefusal::RepositoryArchived),
            Some("p1".to_owned())
        )
    );

    assert!(store.restore_project("p1").unwrap());
    assert_eq!(
        store
            .set_document(
                &owner,
                document("pr-size", reference, "Under 200 lines."),
                DocumentWriter::User,
                40
            )
            .unwrap(),
        DocumentWriteOutcome::Updated
    );
}

#[test]
fn an_unknown_repository_is_a_not_found_error() {
    let (_directory, _path, store) = open();
    assert!(matches!(
        store.document_index(&repository("nope")),
        Err(StoreError::RecordNotFound {
            entity: "project",
            ..
        })
    ));
    assert!(matches!(
        store.set_document(
            &repository("nope"),
            document("notes", DocumentKind::Reference, "Body."),
            DocumentWriter::User,
            1
        ),
        Err(StoreError::RecordNotFound {
            entity: "project",
            ..
        })
    ));
}

#[test]
fn project_learnings_and_preferences_become_repository_documents_and_everything_else_stays() {
    let (_directory, path, store) = open();
    register(&store, "p2");
    store.archive_project("p2").unwrap();
    store
        .set_document(
            &repository("p1"),
            document("ship-plan", DocumentKind::Reference, "Existing plan."),
            DocumentWriter::User,
            5,
        )
        .unwrap();
    execute(
        &path,
        "INSERT INTO memory_entries (kind, scope, key, text, written_by, created_at_ms, \
         confirmed_at_ms) VALUES \
         ('learning', 'project:p1', 'pr-size', 'Keep pull requests under 400 lines.', \
          'orchestrator', 100, 200), \
         ('preference', 'project:p1', 'tone', 'Write short answers.', 'user', 300, 400), \
         ('brief', 'project:p1', 'standing', 'Standing brief text.', 'orchestrator', 500, 600), \
         ('commitment', 'project:p1', 'ship-release', 'Ship the release on Friday.', 'user', \
          700, 800), \
         ('learning', 'project:p1', 'ship-plan', 'Plan text.', 'orchestrator', 900, 1000), \
         ('learning', 'project:p1', 'token-note', 'token ghp_abcdefghijklmnop', 'orchestrator', \
          900, 1000), \
         ('learning', 'project:p1', 'bell-note', 'bell\u{7}ring', 'orchestrator', 900, 1000), \
         ('learning', 'project:missing', 'orphan', 'Orphan learning.', 'orchestrator', 1, 1), \
         ('learning', 'project:p2', 'archived-note', 'Archived learning.', 'orchestrator', 1, 1), \
         ('learning', 'global', 'shared', 'Global learning.', 'orchestrator', 1, 1)",
    );

    let report = store
        .migrate_project_memory_to_repository_knowledge(5_000)
        .unwrap();
    assert_eq!(report.moved, 2);
    let skipped: Vec<(&str, &str, MemoryKind, &str)> = report
        .skipped
        .iter()
        .map(|entry| {
            (
                entry.project_id.as_str(),
                entry.key.as_str(),
                entry.kind,
                entry.reason.as_str(),
            )
        })
        .collect();
    assert_eq!(
        skipped,
        [
            ("missing", "orphan", MemoryKind::Learning, "unknown_project"),
            ("p1", "bell-note", MemoryKind::Learning, "control_character"),
            ("p1", "ship-plan", MemoryKind::Learning, "key_in_use"),
            ("p1", "token-note", MemoryKind::Learning, "looks_sensitive"),
            (
                "p2",
                "archived-note",
                MemoryKind::Learning,
                "repository_archived"
            ),
        ]
    );

    let pr_size = store
        .document(&repository("p1"), "pr-size")
        .unwrap()
        .expect("moved");
    assert_eq!(pr_size.title, "Pr size");
    assert_eq!(pr_size.summary, "Keep pull requests under 400 lines.");
    assert_eq!(pr_size.body, "Keep pull requests under 400 lines.");
    assert_eq!(pr_size.written_by, DocumentWriter::Orchestrator);
    assert_eq!((pr_size.created_at_ms, pr_size.confirmed_at_ms), (100, 200));

    let tone = store
        .document(&repository("p1"), "tone")
        .unwrap()
        .expect("moved");
    assert_eq!(tone.title, "Preference: Tone");
    assert_eq!(tone.summary, "Preference: Write short answers.");
    assert_eq!(tone.body, "Write short answers.");
    assert_eq!(tone.written_by, DocumentWriter::User);
    assert_eq!((tone.created_at_ms, tone.confirmed_at_ms), (300, 400));

    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM repository_documents WHERE project_id = 'p1'"
        ),
        3
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM memory_archive WHERE scope = 'project:p1' \
             AND reason = 'replaced' AND archived_by = 'orchestrator' AND archived_at_ms = 5000"
        ),
        2
    );
    assert_eq!(
        strings(
            &path,
            "SELECT text FROM memory_entries WHERE kind IN ('brief', 'commitment') ORDER BY key"
        ),
        ["Ship the release on Friday.", "Standing brief text."]
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM memory_entries WHERE scope = 'project:p1' \
             AND kind IN ('learning', 'preference')"
        ),
        3
    );
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM memory_entries WHERE scope = 'global'"
        ),
        1
    );

    let again = store
        .migrate_project_memory_to_repository_knowledge(6_000)
        .unwrap();
    assert_eq!(again.moved, 0);
    assert_eq!(again.skipped, report.skipped);
    assert_eq!(scalar(&path, "SELECT COUNT(*) FROM memory_archive"), 2);
    assert_eq!(
        scalar(
            &path,
            "SELECT COUNT(*) FROM repository_documents WHERE project_id = 'p1'"
        ),
        3
    );
}
