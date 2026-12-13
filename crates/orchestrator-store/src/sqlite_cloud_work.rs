//! Local-only grants to export reviewed input and receipts for repo-less cloud runs.

use std::path::PathBuf;

use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::sqlite_process_audit::user_row;
use crate::{AuditChainBreak, IdempotencyStart, SqliteStore, StoreError};

const SUBMIT_METHOD: &str = "cloud.work_submit";

/// Metadata bound to the owner's reviewed request. Never projected to SIEM.
#[derive(Serialize)]
pub struct CloudWorkApproval {
    pub approval_sha256: String,
    pub input_policy: String,
    pub inputs: Vec<ReviewedCloudInput>,
}

/// Exact local path and digest of a reviewed input, not its contents.
#[derive(Serialize)]
pub struct ReviewedCloudInput {
    pub path: PathBuf,
    pub sha256: String,
}

impl SqliteStore {
    /// Records the authorization before an export attempt. The typed payload deliberately has no
    /// task text, file contents or upload URLs. Paths stay in this local-only journal row.
    pub fn record_cloud_work_approval(
        &self,
        fingerprint: &str,
        approval: CloudWorkApproval,
    ) -> Result<(), StoreError> {
        let mut payload = user_row(serde_json::to_value(approval)?);
        payload["request_fingerprint"] = json!(fingerprint);
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            append_work_audit(&mut transaction, "cloud_work.export_authorized", &payload).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Records the verified cloud receipt and its replay reference in one transaction. A receipt
    /// means the service allocated a run ID, even if upload or startup could not be confirmed.
    pub fn record_cloud_work_receipt(
        &self,
        fingerprint: &str,
        receipt: &Value,
    ) -> Result<(), StoreError> {
        let reference = &receipt["reference"];
        let payload = json!({
            "request_fingerprint": fingerprint,
            "run_id": reference["run_id"],
            "source_sha256": reference["source_sha256"],
            "status": receipt["status"],
        });
        let key = receipt_key(fingerprint);
        let fingerprint = fingerprint.to_owned();
        let reference = serde_json::to_string(reference)?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let persisted = sqlx::query(
                "INSERT INTO idempotency_records (key, method, fingerprint, result) \
                 VALUES (?, ?, ?, ?) ON CONFLICT(key) DO UPDATE SET result = excluded.result \
                 WHERE method = excluded.method AND fingerprint = excluded.fingerprint \
                 AND (result IS NULL OR result = excluded.result)",
            )
            .bind(key)
            .bind(SUBMIT_METHOD)
            .bind(fingerprint)
            .bind(reference)
            .execute(&mut *transaction)
            .await?;
            if persisted.rows_affected() != 1 {
                return Err(StoreError::IdempotencyConflict);
            }
            append_work_audit(&mut transaction, "cloud_work.run_admitted", &payload).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Checks the private work journal without exposing input metadata to the task event stream.
    pub fn verify_cloud_work_audit_chain(&self) -> Result<i64, StoreError> {
        self.call(|pool| async move {
            let mut transaction = pool.begin().await?;
            let head = verify_work_chain(&mut transaction).await?;
            transaction.commit().await?;
            Ok(head)
        })
    }

    /// Reads a local cloud run reference without claiming a submission or reauthorizing export.
    pub fn cloud_work_reference(&self, fingerprint: &str) -> Result<Option<Value>, StoreError> {
        match self.lookup_idempotency(&receipt_key(fingerprint), SUBMIT_METHOD, fingerprint)? {
            Some(IdempotencyStart::Completed(reference)) => Ok(Some(reference)),
            Some(IdempotencyStart::Started | IdempotencyStart::InProgress) | None => Ok(None),
        }
    }
}

#[derive(sqlx::FromRow)]
struct WorkAuditRecord {
    sequence: i64,
    kind: String,
    payload: String,
    observed_at: String,
    prev_hash: Option<String>,
    record_hash: String,
}

impl WorkAuditRecord {
    fn compute_hash(&self) -> Result<String, serde_json::Error> {
        let bytes = serde_json::to_vec(&(
            "mcao.cloud_work.audit.v1",
            &self.prev_hash,
            self.sequence,
            &self.kind,
            &self.payload,
            &self.observed_at,
        ))?;
        Ok(format!("sha256:{:x}", Sha256::digest(bytes)))
    }
}

async fn work_head(connection: &mut SqliteConnection) -> Result<(i64, Option<String>), StoreError> {
    Ok(
        sqlx::query_as("SELECT sequence, record_hash FROM cloud_work_audit_head WHERE id = 1")
            .fetch_one(connection)
            .await?,
    )
}

async fn append_work_audit(
    transaction: &mut Transaction<'_, Sqlite>,
    kind: &str,
    payload: &Value,
) -> Result<(), StoreError> {
    let (sequence, prev_hash) = work_head(transaction).await?;
    let mut record = WorkAuditRecord {
        sequence: sequence + 1,
        kind: kind.to_owned(),
        payload: serde_json::to_string(payload)?,
        observed_at: crate::instant::observed_now(),
        prev_hash,
        record_hash: String::new(),
    };
    record.record_hash = record.compute_hash()?;
    sqlx::query(
        "INSERT INTO cloud_work_audit (sequence, kind, payload, observed_at, prev_hash, record_hash) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(record.sequence)
    .bind(&record.kind)
    .bind(&record.payload)
    .bind(&record.observed_at)
    .bind(&record.prev_hash)
    .bind(&record.record_hash)
    .execute(&mut **transaction)
    .await?;
    sqlx::query("UPDATE cloud_work_audit_head SET sequence = ?, record_hash = ? WHERE id = 1")
        .bind(record.sequence)
        .bind(&record.record_hash)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

pub(crate) async fn verify_work_chain(
    connection: &mut SqliteConnection,
) -> Result<i64, StoreError> {
    let (expected_head, head_hash) = work_head(connection).await?;
    let mut cursor = 0;
    let mut previous = None;
    loop {
        let records = sqlx::query_as::<_, WorkAuditRecord>(
            "SELECT sequence, kind, payload, observed_at, prev_hash, record_hash \
             FROM cloud_work_audit WHERE sequence > ? ORDER BY sequence LIMIT 1024",
        )
        .bind(cursor)
        .fetch_all(&mut *connection)
        .await?;
        if records.is_empty() {
            break;
        }
        for record in records {
            let expected = cursor + 1;
            let sequence = record.sequence;
            if sequence != expected {
                return Err(StoreError::AuditChain(AuditChainBreak::Gap {
                    expected,
                    found: sequence,
                }));
            }
            if record.prev_hash != previous {
                return Err(StoreError::AuditChain(AuditChainBreak::Link { sequence }));
            }
            if record.compute_hash()? != record.record_hash {
                return Err(StoreError::AuditChain(AuditChainBreak::Hash { sequence }));
            }
            previous = Some(record.record_hash);
            cursor = sequence;
        }
    }
    if cursor != expected_head || previous != head_hash {
        return Err(StoreError::AuditChain(AuditChainBreak::Head {
            expected: expected_head,
            found: cursor,
        }));
    }
    Ok(cursor)
}

fn receipt_key(fingerprint: &str) -> String {
    format!("cloud-work-{fingerprint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_approval_is_chained_without_reaching_task_or_siem_cursors() {
        let directory = tempfile::tempdir().unwrap();
        let store = SqliteStore::new(&directory.path().join("store.sqlite")).unwrap();
        store
            .record_cloud_work_approval(
                &"d".repeat(64),
                CloudWorkApproval {
                    approval_sha256: "a".repeat(64),
                    input_policy: "approved".to_owned(),
                    inputs: vec![ReviewedCloudInput {
                        path: "/private/reviewed.txt".into(),
                        sha256: "b".repeat(64),
                    }],
                },
            )
            .unwrap();
        assert_eq!(store.verify_cloud_work_audit_chain().unwrap(), 1);
        assert!(store.stream_events_after(0, 10).unwrap().is_empty());
        assert_eq!(store.verify_audit_chain().unwrap().head_sequence, 0);
        store
            .call(|pool| async move {
                sqlx::query("UPDATE cloud_work_audit SET payload = '{}' WHERE sequence = 1")
                    .execute(&pool)
                    .await?;
                Ok(())
            })
            .unwrap();
        assert!(matches!(
            store.verify_audit_chain(),
            Err(StoreError::AuditChain(AuditChainBreak::Hash {
                sequence: 1
            }))
        ));
    }
}
