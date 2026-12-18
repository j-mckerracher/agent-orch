//! Worker status, waits and replies (DPES-1108 phase 4, migration 0065).
//!
//! A task worker reports on a status file; each accepted line is a `task_status_events` row,
//! keyed by its line in the attempt's file so a second read adds nothing. A worker that reports
//! `needs-decision` or `blocked` ends its turn, and [`SqliteStore::enter_waiting`] parks the
//! task in one transaction: the session ends, the attempt and the task wait, and the worker's
//! questions are raised. A reply for a waiting task is a `task_messages` row: the user's answer
//! or reconcile (written by the close of a question, in its own transaction) or a
//! `task.message`. [`SqliteStore::begin_resume`] delivers replies once, in the transaction that
//! moves the task back to `Running` with a new session of the same attempt.
//!
//! Every multi-record change is one transaction, so a crash never leaves a half-parked task
//! for the restart gate to refuse.

use std::collections::BTreeSet;
use std::fmt;
use std::io;

use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::task::{
    AttemptState, Session, SessionState, TaskEvent, TaskState, TransitionError, WaitReason,
    attempt_transition, session_transition,
};
use orchestrator_core::worker_status::{StatusLine, StatusVerb};
use sqlx::{Row, Sqlite, Transaction};

use crate::sqlite_conversations::corrupt;
use crate::sqlite_events::append_durable_event;
use crate::sqlite_ops::{
    apply_task_event_in, bump_task_version, current_task_state, decode, encode, validate_task_id,
};
use crate::sqlite_questions::QuestionRaiser;
use crate::{SqliteStore, StoreError};

pub(crate) type WorkerResumeCheck = fn(&str, PermissionLevel) -> bool;

/// Most `task.message` replies one author holds undelivered on a waiting task. Answers are not
/// counted: a question closes whatever the queue holds. Each author has its own count, so the
/// orchestrator's messages cannot fill the user's.
pub const MAX_QUEUED_MESSAGES: i64 = 2;

/// One status line as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEvent {
    pub attempt_id: String,
    pub session_id: String,
    pub line_no: u32,
    pub verb: StatusVerb,
    pub key: Option<String>,
    pub note: Option<String>,
    pub recorded_at: String,
}

/// A question a worker raised, to be stored with its wait.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerQuestion {
    pub id: String,
    pub question: String,
    pub key: Option<String>,
}

/// Where a resume continues: the waiting attempt and the agent session it ran last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeTarget {
    pub attempt_id: String,
    pub attempt_number: u32,
    /// The attempt number whose status directory the run reports to: its own, or for a
    /// follow-up the one it continues, so the agent keeps the path it was told.
    pub status_attempt_number: u32,
    /// Whether the attempt is a follow-up to a finished one.
    pub follow_up: bool,
    /// Whether the follow-up needs a new slot, the one it continues having been returned.
    pub fresh_workspace: bool,
    /// Sessions the attempt has had, so the next one can be named.
    pub sessions: u32,
    /// The agent CLI's own id of the attempt's newest session that recorded one.
    pub agent_session_id: Option<String>,
    /// The agent that session ran as: the admitted agent, or a role's backup after a provider
    /// failover (DPES-1106).
    pub agent: Option<String>,
}

/// Who wrote a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyKind {
    Answer,
    /// An answer an orchestrator gave through `decision.answer`, not the user.
    OrchestratorAnswer,
    Reconcile,
    Message,
    /// A `tasks.message`: the user's own words.
    UserMessage,
    /// The events MCAO found on the worker's pull request: CI, reviews, threads and conflicts.
    PullRequestEvents,
}

/// Who queued a `task.message`: the orchestrator's approved action, the user, or the pull request
/// watch that reports what reviewers and CI said about the worker's pull request (DPES-1108).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageAuthor {
    Orchestrator,
    User,
    PullRequest,
}

impl MessageAuthor {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::User => "user",
            Self::PullRequest => "pull_request",
        }
    }
}

macro_rules! local_replies_only {
    () => {
        " AND NOT (m.author = 'pull_request' AND (\
            EXISTS (SELECT 1 FROM cloud_first_delivered_pull_requests p WHERE p.task_id = m.task_id) \
            OR EXISTS (SELECT 1 FROM cloud_pr_repairs r WHERE r.parent_id = m.task_id AND r.message_id = m.id)))"
    };
}

macro_rules! pending_reply_rows {
    () => {
        "FROM task_messages m LEFT JOIN decision_holds q ON q.id = m.question_id \
         LEFT JOIN decision_answers a ON a.id = (SELECT id FROM decision_answers \
             WHERE hold_id = m.question_id AND kind <> 'defer' ORDER BY id DESC LIMIT 1) \
         WHERE m.task_id = ? AND m.delivered_session_id IS NULL \
         AND (m.question_id IS NULL OR (q.state = 'released' AND a.kind <> 'retract'))"
    };
}

pub(crate) async fn has_pending_decision_answer(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar(concat!(
        "SELECT EXISTS (SELECT 1 ",
        pending_reply_rows!(),
        " AND a.kind IN ('answer', 'amend'))",
    ))
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?)
}

/// A reply not yet delivered, with the text the worker will read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingReply {
    pub id: i64,
    pub record_id: Option<i64>,
    pub answer_changed: bool,
    pub kind: ReplyKind,
    /// The question an answer or a reconcile closed.
    pub question: Option<String>,
    /// The user's words, the reconcile evidence or the message, exactly as stored.
    pub text: String,
}

impl PendingReply {
    pub const fn delivery_token(&self) -> (i64, Option<i64>) {
        (self.id, self.record_id)
    }
}

async fn check_delivery_replies(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    replies: &[(i64, Option<i64>)],
    resuming: bool,
) -> Result<(), StoreError> {
    crate::sqlite_questions::refuse_open_task_question(transaction, task_id).await?;
    // The caller rendered before this transaction. A new message or a changed decision
    // invalidates that brief even if every task_messages id stayed the same.
    let pending: Vec<(i64, Option<i64>)> = sqlx::query_as(concat!(
        "SELECT m.id, a.id ",
        pending_reply_rows!(),
        local_replies_only!(),
        " AND (NOT ? OR NOT (m.author = 'pull_request' AND EXISTS (SELECT 1 \
             FROM pull_request_watch w WHERE w.task_id = m.task_id AND w.watch_state <> 'active'))) \
          ORDER BY m.id",
    ))
    .bind(task_id)
    .bind(resuming)
    .fetch_all(&mut **transaction)
    .await?;
    if pending.as_slice() != replies {
        return Err(WaitError::ReplyChanged.into());
    }
    Ok(())
}

