//! The watch of a worker's pull request (DPES-1108, migrations 0109 and 0110).
//!
//! While a task waits for the pull request its worker opened, MCAO reads that pull request and
//! queues one message for the worker when CI failed on its head, a reviewer wrote something new, or
//! the head conflicts with its base. The store keeps what the watch has settled: the item keys it
//! queued or saw the worker write, and the heads whose failure or conflict it already reported. It
//! also keeps the counts that cap the resumes (migration 0111). A pass writes all of that in one
//! transaction, so a message and the items it reports land together or not at all.

use std::collections::{BTreeMap, BTreeSet};

use orchestrator_core::question::check_pull_request_text;
use orchestrator_core::task::{SessionState, TaskState};
use sqlx::{Row, Sqlite, Transaction};

use crate::sqlite_conversations::corrupt;
use crate::sqlite_events::append_durable_event;
use crate::sqlite_ops::{bump_task_version, encode, validate_task_id};
use crate::sqlite_pull_request_claims::waits_for_pull_request;
use crate::sqlite_pull_requests::{PULL_REQUEST_COLUMNS, PullRequestRow, pull_request_from_row};
use crate::sqlite_worker_status::{
    MessageAuthor, WaitError, insert_message, message_queued, waiting_attempt,
};
use crate::{SqliteStore, StoreError};

/// Longest message key, in characters. The store's `message_key` column bounds it.
const MAX_MESSAGE_KEY_CHARS: usize = 160;

/// What the watch remembers of one task's pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestWatch {
    /// The attempt the watch last wrote, which is the one that waits.
    pub attempt_id: String,
    /// The head the watch last read.
    pub last_head_sha: Option<String>,
    /// The head whose failed checks a message already reported.
    pub ci_reported_sha: Option<String>,
    /// The head whose conflict a message already reported.
    pub conflict_reported_sha: Option<String>,
    /// Resumes the watch caused: messages it queued, and refused claims it reported.
    pub resumes_total: u32,
    /// For each check, the resumes in a row in which it was failing. A check that passes on a
    /// later head starts over.
    pub check_streaks: BTreeMap<String, u32>,
    /// Why the watch stopped queueing resumes, or why an active cloud repair admission waits.
    pub stopped_reason: Option<String>,
    /// Where the watch stands. It is independent of the task's state and of `pull_requests.adopted`.
    pub watch_state: WatchState,
    /// When the watch state last changed, in Unix milliseconds. Zero when no change was recorded.
    pub updated_ms: i64,
}

/// Where the watch of one pull request stands. A watch that is not `Active` queues no resume: a
/// `Capped` one waits for the user's answer to its cap question, a `Stopped` one was stopped by the
/// user, and an `Ended` one follows a pull request that merged or closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WatchState {
    Active,
    Capped,
    Stopped,
    Ended,
}

impl WatchState {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "capped" => Some(Self::Capped),
            "stopped" => Some(Self::Stopped),
            "ended" => Some(Self::Ended),
            _ => None,
        }
    }

    /// The wire word the orchestrator and the app read.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Capped => "capped",
            Self::Stopped => "stopped",
            Self::Ended => "ended",
        }
    }
}

/// A span in which an agent session ran, as RFC 3339 UTC text, padded by two minutes at each end
/// for clock skew between this machine and the forge. Both ends have the forge's own format, so
/// they compare as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionWindow {
    pub starts_at: String,
    pub ends_at: String,
}

/// One message the watch queues for a waiting worker, with what it settles once queued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestMessage {
    /// `pr:<task>:<head>:<digest>`. The same events under the same head queue at most once.
    pub key: String,
    pub text: String,
    /// The item keys the message reports. They are handled once the message is queued.
    pub items: BTreeSet<String>,
    /// The head whose failed checks the message reports, when it reports them.
    pub ci_sha: Option<String>,
    /// The head whose conflict the message reports, when it reports one.
    pub conflict_sha: Option<String>,
    /// The checks the message reports as failing. Queuing the message counts one more resume in
    /// each one's streak.
    pub failing_checks: BTreeSet<String>,
}

impl SqliteStore {
    /// The watch set: open pull requests the worker opened whose task waits for them, oldest change
    /// first, at most `limit`.
    pub fn pull_requests_awaiting_events(
        &self,
        limit: i64,
    ) -> Result<Vec<PullRequestRow>, StoreError> {
        self.pull_requests_awaiting_events_after(0, "", limit)
    }

