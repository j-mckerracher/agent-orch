//! Retention and storage (DPES-1220, migration 0087): what each prune removes and keeps, the
//! database cap, the usage and preview reports, and the cleanup that applies them.
//!
//! A cleanup prunes by age, then by size when the database is over its cap. Each record kind has
//! its own protections, and [`SqliteStore::preview_retention`] uses the same predicates as the
//! cleanup. Deletes run in chunks of at most [`CHUNK_ROWS`] rows, each chunk in its own
//! `BEGIN IMMEDIATE` transaction that opens `retention_gate` only for its own deletes. A pass that
//! finds nothing changes nothing, so a second pass is a no-op.
//!
//! - Transcript: the newest [`PROTECTED_TURNS`] user turns and wake turns of each conversation,
//!   and every running turn, are kept, so the newest exchanges can still be rebuilt.
//! - Agent activity: the sessions the caller names as active are kept.
//! - Decisions: a decision whose task or workstream is still open is kept.
//! - Handoffs and brief versions: the newest N per scope are kept.
//! - Workstream and repository knowledge (DPES-1108): the newest `KNOWLEDGE_VERSIONS_KEEP`
//!   replaced versions of each document in each workstream or repository are kept. A removed
//!   document's archive row is never pruned.
//! - Finished tasks: an archived task is pruned only once its committed work has landed or was
//!   discarded, and no open commitment names it. Its activity, worker status lines and replies go;
//!   its row, its events and its origin stay, and it refuses a follow-up.
//!
//! The database cap removes the oldest unprotected transcript rows, then the oldest unprotected
//! activity, and never a decision or a handoff. When the database is still over the cap after
//! that, the report says the protected rows alone are over it.
//!
//! The store removes no files. The git layer removes the worktree slots that
//! [`SqliteStore::worktree_cleanup_candidates`] lists, and records each removal back to the store.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;

use orchestrator_core::retention::{
    RetentionSettings, StorageCleanupReport, StorageOrchestratorUsage, StoragePreviewItem,
    StoragePreviewReport, StorageRecordKindUsage, StorageUsageReport, StorageWorktreeRepoUsage,
    DAY_MS,
};
use sqlx::{SqliteConnection, SqlitePool};

use crate::sqlite_authority::unlanded;
use crate::sqlite_history::checkpoint_wal;
use crate::sqlite_record::{db_ms, idle_cutoff, ms};
use crate::sqlite_settings::read_settings;
use crate::{ConversationTarget, SqliteStore, StoreError};

/// Most rows one chunk deletes. Each chunk is its own transaction.
const CHUNK_ROWS: i64 = 500;
/// The newest user turns, and the newest wake turns, of each conversation that a prune keeps.
const PROTECTED_TURNS: i64 = 20;
/// Free space at which a cleanup compacts the file: this much, or a tenth of the file, if larger.
const MIN_RECLAIM_BYTES: u64 = 4 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;

/// The usage kinds and their labels, in report order.
const KINDS: [(&str, &str); 7] = [
    ("conversation_entries", "Messages and replies"),
    ("session_activity", "Agent activity"),
    ("decision_log", "Decision log"),
    ("session_handoffs", "Session handoffs"),
    ("memory", "Memory"),
    ("tasks", "Tasks"),
    ("other", "Everything else"),
];

/// Tables the usage report counts as tasks, besides the ones whose name starts with `task`.
const TASK_TABLES: [&str; 10] = [
    "attempts",
    "sessions",
    "durable_events",
    "approvals",
    "approval_events",
    "verification_runs",
    "artifacts",
    "workspaces",
    "delivery_steps",
    "delivery_step_events",
];

/// An archived task a prune may take: archived before the cutoff, not pruned, and named by no open
/// commitment. Whether its committed work has landed is checked in Rust, with `unlanded`.
const TASK_PRUNABLE: &str = "t.archived_at IS NOT NULL AND t.pruned_at IS NULL \
    AND t.archived_at < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch') \
    AND NOT EXISTS (SELECT 1 FROM memory_entries m \
        WHERE m.kind = 'commitment' AND instr(m.text, t.id) > 0)";

/// A decision is open while its task or its workstream is not archived. An open decision is kept.
const DECISION_OPEN: &str = "(EXISTS (SELECT 1 FROM tasks t WHERE t.id = d.task_id \
        AND t.archived_at IS NULL) \
    OR EXISTS (SELECT 1 FROM workstreams w WHERE w.state <> 'archived' \
        AND (w.id = d.workstream_id OR (d.scope_kind = 'workstream' AND w.id = d.scope_id))))";

const TRANSCRIPT_CHUNK: &str = "SELECT sequence, conversation_id FROM conversation_entries \
    WHERE (? IS NULL OR created_at < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch')) \
    AND turn_id NOT IN (SELECT value FROM json_each(?)) \
    ORDER BY sequence LIMIT ?";

const TRANSCRIPT_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(body AS BLOB)) \
    + COALESCE((SELECT SUM(byte_size) FROM conversation_attachments \
        WHERE entry_id = conversation_entries.id), 0)), 0) \
    FROM conversation_entries \
    WHERE created_at < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch') \
    AND turn_id NOT IN (SELECT value FROM json_each(?))";

const ACTIVITY_CHUNK: &str = "DELETE FROM session_activity WHERE sequence IN (\
    SELECT sequence FROM session_activity \
    WHERE (? IS NULL OR created_at < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch')) \
    AND session_id NOT IN (SELECT value FROM json_each(?)) \
    ORDER BY sequence LIMIT ?)";

const ACTIVITY_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(body AS BLOB))), 0) \
    FROM session_activity \
    WHERE created_at < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch') \
    AND session_id NOT IN (SELECT value FROM json_each(?))";

