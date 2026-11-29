//! Scout report decision inventory (step 9) and remote crew-host registry/audit (step 10).

use std::collections::BTreeSet;
use std::fmt;
use std::io;

use sha2::{Digest, Sha256};
use sqlx::Row;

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

/// Enrolled remote crew host (Form B SSH stdio channel).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CrewHostRecord {
    pub host_id: String,
    pub label: String,
    pub ssh_alias: String,
    pub host_public_key: String,
    pub identity_file: String,
    pub project_aliases: Vec<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

/// Scope binding for an enrolled crew host.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CrewHostBinding {
    pub target_kind: String,
    pub target_id: String,
    pub host_id: String,
    pub bound_at: String,
}

/// Result of checking or inserting a cross-host idempotency key (R12).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrewIdempotencyOutcome {
    Recorded,
    Replayed(String),
    DigestConflict,
}

/// Append-only audit entry for a cross-host message (R16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrewAuditRow {
    pub seq: i64,
    pub host_id: String,
    pub direction: String,
    pub method: String,
    pub payload_digest: String,
    pub outcome: String,
    pub correlation_id: String,
    pub created_at: String,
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

    /// True if the task has a stored report whose inventory is missing or invalidated by a newer
    /// report digest or a newer linked question.
    pub fn report_needs_current_inventory(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let body: Option<String> =
                sqlx::query_scalar("SELECT body FROM task_reports WHERE task_id = ?")
                    .bind(&task_id)
                    .fetch_optional(&pool)
                    .await?;
            let Some(body) = body else {
                return Ok(false);
            };
            let current_digest = sha256_hex(&body);
            let linked_rows: Vec<(String, i64)> = sqlx::query_as(
                "SELECT id, rowid FROM decision_holds WHERE subject_kind = 'question' AND subject_id = ?",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            let expected: BTreeSet<String> = linked_rows.iter().map(|(id, _)| id.clone()).collect();
            let max_gen = linked_rows.iter().map(|(_, rowid)| *rowid).max().unwrap_or(0);
            let inv: Option<(String, String, i64)> = sqlx::query_as(
                "SELECT report_digest, decision_ids_json, question_generation FROM report_inventories WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            let Some((stored_digest, ids_json, stored_gen)) = inv else {
                // Only block when there are linked decisions or an unattested scout report with decisions.
                return Ok(!expected.is_empty());
            };
            let stored_ids: BTreeSet<String> = serde_json::from_str::<Vec<String>>(&ids_json)
                .unwrap_or_default()
                .into_iter()
                .collect();
            Ok(stored_digest != current_digest || stored_gen != max_gen || stored_ids != expected)
        })
    }

    pub fn register_crew_host(
        &self,
        host_id: &str,
        label: &str,
        ssh_alias: &str,
        host_public_key: &str,
        identity_file: &str,
        project_aliases: &[String],
    ) -> Result<CrewHostRecord, StoreError> {
        let host_id = host_id.to_owned();
        let label = label.to_owned();
        let ssh_alias = ssh_alias.to_owned();
        let host_public_key = host_public_key.to_owned();
        let identity_file = identity_file.to_owned();
        let aliases_json = serde_json::to_string(project_aliases)
            .map_err(|e| StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, e)))?;
        let aliases = project_aliases.to_vec();
        self.call(move |pool| async move {
            sqlx::query(
                "INSERT INTO crew_hosts (host_id, label, ssh_alias, host_public_key, identity_file, project_aliases_json) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(&host_id)
            .bind(&label)
            .bind(&ssh_alias)
            .bind(&host_public_key)
            .bind(&identity_file)
            .bind(&aliases_json)
            .execute(&pool)
            .await?;
            let created_at: String =
                sqlx::query_scalar("SELECT created_at FROM crew_hosts WHERE host_id = ?")
                    .bind(&host_id)
                    .fetch_one(&pool)
                    .await?;
            Ok(CrewHostRecord {
                host_id,
                label,
                ssh_alias,
                host_public_key,
                identity_file,
                project_aliases: aliases,
                revoked_at: None,
                created_at,
            })
        })
    }

    pub fn list_crew_hosts(&self) -> Result<Vec<CrewHostRecord>, StoreError> {
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT host_id, label, ssh_alias, host_public_key, identity_file, project_aliases_json, revoked_at, created_at \
                 FROM crew_hosts ORDER BY created_at ASC, host_id ASC",
            )
            .fetch_all(&pool)
            .await?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let aliases_json: String = row.try_get("project_aliases_json")?;
                let project_aliases: Vec<String> =
                    serde_json::from_str(&aliases_json).unwrap_or_default();
                out.push(CrewHostRecord {
                    host_id: row.try_get("host_id")?,
                    label: row.try_get("label")?,
                    ssh_alias: row.try_get("ssh_alias")?,
                    host_public_key: row.try_get("host_public_key")?,
                    identity_file: row.try_get("identity_file")?,
                    project_aliases,
                    revoked_at: row.try_get("revoked_at")?,
                    created_at: row.try_get("created_at")?,
                });
            }
            Ok(out)
        })
    }

    pub fn bind_crew_host(
        &self,
        host_id: &str,
        target_kind: &str,
        target_id: &str,
    ) -> Result<CrewHostBinding, StoreError> {
        let host_id = host_id.to_owned();
        let target_kind = target_kind.to_owned();
        let target_id = target_id.to_owned();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let active: Option<Option<String>> =
                sqlx::query_scalar("SELECT revoked_at FROM crew_hosts WHERE host_id = ?")
                    .bind(&host_id)
                    .fetch_optional(&mut *tx)
                    .await?;
            match active {
                Some(None) => {}
                _ => {
                    return Err(StoreError::Io(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "crew host not found or revoked",
                    )));
                }
            }
            sqlx::query(
                "INSERT INTO crew_host_bindings (target_kind, target_id, host_id) VALUES (?, ?, ?) \
                 ON CONFLICT(target_kind, target_id) DO UPDATE SET host_id = excluded.host_id, bound_at = CURRENT_TIMESTAMP",
            )
            .bind(&target_kind)
            .bind(&target_id)
            .bind(&host_id)
            .execute(&mut *tx)
            .await?;
            let bound_at: String = sqlx::query_scalar(
                "SELECT bound_at FROM crew_host_bindings WHERE target_kind = ? AND target_id = ?",
            )
            .bind(&target_kind)
            .bind(&target_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(CrewHostBinding {
                target_kind,
                target_id,
                host_id,
                bound_at,
            })
        })
    }

    pub fn revoke_crew_host(&self, host_id: &str) -> Result<bool, StoreError> {
        let host_id = host_id.to_owned();
        self.call(move |pool| async move {
            let updated = sqlx::query(
                "UPDATE crew_hosts SET revoked_at = CURRENT_TIMESTAMP WHERE host_id = ? AND revoked_at IS NULL",
            )
            .bind(&host_id)
            .execute(&pool)
            .await?
            .rows_affected();
            Ok(updated > 0)
        })
    }

    pub fn record_crew_idempotency(
        &self,
        idempotency_key: &str,
        host_id: &str,
        method: &str,
        payload_digest: &str,
        disposition: &str,
    ) -> Result<CrewIdempotencyOutcome, StoreError> {
        let key = idempotency_key.to_owned();
        let host_id = host_id.to_owned();
        let method = method.to_owned();
        let digest = payload_digest.to_owned();
        let disposition = disposition.to_owned();
        self.call(move |pool| async move {
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
            let existing: Option<(String, String)> = sqlx::query_as(
                "SELECT payload_digest, disposition FROM crew_host_idempotency WHERE idempotency_key = ?",
            )
            .bind(&key)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((prev_digest, prev_disp)) = existing {
                return Ok(if prev_digest == digest {
                    CrewIdempotencyOutcome::Replayed(prev_disp)
                } else {
                    CrewIdempotencyOutcome::DigestConflict
                });
            }
            sqlx::query(
                "INSERT INTO crew_host_idempotency (idempotency_key, host_id, method, payload_digest, disposition) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&key)
            .bind(&host_id)
            .bind(&method)
            .bind(&digest)
            .bind(&disposition)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(CrewIdempotencyOutcome::Recorded)
        })
    }

    pub fn append_crew_audit(
        &self,
        host_id: &str,
        direction: &str,
        method: &str,
        payload_digest: &str,
        outcome: &str,
        correlation_id: &str,
    ) -> Result<i64, StoreError> {
        let host_id = host_id.to_owned();
        let direction = direction.to_owned();
        let method = method.to_owned();
        let payload_digest = payload_digest.to_owned();
        let outcome = outcome.to_owned();
        let correlation_id = correlation_id.to_owned();
        self.call(move |pool| async move {
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO crew_host_audit (host_id, direction, method, payload_digest, outcome, correlation_id) \
                 VALUES (?, ?, ?, ?, ?, ?) RETURNING seq",
            )
            .bind(&host_id)
            .bind(&direction)
            .bind(&method)
            .bind(&payload_digest)
            .bind(&outcome)
            .bind(&correlation_id)
            .fetch_one(&pool)
            .await?;
            Ok(seq)
        })
    }

    pub fn list_crew_audit(&self, host_id: &str) -> Result<Vec<CrewAuditRow>, StoreError> {
        let host_id = host_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT seq, host_id, direction, method, payload_digest, outcome, correlation_id, created_at \
                 FROM crew_host_audit WHERE host_id = ? ORDER BY seq ASC",
            )
            .bind(&host_id)
            .fetch_all(&pool)
            .await?;
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                out.push(CrewAuditRow {
                    seq: row.try_get("seq")?,
                    host_id: row.try_get("host_id")?,
                    direction: row.try_get("direction")?,
                    method: row.try_get("method")?,
                    payload_digest: row.try_get("payload_digest")?,
                    outcome: row.try_get("outcome")?,
                    correlation_id: row.try_get("correlation_id")?,
                    created_at: row.try_get("created_at")?,
                });
            }
            Ok(out)
        })
    }
}
