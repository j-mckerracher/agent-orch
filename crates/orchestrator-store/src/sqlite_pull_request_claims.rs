//! The pull requests a worker reports it opened (DPES-1108, migration 0108).
//!
//! A `pr-opened` status line writes one `claimed` row per URL, under the attempt that reported
//! it. The daemon checks each claim against the forge before it adopts the pull request, and a
//! claim that fails the check is `refused` with a reason. The rows hold the URL and the head
//! branch as the worker wrote them, and nothing else from the remote.
//!
//! A claim is checked and adopted only while its task waits for its pull request. The adoption
//! repeats that test inside its transaction, so a task that started waiting for a question in
//! the meantime adopts nothing.

use orchestrator_core::task::{AttemptState, TaskEvent, TaskState};
use orchestrator_core::worker_status::PullRequestReport;
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, Transaction};

use crate::sqlite_ops::{apply_task_event_in, bump_task_version, encode, validate_task_id};
use crate::sqlite_pull_requests::{
    PULL_REQUEST_COLUMNS, PullRequestChange, PullRequestRow, pull_request_from_row,
};
use crate::sqlite_worker_status::{
    MessageAuthor, WaitError, check_message_text, insert_message, message_queued,
    set_attempt_state, waiting_attempt,
};
use crate::{PullRequestSeen, SqliteStore, StoreError};

/// The wait a task is parked for, as its event journal records it: the last wait is the pull
/// request one. A `FollowUpQueued` ends any earlier pull request wait. The fragment reads the `c`
/// alias of `pull_request_claims`.
const WAITING_ON_PULL_REQUEST: &str = "(SELECT e.kind FROM events e WHERE e.task_id = c.task_id \
     AND e.kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued', 'ExecutionParked') \
     ORDER BY e.seq DESC LIMIT 1) = 'WorkerAwaitingPullRequest'";
/// A pull request a worker reported, as the claim holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestClaim {
    pub task_id: String,
    pub attempt_id: String,
    pub url: String,
    pub head_branch: String,
    pub created_ms: i64,
}

