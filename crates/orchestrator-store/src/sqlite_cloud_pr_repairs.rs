//! Durable claims on the pull request messages that Cloud First repairs own.

use std::io;

use orchestrator_core::assignment_profile::TaskAssignment;
use orchestrator_core::contract::{ExecutionTarget, TaskContract, TaskKind};
use orchestrator_core::execution_guard::{GUARD_ADMITTED, admission_capacity};
use orchestrator_core::task::{TaskEvent, TaskState};
use serde_json::json;
use sqlx::{Sqlite, SqliteConnection, Transaction};

use crate::sqlite_cloud::{count_cloud_tasks_on, is_valid_sha};
use crate::sqlite_events::append_durable_event;
use crate::sqlite_ops::{
    apply_task_event_with_fields_in, bump_task_version, create_in, validate_task_id,
};
use crate::{SqliteStore, StoreError};

/// The child task and immutable target of one pull request repair attempt.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CloudPrRepair {
    pub task_id: String,
    pub parent_id: String,
    pub message_id: i64,
    /// The bound GitHub `owner/name`, without a host, URL or credentials.
    pub repository: String,
    #[sqlx(try_from = "i64")]
    pub number: u64,
    pub branch: String,
    pub head_sha: String,
    pub base_branch: String,
    /// The base commit the worker may merge to resolve a conflict, pinned at admission.
    pub merge_from_sha: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloudPrRepairDispatch {
    Ready,
    Paused,
    TargetChanged,
}

/// An undelivered pull request watch message available for a cloud repair.
#[derive(Clone, Debug, PartialEq, Eq, sqlx::FromRow)]
pub struct CloudPrRepairMessage {
    pub parent_id: String,
    pub message_id: i64,
    pub text: String,
    /// The head the watch observed when it wrote the message, not the latest PR head.
    pub head_sha: String,
}

macro_rules! unclaimed_repair_messages {
    () => {
        "FROM cloud_pr_repair_parents p JOIN task_messages m ON m.task_id = p.task_id \
         WHERE m.author = 'pull_request' AND m.delivered_session_id IS NULL \
         AND m.pull_request_head_sha IS NOT NULL \
         AND NOT EXISTS (SELECT 1 FROM cloud_pr_repairs r WHERE r.parent_id = p.task_id \
             AND r.message_id = m.id) \
         AND NOT EXISTS (SELECT 1 FROM cloud_pr_repairs r WHERE r.parent_id = p.task_id \
             AND r.outcome IS NULL)"
    };
}

macro_rules! repair_columns {
    () => {
        "task_id, parent_id, message_id, repository, number, branch, head_sha, base_branch, merge_from_sha"
    };
}

const AUDIT_PREFIX: &str = "delivery.cloud_pr_repair_";
const OUTCOMES: &[(&str, &str)] = &[
    ("published", "success"),
    ("unchanged", "not_applicable"),
    ("stale", "rejected"),
    ("failed", "failure"),
    ("cancelled", "rejected"),
    ("unconfirmed", "failure"),
];

pub(crate) fn repair_audit_outcome(kind: &str) -> Option<&'static str> {
    let suffix = kind.strip_prefix(AUDIT_PREFIX)?;
    if suffix == "claimed" {
        return Some("not_applicable");
    }
    OUTCOMES
        .iter()
        .find_map(|&(outcome, activity)| (outcome == suffix).then_some(activity))
}