/// Keeps the newest N handoffs of each scope, deleting the rest one chunk at a time.
const HANDOFF_TRIM: &str = "DELETE FROM session_handoffs WHERE rowid IN (SELECT rowid FROM (\
    SELECT rowid, ROW_NUMBER() OVER (PARTITION BY scope_kind, scope_id \
        ORDER BY created_at_ms DESC, rowid DESC) AS newest \
    FROM session_handoffs) WHERE newest > ? LIMIT ?)";

const HANDOFF_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(summary AS BLOB))), 0) \
    FROM (SELECT summary, ROW_NUMBER() OVER (PARTITION BY scope_kind, scope_id \
        ORDER BY created_at_ms DESC, rowid DESC) AS newest FROM session_handoffs) \
    WHERE newest > ?";

/// Keeps the newest N archived versions of a standing brief in each scope.
const BRIEF_TRIM: &str = "DELETE FROM memory_archive WHERE id IN (SELECT id FROM (\
    SELECT id, ROW_NUMBER() OVER (PARTITION BY scope ORDER BY id DESC) AS newest \
    FROM memory_archive WHERE kind = 'brief') WHERE newest > ? LIMIT ?)";

const BRIEF_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(text AS BLOB))), 0) \
    FROM (SELECT text, ROW_NUMBER() OVER (PARTITION BY scope ORDER BY id DESC) AS newest \
        FROM memory_archive WHERE kind = 'brief') WHERE newest > ?";

/// Most replaced versions of one workstream document that retention keeps, newest first. A
/// removed document is not a version, so its archive row is never pruned.
const KNOWLEDGE_VERSIONS_KEEP: u32 = 10;

const KNOWLEDGE_TRIM: &str = "DELETE FROM workstream_document_archive WHERE id IN (SELECT id \
    FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY workstream_id, key ORDER BY id DESC) \
        AS newest FROM workstream_document_archive WHERE reason = 'replaced') \
    WHERE newest > ? LIMIT ?)";

const KNOWLEDGE_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) \
    + LENGTH(CAST(title AS BLOB)) + LENGTH(CAST(summary AS BLOB)) + LENGTH(CAST(body AS BLOB))), 0) \
    FROM (SELECT key, title, summary, body, ROW_NUMBER() OVER (PARTITION BY workstream_id, key \
        ORDER BY id DESC) AS newest FROM workstream_document_archive WHERE reason = 'replaced') \
    WHERE newest > ?";

/// The same for a repository's documents, partitioned by project.
const REPOSITORY_KNOWLEDGE_TRIM: &str = "DELETE FROM repository_document_archive WHERE id IN \
    (SELECT id FROM (SELECT id, ROW_NUMBER() OVER (PARTITION BY project_id, key ORDER BY id DESC) \
        AS newest FROM repository_document_archive WHERE reason = 'replaced') \
    WHERE newest > ? LIMIT ?)";

const REPOSITORY_KNOWLEDGE_PREVIEW: &str = "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(key AS BLOB)) \
    + LENGTH(CAST(title AS BLOB)) + LENGTH(CAST(summary AS BLOB)) + LENGTH(CAST(body AS BLOB))), 0) \
    FROM (SELECT key, title, summary, body, ROW_NUMBER() OVER (PARTITION BY project_id, key \
        ORDER BY id DESC) AS newest FROM repository_document_archive WHERE reason = 'replaced') \
    WHERE newest > ?";

const TASK_PAYLOAD_BYTES: &str = "SELECT (SELECT COALESCE(SUM(LENGTH(CAST(a.body AS BLOB))), 0) \
    FROM session_activity a JOIN sessions s ON s.id = a.session_id WHERE s.task_id = ?1) \
    + (SELECT COALESCE(SUM(LENGTH(CAST(note AS BLOB))), 0) FROM task_status_events \
        WHERE task_id = ?1) \
    + (SELECT COALESCE(SUM(LENGTH(CAST(text AS BLOB))), 0) FROM task_messages WHERE task_id = ?1) \
    + (SELECT COALESCE(SUM(LENGTH(i.data)), 0) FROM task_message_images i \
        JOIN task_messages m ON m.id = i.message_id WHERE m.task_id = ?1)";

/// The bytes and rows of one worktree project, measured by the caller: the store does not walk
/// the disk. `deps_bytes` is the part of `total_bytes` in dependency directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeBytes {
    pub project_id: String,
    pub total_bytes: u64,
    pub deps_bytes: u64,
}

/// What a conversation's retention marker says: how many of its rows were removed, when last, and
/// for how many days (`None` when the removal was by size, or the setting was forever).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationRetentionStatus {
    pub pruned_count: u64,
    pub last_pruned_at_ms: u64,
    pub retention_days: Option<u32>,
}

/// The file's page counts and page size.
struct Pages {
    total: u64,
    free: u64,
    size: u64,
}

impl Pages {
    fn file_bytes(&self) -> u64 {
        self.total * self.size
    }

    fn free_bytes(&self) -> u64 {
        self.free * self.size
    }

    fn live_bytes(&self) -> u64 {
        self.total.saturating_sub(self.free) * self.size
    }
}

/// Rows of the record kinds the usage report counts.
struct Rows {
    conversation_entries: u64,
    session_activity: u64,
    decision_log: u64,
    session_handoffs: u64,
    memory: u64,
    tasks: u64,
}

impl Rows {
    fn of(&self, kind: &str) -> u64 {
        match kind {
            "conversation_entries" => self.conversation_entries,
            "session_activity" => self.session_activity,
            "decision_log" => self.decision_log,
            "session_handoffs" => self.session_handoffs,
            "memory" => self.memory,
            "tasks" => self.tasks,
            _ => 0,
        }
    }
}

fn cutoff_secs(now_ms: u64, days: u32) -> i64 {
    i64::try_from(now_ms.saturating_sub(u64::from(days) * DAY_MS) / 1000).unwrap_or(i64::MAX)
}

