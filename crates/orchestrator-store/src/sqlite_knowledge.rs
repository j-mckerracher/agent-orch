//! Knowledge documents (DPES-1108, migrations 0132 and 0133): a workstream's or a repository's
//! documents, a workstream's one instructions document, and the archive of every version that left
//! them.
//!
//! [`orchestrator_core::knowledge`] holds the rules. Every write runs in one `BEGIN IMMEDIATE`
//! transaction that reads the owner's state and documents, checks the rules and writes. A document
//! that is replaced or removed is copied to its owner's archive in the same transaction, so nothing
//! is lost and the user can restore it. The store checks the core rules again, so a caller that
//! skipped them cannot plant a refused document. A refusal is an outcome with a stable code, never
//! the document text. An unknown owner is a not-found error, and an archived owner refuses writes
//! while its documents stay readable.
//!
//! A workstream and a repository run the same statements. [`Tables`] names the tables and the owner
//! column of each kind. A workstream is archived by its state, a repository by its project's
//! `archived_at` marker.

use orchestrator_core::knowledge::{
    check_document_for, check_write_for, document_bytes, DocumentKind, HeldDocument,
    KnowledgeOwner, KnowledgeOwnerKind, KnowledgeRefusal, MAX_SUMMARY_BYTES, MAX_TITLE_CHARS,
};
use orchestrator_core::memory::MemoryKind;
use orchestrator_core::workstream::WorkstreamState;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_record::{db_ms, ms};
use crate::{SqliteStore, StoreError};

/// Most archived documents one listing returns, newest first.
pub const KNOWLEDGE_ARCHIVE_LISTED: usize = 50;

/// The bytes of one stored document's key, title, summary and body, measured in SQL so that an
/// index read never loads a body. The same number as [`document_bytes`] of the same text.
const DOCUMENT_BYTES: &str = "LENGTH(CAST(key AS BLOB)) + LENGTH(CAST(title AS BLOB)) \
    + LENGTH(CAST(summary AS BLOB)) + LENGTH(CAST(body AS BLOB))";

/// Who wrote a document, or archived one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentWriter {
    /// The user, through the knowledge section of a workstream or a repository.
    User,
    /// An orchestrator, through an approved `knowledge.set` or `knowledge.remove` action, or the
    /// memory migration.
    Orchestrator,
}

impl DocumentWriter {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Orchestrator => "orchestrator",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "orchestrator" => Some(Self::Orchestrator),
            _ => None,
        }
    }
}

/// Why a document left its owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArchiveReason {
    /// A newer version replaced it.
    Replaced,
    /// It was removed.
    Removed,
}

impl ArchiveReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replaced => "replaced",
            Self::Removed => "removed",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "replaced" => Some(Self::Replaced),
            "removed" => Some(Self::Removed),
            _ => None,
        }
    }
}

/// One document, with its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkstreamDocument {
    pub key: String,
    pub kind: DocumentKind,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub written_by: DocumentWriter,
    pub created_at_ms: u64,
    pub confirmed_at_ms: u64,
}

/// One document as the index lists it: everything but the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentIndexEntry {
    pub key: String,
    pub kind: DocumentKind,
    pub title: String,
    pub summary: String,
    pub written_by: DocumentWriter,
    pub created_at_ms: u64,
    pub confirmed_at_ms: u64,
    /// The bytes the document takes from the owner's budget.
    pub bytes: usize,
}

/// One archived version of a document, without its body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivedDocument {
    pub id: i64,
    pub key: String,
    pub kind: DocumentKind,
    pub title: String,
    pub summary: String,
    pub written_by: DocumentWriter,
    pub archived_at_ms: u64,
    pub reason: ArchiveReason,
    pub archived_by: DocumentWriter,
    pub restored: bool,
    /// The bytes the archived version took from the owner's budget.
    pub bytes: usize,
}

/// One page of an owner's archive, newest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchivePage {
    /// At most [`KNOWLEDGE_ARCHIVE_LISTED`] rows, newest first. No bodies.
    pub archived: Vec<ArchivedDocument>,
    /// Whether older rows remain. The page's last id is the `before_id` that reads them.
    pub has_more: bool,
}

/// What a write asks to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentInput {
    pub key: String,
    pub kind: DocumentKind,
    pub title: String,
    pub summary: String,
    pub body: String,
}

/// A workstream's instructions document, and its index. The index lists every document, the
/// instructions one included, flagged by its kind, with the instructions first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkstreamKnowledge {
    pub instructions: Option<WorkstreamDocument>,
    pub index: Vec<DocumentIndexEntry>,
}