impl SqliteStore {
    /// Lists eligible watch messages oldest first. Admission must recheck their eligibility.
    pub fn cloud_pr_repair_messages(
        &self,
        after_message_id: i64,
        limit: u32,
    ) -> Result<Vec<CloudPrRepairMessage>, StoreError> {
        self.call_read(move |pool| async move {
            Ok(sqlx::query_as(concat!(
                "SELECT p.task_id AS parent_id, m.id AS message_id, m.text, m.pull_request_head_sha AS head_sha ",
                unclaimed_repair_messages!(),
                " AND m.id > ? ORDER BY m.id LIMIT ?",
            ))
            .bind(after_message_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?)
        })
    }

    /// Claims a still-pending message and admits its explicit cloud child in the same transaction.
    /// A full queue, changed target, revoked authorization or previously claimed message writes nothing.
    pub fn queue_cloud_pr_repair(
        &self,
        repair: &CloudPrRepair,
        contract: &TaskContract,
        assignment: &TaskAssignment,
        queue_limit: usize,
    ) -> Result<bool, StoreError> {
        validate_task_id(&repair.task_id)?;
        validate_task_id(&repair.parent_id)?;
        let Ok(number) = i64::try_from(repair.number) else {
            return Ok(false);
        };
        if repair.task_id != contract.id
            || repair.task_id == repair.parent_id
            || contract.parent_id.as_deref() != Some(repair.parent_id.as_str())
            || contract.kind != TaskKind::Implement
            || contract.execution_target != Some(ExecutionTarget::Cloud)
            || assignment.base_commit.as_deref() != Some(repair.head_sha.as_str())
            || repair
                .merge_from_sha
                .as_deref()
                .is_some_and(|sha| !is_valid_sha(sha))
        {
            return Ok(false);
        }
        let (repair, contract, assignment) = (repair.clone(), contract.clone(), assignment.clone());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let matches: bool = sqlx::query_scalar(concat!(
                "SELECT EXISTS (SELECT 1 ",
                unclaimed_repair_messages!(),
                " AND p.task_id = ? AND m.id = ? AND p.project_id = ? \
                  AND p.repository = ? COLLATE NOCASE AND p.number = ? AND p.branch = ? \
                  AND p.head_sha = ? AND p.base_branch = ? \
                  AND m.pull_request_head_sha = p.head_sha AND p.watched_head_sha = p.head_sha)",
            ))
            .bind(&repair.parent_id)
            .bind(repair.message_id)
            .bind(&contract.project_id)
            .bind(&repair.repository)
            .bind(number)
            .bind(&repair.branch)
            .bind(&repair.head_sha)
            .bind(&repair.base_branch)
            .fetch_one(&mut *transaction)
            .await?;
            if !matches {
                return Ok(false);
            }
            let queued = count_cloud_tasks_on(&mut transaction, TaskState::Queued, queue_limit).await?;
            if admission_capacity(queued, 1, queue_limit).is_err() {
                return Ok(false);
            }
            create_in(&mut transaction, &contract, &assignment, false).await?;
            sqlx::query(concat!(
                "INSERT INTO cloud_pr_repairs (",
                repair_columns!(),
                ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            ))
            .bind(&repair.task_id)
            .bind(&repair.parent_id)
            .bind(repair.message_id)
            .bind(&repair.repository)
            .bind(number)
            .bind(&repair.branch)
            .bind(&repair.head_sha)
            .bind(&repair.base_branch)
            .bind(repair.merge_from_sha.as_deref())
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT INTO workstream_tasks (task_id, workstream_id, objective_id) \
                 SELECT ?, workstream_id, objective_id FROM workstream_tasks WHERE task_id = ?",
            )
            .bind(&repair.task_id)
            .bind(&repair.parent_id)
            .execute(&mut *transaction)
            .await?;
            apply_task_event_with_fields_in(
                &mut transaction,
                &repair.task_id,
                TaskEvent::Admit,
                &[("guard", GUARD_ADMITTED)],
            )
            .await?;
            let cleared = sqlx::query(
                "UPDATE pull_request_watch SET stopped_reason = NULL \
                 WHERE task_id = ? AND watch_state = 'active' AND stopped_reason IS NOT NULL",
            )
            .bind(&repair.parent_id)
            .execute(&mut *transaction)
            .await?;
            if cleared.rows_affected() != 0 {
                bump_task_version(&mut transaction, &repair.parent_id).await?;
            }
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Gets the repair target even after settlement, so the child never reverts to ordinary delivery.
    pub fn cloud_pr_repair(&self, task_id: &str) -> Result<Option<CloudPrRepair>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            Ok(sqlx::query_as(concat!(
                "SELECT ",
                repair_columns!(),
                " FROM cloud_pr_repairs WHERE task_id = ?",
            ))
            .bind(task_id)
            .fetch_optional(&pool)
            .await?)
        })
    }

    /// Lists outstanding claims even if authorization was revoked, for reconciliation after a restart.
    pub fn open_cloud_pr_repairs(
        &self,
        after_task_id: &str,
        limit: u32,
    ) -> Result<Vec<CloudPrRepair>, StoreError> {
        let after_task_id = after_task_id.to_owned();
        self.call_read(move |pool| async move {
            Ok(sqlx::query_as(concat!(
                "SELECT ",
                repair_columns!(),
                " FROM cloud_pr_repairs WHERE outcome IS NULL AND task_id > ? ORDER BY task_id LIMIT ?",
            ))
            .bind(after_task_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?)
        })
    }

    /// Records a final outcome and its audit receipt once, releasing the watch to queue another batch.
    pub fn settle_cloud_pr_repair(&self, task_id: &str, outcome: &str) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let Some(&(outcome, _)) = OUTCOMES.iter().find(|&&(known, _)| known == outcome) else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown cloud PR repair outcome",
            )
            .into());
        };
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let settled = sqlx::query(
                "UPDATE cloud_pr_repairs SET outcome = ? WHERE task_id = ? AND outcome IS NULL",
            )
            .bind(outcome)
            .bind(&task_id)
            .execute(&mut *transaction)
            .await?;
            if settled.rows_affected() != 1 {
                return Ok(false);
            }
            append_repair_event(&mut transaction, &task_id, outcome).await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Rechecks the admitted target and current local authorization.
    pub fn cloud_pr_repair_authorized(&self, repair: &CloudPrRepair) -> Result<bool, StoreError> {
        let repair = repair.clone();
        self.call_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            repair_authorized(&mut connection, &repair).await
        })
    }

    /// Reads the operator switches and the target in one snapshot. A pause is reversible;
    /// a target that no longer authorizes this repair must not be submitted.
    pub fn cloud_pr_repair_dispatch(
        &self,
        repair: &CloudPrRepair,
    ) -> Result<CloudPrRepairDispatch, StoreError> {
        let repair = repair.clone();
        self.call_read(move |pool| async move {
            let mut snapshot = pool.begin().await?;
            let paused: bool = sqlx::query_scalar(
                "SELECT cloud_first = 0 OR autonomous_actions = 0 FROM orchestrator_settings WHERE id = 1",
            )
            .fetch_one(&mut *snapshot)
            .await?;
            let disposition = if paused {
                CloudPrRepairDispatch::Paused
            } else if repair_authorized(&mut snapshot, &repair).await? {
                CloudPrRepairDispatch::Ready
            } else {
                CloudPrRepairDispatch::TargetChanged
            };
            snapshot.commit().await?;
            Ok(disposition)
        })
    }

    /// Records the exact commit a succeeded repair may push once. The write transaction orders the
    /// claim against stop, pause and policy changes. A later revocation does not undo this claim.
    pub fn claim_cloud_pr_repair_publication(
        &self,
        repair: &CloudPrRepair,
        candidate: &str,
    ) -> Result<bool, StoreError> {
        if !is_valid_sha(candidate) || candidate == repair.head_sha {
            return Ok(false);
        }
        let (repair, candidate) = (repair.clone(), candidate.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if !repair_authorized(&mut transaction, &repair).await? {
                return Ok(false);
            }
            let claimed = sqlx::query(
                "UPDATE cloud_pr_repairs SET publication_sha = ? \
                 WHERE task_id = ? AND publication_sha IS NULL \
                 AND EXISTS (SELECT 1 FROM tasks child \
                     JOIN effective_project_defaults d ON d.project_id = child.project_id \
                     JOIN orchestrator_settings s ON s.id = 1 \
                     WHERE child.id = cloud_pr_repairs.task_id AND child.state = '\"Succeeded\"' \
                     AND s.auto_create_pull_requests = 1 \
                     AND (d.base_branch IS NULL OR d.base_branch = cloud_pr_repairs.base_branch))",
            )
            .bind(&candidate)
            .bind(&repair.task_id)
            .execute(&mut *transaction)
            .await?;
            if claimed.rows_affected() != 1 {
                return Ok(false);
            }
            append_repair_event(&mut transaction, &repair.task_id, "claimed").await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Reads the exact candidate of an open publication claim. A claim left by the previous
    /// daemon can be reconciled by reading the live branch but cannot start a second push.
    pub fn cloud_pr_repair_publication_claim(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            Ok(sqlx::query_scalar(
                "SELECT publication_sha FROM cloud_pr_repairs \
                 WHERE task_id = ? AND outcome IS NULL AND publication_sha IS NOT NULL",
            )
            .bind(task_id)
            .fetch_optional(&pool)
            .await?)
        })
    }
}