fn cutoff_ms(now_ms: u64, days: u32) -> i64 {
    db_ms(now_ms.saturating_sub(u64::from(days) * DAY_MS))
}

/// The usage kind a table's pages count toward.
fn kind_of(table: &str) -> &'static str {
    match table {
        "conversation_entries" => "conversation_entries",
        "conversation_attachments" => "conversation_entries",
        "session_activity" => "session_activity",
        "decision_log" => "decision_log",
        "session_handoffs" => "session_handoffs",
        "memory_entries"
        | "memory_archive"
        | "workstream_documents"
        | "workstream_document_archive"
        | "repository_documents"
        | "repository_document_archive" => "memory",
        _ if table.starts_with("task") || TASK_TABLES.contains(&table) => "tasks",
        _ => "other",
    }
}

fn label_of(kind: &str) -> &'static str {
    KINDS
        .iter()
        .find(|(name, _)| *name == kind)
        .map_or("Everything else", |(_, label)| *label)
}

/// A size as the user reads it, in KB or MB.
fn human_size(bytes: u64) -> String {
    if bytes >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB as f64)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

async fn set_gate(connection: &mut SqliteConnection, open: bool) -> Result<(), StoreError> {
    sqlx::query("UPDATE retention_gate SET open = ? WHERE id = 1")
        .bind(i64::from(open))
        .execute(connection)
        .await?;
    Ok(())
}

async fn pages(connection: &mut SqliteConnection) -> Result<Pages, StoreError> {
    let total: i64 = sqlx::query_scalar("PRAGMA page_count")
        .fetch_one(&mut *connection)
        .await?;
    let free: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(&mut *connection)
        .await?;
    let size: i64 = sqlx::query_scalar("PRAGMA page_size")
        .fetch_one(&mut *connection)
        .await?;
    Ok(Pages {
        total: ms(total),
        free: ms(free),
        size: ms(size),
    })
}

async fn pages_of(pool: &SqlitePool) -> Result<Pages, StoreError> {
    let mut connection = pool.acquire().await?;
    pages(&mut connection).await
}

/// Each table's bytes from `dbstat`, or `None` when the build does not provide it.
async fn table_bytes(connection: &mut SqliteConnection) -> Option<BTreeMap<String, u64>> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT m.tbl_name, COALESCE(SUM(d.pgsize), 0) FROM dbstat d \
         JOIN sqlite_master m ON m.name = d.name GROUP BY m.tbl_name",
    )
    .fetch_all(connection)
    .await
    .ok()?;
    Some(
        rows.into_iter()
            .map(|(table, bytes)| (table, ms(bytes)))
            .collect(),
    )
}

async fn count(connection: &mut SqliteConnection, table: &str) -> Result<u64, StoreError> {
    let rows: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        // Safe to assert: `table` is one of the fixed names in this module.
        "SELECT COUNT(*) FROM {table}"
    )))
    .fetch_one(connection)
    .await?;
    Ok(ms(rows))
}

async fn project_name(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> Result<String, StoreError> {
    let root: Option<String> = sqlx::query_scalar("SELECT root_path FROM projects WHERE id = ?")
        .bind(project_id)
        .fetch_optional(connection)
        .await?;
    Ok(root
        .as_deref()
        .and_then(|root| Path::new(root).file_name())
        .map_or_else(
            || project_id.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        ))
}

async fn workstream_title(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<String, StoreError> {
    let title: Option<String> = sqlx::query_scalar("SELECT title FROM workstreams WHERE id = ?")
        .bind(id)
        .fetch_optional(connection)
        .await?;
    Ok(title.unwrap_or_else(|| id.to_owned()))
}

/// The turns a prune keeps: the newest [`PROTECTED_TURNS`] user and wake turns of each
/// conversation, counted by their opening message (a steer is not one), and every turn still running.
async fn protected_turns(connection: &mut SqliteConnection) -> Result<Vec<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT turn_id FROM (SELECT e.turn_id, ROW_NUMBER() OVER (PARTITION BY e.conversation_id, \
            t.trigger_kind ORDER BY e.sequence DESC) AS newest \
         FROM conversation_entries e JOIN conversation_turns t ON t.id = e.turn_id \
         WHERE e.id = t.id || ':user') WHERE newest <= ? \
         UNION SELECT id FROM conversation_turns WHERE state = 'running'",
    )
    .bind(PROTECTED_TURNS)
    .fetch_all(connection)
    .await?)
}

/// Adds the rows one chunk removed to the conversation's retention marker.
async fn record_pruned(
    connection: &mut SqliteConnection,
    conversation_id: &str,
    count: i64,
    now_ms: u64,
    days: Option<u32>,
) -> Result<(), StoreError> {
    let (scope_kind, scope_id): (String, String) = sqlx::query_as(
        "SELECT target_kind, COALESCE(workstream_id, project_id, '') \
         FROM conversations WHERE id = ?",
    )
    .bind(conversation_id)
    .fetch_one(&mut *connection)
    .await?;
    sqlx::query(
        "INSERT INTO conversation_retention \
         (scope_kind, scope_id, pruned_count, last_pruned_at_ms, retention_days) \
         VALUES (?, ?, ?, ?, ?) ON CONFLICT(scope_kind, scope_id) DO UPDATE SET \
         pruned_count = pruned_count + excluded.pruned_count, \
         last_pruned_at_ms = excluded.last_pruned_at_ms, \
         retention_days = excluded.retention_days",
    )
    .bind(scope_kind)
    .bind(scope_id)
    .bind(count)
    .bind(db_ms(now_ms))
    .bind(days.map(i64::from))
    .execute(connection)
    .await?;
    Ok(())
}