/// What a write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DocumentWriteOutcome {
    /// A new key.
    Created,
    /// The key held other content, which is now archived as `replaced`.
    Updated,
    /// The key held the same content: only its last-confirmed time moved.
    Confirmed,
    /// Nothing was written.
    Refused(KnowledgeRefusal),
}

/// What a confirm did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmOutcome {
    Confirmed,
    NotFound,
    Refused(KnowledgeRefusal),
}

/// What a remove did. A removed document is archived as `removed`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    NotFound,
    Refused(KnowledgeRefusal),
}

/// What a restore did. A restored version is written back as confirmed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored,
    NotFound,
    Refused(KnowledgeRefusal),
}

/// A project memory entry the migration left in memory, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemoryMigrationSkipped {
    pub project_id: String,
    pub key: String,
    pub kind: MemoryKind,
    /// A stable code: a refusal's code, or `unknown_project`, `repository_archived` or `key_in_use`.
    pub reason: String,
}

/// What the memory migration did: how many entries became repository documents, and the entries it
/// left in memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectMemoryMigrationReport {
    pub moved: usize,
    pub skipped: Vec<ProjectMemoryMigrationSkipped>,
}

/// The tables of one kind of owner's documents, and the column that names the owner in each.
struct Tables {
    owner: &'static str,
    documents: &'static str,
    archive: &'static str,
}

const WORKSTREAM_TABLES: Tables = Tables {
    owner: "workstream_id",
    documents: "workstream_documents",
    archive: "workstream_document_archive",
};

const REPOSITORY_TABLES: Tables = Tables {
    owner: "project_id",
    documents: "repository_documents",
    archive: "repository_document_archive",
};

fn tables_of(kind: KnowledgeOwnerKind) -> &'static Tables {
    match kind {
        KnowledgeOwnerKind::Workstream => &WORKSTREAM_TABLES,
        KnowledgeOwnerKind::Repository => &REPOSITORY_TABLES,
    }
}

/// One archived row as a restore reads it.
struct ArchivedRow {
    owner_id: String,
    document: WorkstreamDocument,
    restored: bool,
}

/// A row that holds a stored value this build does not know. The database checks prevent it, so
/// it reads as a decode error rather than a default.
fn corrupt(column: &str, value: &str) -> StoreError {
    sqlx::Error::Decode(format!("stored {column} {value:?} is not a known value").into()).into()
}

fn decode_kind(value: &str) -> Result<DocumentKind, StoreError> {
    DocumentKind::parse(value).ok_or_else(|| corrupt("kind", value))
}

fn decode_writer(value: &str) -> Result<DocumentWriter, StoreError> {
    DocumentWriter::parse(value).ok_or_else(|| corrupt("written_by", value))
}

fn decode_reason(value: &str) -> Result<ArchiveReason, StoreError> {
    ArchiveReason::parse(value).ok_or_else(|| corrupt("reason", value))
}

fn size(value: i64) -> usize {
    usize::try_from(value).unwrap_or(0)
}

fn document_from_row(row: &SqliteRow) -> Result<WorkstreamDocument, StoreError> {
    let kind: String = row.try_get("kind")?;
    let written_by: String = row.try_get("written_by")?;
    Ok(WorkstreamDocument {
        key: row.try_get("key")?,
        kind: decode_kind(&kind)?,
        title: row.try_get("title")?,
        summary: row.try_get("summary")?,
        body: row.try_get("body")?,
        written_by: decode_writer(&written_by)?,
        created_at_ms: ms(row.try_get("created_at_ms")?),
        confirmed_at_ms: ms(row.try_get("confirmed_at_ms")?),
    })
}

fn index_entry_from_row(row: &SqliteRow) -> Result<DocumentIndexEntry, StoreError> {
    let kind: String = row.try_get("kind")?;
    let written_by: String = row.try_get("written_by")?;
    Ok(DocumentIndexEntry {
        key: row.try_get("key")?,
        kind: decode_kind(&kind)?,
        title: row.try_get("title")?,
        summary: row.try_get("summary")?,
        written_by: decode_writer(&written_by)?,
        created_at_ms: ms(row.try_get("created_at_ms")?),
        confirmed_at_ms: ms(row.try_get("confirmed_at_ms")?),
        bytes: size(row.try_get("bytes")?),
    })
}

