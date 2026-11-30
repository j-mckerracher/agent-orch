//! Scout report decision inventory (step 9).

use std::collections::BTreeSet;
use std::fmt;
use std::io;

use sha2::{Digest, Sha256};

use crate::{SqliteStore, StoreError};

/// One scout report decision inventory attestation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportInventory {
    pub task_id: String,
    pub report_digest: String,
    pub decision_ids: Vec<String>,
    pub question_generation: i64,
    pub attested_by: String,
    pub attested_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InventoryError {
    NoReport,
    DuplicateDecisionId,
    MismatchDecisionIds,
}

impl fmt::Display for InventoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoReport => "task has no stored report",
            Self::DuplicateDecisionId => "decision_ids contains duplicate ids",
            Self::MismatchDecisionIds => {
                "decision_ids must match the task's linked decisions exactly"
            }
        })
    }
}

impl std::error::Error for InventoryError {}

impl From<InventoryError> for StoreError {
    fn from(error: InventoryError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl InventoryError {
    pub fn of(error: &StoreError) -> Option<Self> {
        match error {
            StoreError::Io(io_err) => io_err.get_ref()?.downcast_ref::<Self>().copied(),
            _ => None,
        }
    }
}

fn sha256_hex(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

impl SqliteStore {
    /// Attests the exact set of linked decision IDs raised by a scout report.
    /// Rejects duplicate, foreign, or missing IDs. An empty list is valid only when the task has
    /// zero linked decisions.
    pub fn record_report_inventory(
        &self,
        task_id: &str,
        decision_ids: &[String],
        attested_by: &str,
    ) -> Result<ReportInventory, StoreError> {
        let mut unique = BTreeSet::new();
        for id in decision_ids {
            if !unique.insert(id.clone()) {
                return Err(InventoryError::DuplicateDecisionId.into());
            }
        }
        let task_id = task_id.to_owned();
        let attested_by = attested_by.to_owned();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let body: Option<String> =
                sqlx::query_scalar("SELECT body FROM task_reports WHERE task_id = ?")
                    .bind(&task_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            let Some(body) = body else {
                return Err(InventoryError::NoReport.into());
            };
            let linked_rows: Vec<(String, i64)> = sqlx::query_as(
                "SELECT id, rowid FROM decision_holds WHERE subject_kind = 'question' AND subject_id = ? ORDER BY rowid ASC",
            )
            .bind(&task_id)
            .fetch_all(&mut *tx)
            .await?;
            let expected: BTreeSet<String> = linked_rows.iter().map(|(id, _)| id.clone()).collect();
            if expected != unique {
                return Err(InventoryError::MismatchDecisionIds.into());
            }
            let generation = linked_rows.iter().map(|(_, rowid)| *rowid).max().unwrap_or(0);
            let report_digest = sha256_hex(&body);
            let sorted_ids: Vec<String> = unique.into_iter().collect();
            let ids_json = serde_json::to_string(&sorted_ids)
                .map_err(|e| StoreError::Io(io::Error::new(io::ErrorKind::InvalidData, e)))?;
            sqlx::query(
                "INSERT INTO report_inventories (task_id, report_digest, decision_ids_json, question_generation, attested_by) \
                 VALUES (?, ?, ?, ?, ?) \
                 ON CONFLICT(task_id) DO UPDATE SET \
                   report_digest = excluded.report_digest, \
                   decision_ids_json = excluded.decision_ids_json, \
                   question_generation = excluded.question_generation, \
                   attested_by = excluded.attested_by, \
                   attested_at = CURRENT_TIMESTAMP",
            )
            .bind(&task_id)
            .bind(&report_digest)
            .bind(&ids_json)
            .bind(generation)
            .bind(&attested_by)
            .execute(&mut *tx)
            .await?;
            let attested_at: String =
                sqlx::query_scalar("SELECT attested_at FROM report_inventories WHERE task_id = ?")
                    .bind(&task_id)
                    .fetch_one(&mut *tx)
                    .await?;
            tx.commit().await?;
            Ok(ReportInventory {
                task_id,
                report_digest,
                decision_ids: sorted_ids,
                question_generation: generation,
                attested_by,
                attested_at,
            })
        })
    }

    /// True if an `Investigate` (scout) task has a stored report with open (active) linked
    /// questions or an existing inventory that was invalidated by a newer report digest or
    /// newer linked question. Non-scout tasks and scouts whose questions are all answered/reconciled
    /// with no invalidated inventory are not blocked from archiving.
    pub fn report_needs_current_inventory(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT r.body, t.contract_json \
                 FROM task_reports r JOIN tasks t ON t.id = r.task_id \
                 WHERE r.task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            let Some((body, contract_json)) = row else {
                return Ok(false);
            };
            let is_scout = serde_json::from_str::<orchestrator_core::contract::TaskContract>(
                &contract_json,
            )
            .is_ok_and(|c| c.kind == orchestrator_core::contract::TaskKind::Investigate);
            if !is_scout {
                return Ok(false);
            }
            let current_digest = sha256_hex(&body);
            let linked_rows: Vec<(String, i64, String)> = sqlx::query_as(
                "SELECT id, rowid, state FROM decision_holds WHERE subject_kind = 'question' AND subject_id = ?",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            let expected: BTreeSet<String> = linked_rows.iter().map(|(id, _, _)| id.clone()).collect();
            let max_gen = linked_rows.iter().map(|(_, rowid, _)| *rowid).max().unwrap_or(0);
            let has_open_question = linked_rows.iter().any(|(_, _, state)| state == "active");
            let inv: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT report_digest, decision_ids_json, question_generation FROM report_inventories WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            let Some((stored_digest, ids_json, stored_gen)) = inv else {
                // Only require explicit attestation when the scout still has active open questions;
                // answered/reconciled scouts without an inventory are not permanently blocked.
                return Ok(has_open_question);
            };
            let stored_ids: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&ids_json)
                .unwrap_or_default()
                .into_iter()
                .collect();
            Ok(stored_digest != current_digest || stored_gen != max_gen || stored_ids != expected)
        })
    }
}