pub(crate) async fn add_delivery_session(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    session: &Session,
    agent_session_id: Option<&str>,
) -> Result<(), StoreError> {
    if session.state != SessionState::Spawning {
        return Err(StoreError::SessionNotSpawning {
            session_id: session.id.clone(),
            state: session.state,
        });
    }
    sqlx::query(
        "INSERT INTO sessions (id, task_id, attempt_id, adapter, state, agent_session_id) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&session.id)
    .bind(task_id)
    .bind(&session.attempt_id)
    .bind(&session.adapter)
    .bind(encode(&session.state)?)
    .bind(agent_session_id)
    .execute(&mut **transaction)
    .await?;
    let payload = serde_json::json!({
        "session_id": &session.id,
        "attempt_id": &session.attempt_id,
        "state": session.state,
    });
    append_durable_event(
        transaction,
        task_id,
        Some(&session.id),
        "session.created",
        &payload,
    )
    .await
}

async fn mark_delivery_replies(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    session_id: &str,
    replies: &[(i64, Option<i64>)],
) -> Result<(), StoreError> {
    for (id, _) in replies {
        let marked = sqlx::query(
            "UPDATE task_messages SET delivered_session_id = ? \
             WHERE id = ? AND task_id = ? AND delivered_session_id IS NULL",
        )
        .bind(session_id)
        .bind(id)
        .bind(task_id)
        .execute(&mut **transaction)
        .await?
        .rows_affected();
        if marked != 1 {
            return Err(WaitError::UnknownReply.into());
        }
    }
    Ok(())
}

/// One picture a user's message to a task carries: its declared type and its decoded bytes. Stored once,
/// with the message, and read back only to deliver it.
#[derive(Clone, PartialEq, Eq)]
pub struct TaskMessageImage {
    pub mime_type: String,
    pub data: Vec<u8>,
}

impl fmt::Debug for TaskMessageImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskMessageImage")
            .field("mime_type", &self.mime_type)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// Why the store refused a wait or reply write. Carried inside a `StoreError::Io` of kind
/// `InvalidInput`; [`WaitError::of`] reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitError {
    /// The task is not waiting.
    NotWaiting,
    /// The task already holds [`MAX_QUEUED_MESSAGES`] undelivered messages.
    QueueFull,
    /// A decision holds the task until it is answered and the selected worker can receive it.
    /// A user's message is refused rather than left waiting behind an open question.
    QuestionOpen,
    /// The task's undelivered replies or their revisions changed after the prompt was planned.
    /// Nothing is written, and the next pass plans the prompt again.
    ReplyChanged,
    /// A reply named for delivery is not an undelivered reply of the task.
    UnknownReply,
    /// A worker question or a status line breaks a rule of the core parser.
    BadLine,
    /// A finished task has no agent session to continue: no run of it ever reported one.
    NoSession,
    /// The task's record was pruned by retention (DPES-1220). Its agent session is gone, so it
    /// cannot be continued; a new task carries the work on.
    TaskPruned,
    CloudSubmitting,
    /// A message with pictures reached a task that takes none in its state: a running, unstarted, verifying or
    /// pruned task takes its messages text-only. Nothing is written.
    PicturesNotQueueable,
    /// The pictures waiting for the task, with the ones in this message, would take more than one OMP frame's
    /// budget. Nothing is written.
    PicturesFull,
}

impl fmt::Display for WaitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotWaiting => "the task is not waiting for a reply",
            Self::QueueFull => "the task already holds the most messages it can wait with",
            Self::QuestionOpen => "the task is waiting on a decision",
            Self::ReplyChanged => "the task's replies changed before its resume started",
            Self::UnknownReply => "a reply is not an undelivered reply of the task",
            Self::BadLine => "a status line or a worker question is not accepted",
            Self::NoSession => "the task has no agent session to continue",
            Self::TaskPruned => "the task was pruned by retention and cannot be continued",
            Self::CloudSubmitting => "this task is already being sent to a cloud agent and cannot take a queued message",
            Self::PicturesNotQueueable => "pictures go only to a task waiting for its next message",
            Self::PicturesFull => {
                "the pictures waiting for the task would take more than one frame's budget"
            }
        })
    }
}

impl std::error::Error for WaitError {}

impl From<WaitError> for StoreError {
    fn from(error: WaitError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl WaitError {
    /// The refusal inside `error`, if it is one.
    pub fn of(error: &StoreError) -> Option<Self> {
        match error {
            StoreError::Io(cause) if cause.kind() == io::ErrorKind::InvalidInput => cause
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<Self>())
                .copied(),
            _ => None,
        }
    }
}

fn verb_from(value: &str) -> Result<StatusVerb, StoreError> {
    StatusVerb::parse(value).ok_or_else(|| corrupt(format!("unknown status verb {value:?}")))
}

impl SqliteStore {
    /// Stores accepted status lines of one session. A line already stored for the attempt is
    /// left as it is, so reading a file twice is harmless. Notes must already be redacted.
    pub fn record_status_events(
        &self,
        task_id: &str,
        attempt_id: &str,
        session_id: &str,
        lines: &[(u32, StatusLine)],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        if lines.is_empty() {
            return Ok(());
        }
        let (task_id, attempt_id, session_id) = (
            task_id.to_owned(),
            attempt_id.to_owned(),
            session_id.to_owned(),
        );
        let lines = lines.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for (line_no, line) in &lines {
                sqlx::query(
                    "INSERT OR IGNORE INTO task_status_events \
                     (task_id, attempt_id, session_id, line_no, verb, status_key, note) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(&task_id)
                .bind(&attempt_id)
                .bind(&session_id)
                .bind(i64::from(*line_no))
                .bind(line.verb.as_str())
                .bind(&line.key)
                .bind(&line.note)
                .execute(&mut *transaction)
                .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The agent session a finished task would continue, with the agent it ran as: the newest
    /// attempt's, or the one it continued. `None` when no run of the task ever reported one.
    pub fn continuable_session(
        &self,
        task_id: &str,
    ) -> Result<Option<(String, String)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            let newest: Option<String> = sqlx::query_scalar(
                "SELECT id FROM attempts WHERE task_id = ? ORDER BY attempt_number DESC LIMIT 1",
            )
            .bind(&task_id)
            .fetch_optional(&mut *connection)
            .await?;
            match newest {
                Some(attempt) => last_agent_session(&mut connection, &task_id, &attempt).await,
                None => Ok(None),
            }
        })
    }