impl SqliteStore {
    /// Records the pull requests one run reported, as `claimed` claims of `attempt_id`. A URL the
    /// attempt already claimed keeps its row, so a repeated line changes nothing, except that a
    /// refused claim is checked again: its worker reported it after a fix. Time is passed in by the
    /// caller.
    pub fn record_pull_request_claims(
        &self,
        task_id: &str,
        attempt_id: &str,
        reports: &[PullRequestReport],
        now_ms: i64,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, attempt_id) = (task_id.to_owned(), attempt_id.to_owned());
        let reports = reports.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for report in &reports {
                sqlx::query(
                    "INSERT INTO pull_request_claims \
                     (task_id, attempt_id, url, head_branch, state, created_ms) \
                     VALUES (?, ?, ?, ?, 'claimed', ?) \
                     ON CONFLICT (attempt_id, url) DO UPDATE SET \
                       state = 'claimed', \
                       reason = NULL, \
                       head_branch = excluded.head_branch, \
                       created_ms = excluded.created_ms \
                     WHERE pull_request_claims.state = 'refused'",
                )
                .bind(&task_id)
                .bind(&attempt_id)
                .bind(&report.url)
                .bind(&report.head_branch)
                .bind(now_ms)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Whether the attempt reported a pull request, whatever became of it. A clean exit of such
    /// an attempt waits for the pull request and never becomes a candidate.
    pub fn attempt_reported_pull_request(&self, attempt_id: &str) -> Result<bool, StoreError> {
        let attempt_id = attempt_id.to_owned();
        self.call(move |pool| async move {
            let reported: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pull_request_claims WHERE attempt_id = ?)",
            )
            .bind(&attempt_id)
            .fetch_one(&pool)
            .await?;
            Ok(reported)
        })
    }

    /// The claims to check now: `claimed`, of a task that waits for its pull request in the attempt
    /// that reported it. Oldest first, at most `limit`.
    pub fn claims_to_check(&self, limit: i64) -> Result<Vec<PullRequestClaim>, StoreError> {
        self.claims_to_check_after(0, "", limit)
    }

    /// Paginated `claims_to_check` starting strictly after `(after_created_ms, after_url)`, so
    /// callers can scan past claims whose retry deadline has not passed or that are held at a cap.
    pub fn claims_to_check_after(
        &self,
        after_created_ms: i64,
        after_url: &str,
        limit: i64,
    ) -> Result<Vec<PullRequestClaim>, StoreError> {
        let waiting = encode(&TaskState::Waiting)?;
        let waiting_attempt = encode(&AttemptState::Waiting)?;
        let after_url = after_url.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `WAITING_ON_PULL_REQUEST` is a fixed fragment; every value is bound.
                "SELECT c.task_id, c.attempt_id, c.url, c.head_branch, c.created_ms \
                 FROM pull_request_claims c \
                 JOIN tasks t ON t.id = c.task_id \
                 JOIN attempts a ON a.task_id = c.task_id AND a.id = c.attempt_id \
                 WHERE c.state = 'claimed' AND t.state = ? AND a.state = ? \
                   AND {WAITING_ON_PULL_REQUEST} \
                   AND (c.created_ms > ? OR (c.created_ms = ? AND c.url > ?)) \
                 ORDER BY c.created_ms, c.url LIMIT ?"
            )))
            .bind(&waiting)
            .bind(&waiting_attempt)
            .bind(after_created_ms)
            .bind(after_created_ms)
            .bind(&after_url)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(claim_from_row).collect()
        })
    }

    /// Marks a claim `refused`, with the reason the worker was told, and counts the resume that
    /// telling it caused toward the watch's caps. Returns whether the claim was still `claimed`.
    pub fn refuse_pull_request_claim(
        &self,
        attempt_id: &str,
        url: &str,
        reason: &str,
    ) -> Result<bool, StoreError> {
        self.refuse_pull_request_claim_inner(attempt_id, url, reason, None)
    }

    /// Atomically queues the refusal message for the waiting worker, marks the claim `refused`,
    /// and increments `resumes_total` in one store transaction. Returns whether the claim was
    /// still `claimed` and the message was queued.
    pub fn refuse_pull_request_claim_with_message(
        &self,
        attempt_id: &str,
        url: &str,
        reason: &str,
        message_key: &str,
        message_text: &str,
    ) -> Result<bool, StoreError> {
        check_message_text(MessageAuthor::Orchestrator, message_text)?;
        if !(1..=160).contains(&message_key.len()) {
            return Err(WaitError::BadLine.into());
        }
        self.refuse_pull_request_claim_inner(
            attempt_id,
            url,
            reason,
            Some((message_key.to_owned(), message_text.to_owned())),
        )
    }

    fn refuse_pull_request_claim_inner(
        &self,
        attempt_id: &str,
        url: &str,
        reason: &str,
        message: Option<(String, String)>,
    ) -> Result<bool, StoreError> {
        let (attempt_id, url, reason) = (attempt_id.to_owned(), url.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let task_id: Option<String> = sqlx::query_scalar(
                "SELECT task_id FROM pull_request_claims \
                 WHERE attempt_id = ? AND url = ? AND state = 'claimed'",
            )
            .bind(&attempt_id)
            .bind(&url)
            .fetch_optional(&mut *transaction)
            .await?;
            let Some(task_id) = task_id else {
                transaction.commit().await?;
                return Ok(false);
            };
            if let Some((message_key, message_text)) = message {
                if !message_queued(&mut transaction, &message_key).await? {
                    let Some(wait_attempt) = waiting_attempt(&mut transaction, &task_id).await? else {
                        return Err(WaitError::NotWaiting.into());
                    };
                    let asked: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
                         AND state = 'active' AND subject_id = ?)",
                    )
                    .bind(&task_id)
                    .fetch_one(&mut *transaction)
                    .await?;
                    if asked {
                        return Err(WaitError::QuestionOpen.into());
                    }
                    insert_message(
                        &mut transaction,
                        &task_id,
                        Some(&wait_attempt),
                        &message_key,
                        &message_text,
                        MessageAuthor::Orchestrator,
                        None,
                    )
                    .await?;
                    bump_task_version(&mut transaction, &task_id).await?;
                }
            }
            sqlx::query(
                "UPDATE pull_request_claims SET state = 'refused', reason = ? \
                 WHERE attempt_id = ? AND url = ? AND state = 'claimed'",
            )
            .bind(&reason)
            .bind(&attempt_id)
            .bind(&url)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "INSERT INTO pull_request_watch (task_id, attempt_id, resumes_total) \
                 VALUES (?, ?, 1) ON CONFLICT (task_id) DO UPDATE SET \
                 attempt_id = excluded.attempt_id, resumes_total = resumes_total + 1",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Adopts the pull request a claim names, for its task, in one transaction. Nothing is written
    /// unless the claim is still `claimed` and its task still waits for its pull request; then the
    /// result is `None`. A closed row of the task is replaced, since a retried task may adopt a new
    /// pull request. A merged row is final, so it blocks the adoption. The observed pull request is
    /// stored with `adopted` set, and the claim moves to `adopted`.
    pub fn adopt_pull_request_claim(
        &self,
        claim: &PullRequestClaim,
        seen: &PullRequestSeen,
        now_ms: i64,
    ) -> Result<Option<PullRequestChange>, StoreError> {
        let seen = SqliteStore::validated_observation(seen, now_ms)?;
        let claim = claim.clone();
        let waiting = encode(&TaskState::Waiting)?;
        let waiting_attempt = encode(&AttemptState::Waiting)?;
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let waits: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                // Safe assert: `WAITING_ON_PULL_REQUEST` is a fixed fragment; every value is bound.
                "SELECT 1 FROM pull_request_claims c JOIN tasks t ON t.id = c.task_id \
                 JOIN attempts a ON a.task_id = c.task_id AND a.id = c.attempt_id \
                 WHERE c.task_id = ? AND c.attempt_id = ? AND c.url = ? AND c.state = 'claimed' \
                   AND t.state = ? AND a.state = ? AND {WAITING_ON_PULL_REQUEST}"
            )))
            .bind(&claim.task_id)
            .bind(&claim.attempt_id)
            .bind(&claim.url)
            .bind(&waiting)
            .bind(&waiting_attempt)
            .fetch_optional(&mut *transaction)
            .await?;
            if waits.is_none() {
                return Ok(None);
            }
            let stored: Option<String> =
                sqlx::query_scalar("SELECT state FROM pull_requests WHERE task_id = ?")
                    .bind(&seen.task_id)
                    .fetch_optional(&mut *transaction)
                    .await?;
            match stored.as_deref() {
                Some("merged") => return Ok(None),
                Some("closed") => {
                    sqlx::query(
                        "INSERT OR IGNORE INTO pull_request_outcome_history \
                         (project_id, number, state, merged_at, closed_at, base_branch) \
                         SELECT project_id, number, state, merged_at, closed_at, base_branch \
                         FROM pull_requests WHERE task_id = ?",
                    )
                    .bind(&seen.task_id)
                    .execute(&mut *transaction)
                    .await?;
                    sqlx::query("DELETE FROM pull_request_feedback WHERE task_id = ?")
                        .bind(&seen.task_id)
                        .execute(&mut *transaction)
                        .await?;
                    sqlx::query("DELETE FROM pull_requests WHERE task_id = ?")
                        .bind(&seen.task_id)
                        .execute(&mut *transaction)
                        .await?;
                    sqlx::query("DELETE FROM pull_request_handled_items WHERE task_id = ?")
                        .bind(&seen.task_id)
                        .execute(&mut *transaction)
                        .await?;
                    // Preserve only refusals belonging to the replacement attempt; clear old PR
                    // counters, check streaks, reported-head markers, and stop state.
                    let replacement_refusals: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM pull_request_claims \
                         WHERE task_id = ? AND attempt_id = ? AND state = 'refused'",
                    )
                    .bind(&seen.task_id)
                    .bind(&claim.attempt_id)
                    .fetch_one(&mut *transaction)
                    .await?;
                    sqlx::query("DELETE FROM pull_request_watch WHERE task_id = ?")
                        .bind(&seen.task_id)
                        .execute(&mut *transaction)
                        .await?;
                    if replacement_refusals > 0 {
                        sqlx::query(
                            "INSERT INTO pull_request_watch (task_id, attempt_id, resumes_total) \
                             VALUES (?, ?, ?)",
                        )
                        .bind(&seen.task_id)
                        .bind(&claim.attempt_id)
                        .bind(replacement_refusals)
                        .execute(&mut *transaction)
                        .await?;
                    }
                }
                _ => {}
            }
            let change = SqliteStore::observe_in(&mut transaction, &seen, now_ms).await?;
            sqlx::query(
                "UPDATE pull_requests SET adopted = 1 WHERE task_id = ? AND state = 'open'",
            )
            .bind(&seen.task_id)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "UPDATE pull_request_claims SET state = 'adopted' \
                 WHERE attempt_id = ? AND url = ? AND state = 'claimed'",
            )
            .bind(&claim.attempt_id)
            .bind(&claim.url)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(Some(change))
        })
    }
}