    /// Paginated watch set, starting strictly after `(after_changed_ms, after_task_id)`. It holds the
    /// open pull requests whose watch is neither stopped nor ended, and whose task either succeeded or
    /// waits on the pull request its worker opened. A waiting task counts only while its latest wait is
    /// that pull request, so a task blocked on a question or a blocker is left out. Archived tasks and
    /// projects, and discarded tasks, are left out. A capped watch stays, so its cap question is raised
    /// again when it closes unanswered.
    pub fn pull_requests_awaiting_events_after(
        &self,
        after_changed_ms: i64,
        after_task_id: &str,
        limit: i64,
    ) -> Result<Vec<PullRequestRow>, StoreError> {
        let (succeeded, waiting) = (encode(&TaskState::Succeeded)?, encode(&TaskState::Waiting)?);
        let after_task_id = after_task_id.to_owned();
        self.call(move |pool| async move {
            let qualified_columns = PULL_REQUEST_COLUMNS
                .split(',')
                .map(|column| format!("p.{}", column.trim()))
                .collect::<Vec<_>>()
                .join(", ");
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `PULL_REQUEST_COLUMNS` is a fixed list of column names; every value is bound.
                "SELECT {qualified_columns} FROM pull_requests p \
                 JOIN tasks t ON t.id = p.task_id \
                 LEFT JOIN pull_request_watch w ON w.task_id = p.task_id \
                 WHERE p.state = 'open' \
                   AND t.archived_at IS NULL \
                   AND t.id NOT IN (SELECT task_id FROM task_discards) \
                   AND NOT EXISTS (SELECT 1 FROM projects pr WHERE pr.id = p.project_id AND pr.archived_at IS NOT NULL) \
                   AND COALESCE(w.watch_state, 'active') NOT IN ('stopped', 'ended') \
                   AND (t.state = ? \
                        OR (t.state = ? AND p.adopted = 1 \
                            AND (SELECT e.kind FROM events e WHERE e.task_id = p.task_id \
                                 AND e.kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued', 'ExecutionParked') \
                                 ORDER BY e.seq DESC LIMIT 1) = 'WorkerAwaitingPullRequest')) \
                   AND (p.changed_ms > ? OR (p.changed_ms = ? AND p.task_id > ?)) \
                 ORDER BY p.changed_ms, p.task_id LIMIT ?"
            )))
            .bind(&succeeded)
            .bind(&waiting)
            .bind(after_changed_ms)
            .bind(after_changed_ms)
            .bind(&after_task_id)
            .bind(limit)
            .fetch_all(&pool)
            .await?;
            rows.iter().map(pull_request_from_row).collect()
        })
    }

    /// What the watch remembers of `task_id`, or `None` before its first pass wrote it.
    pub fn pull_request_watch(
        &self,
        task_id: &str,
    ) -> Result<Option<PullRequestWatch>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row = sqlx::query(
                "SELECT attempt_id, last_head_sha, ci_reported_sha, conflict_reported_sha, \
                        resumes_total, check_streaks_json, stopped_reason, watch_state, updated_ms \
                 FROM pull_request_watch WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            row.map(|row| -> Result<PullRequestWatch, StoreError> {
                let resumes_total: i64 = row.try_get("resumes_total")?;
                let streaks: String = row.try_get("check_streaks_json")?;
                let state: String = row.try_get("watch_state")?;
                Ok(PullRequestWatch {
                    attempt_id: row.try_get("attempt_id")?,
                    last_head_sha: row.try_get("last_head_sha")?,
                    ci_reported_sha: row.try_get("ci_reported_sha")?,
                    conflict_reported_sha: row.try_get("conflict_reported_sha")?,
                    resumes_total: u32::try_from(resumes_total).unwrap_or(u32::MAX),
                    check_streaks: parse_streaks(&streaks)?,
                    stopped_reason: row.try_get("stopped_reason")?,
                    watch_state: WatchState::parse(&state)
                        .ok_or_else(|| corrupt("the watch state is not known".to_owned()))?,
                    updated_ms: row.try_get("updated_ms")?,
                })
            })
            .transpose()
        })
    }

    /// The windows in which each agent session of `task_id` ran and has exited: from its creation
    /// to its exit, padded by two minutes on each side. A session still running has no window.
    pub fn worker_session_windows(&self, task_id: &str) -> Result<Vec<SessionWindow>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT strftime('%Y-%m-%dT%H:%M:%SZ', s.created_at, '-2 minutes') AS starts_at, \
                        strftime('%Y-%m-%dT%H:%M:%SZ', e.created_at, '+2 minutes') AS ends_at \
                 FROM durable_events s \
                 JOIN durable_events e ON e.task_id = s.task_id AND e.session_id = s.session_id \
                  AND e.kind = 'session.state_changed' \
                  AND json_extract(e.payload, '$.state') IN ('Exited', 'Aborted') \
                 WHERE s.task_id = ? AND s.kind = 'session.created' \
                 ORDER BY s.sequence",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    Ok(SessionWindow {
                        starts_at: row.try_get("starts_at")?,
                        ends_at: row.try_get("ends_at")?,
                    })
                })
                .collect()
        })
    }

    /// Every item key the watch has settled for `task_id`.
    pub fn handled_item_keys(&self, task_id: &str) -> Result<BTreeSet<String>, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let keys: Vec<String> = sqlx::query_scalar(
                "SELECT item_key FROM pull_request_handled_items WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            Ok(keys.into_iter().collect())
        })
    }

    /// Records one watch pass, in one transaction: the head it read, the items the worker wrote
    /// itself, the checks that passed on that head, and, when `message` is given, the message and the
    /// items it reports. A message is queued only while the task waits for its pull request, or has
    /// finished with it (DPES-1295), with no open question and no undelivered pull request message.
    /// Returns whether the message was queued; the caller then wakes the scheduler. A pass for any
    /// other task records nothing.
    pub fn record_pull_request_pass(
        &self,
        task_id: &str,
        head_sha: &str,
        absorbed: &BTreeSet<String>,
        passed_checks: &BTreeSet<String>,
        message: Option<&PullRequestMessage>,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        if let Some(message) = message {
            check_pull_request_text(&message.text).map_err(|_| WaitError::BadLine)?;
            if !(1..=MAX_MESSAGE_KEY_CHARS).contains(&message.key.len()) {
                return Err(WaitError::BadLine.into());
            }
        }
        let (task_id, head_sha) = (task_id.to_owned(), head_sha.to_owned());
        let absorbed = absorbed.clone();
        let passed_checks = passed_checks.clone();
        let message = message.cloned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(attempt_id) = awaiting_attempt(&mut transaction, &task_id).await? else {
                transaction.commit().await?;
                return Ok(false);
            };
            upsert_watch(&mut transaction, &task_id, &attempt_id, &head_sha).await?;
            for key in &absorbed {
                mark_handled(&mut transaction, &task_id, key).await?;
            }
            let queued = match &message {
                Some(message) => may_queue(&mut transaction, &task_id, &message.key).await?,
                None => false,
            };
            let failing = message
                .as_ref()
                .filter(|_| queued)
                .map(|message| message.failing_checks.clone())
                .unwrap_or_default();
            settle_streaks(&mut transaction, &task_id, &passed_checks, &failing).await?;
            let Some(message) = message.filter(|_| queued) else {
                transaction.commit().await?;
                return Ok(false);
            };
            insert_message(
                &mut transaction,
                &task_id,
                Some(&attempt_id),
                &message.key,
                &message.text,
                MessageAuthor::PullRequest,
                Some(&head_sha),
            )
            .await?;
            for key in &message.items {
                mark_handled(&mut transaction, &task_id, key).await?;
            }
            sqlx::query(
                "UPDATE pull_request_watch SET ci_reported_sha = COALESCE(?, ci_reported_sha), \
                 conflict_reported_sha = COALESCE(?, conflict_reported_sha), \
                 resumes_total = resumes_total + 1 WHERE task_id = ?",
            )
            .bind(message.ci_sha.as_deref())
            .bind(message.conflict_sha.as_deref())
            .bind(&task_id)
            .execute(&mut *transaction)
            .await?;
            bump_task_version(&mut transaction, &task_id).await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Starts the resume caps over: the resume count and the check streaks go to zero. A capped watch
    /// becomes active again and its stop reason clears. The user's Keep going answer calls it. A stopped
    /// or ended watch keeps its state.
    pub fn reset_pull_request_caps(&self, task_id: &str, now_ms: i64) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE pull_request_watch SET resumes_total = 0, check_streaks_json = '{}', \
                 watch_state = CASE WHEN watch_state = 'capped' THEN 'active' ELSE watch_state END, \
                 stopped_reason = CASE WHEN watch_state = 'capped' THEN NULL ELSE stopped_reason END, \
                 updated_ms = CASE WHEN watch_state = 'capped' THEN ? ELSE updated_ms END \
                 WHERE task_id = ?",
            )
            .bind(now_ms)
            .bind(&task_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Records the cap that stopped the watch from queueing resumes, for the question that asks the
    /// user. The reason is a short stable word, such as `per_check_cap`. Returns `false`, and writes
    /// nothing, when the task no longer waits for its pull request, its watch is stopped or ended,
    /// or a Cloud First watch has an earlier batch or an open question.
    pub fn stop_pull_request_watch(
        &self,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(attempt_id) = awaiting_attempt(&mut transaction, &task_id).await? else {
                transaction.commit().await?;
                return Ok(false);
            };
            if sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM cloud_pr_repairs r \
                     WHERE r.parent_id = ? AND r.outcome IS NULL) \
                 OR EXISTS (SELECT 1 FROM cloud_first_delivered_pull_requests p \
                     WHERE p.task_id = ? AND ( \
                        EXISTS (SELECT 1 FROM task_messages m WHERE m.task_id = p.task_id \
                            AND m.author = 'pull_request' AND m.delivered_session_id IS NULL \
                            AND NOT EXISTS (SELECT 1 FROM cloud_pr_repairs r \
                                WHERE r.parent_id = p.task_id AND r.message_id = m.id)) \
                        OR EXISTS (SELECT 1 FROM decision_holds h WHERE h.subject_id = p.task_id \
                            AND h.subject_kind = 'question' AND h.state = 'active')))",
            )
            .bind(&task_id)
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?
            {
                return Ok(false);
            }
            let written = sqlx::query(
                "INSERT INTO pull_request_watch (task_id, attempt_id, stopped_reason, watch_state, updated_ms) \
                 VALUES (?, ?, ?, 'capped', ?) \
                 ON CONFLICT (task_id) DO UPDATE SET stopped_reason = excluded.stopped_reason, \
                 watch_state = 'capped', updated_ms = excluded.updated_ms \
                 WHERE pull_request_watch.watch_state IN ('active', 'capped')",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .bind(&reason)
            .bind(now_ms)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            transaction.commit().await?;
            Ok(written > 0)
        })
    }

    /// Stops the watch of the task's open pull request at the user's request. The task keeps its state,
    /// so nothing fails or cancels it. Returns `false`, and writes nothing, when the task has no open
    /// pull request or no attempt, or its watch is already stopped or ended. An ended watch never reopens.
    pub fn stop_pull_request_watch_by_user(
        &self,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        self.stop_open_pull_request_watch(task_id, reason, now_ms)
    }

    /// Shows why a Cloud First watch is waiting without blocking later repair admission.
    pub fn set_cloud_pr_repair_admission_hold(
        &self,
        task_id: &str,
        reason: Option<&str>,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.map(str::to_owned));
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let changed = sqlx::query(
                "UPDATE pull_request_watch SET stopped_reason = ? \
                 WHERE task_id = ? AND watch_state = 'active' AND stopped_reason IS NOT ?",
            )
            .bind(reason.as_deref())
            .bind(&task_id)
            .bind(reason.as_deref())
            .execute(&mut *transaction)
            .await?;
            if changed.rows_affected() != 0 {
                bump_task_version(&mut transaction, &task_id).await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Stops the watch of the task's open pull request because the daemon cannot prepare its babysit (DPES-1295).
    /// The task keeps its state, and the scheduler plans no babysit for the watch until it is restarted.
    pub fn stop_pull_request_watch_on_failure(
        &self,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        self.stop_open_pull_request_watch(task_id, reason, now_ms)
    }

    fn stop_open_pull_request_watch(
        &self,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let number: Option<i64> = sqlx::query_scalar(
                "SELECT number FROM pull_requests WHERE task_id = ? AND state = 'open'",
            )
            .bind(&task_id)
            .fetch_optional(&mut *transaction)
            .await?;
            let attempt_id = match number {
                Some(_) => latest_attempt_id(&mut transaction, &task_id).await?,
                None => None,
            };
            let (Some(number), Some(attempt_id)) = (number, attempt_id) else {
                transaction.commit().await?;
                return Ok(false);
            };
            let written = sqlx::query(
                "INSERT INTO pull_request_watch (task_id, attempt_id, stopped_reason, watch_state, updated_ms) \
                 VALUES (?, ?, ?, 'stopped', ?) \
                 ON CONFLICT (task_id) DO UPDATE SET attempt_id = excluded.attempt_id, \
                 stopped_reason = excluded.stopped_reason, watch_state = 'stopped', \
                 updated_ms = excluded.updated_ms \
                 WHERE pull_request_watch.watch_state IN ('active', 'capped')",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .bind(&reason)
            .bind(now_ms)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if written > 0 {
                append_durable_event(
                    &mut transaction,
                    &task_id,
                    None,
                    "pr.watch_stopped",
                    &serde_json::json!({"task_id": task_id, "pr_number": number, "reason": reason}),
                )
                .await?;
            }
            transaction.commit().await?;
            Ok(written > 0)
        })
    }

    /// Ends the watch of the task's pull request, which merged or closed. `reason` is `merged` or
    /// `closed`. Returns `false`, and writes nothing, when the task has no attempt or its watch has
    /// already ended.
    pub fn end_pull_request_watch(
        &self,
        task_id: &str,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(attempt_id) = latest_attempt_id(&mut transaction, &task_id).await? else {
                transaction.commit().await?;
                return Ok(false);
            };
            let written = sqlx::query(
                "INSERT INTO pull_request_watch (task_id, attempt_id, stopped_reason, watch_state, updated_ms) \
                 VALUES (?, ?, ?, 'ended', ?) \
                 ON CONFLICT (task_id) DO UPDATE SET attempt_id = excluded.attempt_id, \
                 stopped_reason = excluded.stopped_reason, watch_state = 'ended', \
                 updated_ms = excluded.updated_ms \
                 WHERE pull_request_watch.watch_state <> 'ended'",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .bind(&reason)
            .bind(now_ms)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            transaction.commit().await?;
            Ok(written > 0)
        })
    }

    /// Whether a running session of `task_id` babysits its pull request: a pull request message
    /// was delivered to it. Its interrupt parks the task as awaiting that pull request.
    pub fn pull_request_babysit_running(&self, task_id: &str) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, starting, running) = (
            task_id.to_owned(),
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        );
        self.call(move |pool| async move {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM task_messages m \
                 JOIN sessions s ON s.task_id = m.task_id AND s.id = m.delivered_session_id \
                 WHERE m.task_id = ? AND m.author = 'pull_request' AND s.state IN (?, ?))",
            )
            .bind(&task_id)
            .bind(&starting)
            .bind(&running)
            .fetch_one(&pool)
            .await?;
            Ok(found)
        })
    }

    /// Whether session `session_id` of `task_id` babysat a pull request whose watch has ended. Its
    /// interrupt parks the task as awaiting that pull request, so the outcome pass ends the wait.
    pub fn pull_request_babysit_ended(
        &self,
        task_id: &str,
        session_id: &str,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, session_id) = (task_id.to_owned(), session_id.to_owned());
        self.call(move |pool| async move {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM task_messages m \
                 JOIN pull_request_watch w ON w.task_id = m.task_id \
                 WHERE m.task_id = ? AND m.author = 'pull_request' AND m.delivered_session_id = ? \
                 AND w.watch_state = 'ended')",
            )
            .bind(&task_id)
            .bind(&session_id)
            .fetch_one(&pool)
            .await?;
            Ok(found)
        })
    }

    /// The tasks whose pull request the watch reads: those that wait for it now, and those that
    /// finished with it, whose babysit session it keeps (DPES-1295). The pull requests of other tasks
    /// are tracked and not read.
    pub fn tasks_awaiting_pull_requests(&self) -> Result<BTreeSet<String>, StoreError> {
        let (waiting, succeeded) = (encode(&TaskState::Waiting)?, encode(&TaskState::Succeeded)?);
        self.call(move |pool| async move {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT t.id FROM tasks t WHERE (t.state = ? \
                 AND (SELECT e.kind FROM events e WHERE e.task_id = t.id \
                      AND e.kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued', 'ExecutionParked') \
                      ORDER BY e.seq DESC LIMIT 1) = 'WorkerAwaitingPullRequest') \
                 OR t.state = ?",
            )
            .bind(&waiting)
            .bind(&succeeded)
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }
}

/// Settles the check streaks of one pass: a check that passed on this head starts over, and each check
/// that a queued message reports as failing counts one more resume in a row.
async fn settle_streaks(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    passed: &BTreeSet<String>,
    failing: &BTreeSet<String>,
) -> Result<(), StoreError> {
    if passed.is_empty() && failing.is_empty() {
        return Ok(());
    }
    let stored: String =
        sqlx::query_scalar("SELECT check_streaks_json FROM pull_request_watch WHERE task_id = ?")
            .bind(task_id)
            .fetch_one(&mut **transaction)
            .await?;
    let mut streaks = parse_streaks(&stored)?;
    for name in passed {
        streaks.remove(name);
    }
    for name in failing {
        let streak = streaks.entry(name.clone()).or_insert(0);
        *streak = streak.saturating_add(1);
    }
    let json = serde_json::to_string(&streaks)
        .map_err(|_| corrupt("the check streaks do not serialize".to_owned()))?;
    sqlx::query("UPDATE pull_request_watch SET check_streaks_json = ? WHERE task_id = ?")
        .bind(json)
        .bind(task_id)
        .execute(&mut **transaction)
        .await?;
    Ok(())
}

fn parse_streaks(text: &str) -> Result<BTreeMap<String, u32>, StoreError> {
    serde_json::from_str(text).map_err(|_| corrupt("the check streaks are not valid".to_owned()))
}

/// The attempt a watch pass records against: the waiting attempt of a task that waits for the pull
/// request its worker opened, or the latest attempt of a finished task, whose babysit session carries
/// the pull request's events (DPES-1295).
async fn awaiting_attempt(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<Option<String>, StoreError> {
    if waits_for_pull_request(transaction, task_id).await? {
        return waiting_attempt(transaction, task_id).await;
    }
    let finished: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM tasks WHERE id = ? AND state = ?)")
            .bind(task_id)
            .bind(encode(&TaskState::Succeeded)?)
            .fetch_one(&mut **transaction)
            .await?;
    if finished {
        return latest_attempt_id(transaction, task_id).await;
    }
    Ok(None)
}

/// The task's latest attempt, whatever its state.
async fn latest_attempt_id(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<Option<String>, StoreError> {
    let attempt: Option<String> = sqlx::query_scalar(
        "SELECT id FROM attempts WHERE task_id = ? ORDER BY attempt_number DESC LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    Ok(attempt)
}

/// Whether a message may be queued now: the watch is active, the same key is not queued twice,
/// no question holds the task, and no earlier pull request message waits for the worker.
async fn may_queue(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    key: &str,
) -> Result<bool, StoreError> {
    let state: Option<String> = sqlx::query_scalar(
        "SELECT watch_state FROM pull_request_watch WHERE task_id = ?",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    if state.as_deref().is_some_and(|s| s != "active") {
        return Ok(false);
    }
    if message_queued(transaction, key).await? {
        return Ok(false);
    }
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
             AND state = 'active' AND subject_id = ?) \
         OR EXISTS (SELECT 1 FROM task_messages m WHERE m.task_id = ? AND m.author = 'pull_request' \
             AND m.delivered_session_id IS NULL \
             AND NOT EXISTS (SELECT 1 FROM cloud_pr_repairs r WHERE r.parent_id = m.task_id \
                 AND r.message_id = m.id AND r.outcome IS NOT NULL)) \
         OR EXISTS (SELECT 1 FROM cloud_pr_repairs r WHERE r.parent_id = ? AND r.outcome IS NULL)",
    )
    .bind(task_id)
    .bind(task_id)
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?;
    Ok(!blocked)
}

async fn upsert_watch(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    attempt_id: &str,
    head_sha: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO pull_request_watch (task_id, attempt_id, last_head_sha) VALUES (?, ?, ?) \
         ON CONFLICT (task_id) DO UPDATE SET attempt_id = excluded.attempt_id, \
         last_head_sha = excluded.last_head_sha",
    )
    .bind(task_id)
    .bind(attempt_id)
    .bind(head_sha)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn mark_handled(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    key: &str,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT OR IGNORE INTO pull_request_handled_items (task_id, item_key) VALUES (?, ?)",
    )
    .bind(task_id)
    .bind(key)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}