    /// Counts attempts that spend the retry or repair budget. Follow-ups and attempts cancelled
    /// before a worker session was created do not spend it.
    pub fn retry_budget_attempts(&self, task_id: &str) -> Result<u32, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM attempts a WHERE a.task_id = ? AND a.continues_attempt_id IS NULL \
                 AND (a.state <> ? OR EXISTS (SELECT 1 FROM sessions \
                     WHERE task_id = a.task_id AND attempt_id = a.id))",
            )
            .bind(&task_id)
            .bind(encode(&AttemptState::Cancelled)?)
            .fetch_one(&pool)
            .await?;
            Ok(u32::try_from(count).unwrap_or(u32::MAX))
        })
    }

    /// Claims the launch and the exact replies used in its brief in one transaction.
    pub fn begin_launch(
        &self,
        task_id: &str,
        session: &Session,
        replies: &[(i64, Option<i64>)],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, session, replies) = (task_id.to_owned(), session.clone(), replies.to_vec());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            crate::sqlite_cloud::refuse_placed_task(&mut transaction, &task_id).await?;
            check_delivery_replies(&mut transaction, &task_id, &replies, false).await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::ExecutionStarted).await?;
            set_attempt_state(
                &mut transaction,
                &task_id,
                &session.attempt_id,
                AttemptState::Running,
            )
            .await?;
            add_delivery_session(&mut transaction, &task_id, &session, None).await?;
            mark_delivery_replies(&mut transaction, &task_id, &session.id, &replies).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The last stored line number of an attempt's status file, or 0. A new session reads the
    /// file from the line after it.
    pub fn last_status_line(&self, task_id: &str, attempt_id: &str) -> Result<u32, StoreError> {
        let (task_id, attempt_id) = (task_id.to_owned(), attempt_id.to_owned());
        self.call(move |pool| async move {
            // A follow-up shares the status file of the attempt it continues, so it reads on
            // from the lines that attempt, and the ones before it, left.
            let last: i64 = sqlx::query_scalar(
                "WITH RECURSIVE chain(id) AS ( \
                     SELECT ? UNION \
                     SELECT a.continues_attempt_id FROM attempts a JOIN chain c ON a.id = c.id \
                     WHERE a.task_id = ? AND a.continues_attempt_id IS NOT NULL) \
                 SELECT COALESCE(MAX(line_no), 0) FROM task_status_events \
                 WHERE task_id = ? AND attempt_id IN (SELECT id FROM chain)",
            )
            .bind(&attempt_id)
            .bind(&task_id)
            .bind(&task_id)
            .fetch_one(&pool)
            .await?;
            u32::try_from(last).map_err(|_| corrupt("status line number out of range".to_owned()))
        })
    }

    /// Every stored status line of a task, oldest first.
    pub fn status_events(&self, task_id: &str) -> Result<Vec<StatusEvent>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT attempt_id, session_id, line_no, verb, status_key, note, recorded_at \
                 FROM task_status_events WHERE task_id = ? ORDER BY id",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    let line_no: i64 = row.try_get("line_no")?;
                    Ok(StatusEvent {
                        attempt_id: row.try_get("attempt_id")?,
                        session_id: row.try_get("session_id")?,
                        line_no: u32::try_from(line_no)
                            .map_err(|_| corrupt("status line number out of range".to_owned()))?,
                        verb: verb_from(&row.try_get::<String, _>("verb")?)?,
                        key: row.try_get("status_key")?,
                        note: row.try_get("note")?,
                        recorded_at: crate::instant::instant(&row, "recorded_at")?,
                    })
                })
                .collect()
        })
    }

    /// Records the agent CLI's own id for a session, once. The same id again is accepted.
    pub fn record_agent_session_id(
        &self,
        task_id: &str,
        session_id: &str,
        agent_session_id: &str,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, session_id, agent_session_id) = (
            task_id.to_owned(),
            session_id.to_owned(),
            agent_session_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let updated = sqlx::query(
                "UPDATE sessions SET agent_session_id = ? WHERE task_id = ? AND id = ?",
            )
            .bind(&agent_session_id)
            .bind(&task_id)
            .bind(&session_id)
            .execute(&mut *transaction)
            .await?
            .rows_affected();
            if updated != 1 {
                return Err(StoreError::NoSession {
                    session_id,
                    task_id,
                });
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The attempt a waiting task resumes and the agent session it continues. `None` when the
    /// task's newest attempt is not waiting.
    pub fn resume_target(&self, task_id: &str) -> Result<Option<ResumeTarget>, StoreError> {
        let task_id = task_id.to_owned();
        let waiting = encode(&AttemptState::Waiting)?;
        self.call(move |pool| async move {
            let row = sqlx::query(
                "SELECT id, attempt_number, state FROM attempts WHERE task_id = ? \
                 ORDER BY attempt_number DESC LIMIT 1",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            let Some(row) = row else {
                return Ok(None);
            };
            if row.try_get::<String, _>("state")? != waiting {
                return Ok(None);
            }
            let attempt_id: String = row.try_get("id")?;
            let number: i64 = row.try_get("attempt_number")?;
            let sessions: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sessions WHERE task_id = ? AND attempt_id = ?",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .fetch_one(&pool)
            .await?;
            let session = {
                let mut connection = pool.acquire().await?;
                last_agent_session(&mut connection, &task_id, &attempt_id).await?
            };
            let (agent_session_id, agent) = match session {
                Some((session, agent)) => (Some(session), Some(agent)),
                None => (None, None),
            };
            let (status_number, follow_up) = status_root(&pool, &task_id, &attempt_id).await?;
            let fresh_workspace = sqlx::query_scalar::<_, i64>(
                "SELECT fresh_workspace FROM attempts WHERE task_id = ? AND id = ?",
            )
            .bind(&task_id)
            .bind(&attempt_id)
            .fetch_one(&pool)
            .await?
                == 1;
            Ok(Some(ResumeTarget {
                attempt_id,
                attempt_number: u32::try_from(number)
                    .map_err(|_| corrupt("attempt number out of range".to_owned()))?,
                status_attempt_number: u32::try_from(status_number)
                    .map_err(|_| corrupt("attempt number out of range".to_owned()))?,
                follow_up,
                fresh_workspace,
                sessions: u32::try_from(sessions).unwrap_or(u32::MAX),
                agent_session_id,
                agent,
            }))
        })
    }

    /// Parks a task whose worker reported a wait and exited cleanly, in one transaction: the
    /// session ends `Exited`, the attempt and the task go to `Waiting`, and each worker
    /// question is raised (one already open with the same key, or with the same id, is kept).
    pub fn enter_waiting(
        &self,
        task_id: &str,
        attempt_id: &str,
        session_id: &str,
        reason: WaitReason,
        questions: &[WorkerQuestion],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        for question in questions {
            orchestrator_core::question::check_question(
                &question.question,
                &[],
                question.key.as_deref(),
            )
            .map_err(|_| WaitError::BadLine)?;
            if !(1..=128).contains(&question.id.len()) {
                return Err(WaitError::BadLine.into());
            }
        }
        let (task_id, attempt_id, session_id) = (
            task_id.to_owned(),
            attempt_id.to_owned(),
            session_id.to_owned(),
        );
        let questions = questions.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let state = current_task_state(&mut transaction, &task_id).await?;
            let event = TaskEvent::WorkerWaiting { reason };
            if state != TaskState::Running {
                return Err(StoreError::IllegalTransition(TransitionError::Illegal {
                    from: state,
                    event,
                }));
            }
            set_session_state(
                &mut transaction,
                &task_id,
                &session_id,
                SessionState::Exited,
            )
            .await?;
            set_attempt_state(
                &mut transaction,
                &task_id,
                &attempt_id,
                AttemptState::Waiting,
            )
            .await?;
            for question in &questions {
                raise_worker_question(&mut transaction, &task_id, question).await?;
            }
            if reason == WaitReason::Blocker {
                crate::sqlite_ops::apply_task_event_with_fields_in(
                    &mut transaction,
                    &task_id,
                    event,
                    &[("attempt_id", &attempt_id), ("session_id", &session_id)],
                )
                .await?;
            } else {
                apply_task_event_in(&mut transaction, &task_id, event).await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Parks a running task MCAO stopped itself, to deliver a queued message or on an interrupt:
    /// ends the active session `Aborted` and moves the attempt and task to `Waiting`, preserving
    /// `agent_session_id` and worktree for the next message. `None` records
    /// [`TaskEvent::ExecutionParked`], since the worker reported no wait. `Some(reason)` parks it
    /// as that worker wait, as a settled pull request's babysit waits for its pull request.
    pub fn interrupt_running_to_waiting(
        &self,
        task_id: &str,
        attempt_id: &str,
        session_id: &str,
        reason: Option<WaitReason>,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, attempt_id, session_id) = (
            task_id.to_owned(),
            attempt_id.to_owned(),
            session_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let state = current_task_state(&mut transaction, &task_id).await?;
            let event = reason.map_or(TaskEvent::ExecutionParked, |reason| {
                TaskEvent::WorkerWaiting { reason }
            });
            if state != TaskState::Running {
                return Err(StoreError::IllegalTransition(TransitionError::Illegal {
                    from: state,
                    event,
                }));
            }
            set_session_state(
                &mut transaction,
                &task_id,
                &session_id,
                SessionState::Aborted,
            )
            .await?;
            set_attempt_state(
                &mut transaction,
                &task_id,
                &attempt_id,
                AttemptState::Waiting,
            )
            .await?;
            if reason == Some(WaitReason::Blocker) {
                crate::sqlite_ops::apply_task_event_with_fields_in(
                    &mut transaction,
                    &task_id,
                    event,
                    &[("attempt_id", &attempt_id), ("session_id", &session_id)],
                )
                .await?;
            } else {
                apply_task_event_in(&mut transaction, &task_id, event).await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Queues a `task.message` for a waiting task under `key`, the execution key of the
    /// approved action or the client's key for `tasks.message`: a second call with the same key
    /// queues nothing. The text follows the reply rules. Refused unless the task waits, or when
    /// the author's queue is full. The user's own message also reaches a task that has not
    /// started (the launch delivers it) and a finished one (it is reopened to resume).
    pub fn queue_task_message(
        &self,
        task_id: &str,
        key: &str,
        text: &str,
        author: MessageAuthor,
    ) -> Result<(), StoreError> {
        self.queue_message(task_id, key, text, author, false)
    }

    /// [`Self::queue_task_message`] with the caller's word on whether the task's slot has been
    /// returned to the pool (archived, or its pull request merged): a finished task reopened
    /// then needs a new slot.
    pub fn queue_message(
        &self,
        task_id: &str,
        key: &str,
        text: &str,
        author: MessageAuthor,
        slot_returned: bool,
    ) -> Result<(), StoreError> {
        self.queue_message_with_images(task_id, key, text, author, slot_returned, Vec::new(), 0)
    }

    /// Reopens a finished task whose user messages were queued behind its babysit (DPES-1295), once no session of it
    /// runs. `slot_returned` says whether its slot went back to the pool, as the daemon reads it. Returns whether the
    /// task reopened.
    pub fn reopen_for_queued_messages(
        &self,
        task_id: &str,
        slot_returned: bool,
    ) -> Result<bool, StoreError> {
        validate_task_id(task_id)?;
        let task_id = task_id.to_owned();
        let (starting, running) = (
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let queued: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM task_messages WHERE task_id = ? AND kind = 'message' \
                 AND author = 'user' AND delivered_session_id IS NULL)",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE task_id = ? AND state IN (?, ?))",
            )
            .bind(&task_id)
            .bind(&starting)
            .bind(&running)
            .fetch_one(&mut *transaction)
            .await?;
            let finished =
                current_task_state(&mut transaction, &task_id).await? == TaskState::Succeeded;
            if !finished || !queued || live {
                transaction.commit().await?;
                return Ok(false);
            }
            reopen_finished(&mut transaction, &task_id, slot_returned).await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// [`Self::queue_message`] for a message that carries pictures. They are written with the message, in its
    /// transaction. A message with pictures may have no text. The task's state and the pictures waiting for it
    /// plus these are checked in the same transaction, so a concurrent resume cannot slip past either check.
    pub fn queue_message_with_images(
        &self,
        task_id: &str,
        key: &str,
        text: &str,
        author: MessageAuthor,
        slot_returned: bool,
        images: Vec<TaskMessageImage>,
        picture_budget: usize,
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        if images.is_empty() || !text.is_empty() {
            check_message_text(author, text)?;
        }
        if !(1..=160).contains(&key.len()) {
            return Err(WaitError::BadLine.into());
        }
        let (task_id, key, text) = (task_id.to_owned(), key.to_owned(), text.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if message_queued(&mut transaction, &key).await? {
                return Ok(());
            }
            // A pruned task has no agent session left to continue, so it takes no message.
            let pruned: Option<Option<i64>> =
                sqlx::query_scalar("SELECT pruned_at FROM tasks WHERE id = ?")
                    .bind(&task_id)
                    .fetch_optional(&mut *transaction)
                    .await?;
            if matches!(pruned, Some(Some(_))) {
                return Err(WaitError::TaskPruned.into());
            }
            let state = current_task_state(&mut transaction, &task_id).await?;
            if matches!(state, TaskState::Queued | TaskState::Running) {
                let cloud_submitting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM tasks JOIN cloud_requests ON cloud_requests.task_id = tasks.id \
                     WHERE tasks.id = ? AND tasks.placement = 'cloud' \
                     AND json_extract(tasks.placement_reason_json, '$.source') = 'cloud_first')",
                )
                .bind(&task_id)
                .fetch_one(&mut *transaction)
                .await?;
                if cloud_submitting {
                    return Err(WaitError::CloudSubmitting.into());
                }
            }
            if !images.is_empty() && !takes_pictures(&state) {
                return Err(WaitError::PicturesNotQueueable.into());
            }
            // A session of the finished task still runs, such as its babysit: a message queued now waits behind it.
            let live_session: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE task_id = ? AND state IN (?, ?))",
            )
            .bind(&task_id)
            .bind(encode(&SessionState::Spawning)?)
            .bind(encode(&SessionState::Running)?)
            .fetch_one(&mut *transaction)
            .await?;
            let attempt_id = match state {
                TaskState::Waiting => waiting_attempt(&mut transaction, &task_id).await?,
                // Both user and coordinator/global orchestrator messages can target a running
                // task (firstmate cutover step 3): queued for immediate delivery/steer, or held
                // if an open conflict/question is active.
                TaskState::Running => {
                    let running_state = encode(&AttemptState::Running)?;
                    let running: Option<String> = sqlx::query_scalar(
                        "SELECT id FROM attempts WHERE task_id = ? AND state = ? \
                         ORDER BY attempt_number DESC LIMIT 1",
                    )
                    .bind(&task_id)
                    .bind(&running_state)
                    .fetch_optional(&mut *transaction)
                    .await?;
                    match running {
                        Some(id) => Some(id),
                        None => {
                            sqlx::query_scalar(
                                "SELECT id FROM attempts WHERE task_id = ? \
                                 ORDER BY attempt_number DESC LIMIT 1",
                            )
                            .bind(&task_id)
                            .fetch_optional(&mut *transaction)
                            .await?
                        }
                    }
                }
                // worker alone. A task that has not started has no attempt yet; the launch
                // delivers the message with the brief.
                TaskState::Created | TaskState::Queued if author == MessageAuthor::User => None,
                TaskState::Succeeded
                | TaskState::Failed
                | TaskState::VerificationFailed
                | TaskState::Cancelled
                    if author == MessageAuthor::User =>
                {
                    if live_session {
                        // The message queues behind the running session and reopens the task once that ends.
                        sqlx::query_scalar::<_, String>(
                            "SELECT id FROM attempts WHERE task_id = ? ORDER BY attempt_number DESC LIMIT 1",
                        )
                        .bind(&task_id)
                        .fetch_optional(&mut *transaction)
                        .await?
                    } else {
                        Some(reopen_finished(&mut transaction, &task_id, slot_returned).await?)
                    }
                }
                _ => return Err(WaitError::NotWaiting.into()),
            };
            // A worker resumes only once its questions close (`tasks_ready_to_resume`), so a
            // user's message sent now would wait behind the question. Refuse it instead.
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
            let queued: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM task_messages WHERE task_id = ? AND kind = 'message' \
                 AND author = ? AND delivered_session_id IS NULL",
            )
            .bind(&task_id)
            .bind(author.as_str())
            .fetch_one(&mut *transaction)
            .await?;
            if queued >= MAX_QUEUED_MESSAGES {
                return Err(WaitError::QueueFull.into());
            }
            if !images.is_empty() {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT COALESCE(SUM((LENGTH(i.data) + 2) / 3 * 4), 0) FROM task_message_images i \
                     JOIN task_messages m ON m.id = i.message_id \
                     WHERE m.task_id = ? AND m.delivered_session_id IS NULL",
                )
                .bind(&task_id)
                .fetch_one(&mut *transaction)
                .await?;
                let waiting = usize::try_from(waiting).unwrap_or(usize::MAX);
                let incoming: usize = images.iter().map(|image| base64_len(image.data.len())).sum();
                if waiting.saturating_add(incoming) > picture_budget {
                    return Err(WaitError::PicturesFull.into());
                }
            }
            let message_id = insert_message(
                &mut transaction,
                &task_id,
                attempt_id.as_deref(),
                &key,
                &text,
                author,
                None,
            )
            .await?;
            insert_images(&mut transaction, message_id, &images).await?;
            bump_task_version(&mut transaction, &task_id).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Whether a `task.message` was queued under `key`.
    pub fn task_message_queued(&self, key: &str) -> Result<bool, StoreError> {
        let key = key.to_owned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let queued = message_queued(&mut transaction, &key).await?;
            transaction.commit().await?;
            Ok(queued)
        })
    }

    /// Whether a task has any undelivered `task_messages` rows.
    pub fn has_undelivered_task_messages(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM task_messages \
                 WHERE task_id = ? AND delivered_session_id IS NULL)",
            )
            .bind(&task_id)
            .fetch_one(&pool)
            .await?;
            Ok(exists)
        })
    }

    /// The pictures of the task's undelivered messages, by message id and in the order sent. A resume reads them
    /// before it plans its batch, so a picture travels only with a message that batch delivers.
    pub fn undelivered_message_images(
        &self,
        task_id: &str,
    ) -> Result<Vec<(i64, TaskMessageImage)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(
                "SELECT i.message_id, i.mime_type, i.data FROM task_message_images i \
                 JOIN task_messages m ON m.id = i.message_id \
                 WHERE m.task_id = ? AND m.delivered_session_id IS NULL \
                 ORDER BY i.message_id, i.position",
            )
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| -> Result<(i64, TaskMessageImage), StoreError> {
                    Ok((
                        row.try_get::<i64, _>("message_id")?,
                        TaskMessageImage {
                            mime_type: row.try_get::<String, _>("mime_type")?,
                            data: row.try_get::<Vec<u8>, _>("data")?,
                        },
                    ))
                })
                .collect()
        })
    }

    /// Whether `task_id` has an undelivered order queued by a different `author`
    /// (firstmate cutover step 3: pause on conflicting orders instead of silently overwriting).
    pub fn has_conflicting_undelivered_order(
        &self,
        task_id: &str,
        author: MessageAuthor,
    ) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        let author = author.as_str().to_owned();
        self.call(move |pool| async move {
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM task_messages \
                 WHERE task_id = ? AND kind = 'message' AND author <> ? \
                 AND delivered_session_id IS NULL)",
            )
            .bind(&task_id)
            .bind(&author)
            .fetch_one(&pool)
            .await?;
            Ok(exists)
        })
    }

    /// The waiting tasks that have a reply to deliver and no open question, and whose pull request watch
    /// is not capped: the tasks the scheduler may resume. A pull request message of a watch that is no
    /// longer active is not a reply that resumes its task.
    pub fn tasks_ready_to_resume(&self) -> Result<BTreeSet<String>, StoreError> {
        let waiting = encode(&TaskState::Waiting)?;
        self.call(move |pool| async move {
            let ids: Vec<String> = sqlx::query_scalar(concat!(
                "SELECT t.id FROM tasks t WHERE t.state = ? \
             AND EXISTS (SELECT 1 FROM task_messages m \
                 WHERE m.task_id = t.id AND m.delivered_session_id IS NULL \
                 AND NOT (m.author = 'pull_request' AND EXISTS (SELECT 1 FROM pull_request_watch w \
                     WHERE w.task_id = m.task_id AND w.watch_state <> 'active'))",
                local_replies_only!(),
                ") AND NOT EXISTS (SELECT 1 FROM decision_holds q \
                 WHERE q.subject_kind = 'question' AND q.state = 'active' \
                 AND q.subject_id = t.id) \
             AND NOT EXISTS (SELECT 1 FROM pull_request_watch w \
                 WHERE w.task_id = t.id AND w.watch_state = 'capped')",
            ))
            .bind(&waiting)
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// The finished tasks whose pull request a babysit session keeps (DPES-1295): an open pull request,
    /// a pull request message no session has taken, no open question, no capped watch, and no session
    /// starting or running. Each one may start a babysit the scheduler admits.
    pub fn tasks_ready_to_babysit(&self) -> Result<BTreeSet<String>, StoreError> {
        let (succeeded, starting, running) = (
            encode(&TaskState::Succeeded)?,
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        );
        self.call(move |pool| async move {
            let ids: Vec<String> = sqlx::query_scalar(concat!(
                "SELECT t.id FROM tasks t \
                 WHERE t.state = ? AND t.archived_at IS NULL \
                 AND t.id NOT IN (SELECT task_id FROM task_discards) \
                 AND EXISTS (SELECT 1 FROM pull_requests p WHERE p.task_id = t.id AND p.state = 'open') \
                 AND EXISTS (SELECT 1 FROM task_messages m WHERE m.task_id = t.id \
                     AND m.author = 'pull_request' AND m.delivered_session_id IS NULL \
                     AND NOT EXISTS (SELECT 1 FROM pull_request_watch w \
                         WHERE w.task_id = m.task_id AND w.watch_state <> 'active')",
                local_replies_only!(),
                ") AND NOT EXISTS (SELECT 1 FROM decision_holds q \
                     WHERE q.subject_kind = 'question' AND q.state = 'active' AND q.subject_id = t.id) \
                 AND NOT EXISTS (SELECT 1 FROM pull_request_watch w \
                     WHERE w.task_id = t.id AND w.watch_state = 'capped') \
                 AND NOT EXISTS (SELECT 1 FROM sessions s \
                     WHERE s.task_id = t.id AND s.state IN (?, ?))",
            ))
            .bind(&succeeded)
            .bind(&starting)
            .bind(&running)
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// The finished tasks with an agent session that is starting or running: a babysit of their pull
    /// request. The scheduler counts each one as running, so it holds a worker slot like any task.
    pub fn finished_tasks_with_live_session(&self) -> Result<BTreeSet<String>, StoreError> {
        let (succeeded, starting, running) = (
            encode(&TaskState::Succeeded)?,
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        );
        self.call(move |pool| async move {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT DISTINCT s.task_id FROM sessions s JOIN tasks t ON t.id = s.task_id \
                 WHERE t.state = ? AND s.state IN (?, ?)",
            )
            .bind(&succeeded)
            .bind(&starting)
            .bind(&running)
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// Whether a message was marked delivered to this session. A launch whose prompt the agent refused leaves its
    /// messages delivered and unread, so the failure must say they need sending again.
    pub fn messages_delivered_to_session(&self, session_id: &str) -> Result<bool, StoreError> {
        let session_id = session_id.to_owned();
        self.call(move |pool| async move {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM task_messages WHERE delivered_session_id = ?)",
            )
            .bind(&session_id)
            .fetch_one(&pool)
            .await?;
            Ok(found)
        })
    }

    /// The undelivered replies for a local worker, oldest first. Cloud-owned PR events have their own queue.
    pub fn pending_replies(&self, task_id: &str) -> Result<Vec<PendingReply>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let rows = sqlx::query(concat!(
                "SELECT m.id, a.id AS record_id, \
                    CASE a.kind WHEN 'amend' THEN 'answer' ELSE COALESCE(a.kind, m.kind) END AS kind, \
                    COALESCE(a.recorded_by, m.author) AS author, COALESCE(a.text, m.text) AS text, \
                    q.question, EXISTS (SELECT 1 FROM decision_answers old \
                         WHERE old.hold_id = a.hold_id AND old.kind = 'retract' AND old.id < a.id) \
                       OR EXISTS (SELECT 1 FROM task_messages old WHERE old.question_id = m.question_id \
                         AND old.delivered_session_id IS NOT NULL) AS answer_changed ",
                pending_reply_rows!(),
                local_replies_only!(),
                " ORDER BY m.id",
            ))
            .bind(&task_id)
            .fetch_all(&pool)
            .await?;
            rows.into_iter()
                .map(|row| {
                    let kind = match row.try_get::<String, _>("kind")?.as_str() {
                        "answer" => match row.try_get::<String, _>("author")?.as_str() {
                            "orchestrator" => ReplyKind::OrchestratorAnswer,
                            _ => ReplyKind::Answer,
                        },
                        "reconcile" => ReplyKind::Reconcile,
                        "message" => match row.try_get::<String, _>("author")?.as_str() {
                            "orchestrator" => ReplyKind::Message,
                            "user" => ReplyKind::UserMessage,
                            "pull_request" => ReplyKind::PullRequestEvents,
                            other => {
                                return Err(corrupt(format!("unknown message author {other:?}")));
                            }
                        },
                        other => return Err(corrupt(format!("unknown reply kind {other:?}"))),
                    };
                    let text = row.try_get("text")?;
                    Ok(PendingReply {
                        id: row.try_get("id")?,
                        record_id: row.try_get("record_id")?,
                        answer_changed: row.try_get("answer_changed")?,
                        kind,
                        question: row.try_get("question")?,
                        text,
                    })
                })
                .collect()
        })
    }

    /// Starts the resume of a waiting task, in one transaction: a new `Spawning` session of
    /// the waiting attempt that continues `agent_session_id`, the attempt and the task back to
    /// `Running`, and the named replies marked delivered by that session.
    pub fn begin_resume(
        &self,
        task_id: &str,
        session: &Session,
        agent_session_id: &str,
        replies: &[(i64, Option<i64>)],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, session, agent_session_id) = (
            task_id.to_owned(),
            session.clone(),
            agent_session_id.to_owned(),
        );
        let replies = replies.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if waiting_attempt(&mut transaction, &task_id)
                .await?
                .as_deref()
                != Some(session.attempt_id.as_str())
            {
                return Err(WaitError::NotWaiting.into());
            }
            let pr_capped: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pull_request_watch \
                 WHERE task_id = ? AND watch_state = 'capped')",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            if pr_capped {
                return Err(WaitError::NotWaiting.into());
            }
            // Inactive watches and cloud-owned pull request events cannot resume a local worker.
            let only_held: bool = sqlx::query_scalar(concat!(
                "SELECT EXISTS (SELECT 1 FROM task_messages WHERE task_id = ? AND delivered_session_id IS NULL) \
                 AND NOT EXISTS (SELECT 1 FROM task_messages m WHERE m.task_id = ? AND m.delivered_session_id IS NULL \
                     AND NOT (m.author = 'pull_request' AND EXISTS (SELECT 1 FROM pull_request_watch w \
                         WHERE w.task_id = m.task_id AND w.watch_state <> 'active'))",
                local_replies_only!(),
                ")",
            ))
            .bind(&task_id)
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            if only_held {
                return Err(WaitError::NotWaiting.into());
            }
            check_delivery_replies(&mut transaction, &task_id, &replies, true).await?;
            add_delivery_session(&mut transaction, &task_id, &session, Some(&agent_session_id))
                .await?;
            set_attempt_state(
                &mut transaction,
                &task_id,
                &session.attempt_id,
                AttemptState::Running,
            )
            .await?;
            mark_delivery_replies(&mut transaction, &task_id, &session.id, &replies).await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::ResumeStarted).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Starts a babysit session of a finished task, in one transaction: a `Spawning` session of the task's
    /// latest attempt, and the named pull request replies marked delivered by it. The task keeps its state
    /// and no attempt changes. Refused unless the task is finished, its latest attempt is the session's,
    /// no session of it runs, and the undelivered pull request replies are exactly `reply_ids`.
    pub fn begin_babysit(
        &self,
        task_id: &str,
        session: &Session,
        reply_ids: &[i64],
    ) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, session) = (task_id.to_owned(), session.clone());
        let reply_ids = reply_ids.to_vec();
        let (starting, running) = (
            encode(&SessionState::Spawning)?,
            encode(&SessionState::Running)?,
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if current_task_state(&mut transaction, &task_id).await? != TaskState::Succeeded {
                return Err(WaitError::NotWaiting.into());
            }
            let latest: Option<String> = sqlx::query_scalar(
                "SELECT id FROM attempts WHERE task_id = ? ORDER BY attempt_number DESC LIMIT 1",
            )
            .bind(&task_id)
            .fetch_optional(&mut *transaction)
            .await?;
            if latest.as_deref() != Some(session.attempt_id.as_str()) {
                return Err(WaitError::NotWaiting.into());
            }
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM sessions WHERE task_id = ? AND state IN (?, ?))",
            )
            .bind(&task_id)
            .bind(&starting)
            .bind(&running)
            .fetch_one(&mut *transaction)
            .await?;
            if live {
                return Err(WaitError::NotWaiting.into());
            }
            // A stop, a settled pull request, or a question can land after the scheduler read eligibility, so the
            // babysit's eligibility is checked again here, in the same transaction (DPES-1295).
            let open_pull_request: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pull_requests p WHERE p.task_id = ? AND p.state = 'open' \
                 AND NOT EXISTS (SELECT 1 FROM cloud_first_delivered_pull_requests owned WHERE owned.task_id = p.task_id))",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            let watch_active: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM pull_request_watch WHERE task_id = ? AND watch_state <> 'active')",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            let questioned: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
                 AND state = 'active' AND subject_id = ?)",
            )
            .bind(&task_id)
            .fetch_one(&mut *transaction)
            .await?;
            if !open_pull_request || !watch_active || questioned {
                return Err(WaitError::NotWaiting.into());
            }
            let undelivered: BTreeSet<i64> = sqlx::query_scalar::<_, i64>(concat!(
                "SELECT m.id FROM task_messages m WHERE m.task_id = ? AND m.author = 'pull_request' \
                 AND m.delivered_session_id IS NULL",
                local_replies_only!(),
            ))
            .bind(&task_id)
            .fetch_all(&mut *transaction)
            .await?
            .into_iter()
            .collect();
            if undelivered != reply_ids.iter().copied().collect::<BTreeSet<i64>>() {
                return Err(WaitError::ReplyChanged.into());
            }
            sqlx::query(
                "INSERT INTO sessions (id, task_id, attempt_id, adapter, state) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&session.id)
            .bind(&task_id)
            .bind(&session.attempt_id)
            .bind(&session.adapter)
            .bind(encode(&session.state)?)
            .execute(&mut *transaction)
            .await?;
            let payload = serde_json::json!({
                "session_id": &session.id,
                "attempt_id": &session.attempt_id,
                "state": session.state,
            });
            append_durable_event(
                &mut transaction,
                &task_id,
                Some(&session.id),
                "session.created",
                &payload,
            )
            .await?;
            for id in &reply_ids {
                let marked = sqlx::query(
                    "UPDATE task_messages SET delivered_session_id = ? \
                     WHERE id = ? AND task_id = ? AND delivered_session_id IS NULL",
                )
                .bind(&session.id)
                .bind(id)
                .bind(&task_id)
                .execute(&mut *transaction)
                .await?
                .rows_affected();
                if marked != 1 {
                    return Err(WaitError::UnknownReply.into());
                }
            }
            bump_task_version(&mut transaction, &task_id).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Fails a waiting task that cannot resume, in one transaction: the waiting attempt ends
    /// `Failed` with `reason` and the task `Failed`, so it can be retried. Its replies stay
    /// undelivered and its questions stay as they are.
    pub fn fail_waiting_task(&self, task_id: &str, reason: &str) -> Result<(), StoreError> {
        validate_task_id(task_id)?;
        let (task_id, reason) = (task_id.to_owned(), reason.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let Some(attempt_id) = waiting_attempt(&mut transaction, &task_id).await? else {
                return Err(WaitError::NotWaiting.into());
            };
            attempt_transition(AttemptState::Waiting, AttemptState::Failed)?;
            sqlx::query(
                "UPDATE attempts SET state = ?, failure_reason = ? WHERE task_id = ? AND id = ?",
            )
            .bind(encode(&AttemptState::Failed)?)
            .bind(&reason)
            .bind(&task_id)
            .bind(&attempt_id)
            .execute(&mut *transaction)
            .await?;
            bump_task_version(&mut transaction, &task_id).await?;
            let payload = serde_json::json!({
                "attempt_id": &attempt_id,
                "state": AttemptState::Failed,
                "failure_reason_available": true,
            });
            append_durable_event(
                &mut transaction,
                &task_id,
                None,
                "attempt.state_changed",
                &payload,
            )
            .await?;
            apply_task_event_in(&mut transaction, &task_id, TaskEvent::ExecutionFailed).await?;
            transaction.commit().await?;
            Ok(())
        })
    }
}