fn claim_from_row(row: &SqliteRow) -> Result<PullRequestClaim, StoreError> {
    Ok(PullRequestClaim {
        task_id: row.try_get("task_id")?,
        attempt_id: row.try_get("attempt_id")?,
        url: row.try_get("url")?,
        head_branch: row.try_get("head_branch")?,
        created_ms: row.try_get("created_ms")?,
    })
}

/// Whether the task's last journaled wait is the pull request one.
pub(crate) async fn waits_for_pull_request(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<bool, StoreError> {
    let last: Option<String> = sqlx::query_scalar(
        "SELECT kind FROM events WHERE task_id = ? \
         AND kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued', 'ExecutionParked') \
         ORDER BY seq DESC LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(last.as_deref() == Some("WorkerAwaitingPullRequest"))
}

impl SqliteStore {
    /// Ends the wait of a task that waits for its pull request in success, in one transaction: the
    /// waiting attempt and the task go to `Succeeded`. `Ok(false)` when the task does not wait for its
    /// pull request, and nothing is written.
    pub fn merge_pull_request_wait(&self, task_id: &str) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if !waits_for_pull_request(&mut transaction, &task_id).await? {
                return Ok(false);
            }
            let Some(attempt_id) = waiting_attempt(&mut transaction, &task_id).await? else {
                return Ok(false);
            };
            set_attempt_state(
                &mut transaction,
                &task_id,
                &attempt_id,
                AttemptState::Succeeded,
            )
            .await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::PullRequestMerged).await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Ends the wait of a task that waits for its pull request in failure, with `reason`, without
    /// raising a recovery question. `Ok(false)` when the task does not wait for its pull request.
    pub fn fail_pull_request_wait(&self, task_id: &str, reason: &str) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if !waits_for_pull_request(&mut transaction, &task_id).await? {
                return Ok(false);
            }
            let Some(attempt_id) = waiting_attempt(&mut transaction, &task_id).await? else {
                return Ok(false);
            };
            orchestrator_core::task::attempt_transition(
                AttemptState::Waiting,
                AttemptState::Failed,
            )?;
            sqlx::query(
                "UPDATE attempts SET state = ?, failure_reason = ? WHERE task_id = ? AND id = ?",
            )
            .bind(encode(&AttemptState::Failed)?)
            .bind(&reason)
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?;
            crate::sqlite_ops::bump_task_version(&mut transaction, &task_id).await?;
            let payload = serde_json::json!({
                "attempt_id": &attempt_id,
                "state": AttemptState::Failed,
                "failure_reason_available": true,
            });
            crate::sqlite_events::append_durable_event(
                &mut transaction,
                &task_id,
                None,
                "attempt.state_changed",
                &payload,
            )
            .await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::ExecutionFailed).await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Ends the wait of a task that waits for its pull request in failure, with `reason`, and
    /// raises its recovery question in the same transaction so a crash or error can never leave
    /// a closed PR task failed without its question. `Ok(false)` when the task does not wait for
    /// its pull request.
    pub fn close_pull_request_wait(
        &self,
        task_id: &str,
        reason: &str,
        question_id: &str,
        question: &str,
        options: &[orchestrator_core::question::QuestionOption],
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        orchestrator_core::question::check_question_detailed(
            question,
            options,
            None,
            Some("pr-closed"),
        )
        .map_err(|_| crate::QuestionError::BadQuestion)?;
        let options_json = serde_json::to_string(options).map_err(|_| {
            crate::sqlite_conversations::corrupt("question options do not serialize".to_owned())
        })?;
        let (task_id, reason, question_id, question) = (
            task_id.to_owned(),
            reason.to_owned(),
            question_id.to_owned(),
            question.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if !waits_for_pull_request(&mut transaction, &task_id).await? {
                return Ok(false);
            }
            let Some(attempt_id) = waiting_attempt(&mut transaction, &task_id).await? else {
                return Ok(false);
            };
            orchestrator_core::task::attempt_transition(
                AttemptState::Waiting,
                AttemptState::Failed,
            )?;
            sqlx::query(
                "UPDATE attempts SET state = ?, failure_reason = ? WHERE task_id = ? AND id = ?",
            )
            .bind(encode(&AttemptState::Failed)?)
            .bind(&reason)
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?;
            crate::sqlite_ops::bump_task_version(&mut transaction, &task_id).await?;
            let payload = serde_json::json!({
                "attempt_id": &attempt_id,
                "state": AttemptState::Failed,
                "failure_reason_available": true,
            });
            crate::sqlite_events::append_durable_event(
                &mut transaction,
                &task_id,
                None,
                "attempt.state_changed",
                &payload,
            )
            .await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::ExecutionFailed).await?;
            sqlx::query(
                "INSERT OR IGNORE INTO decision_holds \
                 (id, subject_kind, subject_id, set_by, question, options_json, question_key, \
                  question_scope, question_turn_id, recommended_option) \
                 VALUES (?, 'question', ?, 'orchestrator', ?, ?, 'pr-closed', NULL, NULL, NULL)",
            )
            .bind(&question_id)
            .bind(&task_id)
            .bind(&question)
            .bind(&options_json)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Adopted pull requests that ended while their task waited for something else: the outcome was
    /// read during a question, and the task still waits for its pull request. Oldest first, at most
    /// `limit`.
    pub fn pull_requests_awaiting_outcome(
        &self,
        limit: i64,
    ) -> Result<Vec<PullRequestRow>, StoreError> {
        let waiting = encode(&TaskState::Waiting)?;
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `PULL_REQUEST_COLUMNS` is a fixed list of column names; every value is bound.
                "SELECT {PULL_REQUEST_COLUMNS} FROM pull_requests p \
                 WHERE p.adopted = 1 AND p.state <> 'open' \
                   AND (SELECT t.state FROM tasks t WHERE t.id = p.task_id) = ? \
                  AND (SELECT e.kind FROM events e WHERE e.task_id = p.task_id \
                       AND e.kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued', 'ExecutionParked') \
                       ORDER BY e.seq DESC LIMIT 1) = 'WorkerAwaitingPullRequest' \
                ORDER BY p.changed_ms LIMIT ?"
            )))
            .bind(&waiting)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(pull_request_from_row).collect()
        })
    }
}
