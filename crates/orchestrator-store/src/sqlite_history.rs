//! Clearing conversation history (DPES-1105).
//!
//! The append-only rule of migration 0031 has one exception, and the clear
//! transactions here are its only users. A clear deletes rows of
//! `conversation_entries` or `conversation_turns` inside one `BEGIN IMMEDIATE`
//! transaction. Migration 0032 aborts every other delete, because the delete
//! triggers check the clear gate, and only these transactions open it. Each clear
//! also drops the idempotency fingerprints of the sends it deleted, and writes one
//! `conversation_audit` row that holds no content.

use std::time::Duration;

use sqlx::{Row, SqliteConnection, SqlitePool};

use crate::{SqliteStore, StoreError};

/// Fingerprint kept for a send whose message was cleared. The message is gone, and
/// a hash of a short message could be checked against a guess, so the hash goes too.
/// The idempotency layer treats this value as matching any request, because the
/// request text it would compare against no longer exists.
pub(crate) const CLEARED_FINGERPRINT: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// What a clear of one conversation did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClearOutcome {
    /// False when nothing was there to delete. Then nothing changed: no generation
    /// bump and no audit row.
    pub cleared: bool,
    pub entries_deleted: u64,
    pub turns_deleted: u64,
    /// The scope's generation after the call. A reader holding an older value
    /// discards what it read, because the log it holds may include cleared messages.
    pub clear_generation: i64,
}

/// One row of the history audit: what happened, to which scope, and how many rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    pub sequence: i64,
    pub action: String,
    /// `conversation:global`, `conversation:workstream:<id>`, or a legacy `coordinator:<project_id>`.
    pub scope: String,
    /// Always absent today: the daemon has no caller identity to record.
    pub actor: Option<String>,
    pub entries_deleted: i64,
    pub turns_deleted: i64,
    pub created_at: String,
}

impl SqliteStore {
    /// Every audit row, oldest first.
    pub fn conversation_audit(&self) -> Result<Vec<AuditRecord>, StoreError> {
        self.call(|pool| async move {
            let rows = sqlx::query(
                "SELECT sequence, action, scope, actor, entries_deleted, turns_deleted, created_at \
                 FROM conversation_audit ORDER BY sequence",
            )
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    Ok(AuditRecord {
                        sequence: row.try_get("sequence")?,
                        action: row.try_get("action")?,
                        scope: row.try_get("scope")?,
                        actor: row.try_get("actor")?,
                        entries_deleted: row.try_get("entries_deleted")?,
                        turns_deleted: row.try_get("turns_deleted")?,
                        created_at: crate::instant::instant(&row, "created_at")?,
                    })
                })
                .collect()
        })
    }

    /// Truncate the write-ahead log into the database file. Once it is empty, the
    /// pages a clear rewrote hold no copy of the deleted text in any file of the data
    /// directory. A busy checkpoint is not an error: the old frames stay until the
    /// next checkpoint.
    pub(crate) fn checkpoint_wal(&self) -> Result<(), StoreError> {
        self.call(|pool| async move { checkpoint_wal(&pool).await.map_err(StoreError::from) })
    }
}

/// Runs a full checkpoint and truncates the log. Used after migrations and after clears.
/// Retries briefly when a concurrent WAL reader makes the checkpoint busy.
pub(crate) async fn checkpoint_wal(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    const MAX_ATTEMPTS: usize = 10;
    const RETRY_DELAY: Duration = Duration::from_millis(25);
    for attempt in 0..MAX_ATTEMPTS {
        let (busy, _, _): (i64, i64, i64) = sqlx::query_as("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(pool)
            .await?;
        if busy == 0 || attempt + 1 == MAX_ATTEMPTS {
            break;
        }
        tokio::time::sleep(RETRY_DELAY).await;
    }
    Ok(())
}

/// Opens or closes the clear gate. Only a clear transaction calls this with `true`,
/// and it always closes the gate again before it commits.
pub(crate) async fn set_clear_gate(
    connection: &mut SqliteConnection,
    open: bool,
) -> Result<(), StoreError> {
    sqlx::query("UPDATE conversation_clear_gate SET open = ? WHERE id = 1")
        .bind(i64::from(open))
        .execute(connection)
        .await?;
    Ok(())
}

/// Appends one audit row. Callers pass counts only, never content.
pub(crate) async fn record_audit(
    connection: &mut SqliteConnection,
    action: &str,
    scope: &str,
    entries_deleted: u64,
    turns_deleted: u64,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO conversation_audit (action, scope, entries_deleted, turns_deleted) \
         VALUES (?, ?, ?, ?)",
    )
    .bind(action)
    .bind(scope)
    .bind(i64::try_from(entries_deleted).unwrap_or(i64::MAX))
    .bind(i64::try_from(turns_deleted).unwrap_or(i64::MAX))
    .execute(connection)
    .await?;
    Ok(())
}

/// Drops the fingerprints of the completed sends whose turns belong to a conversation.
/// Must run before the turns are deleted, because the match goes through them.
pub(crate) async fn tombstone_conversation_sends(
    connection: &mut SqliteConnection,
    conversation_id: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "UPDATE idempotency_records SET fingerprint = ? \
         WHERE method = 'conversations.send' AND result IS NOT NULL \
           AND json_extract(result, '$.body.turn_id') IN \
               (SELECT id FROM conversation_turns WHERE conversation_id = ?)",
    )
    .bind(CLEARED_FINGERPRINT)
    .bind(conversation_id)
    .execute(connection)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{mpsc, Arc};
    use std::thread;
    use std::time::Duration;

    use super::*;

    #[test]
    fn checkpoint_wal_retries_while_reader_holds_transaction_then_truncates() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        let wal_path = directory.path().join("store.sqlite-wal");
        let store = Arc::new(SqliteStore::new(&path).unwrap());

        store
            .call(|pool| async move {
                sqlx::query("CREATE TABLE checkpoint_probe (id INTEGER PRIMARY KEY, body TEXT)")
                    .execute(&pool)
                    .await?;
                sqlx::query("INSERT INTO checkpoint_probe (id, body) VALUES (1, ?)")
                    .bind("x".repeat(4096))
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        assert!(std::fs::metadata(&wal_path).unwrap().len() > 0);

        let (entered_tx, entered_rx) = mpsc::sync_channel::<()>(1);
        let (release_tx, release_rx) = mpsc::sync_channel::<()>(1);
        let reader_store = Arc::clone(&store);
        let reader = thread::spawn(move || {
            reader_store
                .call_read(move |pool| async move {
                    let mut tx = pool.begin().await?;
                    let _count: i64 =
                        sqlx::query_scalar("SELECT COUNT(*) FROM checkpoint_probe")
                            .fetch_one(&mut *tx)
                            .await?;
                    let _ = entered_tx.send(());
                    let _ = release_rx.recv();
                    tx.commit().await?;
                    Ok(())
                })
                .unwrap();
        });

        entered_rx.recv().unwrap();
        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(60));
            let _ = release_tx.send(());
        });

        store.checkpoint_wal().unwrap();
        releaser.join().unwrap();
        reader.join().unwrap();

        assert_eq!(std::fs::metadata(&wal_path).unwrap().len(), 0);
    }
}