/// The attempt number of the status directory an attempt reports to, and whether the attempt is
/// a follow-up: follows `continues_attempt_id` back to the attempt that made the directory.
async fn status_root(
    pool: &sqlx::SqlitePool,
    task_id: &str,
    attempt_id: &str,
) -> Result<(i64, bool), StoreError> {
    let mut attempt = attempt_id.to_owned();
    let mut follow_up = false;
    loop {
        let (number, previous): (i64, Option<String>) = sqlx::query_as(
            "SELECT attempt_number, continues_attempt_id FROM attempts \
             WHERE task_id = ? AND id = ?",
        )
        .bind(task_id)
        .bind(&attempt)
        .fetch_one(pool)
        .await?;
        match previous {
            Some(previous) => {
                follow_up = true;
                attempt = previous;
            }
            None => return Ok((number, follow_up)),
        }
    }
}

/// The agent session an attempt last ran, with the agent it ran as. A follow-up attempt has run
/// nothing yet, so it takes the session of the attempt it continues, and so on back along the chain.
async fn last_agent_session(
    connection: &mut sqlx::SqliteConnection,
    task_id: &str,
    attempt_id: &str,
) -> Result<Option<(String, String)>, StoreError> {
    let mut attempt = attempt_id.to_owned();
    loop {
        let session: Option<(String, String)> = sqlx::query_as(
            "SELECT agent_session_id, adapter FROM sessions WHERE task_id = ? AND attempt_id = ? \
             AND agent_session_id IS NOT NULL ORDER BY sequence DESC LIMIT 1",
        )
        .bind(task_id)
        .bind(&attempt)
        .fetch_optional(&mut *connection)
        .await?;
        if session.is_some() {
            return Ok(session);
        }
        let previous: Option<Option<String>> = sqlx::query_scalar(
            "SELECT continues_attempt_id FROM attempts WHERE task_id = ? AND id = ?",
        )
        .bind(task_id)
        .bind(&attempt)
        .fetch_optional(&mut *connection)
        .await?;
        match previous.flatten() {
            Some(previous) => attempt = previous,
            None => return Ok(None),
        }
    }
}