/// Deletes one chunk of transcript rows that are older than `cutoff` (any age when `None`) and
/// whose turn is not protected, with their images. Returns the rows removed.
async fn transcript_chunk(
    pool: &SqlitePool,
    cutoff: Option<i64>,
    protected: &str,
    now_ms: u64,
    days: Option<u32>,
) -> Result<u64, StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    set_gate(&mut transaction, true).await?;
    let chunk: Vec<(i64, String)> = sqlx::query_as(TRANSCRIPT_CHUNK)
        .bind(cutoff)
        .bind(cutoff)
        .bind(protected)
        .bind(CHUNK_ROWS)
        .fetch_all(&mut *transaction)
        .await?;
    let sequences: Vec<i64> = chunk.iter().map(|(sequence, _)| *sequence).collect();
    let sequences = serde_json::to_string(&sequences)?;
    // An image references its entry, so the chunk's images go before its entries.
    sqlx::query(
        "DELETE FROM conversation_attachments WHERE entry_id IN \
         (SELECT id FROM conversation_entries WHERE sequence IN (SELECT value FROM json_each(?)))",
    )
    .bind(&sequences)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "DELETE FROM conversation_entries WHERE sequence IN (SELECT value FROM json_each(?))",
    )
    .bind(&sequences)
    .execute(&mut *transaction)
    .await?;
    set_gate(&mut transaction, false).await?;
    let mut per_conversation: BTreeMap<&str, i64> = BTreeMap::new();
    for (_, conversation) in &chunk {
        *per_conversation.entry(conversation).or_insert(0) += 1;
    }
    for (conversation, count) in per_conversation {
        record_pruned(&mut transaction, conversation, count, now_ms, days).await?;
    }
    transaction.commit().await?;
    Ok(ms(i64::try_from(chunk.len()).unwrap_or(i64::MAX)))
}

/// Deletes one chunk of agent activity older than `cutoff` (any age when `None`) that belongs to
/// no active session. Returns the rows removed.
async fn activity_chunk(
    pool: &SqlitePool,
    cutoff: Option<i64>,
    active: &str,
) -> Result<u64, StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    set_gate(&mut transaction, true).await?;
    let removed = sqlx::query(ACTIVITY_CHUNK)
        .bind(cutoff)
        .bind(cutoff)
        .bind(active)
        .bind(CHUNK_ROWS)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
    set_gate(&mut transaction, false).await?;
    transaction.commit().await?;
    Ok(removed)
}

/// Deletes one chunk of decisions created before `cutoff` whose task and workstream are closed.
async fn decision_chunk(pool: &SqlitePool, cutoff: i64) -> Result<u64, StoreError> {
    let sql = format!(
        "DELETE FROM decision_log WHERE id IN (SELECT d.id FROM decision_log d \
         WHERE d.created_at_ms < ? AND NOT {DECISION_OPEN} ORDER BY d.created_at_ms LIMIT ?)"
    );
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    set_gate(&mut transaction, true).await?;
    let removed = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(cutoff)
        .bind(CHUNK_ROWS)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
    set_gate(&mut transaction, false).await?;
    transaction.commit().await?;
    Ok(removed)
}

/// Deletes one chunk of rows of `trim` (a statement that keeps the newest `keep` per scope).
async fn trim_chunk(pool: &SqlitePool, trim: &'static str, keep: u32) -> Result<u64, StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    set_gate(&mut transaction, true).await?;
    let removed = sqlx::query(trim)
        .bind(i64::from(keep))
        .bind(CHUNK_ROWS)
        .execute(&mut *transaction)
        .await?
        .rows_affected();
    set_gate(&mut transaction, false).await?;
    transaction.commit().await?;
    Ok(removed)
}

/// Runs `step` until a chunk removes fewer rows than a full chunk, and returns the total.
async fn until_empty<F, Fut>(mut step: F) -> Result<u64, StoreError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<u64, StoreError>>,
{
    let full = ms(CHUNK_ROWS);
    let mut total = 0;
    loop {
        let removed = step().await?;
        total += removed;
        if removed < full {
            return Ok(total);
        }
    }
}

/// Whether `task_id` still qualifies for pruning, checked inside the caller's transaction.
async fn still_prunable(
    connection: &mut SqliteConnection,
    task_id: &str,
    cutoff: i64,
) -> Result<bool, StoreError> {
    let listed: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        // Safe to assert: `TASK_PRUNABLE` is a constant of this module.
        "SELECT 1 FROM tasks t WHERE t.id = ? AND {TASK_PRUNABLE}"
    )))
    .bind(task_id)
    .bind(cutoff)
    .fetch_optional(&mut *connection)
    .await?;
    Ok(listed.is_some() && !unlanded(&mut *connection, task_id).await?)
}

/// The archived tasks past the cutoff whose work has landed or was discarded, oldest first.
async fn prunable_tasks(
    connection: &mut SqliteConnection,
    cutoff: i64,
) -> Result<Vec<String>, StoreError> {
    let candidates: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        // Safe to assert: `TASK_PRUNABLE` is a constant of this module.
        "SELECT t.id FROM tasks t WHERE {TASK_PRUNABLE} ORDER BY t.archived_at, t.id"
    )))
    .bind(cutoff)
    .fetch_all(&mut *connection)
    .await?;
    let mut prunable = Vec::with_capacity(candidates.len());
    for id in candidates {
        if !unlanded(&mut *connection, &id).await? {
            prunable.push(id);
        }
    }
    Ok(prunable)
}

/// What pruning one finished task removed.
struct TaskPrune {
    activity_rows: u64,
    status_bytes: u64,
}

