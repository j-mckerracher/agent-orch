//! Per-record hash chain over `durable_events` (DPES-738).
//!
//! `append_durable_event` stores two columns on each record: `prev_hash`, the previous chained
//! record's `record_hash` (NULL at the chain start), and `record_hash`, which is `sha256:` plus the
//! SHA-256 of a canonical JSON array of the record's fields. The hash covers the stored payload
//! text, so it covers the sanitized payload, never the raw input. It also covers the writer fields
//! `event_id` and `observed_at`, which the SIEM spool projects into the exported event's id and
//! time, so an edit to either fails verification instead of reaching a signed export.
//!
//! `audit_chain_anchor` names the boundary. Records at or below `anchor_sequence` sit outside the
//! chain: legacy rows written before migration 0088, and rows removed by rotation. Verification
//! walks the chained records in sequence order, checks each sequence, link, and hash, then compares
//! the last record with the pinned head, so a removed tail is caught too. Rows at or below the
//! anchor are never read, so a writer who inserts old sequence numbers is not caught.
//!
//! This is tamper evidence, not tamper proofing. A writer who can rewrite the database can rewrite
//! the head pin and every hash after an edit. Nothing signs the head; signed batches (`audit_batch`)
//! cover projected events, not this chain.

use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::{SqliteStore, StoreError};

/// Domain tag hashed into every record. A change to the canonical form needs a new tag.
/// v2 added `event_id` and `observed_at`. No release shipped v1, so no store holds v1 hashes.
const DOMAIN: &str = "mcao.durable_events.chain.v2";
/// Records read per page, so a long chain never loads whole.
const PAGE: i64 = 1024;

/// Why verification failed. Each variant names the first record that breaks the chain.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuditChainBreak {
    /// A sequence is missing: a record was deleted, or one was inserted out of order.
    #[error("audit chain gap: expected sequence {expected}, found {found}")]
    Gap { expected: i64, found: i64 },
    /// A record's `prev_hash` is not the hash of the record before it.
    #[error("audit chain link broken at sequence {sequence}")]
    Link { sequence: i64 },
    /// A record's `record_hash` is missing or does not match its contents.
    #[error("audit record hash mismatch at sequence {sequence}")]
    Hash { sequence: i64 },
    /// The chain ends somewhere other than the pinned head.
    #[error("audit chain ends at sequence {found}, head is pinned at {expected}")]
    Head { expected: i64, found: i64 },
}

/// The span verification covered: every sequence in `(anchor_sequence, head_sequence]` was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditChainReport {
    pub anchor_sequence: i64,
    pub head_sequence: i64,
}

/// One stored record, as its hash covers it.
pub(crate) struct ChainedRecord<'a> {
    pub sequence: i64,
    pub task_id: &'a str,
    pub session_id: Option<&'a str>,
    pub kind: &'a str,
    pub payload: &'a str,
    pub created_at: &'a str,
    pub event_id: Option<&'a str>,
    pub observed_at: Option<&'a str>,
}

fn record_hash(
    prev_hash: Option<&str>,
    record: &ChainedRecord<'_>,
) -> Result<String, serde_json::Error> {
    let canonical = serde_json::to_vec(&json!([
        DOMAIN,
        prev_hash,
        record.sequence,
        record.task_id,
        record.session_id,
        record.kind,
        record.payload,
        record.created_at,
        record.event_id,
        record.observed_at,
    ]))?;
    Ok(format!("sha256:{:x}", Sha256::digest(canonical)))
}