/// Parks a finished task for a user's message, in the caller's transaction: a new `Waiting`
/// attempt that continues the newest attempt's agent session, the task back to `Waiting`, and
/// the task visible again if it was archived. Returns the new attempt's id. A task whose runs
/// never reported an agent session has nothing to continue ([`WaitError::NoSession`]).
async fn reopen_finished(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    slot_returned: bool,
) -> Result<String, StoreError> {
    let (previous, number): (String, i64) = sqlx::query_as(
        "SELECT id, attempt_number FROM attempts WHERE task_id = ? \
         ORDER BY attempt_number DESC LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(WaitError::NoSession)?;
    let mut cursor = Some(previous.clone());
    let mut has_session = false;
    while let Some(attempt) = cursor {
        has_session = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS (SELECT 1 FROM sessions WHERE task_id = ? AND attempt_id = ? \
             AND agent_session_id IS NOT NULL)",
        )
        .bind(task_id)
        .bind(&attempt)
        .fetch_one(&mut **transaction)
        .await?
            == 1;
        if has_session {
            break;
        }
        cursor = sqlx::query_scalar::<_, Option<String>>(
            "SELECT continues_attempt_id FROM attempts WHERE task_id = ? AND id = ?",
        )
        .bind(task_id)
        .bind(&attempt)
        .fetch_one(&mut **transaction)
        .await?;
    }
    if !has_session {
        return Err(WaitError::NoSession.into());
    }
    let attempt_id = format!("{task_id}-attempt-{}", number + 1);
    sqlx::query(
        "INSERT INTO attempts \
         (id, task_id, attempt_number, state, continues_attempt_id, fresh_workspace) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&attempt_id)
    .bind(task_id)
    .bind(number + 1)
    .bind(encode(&AttemptState::Waiting)?)
    .bind(&previous)
    .bind(i64::from(slot_returned))
    .execute(&mut **transaction)
    .await?;
    let payload = serde_json::json!({
        "attempt_id": &attempt_id,
        "attempt_number": number + 1,
        "state": AttemptState::Waiting,
    });
    append_durable_event(transaction, task_id, None, "attempt.created", &payload).await?;
    apply_task_event_in(transaction, task_id, TaskEvent::FollowUpRequested).await?;
    sqlx::query("UPDATE tasks SET archived_at = NULL WHERE id = ?")
        .bind(task_id)
        .execute(&mut **transaction)
        .await?;
    Ok(attempt_id)
}

/// The text a message may carry: a pull request message has its own, larger limit.
pub(crate) fn check_message_text(author: MessageAuthor, text: &str) -> Result<(), StoreError> {
    let checked = match author {
        MessageAuthor::PullRequest => orchestrator_core::question::check_pull_request_text(text),
        MessageAuthor::Orchestrator | MessageAuthor::User => {
            orchestrator_core::question::check_reply(text)
        }
    };
    checked.map_err(|_| WaitError::BadLine)?;
    Ok(())
}

/// Writes one `message` row and returns its id. The caller holds the transaction and decides the limits.
pub(crate) async fn insert_message(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    attempt_id: Option<&str>,
    key: &str,
    text: &str,
    author: MessageAuthor,
    pull_request_head_sha: Option<&str>,
) -> Result<i64, StoreError> {
    let result = sqlx::query(
        "INSERT INTO task_messages (task_id, attempt_id, kind, text, message_key, author, pull_request_head_sha) \
         VALUES (?, ?, 'message', ?, ?, ?, ?)",
    )
    .bind(task_id)
    .bind(attempt_id)
    .bind(text)
    .bind(key)
    .bind(author.as_str())
    .bind(pull_request_head_sha)
    .execute(&mut **transaction)
    .await?;
    Ok(result.last_insert_rowid())
}

/// The base64 text of `bytes` bytes of data, padding included.
fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

/// Whether a message may carry pictures in this state: a waiting task, or a finished one that reopens to resume.
fn takes_pictures(state: &TaskState) -> bool {
    matches!(
        state,
        TaskState::Waiting
            | TaskState::Succeeded
            | TaskState::Failed
            | TaskState::VerificationFailed
            | TaskState::Cancelled
    )
}

/// Writes the pictures of one message, numbered from one in the order sent.
async fn insert_images(
    transaction: &mut Transaction<'_, Sqlite>,
    message_id: i64,
    images: &[TaskMessageImage],
) -> Result<(), StoreError> {
    for (position, image) in (1_i64..).zip(images) {
        sqlx::query(
            "INSERT INTO task_message_images (message_id, position, mime_type, data) \
             VALUES (?, ?, ?, ?)",
        )
        .bind(message_id)
        .bind(position)
        .bind(image.mime_type.as_str())
        .bind(image.data.as_slice())
        .execute(&mut **transaction)
        .await?;
    }
    Ok(())
}

pub(crate) async fn message_queued(
    transaction: &mut Transaction<'_, Sqlite>,
    key: &str,
) -> Result<bool, StoreError> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT 1 FROM task_messages WHERE message_key = ?")
            .bind(key)
            .fetch_optional(&mut **transaction)
            .await?
            .is_some(),
    )
}