/// Prunes one finished task in one transaction, if it still qualifies. Its activity, worker
/// status lines and replies go. Its row, its events and its origin stay, and decisions that named
/// it keep themselves without the link. Returns `None` when it no longer qualifies.
async fn prune_task(
    pool: &SqlitePool,
    task_id: &str,
    cutoff: i64,
    now_ms: u64,
) -> Result<Option<TaskPrune>, StoreError> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !still_prunable(&mut transaction, task_id, cutoff).await? {
        return Ok(None);
    }
    let status_bytes: i64 = sqlx::query_scalar(TASK_PAYLOAD_BYTES)
        .bind(task_id)
        .fetch_one(&mut *transaction)
        .await?;
    set_gate(&mut transaction, true).await?;
    let activity_rows = sqlx::query(
        "DELETE FROM session_activity WHERE session_id IN \
         (SELECT id FROM sessions WHERE task_id = ?)",
    )
    .bind(task_id)
    .execute(&mut *transaction)
    .await?
    .rows_affected();
    sqlx::query("DELETE FROM task_status_events WHERE task_id = ?")
        .bind(task_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("DELETE FROM task_message_images WHERE message_id IN (SELECT id FROM task_messages WHERE task_id = ?)")
        .bind(task_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("DELETE FROM task_messages WHERE task_id = ?")
        .bind(task_id)
        .execute(&mut *transaction)
        .await?;
    set_gate(&mut transaction, false).await?;
    sqlx::query("UPDATE decision_log SET task_id = NULL WHERE task_id = ?")
        .bind(task_id)
        .execute(&mut *transaction)
        .await?;
    sqlx::query("UPDATE tasks SET pruned_at = ? WHERE id = ?")
        .bind(db_ms(now_ms))
        .bind(task_id)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(Some(TaskPrune {
        activity_rows,
        status_bytes: ms(status_bytes),
    }))
}

/// The live size the cap enforcement aims for: a little under the cap, so the file that the
/// compaction leaves (a few pages larger than the live pages) is still within the cap.
fn cap_target(cap: u64) -> u64 {
    cap.saturating_sub((cap / 100).max(64 * 1024))
}

/// Removes the oldest unprotected transcript rows, then the oldest unprotected activity, one chunk
/// at a time, until the live size is at or under [`cap_target`] or nothing unprotected is left.
/// Returns the rows removed as (transcript, activity).
async fn enforce_cap(
    pool: &SqlitePool,
    cap: u64,
    protected: &str,
    active: &str,
    now_ms: u64,
) -> Result<(u64, u64), StoreError> {
    let (mut transcript, mut activity) = (0, 0);
    loop {
        let live = {
            let mut connection = pool.acquire().await?;
            pages(&mut connection).await?.live_bytes()
        };
        if live <= cap_target(cap) {
            return Ok((transcript, activity));
        }
        let removed = transcript_chunk(pool, None, protected, now_ms, None).await?;
        if removed > 0 {
            transcript += removed;
            continue;
        }
        let removed = activity_chunk(pool, None, active).await?;
        if removed == 0 {
            return Ok((transcript, activity));
        }
        activity += removed;
    }
}

/// Compacts the file and truncates the write-ahead log, so the removed pages leave the disk.
async fn compact(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::query("VACUUM").execute(pool).await?;
    checkpoint_wal(pool).await?;
    Ok(())
}

async fn save_state(
    pool: &SqlitePool,
    key: &str,
    value: &str,
    now_ms: u64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO retention_state (key, value, updated_at_ms) VALUES (?, ?, ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, \
         updated_at_ms = excluded.updated_at_ms",
    )
    .bind(key)
    .bind(value)
    .bind(db_ms(now_ms))
    .execute(pool)
    .await?;
    Ok(())
}

/// One full cleanup under the stored settings.
async fn clean(
    pool: &SqlitePool,
    now_ms: u64,
    active: &[String],
) -> Result<StorageCleanupReport, StoreError> {
    let settings = {
        let mut connection = pool.acquire().await?;
        read_settings(&mut connection).await?.retention
    };
    let protected = {
        let mut connection = pool.acquire().await?;
        serde_json::to_string(&protected_turns(&mut connection).await?)?
    };
    let active = serde_json::to_string(active)?;
    let before = pages_of(pool).await?.file_bytes();
    let mut report = StorageCleanupReport {
        ran_at_ms: now_ms,
        ..StorageCleanupReport::default()
    };

    if let Some(days) = settings.transcript_days {
        let cutoff = Some(cutoff_secs(now_ms, days));
        report.transcript_rows_removed =
            until_empty(|| transcript_chunk(pool, cutoff, &protected, now_ms, Some(days))).await?;
    }
    let cutoff = Some(cutoff_secs(now_ms, settings.activity_days));
    report.activity_rows_removed = until_empty(|| activity_chunk(pool, cutoff, &active)).await?;
    if let Some(days) = settings.decision_log_days {
        let cutoff = cutoff_ms(now_ms, days);
        report.decision_rows_removed = until_empty(|| decision_chunk(pool, cutoff)).await?;
    }
    let keep = settings.session_handoffs_keep;
    report.handoffs_removed = until_empty(|| trim_chunk(pool, HANDOFF_TRIM, keep)).await?;
    let keep = settings.brief_versions_keep;
    report.brief_versions_removed = until_empty(|| trim_chunk(pool, BRIEF_TRIM, keep)).await?;
    for trim in [KNOWLEDGE_TRIM, REPOSITORY_KNOWLEDGE_TRIM] {
        report.knowledge_versions_removed +=
            until_empty(|| trim_chunk(pool, trim, KNOWLEDGE_VERSIONS_KEEP)).await?;
    }
    if let Some(days) = settings.finished_task_days {
        let cutoff = cutoff_secs(now_ms, days);
        let ids = {
            let mut connection = pool.acquire().await?;
            prunable_tasks(&mut connection, cutoff).await?
        };
        for id in ids {
            if let Some(pruned) = prune_task(pool, &id, cutoff, now_ms).await? {
                report.tasks_pruned += 1;
                report.activity_rows_removed += pruned.activity_rows;
                report.freed_task_status_bytes += pruned.status_bytes;
            }
        }
    }

    let cap = settings
        .database_cap_mb
        .map(|megabytes| u64::from(megabytes) * MIB);
    if let Some(cap) = cap {
        let (transcript, activity) = enforce_cap(pool, cap, &protected, &active, now_ms).await?;
        report.transcript_rows_removed += transcript;
        report.activity_rows_removed += activity;
    }

    let sizes = pages_of(pool).await?;
    let compact_at = MIN_RECLAIM_BYTES.max(sizes.file_bytes() / 10);
    if cap.is_some_and(|cap| sizes.file_bytes() > cap) || sizes.free_bytes() >= compact_at {
        compact(pool).await?;
        report.vacuumed = true;
    }
    let after = pages_of(pool).await?;
    report.freed_database_bytes = before.saturating_sub(after.file_bytes());
    let over_cap = cap.is_some_and(|cap| after.file_bytes() > cap);
    save_state(
        pool,
        "cap_exceeded_protected_only",
        if over_cap { "1" } else { "0" },
        now_ms,
    )
    .await?;
    save_state(pool, "last_cleanup_ms", &now_ms.to_string(), now_ms).await?;
    Ok(report)
}

fn item(kind: &str, rows: u64, bytes: u64, summary: String) -> StoragePreviewItem {
    StoragePreviewItem {
        kind: kind.to_owned(),
        label: label_of(kind).to_owned(),
        rows_to_remove: rows,
        estimated_bytes: bytes,
        summary,
    }
}

/// What a cleanup under `retention` would remove now, with the same predicates the cleanup uses.
/// Writes nothing.
async fn preview(
    pool: &SqlitePool,
    retention: &RetentionSettings,
    now_ms: u64,
    active: &[String],
) -> Result<StoragePreviewReport, StoreError> {
    let mut connection = pool.acquire().await?;
    let protected = serde_json::to_string(&protected_turns(&mut connection).await?)?;
    let active = serde_json::to_string(active)?;
    let mut items = Vec::new();

    let (rows, bytes): (i64, i64) = match retention.transcript_days {
        Some(days) => {
            sqlx::query_as(TRANSCRIPT_PREVIEW)
                .bind(cutoff_secs(now_ms, days))
                .bind(&protected)
                .fetch_one(&mut *connection)
                .await?
        }
        None => (0, 0),
    };
    let summary = match retention.transcript_days {
        Some(days) if rows > 0 => format!(
            "This removes about {} of messages older than {days} days.",
            human_size(ms(bytes))
        ),
        Some(days) => format!("No messages are older than {days} days."),
        None => "Messages are kept forever.".to_owned(),
    };
    items.push(item("conversation_entries", ms(rows), ms(bytes), summary));

    let days = retention.activity_days;
    let (rows, bytes): (i64, i64) = sqlx::query_as(ACTIVITY_PREVIEW)
        .bind(cutoff_secs(now_ms, days))
        .bind(&active)
        .fetch_one(&mut *connection)
        .await?;
    let summary = if rows > 0 {
        format!(
            "This removes about {} of agent activity older than {days} days.",
            human_size(ms(bytes))
        )
    } else {
        format!("No agent activity is older than {days} days.")
    };
    items.push(item("session_activity", ms(rows), ms(bytes), summary));

    let (rows, bytes): (i64, i64) = match retention.decision_log_days {
        Some(days) => {
            let sql = format!(
                "SELECT COUNT(*), COALESCE(SUM(LENGTH(CAST(COALESCE(d.reason, '') AS BLOB)) \
                 + LENGTH(CAST(d.decision AS BLOB))), 0) FROM decision_log d \
                 WHERE d.created_at_ms < ? AND NOT {DECISION_OPEN}"
            );
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(cutoff_ms(now_ms, days))
                .fetch_one(&mut *connection)
                .await?
        }
        None => (0, 0),
    };
    let summary = match retention.decision_log_days {
        Some(days) if rows > 0 => format!(
            "This removes about {} of decisions older than {days} days whose task and \
             workstream are closed.",
            human_size(ms(bytes))
        ),
        Some(days) => format!("No closed decisions are older than {days} days."),
        None => "Decisions are kept forever.".to_owned(),
    };
    items.push(item("decision_log", ms(rows), ms(bytes), summary));

    let keep = retention.session_handoffs_keep;
    let (rows, bytes): (i64, i64) = sqlx::query_as(HANDOFF_PREVIEW)
        .bind(i64::from(keep))
        .fetch_one(&mut *connection)
        .await?;
    let summary = format!(
        "Keeps the newest {keep} handoffs per scope; this removes about {} of older ones.",
        human_size(ms(bytes))
    );
    items.push(item("session_handoffs", ms(rows), ms(bytes), summary));

    let keep = retention.brief_versions_keep;
    let (brief_rows, brief_bytes): (i64, i64) = sqlx::query_as(BRIEF_PREVIEW)
        .bind(i64::from(keep))
        .fetch_one(&mut *connection)
        .await?;
    let (knowledge_rows, knowledge_bytes): (i64, i64) = sqlx::query_as(KNOWLEDGE_PREVIEW)
        .bind(i64::from(KNOWLEDGE_VERSIONS_KEEP))
        .fetch_one(&mut *connection)
        .await?;
    let (repository_rows, repository_bytes): (i64, i64) =
        sqlx::query_as(REPOSITORY_KNOWLEDGE_PREVIEW)
            .bind(i64::from(KNOWLEDGE_VERSIONS_KEEP))
            .fetch_one(&mut *connection)
            .await?;
    let summary = format!(
        "Keeps the newest {keep} brief versions per scope and the newest \
         {KNOWLEDGE_VERSIONS_KEEP} replaced versions of each knowledge document; this removes \
         about {} of older ones.",
        human_size(ms(brief_bytes + knowledge_bytes + repository_bytes))
    );
    items.push(item(
        "memory",
        ms(brief_rows + knowledge_rows + repository_rows),
        ms(brief_bytes + knowledge_bytes + repository_bytes),
        summary,
    ));

    let (mut rows, mut bytes) = (0, 0);
    if let Some(days) = retention.finished_task_days {
        for task_id in prunable_tasks(&mut connection, cutoff_secs(now_ms, days)).await? {
            let payload: i64 = sqlx::query_scalar(TASK_PAYLOAD_BYTES)
                .bind(&task_id)
                .fetch_one(&mut *connection)
                .await?;
            rows += 1;
            bytes += ms(payload);
        }
    }
    let summary = match retention.finished_task_days {
        Some(days) if rows > 0 => format!(
            "This removes the activity and notes of {rows} finished tasks archived more than \
             {days} days ago, about {} in all.",
            human_size(bytes)
        ),
        Some(days) => format!("No finished task was archived more than {days} days ago."),
        None => "Finished tasks are kept forever.".to_owned(),
    };
    items.push(item("tasks", rows, bytes, summary));

    let total_estimated_bytes = items.iter().map(|item| item.estimated_bytes).sum();
    Ok(StoragePreviewReport {
        total_estimated_bytes,
        items,
    })
}

/// The usage report: sizes from `dbstat` when the build has it, else the page count with a
/// per-row estimate.
async fn usage(
    pool: &SqlitePool,
    now_ms: u64,
    worktrees: &[WorktreeBytes],
) -> Result<StorageUsageReport, StoreError> {
    let mut connection = pool.acquire().await?;
    let settings = read_settings(&mut connection).await?.retention;
    let sizes = pages(&mut connection).await?;
    let tables = table_bytes(&mut connection).await;
    let rows = Rows {
        conversation_entries: count(&mut connection, "conversation_entries").await?,
        session_activity: count(&mut connection, "session_activity").await?,
        decision_log: count(&mut connection, "decision_log").await?,
        session_handoffs: count(&mut connection, "session_handoffs").await?,
        memory: count(&mut connection, "memory_entries").await?
            + count(&mut connection, "memory_archive").await?
            + count(&mut connection, "workstream_documents").await?
            + count(&mut connection, "workstream_document_archive").await?
            + count(&mut connection, "repository_documents").await?
            + count(&mut connection, "repository_document_archive").await?,
        tasks: count(&mut connection, "tasks").await?,
    };
    let total_rows: u64 = KINDS.iter().map(|(kind, _)| rows.of(kind)).sum();
    let average = sizes.file_bytes().checked_div(total_rows).unwrap_or(0);
    let by_kind = KINDS
        .iter()
        .map(|(kind, label)| StorageRecordKindUsage {
            kind: (*kind).to_owned(),
            label: (*label).to_owned(),
            bytes: match &tables {
                Some(map) => map
                    .iter()
                    .filter(|(table, _)| kind_of(table) == *kind)
                    .map(|(_, bytes)| bytes)
                    .sum(),
                None => rows.of(kind) * average,
            },
            rows: rows.of(kind),
        })
        .collect();

    let task_status_bytes = match &tables {
        Some(map) => {
            map.get("task_status_events").copied().unwrap_or(0)
                + map.get("task_messages").copied().unwrap_or(0)
                + map.get("task_message_images").copied().unwrap_or(0)
        }
        None => {
            let bytes: i64 = sqlx::query_scalar(
                "SELECT (SELECT COALESCE(SUM(LENGTH(CAST(note AS BLOB))), 0) \
                 FROM task_status_events) \
                 + (SELECT COALESCE(SUM(LENGTH(CAST(text AS BLOB))), 0) FROM task_messages) \
                 + (SELECT COALESCE(SUM(LENGTH(data)), 0) FROM task_message_images)",
            )
            .fetch_one(&mut *connection)
            .await?;
            ms(bytes)
        }
    };

    type ConversationUsageRow = (String, Option<String>, Option<String>, i64, i64);
    let conversations: Vec<ConversationUsageRow> = sqlx::query_as(
        "SELECT c.target_kind, c.workstream_id, c.project_id, COUNT(e.sequence), \
         COALESCE(SUM(LENGTH(CAST(e.body AS BLOB))), 0) \
         + COALESCE((SELECT SUM(a.byte_size) FROM conversation_attachments a \
         WHERE a.conversation_id = c.id), 0) FROM conversations c \
         JOIN conversation_entries e ON e.conversation_id = c.id \
         GROUP BY c.id ORDER BY c.target_kind, c.id",
    )
    .fetch_all(&mut *connection)
    .await?;
    let mut by_orchestrator = Vec::with_capacity(conversations.len());
    for (target_kind, workstream_id, project_id, entries, bytes) in conversations {
        let (label, target_id) = match (target_kind.as_str(), workstream_id, project_id) {
            ("workstream", Some(id), _) => (
                format!(
                    "Workstream {}",
                    workstream_title(&mut connection, &id).await?
                ),
                Some(id),
            ),
            ("project", _, Some(id)) => (
                format!(
                    "Removed repository coordinator {}",
                    project_name(&mut connection, &id).await?
                ),
                Some(id),
            ),
            _ => ("Global orchestrator".to_owned(), None),
        };
        by_orchestrator.push(StorageOrchestratorUsage {
            target_kind,
            target_id,
            label,
            bytes: ms(bytes),
            entries: ms(entries),
        });
    }

    let idle_before = idle_cutoff(now_ms, settings.idle_worktree_days).unwrap_or(i64::MIN);
    let slots: Vec<(String, i64, i64)> = sqlx::query_as(
        "SELECT project_id, COUNT(*), COALESCE(SUM(CASE WHEN released_at_ms IS NOT NULL \
         AND last_used_at_ms < ? THEN 1 ELSE 0 END), 0) FROM worktree_slots \
         GROUP BY project_id ORDER BY project_id",
    )
    .bind(idle_before)
    .fetch_all(&mut *connection)
    .await?;
    let mut repos: BTreeMap<String, StorageWorktreeRepoUsage> = BTreeMap::new();
    for (project_id, slot_count, idle) in slots {
        let project_name = project_name(&mut connection, &project_id).await?;
        repos.insert(
            project_id.clone(),
            StorageWorktreeRepoUsage {
                project_id,
                project_name,
                total_bytes: 0,
                deps_bytes: 0,
                slot_count: ms(slot_count),
                idle_slot_count: ms(idle),
            },
        );
    }
    for measured in worktrees {
        if !repos.contains_key(&measured.project_id) {
            let project_name = project_name(&mut connection, &measured.project_id).await?;
            repos.insert(
                measured.project_id.clone(),
                StorageWorktreeRepoUsage {
                    project_id: measured.project_id.clone(),
                    project_name,
                    total_bytes: 0,
                    deps_bytes: 0,
                    slot_count: 0,
                    idle_slot_count: 0,
                },
            );
        }
        if let Some(repo) = repos.get_mut(&measured.project_id) {
            repo.total_bytes += measured.total_bytes;
            repo.deps_bytes += measured.deps_bytes;
        }
    }
    let worktrees_bytes = repos.values().map(|repo| repo.total_bytes).sum();

    let flagged: Option<String> = sqlx::query_scalar(
        "SELECT value FROM retention_state WHERE key = 'cap_exceeded_protected_only'",
    )
    .fetch_optional(&mut *connection)
    .await?;
    Ok(StorageUsageReport {
        measured_at_ms: now_ms,
        database_bytes: sizes.file_bytes(),
        task_status_bytes,
        worktrees_bytes,
        by_kind,
        by_orchestrator,
        worktrees_by_repo: repos.into_values().collect(),
        cap_mb: settings.database_cap_mb,
        cap_exceeded_protected_only: flagged.as_deref() == Some("1"),
    })
}

impl SqliteStore {
    /// Where the database and the worktrees stand at `now_ms`. The caller measures the worktrees
    /// (`worktrees`), and the store adds their slot counts. Bytes are zero for a project the caller
    /// did not measure.
    pub fn storage_usage(
        &self,
        now_ms: u64,
        worktrees: &[WorktreeBytes],
    ) -> Result<StorageUsageReport, StoreError> {
        let worktrees = worktrees.to_vec();
        self.call(move |pool| async move { usage(&pool, now_ms, &worktrees).await })
    }

    /// What a cleanup under `retention` would remove at `now_ms`. Writes nothing.
    pub fn preview_retention(
        &self,
        retention: &RetentionSettings,
        now_ms: u64,
        active_sessions: &[String],
    ) -> Result<StoragePreviewReport, StoreError> {
        let (retention, active) = (*retention, active_sessions.to_vec());
        self.call(move |pool| async move { preview(&pool, &retention, now_ms, &active).await })
    }

    /// Applies the stored retention settings at `now_ms`: prunes by age, then by the database
    /// cap, then compacts when enough space is free or the file is over the cap. Sessions named in
    /// `active_sessions` keep their agent activity.
    pub fn storage_cleanup(
        &self,
        now_ms: u64,
        active_sessions: &[String],
    ) -> Result<StorageCleanupReport, StoreError> {
        let active = active_sessions.to_vec();
        self.call(move |pool| async move { clean(&pool, now_ms, &active).await })
    }

    /// The retention marker of one conversation, once rows of it were removed.
    pub fn conversation_retention_status(
        &self,
        target: &ConversationTarget,
    ) -> Result<Option<ConversationRetentionStatus>, StoreError> {
        let (scope_kind, scope_id) = match target {
            ConversationTarget::Global => ("global", String::new()),
            ConversationTarget::Workstream(id) => ("workstream", id.clone()),
        };
        self.call(move |pool| async move {
            let row: Option<(i64, i64, Option<i64>)> = sqlx::query_as(
                "SELECT pruned_count, last_pruned_at_ms, retention_days \
                 FROM conversation_retention \
                 WHERE scope_kind = ? AND scope_id = ?",
            )
            .bind(scope_kind)
            .bind(scope_id)
            .fetch_optional(&pool)
            .await?;
            Ok(row.map(|(count, last, days)| ConversationRetentionStatus {
                pruned_count: ms(count),
                last_pruned_at_ms: ms(last),
                retention_days: days.and_then(|days| u32::try_from(days).ok()),
            }))
        })
    }

    /// When a task's record was pruned, if it was. A pruned task refuses a follow-up.
    pub fn task_pruned_at_ms(&self, task_id: &str) -> Result<Option<u64>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let pruned: Option<Option<i64>> =
                sqlx::query_scalar("SELECT pruned_at FROM tasks WHERE id = ?")
                    .bind(&task_id)
                    .fetch_optional(&pool)
                    .await?;
            Ok(pruned.flatten().map(ms))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::protected_turns;
    use crate::{ConversationTarget, SqliteStore, TurnOutcome};

    #[test]
    fn steers_do_not_take_the_protected_slots_of_older_turns() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
        let target = ConversationTarget::Global;
        for turn in ["t1", "t2", "t3"] {
            store
                .begin_conversation_turn(&target, turn, "hi", "omp", "1")
                .unwrap();
            store
                .finish_conversation_turn(turn, &TurnOutcome::Completed)
                .unwrap();
        }
        // Far more steers on the newest turn than there are protected slots.
        for index in 0..25 {
            store
                .append_conversation_steer("t3", &format!("t3:steer:{index}"), "steer")
                .unwrap();
        }
        let mut protected = store
            .call(move |pool| async move {
                let mut connection = pool.acquire().await?;
                protected_turns(&mut connection).await
            })
            .unwrap();
        protected.sort();
        assert_eq!(protected, ["t1", "t2", "t3"]);
    }
}