fn held_from_row(row: &SqliteRow) -> Result<HeldDocument, StoreError> {
    let kind: String = row.try_get("kind")?;
    Ok(HeldDocument {
        key: row.try_get("key")?,
        kind: decode_kind(&kind)?,
        bytes: size(row.try_get("bytes")?),
    })
}

fn archived_from_row(row: &SqliteRow) -> Result<ArchivedDocument, StoreError> {
    let kind: String = row.try_get("kind")?;
    let written_by: String = row.try_get("written_by")?;
    let reason: String = row.try_get("reason")?;
    let archived_by: String = row.try_get("archived_by")?;
    let restored: Option<i64> = row.try_get("restored_at_ms")?;
    Ok(ArchivedDocument {
        id: row.try_get("id")?,
        key: row.try_get("key")?,
        kind: decode_kind(&kind)?,
        title: row.try_get("title")?,
        summary: row.try_get("summary")?,
        written_by: decode_writer(&written_by)?,
        archived_at_ms: ms(row.try_get("archived_at_ms")?),
        reason: decode_reason(&reason)?,
        archived_by: decode_writer(&archived_by)?,
        restored: restored.is_some(),
        bytes: size(row.try_get("bytes")?),
    })
}

fn archived_row_from(row: &SqliteRow) -> Result<ArchivedRow, StoreError> {
    let restored: Option<i64> = row.try_get("restored_at_ms")?;
    Ok(ArchivedRow {
        owner_id: row.try_get("owner_id")?,
        document: document_from_row(row)?,
        restored: restored.is_some(),
    })
}

/// Whether the owner is archived: a workstream by its state, a repository by its project's archive
/// marker. An unknown owner is a not-found error, which every call reports, read or write.
async fn owner_archived(
    connection: &mut SqliteConnection,
    kind: KnowledgeOwnerKind,
    id: &str,
) -> Result<bool, StoreError> {
    match kind {
        KnowledgeOwnerKind::Workstream => {
            let state: Option<String> =
                sqlx::query_scalar("SELECT state FROM workstreams WHERE id = ?")
                    .bind(id)
                    .fetch_optional(connection)
                    .await?;
            state
                .map(|state| state == WorkstreamState::Archived.tag())
                .ok_or_else(|| StoreError::RecordNotFound {
                    entity: "workstream",
                    id: id.to_owned(),
                })
        }
        KnowledgeOwnerKind::Repository => {
            let archived: Option<Option<String>> =
                sqlx::query_scalar("SELECT archived_at FROM projects WHERE id = ?")
                    .bind(id)
                    .fetch_optional(connection)
                    .await?;
            archived
                .map(|archived| archived.is_some())
                .ok_or_else(|| StoreError::RecordNotFound {
                    entity: "project",
                    id: id.to_owned(),
                })
        }
    }
}

/// The refusal of a write to an archived owner.
const fn archived_refusal(kind: KnowledgeOwnerKind) -> KnowledgeRefusal {
    match kind {
        KnowledgeOwnerKind::Workstream => KnowledgeRefusal::WorkstreamArchived,
        KnowledgeOwnerKind::Repository => KnowledgeRefusal::RepositoryArchived,
    }
}

async fn held_documents(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
) -> Result<Vec<HeldDocument>, StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, {DOCUMENT_BYTES} AS bytes FROM {documents} WHERE {owner} = ?"
    )))
    .bind(id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(held_from_row).collect()
}

async fn read_index(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
) -> Result<Vec<DocumentIndexEntry>, StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, title, summary, written_by, created_at_ms, confirmed_at_ms, \
         {DOCUMENT_BYTES} AS bytes FROM {documents} WHERE {owner} = ? \
         ORDER BY (kind = 'instructions') DESC, confirmed_at_ms DESC, key"
    )))
    .bind(id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(index_entry_from_row).collect()
}

async fn read_document(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    key: &str,
) -> Result<Option<WorkstreamDocument>, StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms \
         FROM {documents} WHERE {owner} = ? AND key = ?"
    )))
    .bind(id)
    .bind(key)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(document_from_row).transpose()
}

async fn read_instructions(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
) -> Result<Option<WorkstreamDocument>, StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms \
         FROM {documents} WHERE {owner} = ? AND kind = 'instructions'"
    )))
    .bind(id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(document_from_row).transpose()
}

async fn archived_row(
    connection: &mut SqliteConnection,
    tables: &Tables,
    archive_id: i64,
) -> Result<Option<ArchivedRow>, StoreError> {
    let Tables { owner, archive, .. } = tables;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {owner} AS owner_id, key, kind, title, summary, body, written_by, created_at_ms, \
         confirmed_at_ms, restored_at_ms FROM {archive} WHERE id = ?"
    )))
    .bind(archive_id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(archived_row_from).transpose()
}