/// Chains the record `transaction` just inserted onto the head. The caller's insert has already
/// taken the write lock, so this head read and the updates see the same chain.
pub(crate) async fn link_record(
    transaction: &mut Transaction<'_, Sqlite>,
    record: &ChainedRecord<'_>,
) -> Result<(), StoreError> {
    let head_hash: Option<String> =
        sqlx::query_scalar("SELECT head_hash FROM audit_chain_anchor WHERE id = 1")
            .fetch_one(&mut **transaction)
            .await?;
    let hash = record_hash(head_hash.as_deref(), record)?;
    sqlx::query("UPDATE durable_events SET prev_hash = ?, record_hash = ? WHERE sequence = ?")
        .bind(head_hash.as_deref())
        .bind(&hash)
        .bind(record.sequence)
        .execute(&mut **transaction)
        .await?;
    sqlx::query("UPDATE audit_chain_anchor SET head_sequence = ?, head_hash = ? WHERE id = 1")
        .bind(record.sequence)
        .bind(&hash)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

/// Walks the chain from the anchor to the pinned head on `connection`.
pub(crate) async fn verify_chain(
    connection: &mut SqliteConnection,
) -> Result<AuditChainReport, StoreError> {
    let anchor = sqlx::query(
        "SELECT anchor_sequence, anchor_hash, head_sequence, head_hash \
         FROM audit_chain_anchor WHERE id = 1",
    )
    .fetch_one(&mut *connection)
    .await?;
    let anchor_sequence: i64 = anchor.try_get("anchor_sequence")?;
    let head_sequence: i64 = anchor.try_get("head_sequence")?;
    let head_hash: Option<String> = anchor.try_get("head_hash")?;
    let mut prev_hash: Option<String> = anchor.try_get("anchor_hash")?;

    let mut cursor = anchor_sequence;
    let mut expected = anchor_sequence + 1;
    loop {
        let rows = sqlx::query(
            "SELECT sequence, task_id, session_id, kind, payload, created_at, event_id, observed_at, \
             prev_hash, record_hash FROM durable_events WHERE sequence > ? ORDER BY sequence LIMIT ?",
        )
        .bind(cursor)
        .bind(PAGE)
        .fetch_all(&mut *connection)
        .await?;
        if rows.is_empty() {
            break;
        }
        for row in &rows {
            let sequence: i64 = row.try_get("sequence")?;
            if sequence != expected {
                return Err(StoreError::AuditChain(AuditChainBreak::Gap {
                    expected,
                    found: sequence,
                }));
            }
            let task_id: String = row.try_get("task_id")?;
            let session_id: Option<String> = row.try_get("session_id")?;
            let kind: String = row.try_get("kind")?;
            let payload: String = row.try_get("payload")?;
            let created_at: String = row.try_get("created_at")?;
            let event_id: Option<String> = row.try_get("event_id")?;
            let observed_at: Option<String> = row.try_get("observed_at")?;
            let record = ChainedRecord {
                sequence,
                task_id: &task_id,
                session_id: session_id.as_deref(),
                kind: &kind,
                payload: &payload,
                created_at: &created_at,
                event_id: event_id.as_deref(),
                observed_at: observed_at.as_deref(),
            };
            if row.try_get::<Option<String>, _>("prev_hash")? != prev_hash {
                return Err(StoreError::AuditChain(AuditChainBreak::Link { sequence }));
            }
            let hash = record_hash(prev_hash.as_deref(), &record)?;
            if row.try_get::<Option<String>, _>("record_hash")?.as_deref() != Some(hash.as_str()) {
                return Err(StoreError::AuditChain(AuditChainBreak::Hash { sequence }));
            }
            prev_hash = Some(hash);
            expected += 1;
        }
        cursor = expected - 1;
    }
    let found = expected - 1;
    if found != head_sequence || prev_hash != head_hash {
        return Err(StoreError::AuditChain(AuditChainBreak::Head {
            expected: head_sequence,
            found,
        }));
    }
    Ok(AuditChainReport {
        anchor_sequence,
        head_sequence,
    })
}

impl SqliteStore {
    /// Verifies every chained record after the anchor, and the pinned head, in one read snapshot.
    pub fn verify_audit_chain(&self) -> Result<AuditChainReport, StoreError> {
        self.call(|pool| async move {
            let mut transaction = pool.begin().await?;
            let report = verify_chain(&mut transaction).await?;
            crate::sqlite_cloud_work::verify_work_chain(&mut transaction).await?;
            transaction.commit().await?;
            Ok(report)
        })
    }

    /// Removes every record through `through_sequence` and moves the anchor there. The whole chain
    /// must verify first, so rotation never seals a broken record in as the new boundary.
    pub fn rotate_audit_chain(
        &self,
        through_sequence: i64,
    ) -> Result<AuditChainReport, StoreError> {
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let report = verify_chain(&mut transaction).await?;
            if through_sequence <= report.anchor_sequence || through_sequence > report.head_sequence
            {
                return Err(StoreError::InvalidAuditRotation {
                    through: through_sequence,
                    anchor: report.anchor_sequence,
                    head: report.head_sequence,
                });
            }
            crate::siem_spool::refuse_rotation_past_projection(&mut transaction, through_sequence)
                .await?;
            let boundary_hash: String =
                sqlx::query_scalar("SELECT record_hash FROM durable_events WHERE sequence = ?")
                    .bind(through_sequence)
                    .fetch_one(&mut *transaction)
                    .await?;
            sqlx::query("DELETE FROM durable_events WHERE sequence <= ?")
                .bind(through_sequence)
                .execute(&mut *transaction)
                .await?;
            sqlx::query(
                "UPDATE audit_chain_anchor SET anchor_sequence = ?, anchor_hash = ? WHERE id = 1",
            )
            .bind(through_sequence)
            .bind(&boundary_hash)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(AuditChainReport {
                anchor_sequence: through_sequence,
                head_sequence: report.head_sequence,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use orchestrator_core::Project;
    use serde_json::json;

    use super::{record_hash, ChainedRecord};
    use crate::sqlite_events::append_durable_event;
    use crate::SqliteStore;

    #[test]
    fn record_hash_matches_the_pinned_canonical_form() {
        let record = ChainedRecord {
            sequence: 1,
            task_id: "t1",
            session_id: None,
            kind: "task.archived",
            payload: "{}",
            created_at: "2026-11-21 10:00:00",
            event_id: Some("018f0000-0000-7000-8000-000000000001"),
            observed_at: Some("2026-11-21T10:00:00.000Z"),
        };
        assert_eq!(
            record_hash(None, &record).unwrap(),
            "sha256:bdadb36b336b6ac881ada45d275eff99ebc683b9e3d077b807b016849a975a73"
        );
    }

    #[test]
    fn appended_payload_is_sanitized_before_it_is_hashed() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&dir.path().join("store.sqlite")).unwrap();
        store
            .register_project(&Project {
                id: "p1".to_owned(),
                root_path: "/work/p1".to_owned(),
                settings: json!({}),
            })
            .unwrap();
        store
            .call(|pool| async move {
                sqlx::query(
                    "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
                     VALUES ('t1', 'p1', NULL, '\"Running\"', '{}', 1)",
                )
                .execute(&pool)
                .await?;
                let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
                append_durable_event(
                    &mut transaction,
                    "t1",
                    None,
                    "task.note",
                    &json!({"prompt": "write the migration"}),
                )
                .await?;
                transaction.commit().await?;
                Ok(())
            })
            .unwrap();

        let events = store.stream_events_after(0, 10).unwrap();
        assert_eq!(events[0].payload, json!({"prompt_bytes": 19}));
        assert_eq!(store.verify_audit_chain().unwrap().head_sequence, 1);
    }
}