async fn append_repair_event(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    outcome: &str,
) -> Result<(), StoreError> {
    // A repair can settle without a local claim, for example if GitHub already shows its candidate.
    let binding: (String, String, i64, String, String, Option<String>) = sqlx::query_as(
        "SELECT parent_id, repository, number, branch, head_sha, COALESCE(publication_sha, \
             (SELECT \"commit\" FROM verification_runs WHERE task_id = r.task_id \
              ORDER BY finished_at_ms DESC, id DESC LIMIT 1), \
             (SELECT json_extract(payload, '$.candidate_commit') FROM durable_events \
              WHERE task_id = r.task_id AND kind = 'task.transition' \
              AND json_extract(payload, '$.candidate_commit') IS NOT NULL \
              ORDER BY sequence DESC LIMIT 1)) \
         FROM cloud_pr_repairs r WHERE task_id = ?",
    )
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?;
    let (parent_id, repository, number, branch, head, candidate) = binding;
    let payload = json!({
        "repair_task_id": task_id,
        "repository": repository,
        "pr_number": number,
        "target_ref": format!("refs/heads/{branch}"),
        "base_commit": head,
        "candidate_commit": candidate.filter(|sha| is_valid_sha(sha)),
        "outcome": outcome,
    });
    append_durable_event(
        transaction,
        &parent_id,
        None,
        &format!("{AUDIT_PREFIX}{outcome}"),
        &payload,
    )
    .await
}