/// The waiting attempt of a waiting task, or `None` when the task does not wait.
pub(crate) async fn waiting_attempt(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<Option<String>, StoreError> {
    if current_task_state(transaction, task_id).await? != TaskState::Waiting {
        return Ok(None);
    }
    let attempt: Option<String> = sqlx::query_scalar(
        "SELECT id FROM attempts WHERE task_id = ? AND state = ? \
         ORDER BY attempt_number DESC LIMIT 1",
    )
    .bind(task_id)
    .bind(encode(&AttemptState::Waiting)?)
    .fetch_optional(&mut **transaction)
    .await?;
    match attempt {
        Some(attempt) => Ok(Some(attempt)),
        None => Err(corrupt(format!(
            "task {task_id:?} waits with no waiting attempt"
        ))),
    }
}

/// Queues a closing reply for a waiting worker or for the task's first launch. An amendment
/// supplies `can_resume` to queue a correction only if the actual session can take it.
pub(crate) async fn queue_question_reply(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    question_id: &str,
    kind: crate::sqlite_questions::ClosingKind,
    author: &str,
    can_resume: Option<WorkerResumeCheck>,
) -> Result<bool, StoreError> {
    let (state, cloud, permission): (String, bool, Option<String>) = sqlx::query_as(
        "SELECT state, COALESCE(placement, json_extract(contract_json, '$.execution_target')) IS 'cloud', \
         json_extract(contract_json, '$.permission') FROM tasks WHERE id = ?",
    )
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?;
    if cloud {
        // A reopened hold from before cloud retraction was refused must not release the task
        // with a replacement answer the cloud worker cannot read.
        if can_resume.is_none() && kind == crate::sqlite_questions::ClosingKind::Answer {
            let retracted: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM decision_answers WHERE hold_id = ? AND kind = 'retract')",
            )
            .bind(question_id)
            .fetch_one(&mut **transaction)
            .await?;
            if retracted {
                return Err(crate::sqlite_questions::QuestionError::AnswerDeliveryUnsupported.into());
            }
        }
        return Ok(false);
    }
    let state = decode(&state)?;
    let attempt_id = match state {
        TaskState::Created | TaskState::Queued => None,
        TaskState::Waiting => waiting_attempt(transaction, task_id).await?,
        TaskState::Running if can_resume.is_some() => {
            let attempt = sqlx::query_scalar(
                "SELECT id FROM attempts WHERE task_id = ? AND state = ? \
                 ORDER BY attempt_number DESC LIMIT 1",
            )
            .bind(task_id)
            .bind(encode(&AttemptState::Running)?)
            .fetch_optional(&mut **transaction)
            .await?;
            let Some(attempt) = attempt else {
                return Ok(false);
            };
            Some(attempt)
        }
        _ => return Ok(false),
    };
    if let (Some(can_resume), Some(attempt)) = (can_resume, &attempt_id) {
        let adapter = if state == TaskState::Running {
            sqlx::query_scalar(
                "SELECT adapter FROM sessions WHERE task_id = ? AND attempt_id = ? \
                 ORDER BY sequence DESC LIMIT 1",
            )
            .bind(task_id)
            .bind(attempt)
            .fetch_optional(&mut **transaction)
            .await?
        } else {
            last_agent_session(transaction, task_id, attempt)
                .await?
                .map(|(_, adapter)| adapter)
        };
        let permission = match permission {
            None => PermissionLevel::default(),
            Some(permission) => PermissionLevel::parse(&permission)
                .ok_or_else(|| corrupt(format!("unknown permission level {permission:?}")))?,
        };
        if !adapter.is_some_and(|adapter| can_resume(&adapter, permission)) {
            return Ok(false);
        }
    }
    let inserted = sqlx::query(
        "INSERT INTO task_messages (task_id, attempt_id, kind, question_id, author) \
         SELECT ?, ?, ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM task_messages \
           WHERE question_id = ? AND delivered_session_id IS NULL)",
    )
    .bind(task_id)
    .bind(attempt_id)
    .bind(kind.as_str())
    .bind(question_id)
    .bind(author)
    .bind(question_id)
    .execute(&mut **transaction)
    .await?;
    if inserted.rows_affected() != 0 {
        bump_task_version(transaction, task_id).await?;
    }
    Ok(true)
}

