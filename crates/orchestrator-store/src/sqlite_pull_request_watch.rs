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
use orchestrator_core::task::TaskState;
use sqlx::{Row, Sqlite, Transaction};

use crate::sqlite_conversations::corrupt;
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
    /// Why the watch stopped queueing resumes, until the user answers its question.
    pub stopped_reason: Option<String>,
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

    /// Paginated `pull_requests_awaiting_events` starting strictly after
    /// `(after_changed_ms, after_task_id)`, excluding archived projects so archived or unchanged
    /// older rows cannot hide later waiting pull requests.
    pub fn pull_requests_awaiting_events_after(
        &self,
        after_changed_ms: i64,
        after_task_id: &str,
        limit: i64,
    ) -> Result<Vec<PullRequestRow>, StoreError> {
        let waiting = encode(&TaskState::Waiting)?;
        let after_task_id = after_task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
                // Safe assert: `PULL_REQUEST_COLUMNS` is a fixed list of column names; every value is bound.
                "SELECT {PULL_REQUEST_COLUMNS} FROM pull_requests p \
                 WHERE p.adopted = 1 AND p.state = 'open' \
                   AND (SELECT t.state FROM tasks t WHERE t.id = p.task_id) = ? \
                   AND NOT EXISTS (SELECT 1 FROM projects pr WHERE pr.id = p.project_id AND pr.archived_at IS NOT NULL) \
                   AND (SELECT e.kind FROM events e WHERE e.task_id = p.task_id \
                        AND e.kind IN ('WorkerNeedsDecision', 'WorkerBlocked', 'WorkerAwaitingPullRequest', 'FollowUpQueued') \
                        ORDER BY e.seq DESC LIMIT 1) = 'WorkerAwaitingPullRequest' \
                   AND (p.changed_ms > ? OR (p.changed_ms = ? AND p.task_id > ?)) \
                 ORDER BY p.changed_ms, p.task_id LIMIT ?"
            )))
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
                        resumes_total, check_streaks_json, stopped_reason \
                 FROM pull_request_watch WHERE task_id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            row.map(|row| -> Result<PullRequestWatch, StoreError> {
                let resumes_total: i64 = row.try_get("resumes_total")?;
                let streaks: String = row.try_get("check_streaks_json")?;
                Ok(PullRequestWatch {
                    attempt_id: row.try_get("attempt_id")?,
                    last_head_sha: row.try_get("last_head_sha")?,
                    ci_reported_sha: row.try_get("ci_reported_sha")?,
                    conflict_reported_sha: row.try_get("conflict_reported_sha")?,
                    resumes_total: u32::try_from(resumes_total).unwrap_or(u32::MAX),
                    check_streaks: parse_streaks(&streaks)?,
                    stopped_reason: row.try_get("stopped_reason")?,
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
    /// items it reports. A message is queued only while the task waits for its pull request, with no
    /// open question and no undelivered pull request message. Returns whether the message was queued;
    /// the caller then wakes the scheduler. A pass for a task that is not waiting for its pull request
    /// records nothing.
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

    /// Starts the resume caps over: the resume count and the check streaks go to zero, and the stop
    /// reason clears. The user's Keep going answer calls it.
    pub fn reset_pull_request_caps(&self, task_id: &str) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            sqlx::query(
                "UPDATE pull_request_watch SET resumes_total = 0, check_streaks_json = '{}', \
                 stopped_reason = NULL WHERE task_id = ?",
            )
            .bind(&task_id)
            .execute(&pool)
            .await?;
            Ok(())
        })
    }

    /// Records the cap that stopped the watch from queueing resumes, for the question that asks the
    /// user. The reason is a short stable word, such as `per_check_cap`. Returns `false`, and writes
    /// nothing, when the task no longer waits for its pull request.
    pub fn stop_pull_request_watch(&self, task_id: &str, reason: &str) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(attempt_id) = awaiting_attempt(&mut transaction, &task_id).await? else {
                transaction.commit().await?;
                return Ok(false);
            };
            sqlx::query(
                "INSERT INTO pull_request_watch (task_id, attempt_id, stopped_reason) \
                 VALUES (?, ?, ?) \
                 ON CONFLICT (task_id) DO UPDATE SET stopped_reason = excluded.stopped_reason",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .bind(&reason)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            Ok(true)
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

/// The waiting attempt, when the task waits for the pull request its worker opened.
async fn awaiting_attempt(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<Option<String>, StoreError> {
    if !waits_for_pull_request(transaction, task_id).await? {
        return Ok(None);
    }
    waiting_attempt(transaction, task_id).await
}

/// Whether a message may be queued now: the same key is not queued twice, no question holds the
/// task, and no earlier pull request message waits for the worker.
async fn may_queue(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    key: &str,
) -> Result<bool, StoreError> {
    if message_queued(transaction, key).await? {
        return Ok(false);
    }
    let blocked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
             AND state = 'active' AND subject_id = ?) \
         OR EXISTS (SELECT 1 FROM task_messages WHERE task_id = ? AND author = 'pull_request' \
             AND delivered_session_id IS NULL)",
    )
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
