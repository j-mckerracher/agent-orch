//! Workstream knowledge (DPES-1108, migration 0130): a workstream's documents, its one instructions
//! document, and the archive of every version that left them.
//!
//! [`orchestrator_core::knowledge`] holds the rules. Every write runs in one `BEGIN IMMEDIATE`
//! transaction that reads the workstream's state and documents, checks the rules and writes. A
//! document that is replaced or removed is copied to `workstream_document_archive` in the same
//! transaction, so nothing is lost and the user can restore it. The store checks the core rules
//! again, so a caller that skipped them cannot plant a refused document. A refusal is an outcome
//! with a stable code, never the document text. An unknown workstream is a not-found error, and an
//! archived workstream refuses writes while its documents stay readable.

use orchestrator_core::knowledge::{
    check_document, check_write, document_bytes, DocumentKind, HeldDocument, KnowledgeRefusal,
};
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
    /// The user, through the workstream's knowledge section.
    User,
    /// An orchestrator, through an approved `knowledge.set` or `knowledge.remove` action.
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

/// Why a document left its workstream.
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
    /// The bytes the document takes from the workstream budget.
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
    /// The bytes the archived version took from the workstream budget.
    pub bytes: usize,
}

/// One page of a workstream's archive, newest first.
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

/// One archived row as a restore reads it.
struct ArchivedRow {
    workstream_id: String,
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
        workstream_id: row.try_get("workstream_id")?,
        document: document_from_row(row)?,
        restored: restored.is_some(),
    })
}

/// Whether the workstream is archived. An unknown workstream is a not-found error, which every
/// call reports, read or write.
async fn workstream_archived(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> Result<bool, StoreError> {
    let state: Option<String> = sqlx::query_scalar("SELECT state FROM workstreams WHERE id = ?")
        .bind(workstream_id)
        .fetch_optional(connection)
        .await?;
    state
        .map(|state| state == WorkstreamState::Archived.tag())
        .ok_or_else(|| StoreError::RecordNotFound {
            entity: "workstream",
            id: workstream_id.to_owned(),
        })
}

async fn held_documents(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> Result<Vec<HeldDocument>, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, {DOCUMENT_BYTES} AS bytes FROM workstream_documents \
         WHERE workstream_id = ?"
    )))
    .bind(workstream_id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(held_from_row).collect()
}

async fn read_index(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> Result<Vec<DocumentIndexEntry>, StoreError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT key, kind, title, summary, written_by, created_at_ms, confirmed_at_ms, \
         {DOCUMENT_BYTES} AS bytes FROM workstream_documents WHERE workstream_id = ? \
         ORDER BY (kind = 'instructions') DESC, confirmed_at_ms DESC, key"
    )))
    .bind(workstream_id)
    .fetch_all(connection)
    .await?;
    rows.iter().map(index_entry_from_row).collect()
}

async fn read_document(
    connection: &mut SqliteConnection,
    workstream_id: &str,
    key: &str,
) -> Result<Option<WorkstreamDocument>, StoreError> {
    let row = sqlx::query(
        "SELECT key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms \
         FROM workstream_documents WHERE workstream_id = ? AND key = ?",
    )
    .bind(workstream_id)
    .bind(key)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(document_from_row).transpose()
}