async fn insert_document(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    document: &WorkstreamDocument,
) -> Result<(), StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {documents} \
         ({owner}, key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )))
    .bind(id)
    .bind(&document.key)
    .bind(document.kind.as_str())
    .bind(&document.title)
    .bind(&document.summary)
    .bind(&document.body)
    .bind(document.written_by.as_str())
    .bind(db_ms(document.created_at_ms))
    .bind(db_ms(document.confirmed_at_ms))
    .execute(connection)
    .await?;
    Ok(())
}

/// Writes a document's text, writer and confirmation over the row under its key. The kind and the
/// creation time never change under a key.
async fn update_document(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    document: &WorkstreamDocument,
) -> Result<(), StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {documents} SET title = ?, summary = ?, body = ?, written_by = ?, \
         confirmed_at_ms = ? WHERE {owner} = ? AND key = ?"
    )))
    .bind(&document.title)
    .bind(&document.summary)
    .bind(&document.body)
    .bind(document.written_by.as_str())
    .bind(db_ms(document.confirmed_at_ms))
    .bind(id)
    .bind(&document.key)
    .execute(connection)
    .await?;
    Ok(())
}

/// Moves the confirmed time of the row under `key`. Returns the rows changed: zero when the owner
/// holds no such key.
async fn confirm_row(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    key: &str,
    now_ms: u64,
) -> Result<u64, StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {documents} SET confirmed_at_ms = ? WHERE {owner} = ? AND key = ?"
    )))
    .bind(db_ms(now_ms))
    .bind(id)
    .bind(key)
    .execute(connection)
    .await?
    .rows_affected();
    Ok(rows)
}

/// Copies one live document to the archive, with the reason it left and who made it leave.
async fn archive_document(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    document: &WorkstreamDocument,
    reason: ArchiveReason,
    by: DocumentWriter,
    now_ms: u64,
) -> Result<(), StoreError> {
    let Tables { owner, archive, .. } = tables;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO {archive} \
         ({owner}, key, kind, title, summary, body, written_by, created_at_ms, \
          confirmed_at_ms, archived_at_ms, reason, archived_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
    )))
    .bind(id)
    .bind(&document.key)
    .bind(document.kind.as_str())
    .bind(&document.title)
    .bind(&document.summary)
    .bind(&document.body)
    .bind(document.written_by.as_str())
    .bind(db_ms(document.created_at_ms))
    .bind(db_ms(document.confirmed_at_ms))
    .bind(db_ms(now_ms))
    .bind(reason.as_str())
    .bind(by.as_str())
    .execute(connection)
    .await?;
    Ok(())
}

async fn delete_document(
    connection: &mut SqliteConnection,
    tables: &Tables,
    id: &str,
    key: &str,
) -> Result<(), StoreError> {
    let Tables {
        owner, documents, ..
    } = tables;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {documents} WHERE {owner} = ? AND key = ?"
    )))
    .bind(id)
    .bind(key)
    .execute(connection)
    .await?;
    Ok(())
}

/// A project's memory entry, as the migration reads it.
struct ProjectEntry {
    scope: String,
    project_id: String,
    kind: MemoryKind,
    key: String,
    text: String,
    written_by: DocumentWriter,
    created_at_ms: u64,
    confirmed_at_ms: u64,
}

fn project_entry_from_row(row: &SqliteRow) -> Result<ProjectEntry, StoreError> {
    let kind: String = row.try_get("kind")?;
    let written_by: String = row.try_get("written_by")?;
    Ok(ProjectEntry {
        scope: row.try_get("scope")?,
        project_id: row.try_get("project_id")?,
        kind: MemoryKind::parse(&kind).ok_or_else(|| corrupt("kind", &kind))?,
        key: row.try_get("key")?,
        text: row.try_get("text")?,
        written_by: decode_writer(&written_by)?,
        created_at_ms: ms(row.try_get("created_at_ms")?),
        confirmed_at_ms: ms(row.try_get("confirmed_at_ms")?),
    })
}