async fn raise_worker_question(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    question: &WorkerQuestion,
) -> Result<(), StoreError> {
    let existing: Option<String> =
        sqlx::query_scalar("SELECT subject_id FROM decision_holds WHERE id = ?")
            .bind(&question.id)
            .fetch_optional(&mut **transaction)
            .await?;
    if let Some(subject) = existing {
        return if subject == task_id {
            Ok(())
        } else {
            Err(crate::sqlite_questions::QuestionError::IdInUse.into())
        };
    }
    if let Some(key) = &question.key {
        let open: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM decision_holds WHERE subject_kind = 'question' AND state = 'active' \
             AND subject_id = ? AND question_key = ?",
        )
        .bind(task_id)
        .bind(key)
        .fetch_optional(&mut **transaction)
        .await?;
        if open.is_some() {
            return Ok(());
        }
    }
    let (stance_raw, monitoring): (String, String) = sqlx::query_as(
        "SELECT question_stance, monitoring_mode FROM orchestrator_settings WHERE id = 1",
    )
    .fetch_one(&mut **transaction)
    .await?;
    let stance = orchestrator_core::question::QuestionStance::parse(&stance_raw)
        .ok_or_else(|| corrupt(format!("unknown question stance {stance_raw:?}")))?;
    let has_coordinator: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM workstream_tasks WHERE task_id = ?)")
            .bind(task_id)
            .fetch_one(&mut **transaction)
            .await?;
    // With monitoring off no orchestrator turn runs, so nothing would answer: the user must see it.
    let routing = if monitoring == "off" {
        orchestrator_core::question::QuestionRouting::User
    } else {
        let base = orchestrator_core::question::initial_question_routing(stance, has_coordinator);
        held_tier_at_raise(transaction, task_id, base).await?
    };
    sqlx::query(
        "INSERT INTO decision_holds \
         (id, subject_kind, subject_id, set_by, question, options_json, question_key, routing, \
          stance, routed_at_ms) \
         VALUES (?, 'question', ?, ?, ?, '[]', ?, ?, ?, CAST(strftime('%s', 'now') AS INTEGER) * 1000)",
    )
    .bind(&question.id)
    .bind(task_id)
    .bind(QuestionRaiser::Worker.as_str())
    .bind(&question.question)
    .bind(&question.key)
    .bind(routing.as_str())
    .bind(stance.as_str())
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