async fn repair_authorized(
    connection: &mut SqliteConnection,
    repair: &CloudPrRepair,
) -> Result<bool, StoreError> {
    let Ok(number) = i64::try_from(repair.number) else {
        return Ok(false);
    };
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM cloud_pr_repairs r \
         JOIN cloud_pr_repair_parents p ON p.task_id = r.parent_id \
         JOIN tasks child ON child.id = r.task_id AND child.project_id = p.project_id \
         WHERE r.task_id = ? AND r.parent_id = ? AND r.message_id = ? AND r.repository = ? \
         AND r.number = ? AND r.branch = ? AND r.head_sha = ? AND r.base_branch = ? \
         AND r.merge_from_sha IS ? AND r.outcome IS NULL \
         AND p.repository = r.repository COLLATE NOCASE AND p.number = r.number AND p.branch = r.branch \
         AND p.head_sha = r.head_sha AND p.watched_head_sha = r.head_sha AND p.base_branch = r.base_branch \
         AND child.archived_at IS NULL \
         AND child.state IN ('\"Queued\"', '\"Running\"', '\"Verifying\"', '\"Succeeded\"') \
         AND NOT EXISTS (SELECT 1 FROM task_discards x WHERE x.task_id = child.id) \
         AND NOT EXISTS (SELECT 1 FROM decision_holds h \
             WHERE h.subject_id = child.id AND h.subject_kind = 'question' AND h.state = 'active') \
         AND NOT EXISTS (SELECT 1 FROM workstream_tasks l JOIN workstreams w ON w.id = l.workstream_id \
             LEFT JOIN workstreams ancestor ON ancestor.id = w.parent_id \
             WHERE l.task_id = child.id AND (w.state <> 'active' OR ancestor.state <> 'active')))",
    )
    .bind(&repair.task_id)
    .bind(&repair.parent_id)
    .bind(repair.message_id)
    .bind(&repair.repository)
    .bind(number)
    .bind(&repair.branch)
    .bind(&repair.head_sha)
    .bind(&repair.base_branch)
    .bind(repair.merge_from_sha.as_deref())
    .fetch_one(connection)
    .await?)
}