/// The reference document a project's memory entry becomes: its key, a title and a summary made
/// from it, and its text as the body. A preference's title and summary say so. The title is cut to
/// [`MAX_TITLE_CHARS`] characters and the summary to [`MAX_SUMMARY_BYTES`] bytes, at a character
/// boundary. The body keeps the whole text.
fn repository_document_of(entry: &ProjectEntry) -> WorkstreamDocument {
    let mut title = humanize(&entry.key);
    let mut summary = entry.text.split_whitespace().collect::<Vec<_>>().join(" ");
    if entry.kind == MemoryKind::Preference {
        title = format!("Preference: {title}");
        if !summary.starts_with("Preference:") {
            summary = format!("Preference: {summary}");
        }
    }
    WorkstreamDocument {
        key: entry.key.clone(),
        kind: DocumentKind::Reference,
        title: title.chars().take(MAX_TITLE_CHARS).collect(),
        summary: truncate_bytes(&summary, MAX_SUMMARY_BYTES).to_owned(),
        body: entry.text.clone(),
        written_by: entry.written_by,
        created_at_ms: entry.created_at_ms,
        confirmed_at_ms: entry.confirmed_at_ms,
    }
}

/// A key as a title: its hyphens become spaces and its first character is capitalized.
fn humanize(key: &str) -> String {
    let spaced = key.replace('-', " ");
    let mut characters = spaced.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

/// The longest prefix of `text` that is at most `max` bytes and ends on a character boundary.
fn truncate_bytes(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Moves one project memory entry into its project's repository documents, inside the migration's
/// transaction. Returns why the entry stays in memory, or `None` once it has moved.
async fn migrate_entry(
    connection: &mut SqliteConnection,
    entry: &ProjectEntry,
    now_ms: u64,
) -> Result<Option<String>, StoreError> {
    let archived: Option<Option<String>> =
        sqlx::query_scalar("SELECT archived_at FROM projects WHERE id = ?")
            .bind(&entry.project_id)
            .fetch_optional(&mut *connection)
            .await?;
    match archived {
        None => return Ok(Some("unknown_project".to_owned())),
        Some(Some(_)) => return Ok(Some(KnowledgeRefusal::RepositoryArchived.code().to_owned())),
        Some(None) => {}
    }
    let document = repository_document_of(entry);
    if let Err(refusal) = check_document_for(
        KnowledgeOwnerKind::Repository,
        &document.key,
        document.kind,
        &document.title,
        &document.summary,
        &document.body,
    ) {
        return Ok(Some(refusal.code().to_owned()));
    }
    let held = held_documents(connection, &REPOSITORY_TABLES, &entry.project_id).await?;
    if held.iter().any(|existing| existing.key == entry.key) {
        return Ok(Some("key_in_use".to_owned()));
    }
    let bytes = document_bytes(
        &document.key,
        &document.title,
        &document.summary,
        &document.body,
    );
    if let Err(refusal) = check_write_for(
        KnowledgeOwnerKind::Repository,
        &held,
        &document.key,
        document.kind,
        bytes,
    ) {
        return Ok(Some(refusal.code().to_owned()));
    }
    insert_document(connection, &REPOSITORY_TABLES, &entry.project_id, &document).await?;
    archive_memory_entry(connection, entry, now_ms).await?;
    Ok(None)
}

/// Copies a memory entry the migration moved to the archive, as replaced by the orchestrator, then
/// deletes it from memory.
async fn archive_memory_entry(
    connection: &mut SqliteConnection,
    entry: &ProjectEntry,
    now_ms: u64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO memory_archive (kind, scope, key, text, written_by, created_at_ms, \
         confirmed_at_ms, archived_at_ms, reason, archived_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(entry.kind.as_str())
    .bind(&entry.scope)
    .bind(&entry.key)
    .bind(&entry.text)
    .bind(entry.written_by.as_str())
    .bind(db_ms(entry.created_at_ms))
    .bind(db_ms(entry.confirmed_at_ms))
    .bind(db_ms(now_ms))
    .bind(ArchiveReason::Replaced.as_str())
    .bind(DocumentWriter::Orchestrator.as_str())
    .execute(&mut *connection)
    .await?;
    sqlx::query("DELETE FROM memory_entries WHERE kind = ? AND scope = ? AND key = ?")
        .bind(entry.kind.as_str())
        .bind(&entry.scope)
        .bind(&entry.key)
        .execute(connection)
        .await?;
    Ok(())
}

impl SqliteStore {
    /// The owner's documents, instructions first, then most recently confirmed first. No bodies.
    /// Unknown owner: a not-found error.
    pub fn document_index(
        &self,
        owner: &KnowledgeOwner,
    ) -> Result<Vec<DocumentIndexEntry>, StoreError> {
        let (kind, id) = (owner.kind(), owner.id().to_owned());
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            owner_archived(&mut connection, kind, &id).await?;
            read_index(&mut connection, tables_of(kind), &id).await
        })
    }

    /// One document with its body, or `None` when the owner holds no such key.
    pub fn document(
        &self,
        owner: &KnowledgeOwner,
        key: &str,
    ) -> Result<Option<WorkstreamDocument>, StoreError> {
        let (kind, id, key) = (owner.kind(), owner.id().to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            owner_archived(&mut connection, kind, &id).await?;
            read_document(&mut connection, tables_of(kind), &id, &key).await
        })
    }

    /// The workstream's instructions document with its body, and its index, read in one
    /// transaction so that both describe the same state. This is what a worker is briefed with.
    pub fn workstream_knowledge(
        &self,
        workstream_id: &str,
    ) -> Result<WorkstreamKnowledge, StoreError> {
        let workstream_id = workstream_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let tables = tables_of(KnowledgeOwnerKind::Workstream);
            owner_archived(
                &mut transaction,
                KnowledgeOwnerKind::Workstream,
                &workstream_id,
            )
            .await?;
            let instructions = read_instructions(&mut transaction, tables, &workstream_id).await?;
            let index = read_index(&mut transaction, tables, &workstream_id).await?;
            transaction.commit().await?;
            Ok(WorkstreamKnowledge {
                instructions,
                index,
            })
        })
    }

    /// Writes one document under its key. A new key is created, a key that holds other content
    /// is updated and the old version archived as `replaced`, and the same content only moves its
    /// confirmed time. A write the rules refuse writes nothing and says why.
    pub fn set_document(
        &self,
        owner: &KnowledgeOwner,
        document: DocumentInput,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<DocumentWriteOutcome, StoreError> {
        let (kind, id) = (owner.kind(), owner.id().to_owned());
        self.call(move |pool| async move {
            let DocumentInput {
                key,
                kind: document_kind,
                title,
                summary,
                body,
            } = document;
            let tables = tables_of(kind);
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if owner_archived(&mut transaction, kind, &id).await? {
                return Ok(DocumentWriteOutcome::Refused(archived_refusal(kind)));
            }
            if let Err(refusal) =
                check_document_for(kind, &key, document_kind, &title, &summary, &body)
            {
                return Ok(DocumentWriteOutcome::Refused(refusal));
            }
            let bytes = document_bytes(&key, &title, &summary, &body);
            let held = held_documents(&mut transaction, tables, &id).await?;
            if let Err(refusal) = check_write_for(kind, &held, &key, document_kind, bytes) {
                return Ok(DocumentWriteOutcome::Refused(refusal));
            }
            let outcome = match read_document(&mut transaction, tables, &id, &key).await? {
                Some(current)
                    if current.title == title
                        && current.summary == summary
                        && current.body == body =>
                {
                    let confirmed = WorkstreamDocument {
                        confirmed_at_ms: now_ms,
                        ..current
                    };
                    update_document(&mut transaction, tables, &id, &confirmed).await?;
                    DocumentWriteOutcome::Confirmed
                }
                Some(current) => {
                    archive_document(
                        &mut transaction,
                        tables,
                        &id,
                        &current,
                        ArchiveReason::Replaced,
                        by,
                        now_ms,
                    )
                    .await?;
                    let next = WorkstreamDocument {
                        key,
                        kind: document_kind,
                        title,
                        summary,
                        body,
                        written_by: by,
                        created_at_ms: current.created_at_ms,
                        confirmed_at_ms: now_ms,
                    };
                    update_document(&mut transaction, tables, &id, &next).await?;
                    DocumentWriteOutcome::Updated
                }
                None => {
                    let created = WorkstreamDocument {
                        key,
                        kind: document_kind,
                        title,
                        summary,
                        body,
                        written_by: by,
                        created_at_ms: now_ms,
                        confirmed_at_ms: now_ms,
                    };
                    insert_document(&mut transaction, tables, &id, &created).await?;
                    DocumentWriteOutcome::Created
                }
            };
            transaction.commit().await?;
            Ok(outcome)
        })
    }

    /// Marks the document as confirmed now, without changing it.
    pub fn confirm_document(
        &self,
        owner: &KnowledgeOwner,
        key: &str,
        now_ms: u64,
    ) -> Result<ConfirmOutcome, StoreError> {
        let (kind, id, key) = (owner.kind(), owner.id().to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if owner_archived(&mut transaction, kind, &id).await? {
                return Ok(ConfirmOutcome::Refused(archived_refusal(kind)));
            }
            if confirm_row(&mut transaction, tables_of(kind), &id, &key, now_ms).await? == 0 {
                return Ok(ConfirmOutcome::NotFound);
            }
            transaction.commit().await?;
            Ok(ConfirmOutcome::Confirmed)
        })
    }

    /// Removes the document under `key`, archiving it as `removed` in the same transaction.
    pub fn remove_document(
        &self,
        owner: &KnowledgeOwner,
        key: &str,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<RemoveOutcome, StoreError> {
        let (kind, id, key) = (owner.kind(), owner.id().to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let tables = tables_of(kind);
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if owner_archived(&mut transaction, kind, &id).await? {
                return Ok(RemoveOutcome::Refused(archived_refusal(kind)));
            }
            let Some(current) = read_document(&mut transaction, tables, &id, &key).await? else {
                return Ok(RemoveOutcome::NotFound);
            };
            archive_document(
                &mut transaction,
                tables,
                &id,
                &current,
                ArchiveReason::Removed,
                by,
                now_ms,
            )
            .await?;
            delete_document(&mut transaction, tables, &id, &key).await?;
            transaction.commit().await?;
            Ok(RemoveOutcome::Removed)
        })
    }

    /// One page of the owner's archived versions, newest first: at most
    /// [`KNOWLEDGE_ARCHIVE_LISTED`] rows with an id below `before_id`, or the newest rows when it
    /// is `None`. No bodies.
    pub fn document_archive(
        &self,
        owner: &KnowledgeOwner,
        before_id: Option<i64>,
    ) -> Result<ArchivePage, StoreError> {
        let (kind, id) = (owner.kind(), owner.id().to_owned());
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            owner_archived(&mut connection, kind, &id).await?;
            let Tables {
                owner: column,
                archive: table,
                ..
            } = tables_of(kind);
            // One row past the page says whether an older one exists.
            let fetch = i64::try_from(KNOWLEDGE_ARCHIVE_LISTED + 1).unwrap_or(i64::MAX);
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT id, key, kind, title, summary, written_by, archived_at_ms, reason, \
                 archived_by, restored_at_ms, {DOCUMENT_BYTES} AS bytes \
                 FROM {table} WHERE {column} = ? AND id < ? ORDER BY id DESC LIMIT ?"
            )))
            .bind(&id)
            .bind(before_id.unwrap_or(i64::MAX))
            .bind(fetch)
            .fetch_all(&mut *connection)
            .await?;
            let has_more = rows.len() > KNOWLEDGE_ARCHIVE_LISTED;
            let archived = rows
                .iter()
                .take(KNOWLEDGE_ARCHIVE_LISTED)
                .map(archived_from_row)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ArchivePage { archived, has_more })
        })
    }

    /// Puts an archived version back under its key, as confirmed now, and records the restore on
    /// its archive row. `kind` names the archive the row is in. The owner the row belongs to is
    /// returned with the outcome, so the caller can name it. A restore checks the rules again,
    /// against the owner as it is now.
    pub fn restore_document(
        &self,
        kind: KnowledgeOwnerKind,
        archive_id: i64,
        now_ms: u64,
    ) -> Result<(RestoreOutcome, Option<String>), StoreError> {
        self.call(move |pool| async move {
            let tables = tables_of(kind);
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(archived) = archived_row(&mut transaction, tables, archive_id).await? else {
                return Ok((RestoreOutcome::NotFound, None));
            };
            let ArchivedRow {
                owner_id,
                document,
                restored,
            } = archived;
            if restored {
                return Ok((
                    RestoreOutcome::Refused(KnowledgeRefusal::AlreadyRestored),
                    Some(owner_id),
                ));
            }
            if owner_archived(&mut transaction, kind, &owner_id).await? {
                return Ok((
                    RestoreOutcome::Refused(archived_refusal(kind)),
                    Some(owner_id),
                ));
            }
            if let Err(refusal) = check_document_for(
                kind,
                &document.key,
                document.kind,
                &document.title,
                &document.summary,
                &document.body,
            ) {
                return Ok((RestoreOutcome::Refused(refusal), Some(owner_id)));
            }
            let held = held_documents(&mut transaction, tables, &owner_id).await?;
            if held.iter().any(|existing| existing.key == document.key) {
                return Ok((
                    RestoreOutcome::Refused(KnowledgeRefusal::KeyInUse),
                    Some(owner_id),
                ));
            }
            let bytes = document_bytes(
                &document.key,
                &document.title,
                &document.summary,
                &document.body,
            );
            if let Err(refusal) = check_write_for(kind, &held, &document.key, document.kind, bytes)
            {
                return Ok((RestoreOutcome::Refused(refusal), Some(owner_id)));
            }
            let restored_document = WorkstreamDocument {
                confirmed_at_ms: now_ms,
                ..document
            };
            insert_document(&mut transaction, tables, &owner_id, &restored_document).await?;
            let Tables { archive, .. } = tables;
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {archive} SET restored_at_ms = ? WHERE id = ?"
            )))
            .bind(db_ms(now_ms))
            .bind(archive_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok((RestoreOutcome::Restored, Some(owner_id)))
        })
    }

    /// Moves each project's learnings and preferences into the project's repository documents
    /// (DPES-1108, migration 0133). An entry moves when the repository rules accept it as a
    /// reference document and its key is free: the document keeps its writer and times, and the
    /// memory row is archived as replaced, in one transaction. Any other entry stays in memory and
    /// is reported with its reason. Brief and commitment entries are never touched, and a second
    /// run moves nothing that already moved.
    pub fn migrate_project_memory_to_repository_knowledge(
        &self,
        now_ms: u64,
    ) -> Result<ProjectMemoryMigrationReport, StoreError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            // `project:` is eight bytes, so the id starts at the ninth.
            let rows = sqlx::query(
                "SELECT kind, scope, substr(scope, 9) AS project_id, key, text, written_by, \
                 created_at_ms, confirmed_at_ms FROM memory_entries \
                 WHERE scope LIKE 'project:%' AND kind IN ('learning', 'preference') \
                 ORDER BY scope, kind, key",
            )
            .fetch_all(&mut *transaction)
            .await?;
            let mut report = ProjectMemoryMigrationReport {
                moved: 0,
                skipped: Vec::new(),
            };
            for row in &rows {
                let entry = project_entry_from_row(row)?;
                match migrate_entry(&mut transaction, &entry, now_ms).await? {
                    None => report.moved += 1,
                    Some(reason) => report.skipped.push(ProjectMemoryMigrationSkipped {
                        project_id: entry.project_id,
                        key: entry.key,
                        kind: entry.kind,
                        reason,
                    }),
                }
            }
            transaction.commit().await?;
            Ok(report)
        })
    }

    /// The workstream's documents, instructions first, then most recently confirmed first. No
    /// bodies. Unknown workstream: a not-found error.
    pub fn workstream_document_index(
        &self,
        workstream_id: &str,
    ) -> Result<Vec<DocumentIndexEntry>, StoreError> {
        self.document_index(&KnowledgeOwner::Workstream(workstream_id.to_owned()))
    }

    /// One workstream document with its body, or `None` when the workstream holds no such key.
    pub fn workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
    ) -> Result<Option<WorkstreamDocument>, StoreError> {
        self.document(&KnowledgeOwner::Workstream(workstream_id.to_owned()), key)
    }

    /// Writes one workstream document under its key. See [`SqliteStore::set_document`].
    pub fn set_workstream_document(
        &self,
        workstream_id: &str,
        document: DocumentInput,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<DocumentWriteOutcome, StoreError> {
        self.set_document(
            &KnowledgeOwner::Workstream(workstream_id.to_owned()),
            document,
            by,
            now_ms,
        )
    }

    /// Marks the workstream document as confirmed now, without changing it.
    pub fn confirm_workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<ConfirmOutcome, StoreError> {
        self.confirm_document(
            &KnowledgeOwner::Workstream(workstream_id.to_owned()),
            key,
            now_ms,
        )
    }

    /// Removes the workstream document under `key`, archiving it as `removed`.
    pub fn remove_workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<RemoveOutcome, StoreError> {
        self.remove_document(
            &KnowledgeOwner::Workstream(workstream_id.to_owned()),
            key,
            by,
            now_ms,
        )
    }

    /// One page of the workstream's archived versions, newest first. See
    /// [`SqliteStore::document_archive`].
    pub fn workstream_document_archive(
        &self,
        workstream_id: &str,
        before_id: Option<i64>,
    ) -> Result<ArchivePage, StoreError> {
        self.document_archive(
            &KnowledgeOwner::Workstream(workstream_id.to_owned()),
            before_id,
        )
    }

    /// Puts an archived workstream version back under its key. See
    /// [`SqliteStore::restore_document`].
    pub fn restore_workstream_document(
        &self,
        archive_id: i64,
        now_ms: u64,
    ) -> Result<(RestoreOutcome, Option<String>), StoreError> {
        self.restore_document(KnowledgeOwnerKind::Workstream, archive_id, now_ms)
    }
}