/// The tier that holds a new question of `task_id`: `base`, unless the task's workstream is
/// suspended or archived, or the workstream above it is, and then the first tier above that can
/// act. A task with no workstream keeps `base`.
async fn held_tier_at_raise(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    base: orchestrator_core::question::QuestionRouting,
) -> Result<orchestrator_core::question::QuestionRouting, StoreError> {
    let workstream: Option<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT ws.state, p.id IS NOT NULL, p.state \
         FROM workstream_tasks wt \
         JOIN workstreams ws ON ws.id = wt.workstream_id \
         LEFT JOIN workstreams p ON p.id = ws.parent_id \
         WHERE wt.task_id = ?",
    )
    .bind(task_id)
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((state, has_parent, parent_state)) = workstream else {
        return Ok(base);
    };
    Ok(orchestrator_core::question::holding_tier(
        base,
        has_parent != 0,
        |tier| match tier {
            orchestrator_core::question::QuestionRouting::DispatchingOrchestrator => {
                state == "active"
            }
            orchestrator_core::question::QuestionRouting::ParentWorkstream => {
                parent_state.as_deref() == Some("active")
            }
            orchestrator_core::question::QuestionRouting::GlobalOrchestrator
            | orchestrator_core::question::QuestionRouting::User => true,
        },
    ))
}

pub(crate) async fn set_session_state(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    session_id: &str,
    state: SessionState,
) -> Result<(), StoreError> {
    let current: String =
        sqlx::query_scalar("SELECT state FROM sessions WHERE task_id = ? AND id = ?")
            .bind(task_id)
            .bind(session_id)
            .fetch_optional(&mut **transaction)
            .await?
            .ok_or_else(|| StoreError::NoSession {
                session_id: session_id.to_owned(),
                task_id: task_id.to_owned(),
            })?;
    let current: SessionState = decode(&current)?;
    if current.is_terminal() {
        return Err(StoreError::TerminalSession {
            session_id: session_id.to_owned(),
            state: current,
        });
    }
    session_transition(current, state)?;
    sqlx::query("UPDATE sessions SET state = ? WHERE task_id = ? AND id = ?")
        .bind(encode(&state)?)
        .bind(task_id)
        .bind(session_id)
        .execute(&mut **transaction)
        .await?;
    bump_task_version(transaction, task_id).await?;
    let payload = serde_json::json!({"session_id": session_id, "state": state});
    append_durable_event(
        transaction,
        task_id,
        Some(session_id),
        "session.state_changed",
        &payload,
    )
    .await
}

pub(crate) async fn set_attempt_state(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
    attempt_id: &str,
    state: AttemptState,
) -> Result<(), StoreError> {
    let current: String =
        sqlx::query_scalar("SELECT state FROM attempts WHERE task_id = ? AND id = ?")
            .bind(task_id)
            .bind(attempt_id)
            .fetch_optional(&mut **transaction)
            .await?
            .ok_or_else(|| StoreError::NoAttempt {
                attempt_id: attempt_id.to_owned(),
                task_id: task_id.to_owned(),
            })?;
    let current: AttemptState = decode(&current)?;
    if current.is_terminal() {
        return Err(StoreError::TerminalAttempt {
            attempt_id: attempt_id.to_owned(),
            state: current,
        });
    }
    attempt_transition(current, state)?;
    sqlx::query("UPDATE attempts SET state = ? WHERE task_id = ? AND id = ?")
        .bind(encode(&state)?)
        .bind(task_id)
        .bind(attempt_id)
        .execute(&mut **transaction)
        .await?;
    bump_task_version(transaction, task_id).await?;
    let payload = serde_json::json!({"attempt_id": attempt_id, "state": state});
    append_durable_event(
        transaction,
        task_id,
        None,
        "attempt.state_changed",
        &payload,
    )
    .await
}