async fn read_instructions(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> Result<Option<WorkstreamDocument>, StoreError> {
    let row = sqlx::query(
        "SELECT key, kind, title, summary, body, written_by, created_at_ms, confirmed_at_ms \
         FROM workstream_documents WHERE workstream_id = ? AND kind = 'instructions'",
    )
    .bind(workstream_id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(document_from_row).transpose()
}

async fn archived_row(
    connection: &mut SqliteConnection,
    archive_id: i64,
) -> Result<Option<ArchivedRow>, StoreError> {
    let row = sqlx::query(
        "SELECT workstream_id, key, kind, title, summary, body, written_by, created_at_ms, \
         confirmed_at_ms, restored_at_ms FROM workstream_document_archive WHERE id = ?",
    )
    .bind(archive_id)
    .fetch_optional(connection)
    .await?;
    row.as_ref().map(archived_row_from).transpose()
}

async fn insert_document(
    connection: &mut SqliteConnection,
    workstream_id: &str,
    document: &WorkstreamDocument,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO workstream_documents \
         (workstream_id, key, kind, title, summary, body, written_by, created_at_ms, \
          confirmed_at_ms) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(workstream_id)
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
    workstream_id: &str,
    document: &WorkstreamDocument,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE workstream_documents SET title = ?, summary = ?, body = ?, written_by = ?, \
         confirmed_at_ms = ? WHERE workstream_id = ? AND key = ?",
    )
    .bind(&document.title)
    .bind(&document.summary)
    .bind(&document.body)
    .bind(document.written_by.as_str())
    .bind(db_ms(document.confirmed_at_ms))
    .bind(workstream_id)
    .bind(&document.key)
    .execute(connection)
    .await?;
    Ok(())
}

/// Moves the confirmed time of the row under `key`. Returns the rows changed: zero when the
/// workstream holds no such key.
async fn confirm_row(
    connection: &mut SqliteConnection,
    workstream_id: &str,
    key: &str,
    now_ms: u64,
) -> Result<u64, StoreError> {
    let rows = sqlx::query(
        "UPDATE workstream_documents SET confirmed_at_ms = ? WHERE workstream_id = ? AND key = ?",
    )
    .bind(db_ms(now_ms))
    .bind(workstream_id)
    .bind(key)
    .execute(connection)
    .await?
    .rows_affected();
    Ok(rows)
}

/// Copies one live document to the archive, with the reason it left and who made it leave.
async fn archive_document(
    connection: &mut SqliteConnection,
    workstream_id: &str,
    document: &WorkstreamDocument,
    reason: ArchiveReason,
    by: DocumentWriter,
    now_ms: u64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO workstream_document_archive \
         (workstream_id, key, kind, title, summary, body, written_by, created_at_ms, \
          confirmed_at_ms, archived_at_ms, reason, archived_by) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(workstream_id)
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

impl SqliteStore {
    /// The workstream's documents, instructions first, then most recently confirmed first. No
    /// bodies. Unknown workstream: a not-found error.
    pub fn workstream_document_index(
        &self,
        workstream_id: &str,
    ) -> Result<Vec<DocumentIndexEntry>, StoreError> {
        let workstream_id = workstream_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            workstream_archived(&mut connection, &workstream_id).await?;
            read_index(&mut connection, &workstream_id).await
        })
    }

    /// One document with its body, or `None` when the workstream holds no such key.
    pub fn workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
    ) -> Result<Option<WorkstreamDocument>, StoreError> {
        let (workstream_id, key) = (workstream_id.to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            workstream_archived(&mut connection, &workstream_id).await?;
            read_document(&mut connection, &workstream_id, &key).await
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
            workstream_archived(&mut transaction, &workstream_id).await?;
            let instructions = read_instructions(&mut transaction, &workstream_id).await?;
            let index = read_index(&mut transaction, &workstream_id).await?;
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
    pub fn set_workstream_document(
        &self,
        workstream_id: &str,
        document: DocumentInput,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<DocumentWriteOutcome, StoreError> {
        let workstream_id = workstream_id.to_owned();
        self.call(move |pool| async move {
            let DocumentInput {
                key,
                kind,
                title,
                summary,
                body,
            } = document;
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if workstream_archived(&mut transaction, &workstream_id).await? {
                return Ok(DocumentWriteOutcome::Refused(
                    KnowledgeRefusal::WorkstreamArchived,
                ));
            }
            if let Err(refusal) = check_document(&key, kind, &title, &summary, &body) {
                return Ok(DocumentWriteOutcome::Refused(refusal));
            }
            let bytes = document_bytes(&key, &title, &summary, &body);
            let held = held_documents(&mut transaction, &workstream_id).await?;
            if let Err(refusal) = check_write(&held, &key, kind, bytes) {
                return Ok(DocumentWriteOutcome::Refused(refusal));
            }
            let outcome = match read_document(&mut transaction, &workstream_id, &key).await? {
                Some(current)
                    if current.title == title
                        && current.summary == summary
                        && current.body == body =>
                {
                    let confirmed = WorkstreamDocument {
                        confirmed_at_ms: now_ms,
                        ..current
                    };
                    update_document(&mut transaction, &workstream_id, &confirmed).await?;
                    DocumentWriteOutcome::Confirmed
                }
                Some(current) => {
                    archive_document(
                        &mut transaction,
                        &workstream_id,
                        &current,
                        ArchiveReason::Replaced,
                        by,
                        now_ms,
                    )
                    .await?;
                    let next = WorkstreamDocument {
                        key,
                        kind,
                        title,
                        summary,
                        body,
                        written_by: by,
                        created_at_ms: current.created_at_ms,
                        confirmed_at_ms: now_ms,
                    };
                    update_document(&mut transaction, &workstream_id, &next).await?;
                    DocumentWriteOutcome::Updated
                }
                None => {
                    let created = WorkstreamDocument {
                        key,
                        kind,
                        title,
                        summary,
                        body,
                        written_by: by,
                        created_at_ms: now_ms,
                        confirmed_at_ms: now_ms,
                    };
                    insert_document(&mut transaction, &workstream_id, &created).await?;
                    DocumentWriteOutcome::Created
                }
            };
            transaction.commit().await?;
            Ok(outcome)
        })
    }

    /// Marks the document as confirmed now, without changing it.
    pub fn confirm_workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
        now_ms: u64,
    ) -> Result<ConfirmOutcome, StoreError> {
        let (workstream_id, key) = (workstream_id.to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if workstream_archived(&mut transaction, &workstream_id).await? {
                return Ok(ConfirmOutcome::Refused(
                    KnowledgeRefusal::WorkstreamArchived,
                ));
            }
            if confirm_row(&mut transaction, &workstream_id, &key, now_ms).await? == 0 {
                return Ok(ConfirmOutcome::NotFound);
            }
            transaction.commit().await?;
            Ok(ConfirmOutcome::Confirmed)
        })
    }

    /// Removes the document under `key`, archiving it as `removed` in the same transaction.
    pub fn remove_workstream_document(
        &self,
        workstream_id: &str,
        key: &str,
        by: DocumentWriter,
        now_ms: u64,
    ) -> Result<RemoveOutcome, StoreError> {
        let (workstream_id, key) = (workstream_id.to_owned(), key.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if workstream_archived(&mut transaction, &workstream_id).await? {
                return Ok(RemoveOutcome::Refused(KnowledgeRefusal::WorkstreamArchived));
            }
            let Some(current) = read_document(&mut transaction, &workstream_id, &key).await? else {
                return Ok(RemoveOutcome::NotFound);
            };
            archive_document(
                &mut transaction,
                &workstream_id,
                &current,
                ArchiveReason::Removed,
                by,
                now_ms,
            )
            .await?;
            sqlx::query("DELETE FROM workstream_documents WHERE workstream_id = ? AND key = ?")
                .bind(&workstream_id)
                .bind(&key)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(RemoveOutcome::Removed)
        })
    }

    /// One page of the workstream's archived versions, newest first: at most
    /// [`KNOWLEDGE_ARCHIVE_LISTED`] rows with an id below `before_id`, or the newest rows when it
    /// is `None`. No bodies.
    pub fn workstream_document_archive(
        &self,
        workstream_id: &str,
        before_id: Option<i64>,
    ) -> Result<ArchivePage, StoreError> {
        let workstream_id = workstream_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            workstream_archived(&mut connection, &workstream_id).await?;
            // One row past the page says whether an older one exists.
            let fetch = i64::try_from(KNOWLEDGE_ARCHIVE_LISTED + 1).unwrap_or(i64::MAX);
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT id, key, kind, title, summary, written_by, archived_at_ms, reason, \
                 archived_by, restored_at_ms, {DOCUMENT_BYTES} AS bytes \
                 FROM workstream_document_archive WHERE workstream_id = ? AND id < ? \
                 ORDER BY id DESC LIMIT ?"
            )))
            .bind(&workstream_id)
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
    /// its archive row. The workstream the row belongs to is returned with the outcome, so the
    /// caller can name it. A restore checks the rules again, against the workstream as it is now.
    pub fn restore_workstream_document(
        &self,
        archive_id: i64,
        now_ms: u64,
    ) -> Result<(RestoreOutcome, Option<String>), StoreError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(archived) = archived_row(&mut transaction, archive_id).await? else {
                return Ok((RestoreOutcome::NotFound, None));
            };
            let ArchivedRow {
                workstream_id,
                document,
                restored,
            } = archived;
            if restored {
                return Ok((
                    RestoreOutcome::Refused(KnowledgeRefusal::AlreadyRestored),
                    Some(workstream_id),
                ));
            }
            if workstream_archived(&mut transaction, &workstream_id).await? {
                return Ok((
                    RestoreOutcome::Refused(KnowledgeRefusal::WorkstreamArchived),
                    Some(workstream_id),
                ));
            }
            if let Err(refusal) = check_document(
                &document.key,
                document.kind,
                &document.title,
                &document.summary,
                &document.body,
            ) {
                return Ok((RestoreOutcome::Refused(refusal), Some(workstream_id)));
            }
            let held = held_documents(&mut transaction, &workstream_id).await?;
            if held.iter().any(|existing| existing.key == document.key) {
                return Ok((
                    RestoreOutcome::Refused(KnowledgeRefusal::KeyInUse),
                    Some(workstream_id),
                ));
            }
            let bytes = document_bytes(
                &document.key,
                &document.title,
                &document.summary,
                &document.body,
            );
            if let Err(refusal) = check_write(&held, &document.key, document.kind, bytes) {
                return Ok((RestoreOutcome::Refused(refusal), Some(workstream_id)));
            }
            let restored_document = WorkstreamDocument {
                confirmed_at_ms: now_ms,
                ..document
            };
            insert_document(&mut transaction, &workstream_id, &restored_document).await?;
            sqlx::query("UPDATE workstream_document_archive SET restored_at_ms = ? WHERE id = ?")
                .bind(db_ms(now_ms))
                .bind(archive_id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok((RestoreOutcome::Restored, Some(workstream_id)))
        })
    }
}
