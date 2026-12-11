//! User decisions (DPES-1108 phase 3, migration 0064).
//!
//! A question for the user is a `decision_holds` row of subject kind `question`, bound to a
//! task. The orchestrator raises one through an approved `decision.ask`; a later phase raises
//! one when a worker reports that it needs a decision ([`QuestionRaiser::Worker`]). While a
//! question is open its task does not start (the scheduler reads [`SqliteStore::tasks_with_open_questions`]).
//!
//! Answers, reconciles, deferrals, amendments and retractions are append-only `decision_answers`
//! records. Only an answer or a reconcile closes a question, and only a retract reopens it.
//! A deferral leaves the question open and hides it until its day ends, by the caller's clock.

use std::fmt;
use std::io;

use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::question::{
    check_question_detailed, check_reply, QuestionOption, QuestionRouting, QuestionStance,
};
use orchestrator_core::task::{SessionState, TaskState};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};

use crate::sqlite_conversations::corrupt;
use crate::sqlite_holds::end_of_day_ms;
use crate::sqlite_ops::{bump_task_version, decode, encode};
use crate::sqlite_record::DecisionRecord;
use crate::sqlite_worker_status::WorkerResumeCheck;
use crate::{SqliteStore, StoreError};

/// 2100-01-01 in milliseconds; migration 0064 bounds `until_ms` by the same number.
const MAX_UNTIL_MS: i64 = 4_102_444_800_000;
const CAP_QUESTION_KEY: &str = "pr-cap";
const CLOSED_PR_QUESTION_KEY: &str = "pr-closed";
const COLUMNS: &str = "id, subject_id, set_by, state, created_at, question, options_json, \
     question_key, question_scope, question_turn_id, recommended_option, routing, stance, routed_at_ms";

/// Who raised a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionRaiser {
    /// The orchestrator, through an approved `decision.ask`.
    Orchestrator,
    /// The task's own worker, when it reports that it needs a decision.
    Worker,
}

impl QuestionRaiser {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Orchestrator => "orchestrator",
            Self::Worker => "worker",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "orchestrator" => Some(Self::Orchestrator),
            "worker" => Some(Self::Worker),
            _ => None,
        }
    }
}

/// How a question was closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosingKind {
    /// The user's own words.
    Answer,
    /// Evidence that the question no longer matters. Never reads as the user's answer.
    Reconcile,
}

impl ClosingKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Reconcile => "reconcile",
        }
    }
}

/// The record that closed a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionClosing {
    pub kind: ClosingKind,
    /// Exactly as given: the answer or the evidence.
    pub text: String,
    pub recorded_at: String,
    pub recorded_by: String,
    pub amended: bool,
    pub record_id: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecisionQuestion {
    pub id: String,
    /// The task this question is bound to, or `None` for a conversation-scoped question.
    pub task_id: Option<String>,
    /// The conversation scope (`conversation:global` or `conversation:workstream:...`) that raised
    /// this question, if any.
    pub scope: Option<String>,
    /// The conversation turn that raised this question via `decision.ask`, if any.
    pub turn_id: Option<String>,
    pub question: String,
    pub options: Vec<QuestionOption>,
    /// Optional 0-based index into `options` marking the recommended choice.
    pub recommended: Option<usize>,
    pub key: Option<String>,
    pub raised_by: QuestionRaiser,
    /// Which tier currently owns this question (`dispatching_orchestrator`, `global_orchestrator`, or `user`).
    pub routing: QuestionRouting,
    /// The stance in force when the question was raised. Escalation follows this, not the setting now.
    pub stance: QuestionStance,
    /// When the question reached its current tier, in Unix milliseconds. Idle escalation measures from it.
    pub routed_at_ms: i64,
    pub created_at: String,
    /// `None` while the question is open.
    pub closing: Option<QuestionClosing>,
    /// The newest non-deferral record, including a retraction on an open question.
    pub revision_record_id: Option<i64>,
    /// The newest deferral, as `YYYY-MM-DD` and the end of that UTC day in milliseconds. It
    /// hides an open question while `until_ms` is after the caller's clock.
    pub deferred_until: Option<(String, i64)>,
}

impl DecisionQuestion {
    /// The `decision_holds.subject_id` backing this question: the task id, or the conversation
    /// scope for a conversation-scoped question.
    pub fn subject_id(&self) -> &str {
        self.task_id
            .as_deref()
            .or(self.scope.as_deref())
            .unwrap_or_default()
    }
}

impl DecisionQuestion {
    pub fn is_open(&self) -> bool {
        self.closing.is_none()
    }

    pub fn answer_is_revisable(&self) -> bool {
        !matches!(
            self.key.as_deref(),
            Some(CAP_QUESTION_KEY | CLOSED_PR_QUESTION_KEY)
        ) && self.closing.as_ref().is_some_and(|closing| {
            closing.kind == ClosingKind::Answer && closing.recorded_by == "user"
        })
    }

    /// Whether a deferral hides the question at `now_ms`.
    pub fn is_deferred_at(&self, now_ms: i64) -> bool {
        self.is_open()
            && self
                .deferred_until
                .as_ref()
                .is_some_and(|(_, until_ms)| *until_ms > now_ms)
    }
}

/// Why the store refused a question write. Carried inside a `StoreError::Io` of kind
/// `InvalidInput`; [`QuestionError::of`] reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionError {
    /// The question id or the task id is empty or too long.
    BadId,
    /// The question, its options or its key break a rule of `orchestrator_core::question`.
    BadQuestion,
    /// The answer or the evidence is blank, too long or holds a refused character.
    BadReply,
    /// The deferral date is not a real `YYYY-MM-DD` before 2100 with its UTC day end.
    BadDate,
    /// The deferral ends before the caller's clock.
    NotInFuture,
    /// The task does not exist.
    NoTask,
    /// The question is closed already.
    Closed,
    /// There is no user answer that may be revised.
    NotRevisable,
    /// A live task must stop before its answer can be retracted.
    TaskRunning,
    /// The task is no longer in a state where a question can hold it.
    TaskNotRetractable,
    /// Cloud workers do not receive decision replies.
    AnswerDeliveryUnsupported,
    /// A question with this id exists and is not the one being raised.
    IdInUse,
    /// The task has a question its worker raised that is still open, so its report may not
    /// be relayed yet.
    WorkerQuestionOpen,
}

impl fmt::Display for QuestionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::BadId => {
                "the question id and the task id must be 1 to 128 and 1 to 160 characters"
            }
            Self::BadQuestion => "the question, its options or its key are not accepted",
            Self::BadReply => "the answer or the evidence is not accepted",
            Self::BadDate => "the date must be a real YYYY-MM-DD before 2100 with its UTC day end",
            Self::NotInFuture => "the deferral must end after now",
            Self::NoTask => "the task does not exist",
            Self::Closed => "the question is closed",
            Self::NotRevisable => "the question does not have a revisable user answer",
            Self::TaskRunning => "the task must stop before its answer can be retracted",
            Self::TaskNotRetractable => "the task cannot be held for a new answer",
            Self::AnswerDeliveryUnsupported => "cloud workers cannot receive a replacement answer",
            Self::IdInUse => "a question with this id already exists",
            Self::WorkerQuestionOpen => "the task has an open question for the user",
        })
    }
}

impl std::error::Error for QuestionError {}

impl From<QuestionError> for StoreError {
    fn from(error: QuestionError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl QuestionError {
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

impl SqliteStore {
    /// Raises a question for the user on `task_id`, in one transaction. The id names the
    /// question; a repeat with the same id and task returns the stored question unchanged.
    /// With a `key`, an open question of the same task and key is returned unchanged
    /// whatever its wording, so asking again does not ask twice. The task may be in any
    /// state; while the question is open the task does not start.
    pub fn raise_question(
        &self,
        id: &str,
        task_id: &str,
        question: &str,
        options: &[String],
        key: Option<&str>,
        raised_by: QuestionRaiser,
    ) -> Result<DecisionQuestion, StoreError> {
        let wrapped: Vec<QuestionOption> =
            options.iter().cloned().map(QuestionOption::from).collect();
        self.raise_question_detailed(
            id,
            Some(task_id),
            None,
            None,
            question,
            &wrapped,
            None,
            key,
            raised_by,
            QuestionRouting::User,
            QuestionStance::AlwaysAskUser,
        )
    }

    /// Raises a question bound to either `task_id` or `scope` (when `task_id` is `None`),
    /// recording optional structured options, recommended index, conversation scope and turn id.
    /// `routing` and `stance` are stored as given: the tier that owns the question, and the stance it
    /// was raised under, which never changes afterwards.
    #[allow(clippy::too_many_arguments)]
    pub fn raise_question_detailed(
        &self,
        id: &str,
        task_id: Option<&str>,
        scope: Option<&str>,
        turn_id: Option<&str>,
        question: &str,
        options: &[QuestionOption],
        recommended: Option<usize>,
        key: Option<&str>,
        raised_by: QuestionRaiser,
        routing: QuestionRouting,
        stance: QuestionStance,
    ) -> Result<DecisionQuestion, StoreError> {
        let (subject_id, is_task) = match (task_id, scope) {
            (Some(tid), _) => (tid, true),
            (None, Some(sc)) if sc.starts_with("conversation:") => (sc, false),
            _ => return Err(QuestionError::BadId.into()),
        };
        if !(1..=128).contains(&id.chars().count())
            || !(1..=160).contains(&subject_id.chars().count())
        {
            return Err(QuestionError::BadId.into());
        }
        if let Some(sc) = scope {
            if !(1..=256).contains(&sc.chars().count()) {
                return Err(QuestionError::BadId.into());
            }
        }
        if let Some(tid) = turn_id {
            if !(1..=128).contains(&tid.chars().count()) {
                return Err(QuestionError::BadId.into());
            }
        }
        check_question_detailed(question, options, recommended, key)
            .map_err(|_| QuestionError::BadQuestion)?;
        let options_json = serde_json::to_string(options)
            .map_err(|_| corrupt("question options do not serialize".to_owned()))?;
        let (id, subject_id, question) =
            (id.to_owned(), subject_id.to_owned(), question.to_owned());
        let scope = scope.map(str::to_owned);
        let turn_id = turn_id.map(str::to_owned);
        let key = key.map(str::to_owned);
        let recommended_i64 = recommended.map(|i| i64::try_from(i).unwrap_or(i64::MAX));
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(found) = read_question(&mut transaction, &id).await? {
                return if found.subject_id() == subject_id {
                    Ok(found)
                } else {
                    Err(QuestionError::IdInUse.into())
                };
            }
            if let Some(key) = &key {
                let open = sqlx::query_scalar::<_, String>(
                    "SELECT id FROM decision_holds WHERE subject_kind = 'question' \
                     AND state = 'active' AND subject_id = ? AND question_key = ?",
                )
                .bind(&subject_id)
                .bind(key)
                .fetch_optional(&mut *transaction)
                .await?;
                if let Some(open) = open {
                    return read_question(&mut transaction, &open)
                        .await?
                        .ok_or_else(|| corrupt("the open question is missing".to_owned()));
                }
            }
            if is_task {
                let task = sqlx::query_scalar::<_, i64>("SELECT 1 FROM tasks WHERE id = ?")
                    .bind(&subject_id)
                    .fetch_optional(&mut *transaction)
                    .await?;
                if task.is_none() {
                    return Err(QuestionError::NoTask.into());
                }
            } else {
                let conversation =
                    sqlx::query_scalar::<_, i64>("SELECT 1 FROM conversations WHERE id = ?")
                        .bind(&subject_id)
                        .fetch_optional(&mut *transaction)
                        .await?;
                if conversation.is_none() {
                    return Err(QuestionError::NoTask.into());
                }
            }
            sqlx::query(
                "INSERT INTO decision_holds \
                 (id, subject_kind, subject_id, set_by, question, options_json, question_key, \
                  question_scope, question_turn_id, recommended_option, routing, stance, routed_at_ms) \
                 VALUES (?, 'question', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, CAST(strftime('%s', 'now') AS INTEGER) * 1000)",
            )
            .bind(&id)
            .bind(&subject_id)
            .bind(raised_by.as_str())
            .bind(&question)
            .bind(&options_json)
            .bind(&key)
            .bind(&scope)
            .bind(&turn_id)
            .bind(recommended_i64)
            .bind(routing.as_str())
            .bind(stance.as_str())
            .execute(&mut *transaction)
            .await?;
            let saved = read_question(&mut transaction, &id)
                .await?
                .ok_or_else(|| corrupt("the question just raised is missing".to_owned()))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// Closes an open question with the user's answer, stored exactly as given. A closed
    /// question is `Closed`; an unknown id is `RecordNotFound`.
    pub fn answer_question(
        &self,
        question_id: &str,
        answer: &str,
    ) -> Result<DecisionQuestion, StoreError> {
        self.close_question(question_id, ClosingKind::Answer, answer, "user", None)
    }

    /// Closes an open question with an orchestrator's answer and queues the reply for the worker.
    ///
    /// `audit` is the decision-log row for the answer. It is written in the closing transaction, so
    /// the question is never closed without its record.
    pub fn answer_question_as_orchestrator(
        &self,
        question_id: &str,
        answer: &str,
        audit: &DecisionRecord,
    ) -> Result<DecisionQuestion, StoreError> {
        self.close_question(
            question_id,
            ClosingKind::Answer,
            answer,
            "orchestrator",
            Some(audit),
        )
    }

    /// Appends replacement words without discarding the old answer. The flag says whether
    /// the amendment is history only. `can_resume` checks the actual adapter while the store
    /// holds the write transaction, so it must not call back into the store.
    pub fn amend_question(
        &self,
        question_id: &str,
        answer: &str,
        can_resume: fn(&str, PermissionLevel) -> bool,
    ) -> Result<(DecisionQuestion, bool), StoreError> {
        check_reply(answer).map_err(|_| QuestionError::BadReply)?;
        self.revise_question(question_id, Some((answer, can_resume)), 0)
    }

    /// Appends a retraction and reopens the original hold in the same transaction.
    pub fn retract_question(
        &self,
        question_id: &str,
        now_ms: i64,
    ) -> Result<(DecisionQuestion, bool), StoreError> {
        self.revise_question(question_id, None, now_ms)
    }

    /// Checks the same store rules as retraction without reopening the hold.
    pub fn question_retraction_eligibility(
        &self,
        question: &DecisionQuestion,
    ) -> Result<(), StoreError> {
        let id = question.id.clone();
        self.call_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let question = read_question(&mut transaction, &id)
                .await?
                .ok_or_else(|| StoreError::RecordNotFound {
                    entity: "decision question",
                    id,
                })?;
            check_retractable(&mut transaction, &question).await
        })
    }

    fn revise_question(
        &self,
        question_id: &str,
        amendment: Option<(&str, WorkerResumeCheck)>,
        now_ms: i64,
    ) -> Result<(DecisionQuestion, bool), StoreError> {
        let question_id = question_id.to_owned();
        let amendment = amendment.map(|(answer, can_resume)| (answer.to_owned(), can_resume));
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let question = read_question(&mut transaction, &question_id)
                .await?
                .ok_or_else(|| StoreError::RecordNotFound {
                    entity: "decision question",
                    id: question_id.clone(),
                })?;
            if amendment.is_none() {
                check_retractable(&mut transaction, &question).await?;
            } else if !question.answer_is_revisable() {
                return Err(QuestionError::NotRevisable.into());
            }
            let mut history_only = false;
            let consumed = if amendment.is_none() && question.task_id.is_some() {
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM task_messages WHERE question_id = ?1 \
                     AND delivered_session_id IS NOT NULL) \
                     AND NOT EXISTS(SELECT 1 FROM task_messages WHERE question_id = ?1 \
                     AND delivered_session_id IS NULL)",
                )
                .bind(&question_id)
                .fetch_one(&mut *transaction)
                .await?
            } else {
                false
            };
            let kind = if amendment.is_some() { "amend" } else { "retract" };
            let record = sqlx::query(
                "INSERT INTO decision_answers (hold_id, kind, text, recorded_by) \
                 VALUES (?, ?, ?, 'user')",
            )
            .bind(&question_id)
            .bind(kind)
            .bind(amendment.as_ref().map(|(answer, _)| answer.as_str()))
            .execute(&mut *transaction)
            .await?
            .last_insert_rowid();
            if amendment.is_none() {
                sqlx::query(
                    "UPDATE decision_holds SET state = 'active', released_at = NULL, \
                     routing = 'user', routed_at_ms = ? WHERE id = ?",
                )
                .bind(now_ms)
                .bind(&question_id)
                .execute(&mut *transaction)
                .await?;
            }
            if let Some(task_id) = &question.task_id {
                if let Some((_, can_resume)) = amendment {
                    history_only = !crate::sqlite_worker_status::queue_question_reply(
                        &mut transaction,
                        task_id,
                        &question_id,
                        ClosingKind::Answer,
                        "user",
                        Some(can_resume),
                    )
                    .await?;
                }
                bump_task_version(&mut transaction, task_id).await?;
            } else {
                queue_conversation_revision(&mut transaction, &question, Some(record)).await?;
            }
            let saved = read_question(&mut transaction, &question_id)
                .await?
                .ok_or_else(|| corrupt("the revised question is missing".to_owned()))?;
            transaction.commit().await?;
            Ok((saved, history_only || consumed))
        })
    }

    /// Moves an open question to a higher routing tier (e.g. dispatching orchestrator -> global
    /// orchestrator -> user).
    ///
    /// The move happens only while the question is still held at `from`, so two escalations cannot
    /// both succeed. `audit` is written in the same transaction as the move.
    pub fn escalate_question(
        &self,
        question_id: &str,
        from: QuestionRouting,
        to: QuestionRouting,
        audit: &DecisionRecord,
    ) -> Result<DecisionQuestion, StoreError> {
        let question_id = question_id.to_owned();
        let audit = audit.clone();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            open_question(&mut transaction, &question_id).await?;
            let routed_at_ms = i64::try_from(audit.created_at_ms).unwrap_or(i64::MAX);
            let moved = sqlx::query(
                "UPDATE decision_holds SET routing = ?, routed_at_ms = ? \
                 WHERE id = ? AND subject_kind = 'question' AND state = 'active' AND routing = ?",
            )
            .bind(to.as_str())
            .bind(routed_at_ms)
            .bind(&question_id)
            .bind(from.as_str())
            .execute(&mut *transaction)
            .await?;
            if moved.rows_affected() != 1 {
                return Err(QuestionError::Closed.into());
            }
            crate::sqlite_record::insert_decision(&mut transaction, &audit).await?;
            let saved = read_question(&mut transaction, &question_id)
                .await?
                .ok_or_else(|| corrupt("the escalated question is missing".to_owned()))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// Closes an open question as moot, with evidence that it no longer matters.
    /// The record says reconcile, never answer.
    pub fn reconcile_question(
        &self,
        question_id: &str,
        evidence: &str,
    ) -> Result<DecisionQuestion, StoreError> {
        self.close_question(question_id, ClosingKind::Reconcile, evidence, "user", None)
    }

    /// Defers an open question to the end of `until_date` (UTC), which `until_ms` must be and
    /// which must be after `now_ms`. The question stays open and its task stays held; it is
    /// only hidden from the list until then. A newer deferral replaces an older one by being
    /// newer; none is changed. Range limits (today to 60 days) belong to the caller.
    pub fn defer_question(
        &self,
        question_id: &str,
        until_date: &str,
        until_ms: i64,
        now_ms: i64,
    ) -> Result<DecisionQuestion, StoreError> {
        if end_of_day_ms(until_date) != Some(until_ms) || until_ms > MAX_UNTIL_MS {
            return Err(QuestionError::BadDate.into());
        }
        if until_ms <= now_ms {
            return Err(QuestionError::NotInFuture.into());
        }
        let (question_id, until_date) = (question_id.to_owned(), until_date.to_owned());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            open_question(&mut transaction, &question_id).await?;
            sqlx::query(
                "INSERT INTO decision_answers (hold_id, kind, until_date, until_ms, recorded_by) \
                 VALUES (?, 'defer', ?, ?, 'user')",
            )
            .bind(&question_id)
            .bind(&until_date)
            .bind(until_ms)
            .execute(&mut *transaction)
            .await?;
            let saved = read_question(&mut transaction, &question_id)
                .await?
                .ok_or_else(|| corrupt("the deferred question is missing".to_owned()))?;
            transaction.commit().await?;
            Ok(saved)
        })
    }

    /// One question by id, open or closed.
    pub fn decision_question(
        &self,
        question_id: &str,
    ) -> Result<Option<DecisionQuestion>, StoreError> {
        let question_id = question_id.to_owned();
        self.call_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            read_question(&mut transaction, &question_id).await
        })
    }

    /// Most recent current user answers, including amended answers. Reconciles and open
    /// questions do not appear here.
    pub fn recent_answered_questions(
        &self,
        limit: u32,
    ) -> Result<Vec<DecisionQuestion>, StoreError> {
        self.call_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let ids = sqlx::query_scalar::<_, String>(
                "SELECT a.hold_id FROM decision_answers a JOIN decision_holds h ON h.id = a.hold_id \
                 WHERE h.state = 'released' AND a.kind IN ('answer', 'amend') AND a.recorded_by = 'user' \
                 AND a.id = (SELECT id FROM decision_answers WHERE hold_id = a.hold_id \
                    AND kind <> 'defer' ORDER BY id DESC LIMIT 1) ORDER BY a.id DESC LIMIT ?",
            )
            .bind(limit.min(50))
            .fetch_all(&mut *transaction)
            .await?;
            read_questions(&mut transaction, ids).await
        })
    }

    /// Latest undelivered decisions, with idle conversations first.
    pub fn pending_conversation_question_revisions(
        &self,
        limit: u32,
    ) -> Result<Vec<DecisionQuestion>, StoreError> {
        self.pending_conversation_question_revisions_page(None, false, 0, limit)
            .map(|(_, questions)| questions)
    }

    /// One page of undelivered decisions after `(after_running, after_record_id)`, ordered with
    /// idle conversations first and then by `record_id`. When `subject_id` is `Some`, filters to
    /// that single conversation before pagination and hydration. Returns the cursor of the last
    /// returned row (when non-empty) alongside the questions so callers can advance past skipped
    /// entries.
    pub fn pending_conversation_question_revisions_page(
        &self,
        subject_id: Option<&str>,
        after_running: bool,
        after_record_id: i64,
        limit: u32,
    ) -> Result<(Option<(bool, i64)>, Vec<DecisionQuestion>), StoreError> {
        let subject_id = subject_id.map(str::to_owned);
        let after_running = i64::from(after_running);
        self.call_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let rows = sqlx::query_as::<_, (String, i64, i64)>(
                "WITH candidates AS ( \
                    SELECT d.hold_id, d.record_id, \
                           EXISTS (SELECT 1 FROM conversation_turns t \
                                   WHERE t.conversation_id = h.subject_id \
                                     AND t.state = 'running') AS running \
                    FROM conversation_question_revisions d \
                    JOIN decision_holds h ON h.id = d.hold_id \
                    WHERE d.record_id = (SELECT id FROM decision_answers \
                       WHERE hold_id = d.hold_id AND kind <> 'defer' ORDER BY id DESC LIMIT 1) \
                    AND (? IS NULL OR h.subject_id = ?) \
                    AND (h.subject_id = 'conversation:global' OR EXISTS (SELECT 1 FROM workstreams w \
                        WHERE h.subject_id = 'conversation:workstream:' || w.id AND w.state <> 'archived')) \
                 ) \
                 SELECT hold_id, running, record_id FROM candidates \
                 WHERE running > ? OR (running = ? AND record_id > ?) \
                 ORDER BY running, record_id LIMIT ?",
            )
            .bind(&subject_id)
            .bind(&subject_id)
            .bind(after_running)
            .bind(after_running)
            .bind(after_record_id)
            .bind(limit.min(50))
            .fetch_all(&mut *transaction)
            .await?;
            let next = rows.last().map(|(_, running, record_id)| (*running != 0, *record_id));
            let ids = rows.into_iter().map(|(id, _, _)| id).collect();
            let questions = read_questions(&mut transaction, ids).await?;
            Ok((next, questions))
        })
    }

    pub fn mark_conversation_question_revision_delivered(
        &self,
        record_id: i64,
    ) -> Result<(), StoreError> {
        self.call(move |pool| async move {
            sqlx::query("DELETE FROM conversation_question_revisions WHERE record_id = ?")
                .bind(record_id)
                .execute(&pool)
                .await?;
            Ok(())
        })
    }

    /// Every open question routed to the user, deferred or not, oldest first. This is `decisions.list`.
    pub fn open_questions(&self) -> Result<Vec<DecisionQuestion>, StoreError> {
        self.open_questions_for_routing(QuestionRouting::User)
    }

    /// Every open question currently routed to `routing`, oldest first.
    pub fn open_questions_for_routing(
        &self,
        routing: QuestionRouting,
    ) -> Result<Vec<DecisionQuestion>, StoreError> {
        let routing = routing.as_str();
        self.call_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let ids = sqlx::query_scalar::<_, String>(
                "SELECT id FROM decision_holds WHERE subject_kind = 'question' \
                 AND state = 'active' AND routing = ? ORDER BY rowid",
            )
            .bind(routing)
            .fetch_all(&mut *transaction)
            .await?;
            read_questions(&mut transaction, ids).await
        })
    }

    /// Under "always decide and log" (DPES-1108 Section G), each open question an orchestrator raised
    /// that sits in the user's review queue goes back to the tier that raised it: the global
    /// orchestrator for a global or unscoped question, else the dispatching one. Its stance becomes
    /// always_decide, so escalating it to the user is refused from now on. The questions in `keep`
    /// stay with the user, as does any question already raised under always_decide. Returns how many
    /// moved.
    pub fn reroute_open_orchestrator_questions_for_always_decide(
        &self,
        keep: &[String],
    ) -> Result<u64, StoreError> {
        let keep = keep.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let rows = sqlx::query_as::<_, (String, String)>(
                "SELECT id, stance FROM decision_holds WHERE subject_kind = 'question' \
                 AND state = 'active' AND set_by = 'orchestrator' AND routing = 'user' \
                 ORDER BY rowid",
            )
            .fetch_all(&mut *transaction)
            .await?;
            let mut moved = 0;
            for (id, stance) in rows.iter().filter(|(id, _)| !keep.contains(id)) {
                // Migration 0116 rejects updating `stance` when it is already `always_decide`,
                // so legacy user-routed rows created under always_decide update `routing` only.
                let sql = if stance == "always_decide" {
                    "UPDATE decision_holds SET routed_at_ms = CAST(strftime('%s', 'now') AS INTEGER) * 1000, \
                     routing = CASE \
                     WHEN question_scope IS NULL OR question_scope = 'conversation:global' \
                     THEN 'global_orchestrator' ELSE 'dispatching_orchestrator' END \
                     WHERE id = ? AND subject_kind = 'question' AND state = 'active' AND routing = 'user'"
                } else {
                    "UPDATE decision_holds SET stance = 'always_decide', \
                     routed_at_ms = CAST(strftime('%s', 'now') AS INTEGER) * 1000, routing = CASE \
                     WHEN question_scope IS NULL OR question_scope = 'conversation:global' \
                     THEN 'global_orchestrator' ELSE 'dispatching_orchestrator' END \
                     WHERE id = ? AND subject_kind = 'question' AND state = 'active' AND routing = 'user'"
                };
                moved += sqlx::query(sql)
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?
                    .rows_affected();
            }
            transaction.commit().await?;
            Ok(moved)
        })
    }

    /// The ids of the tasks that have an open question, deferred or not: the tasks the
    /// scheduler holds back.
    pub fn tasks_with_open_questions(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, StoreError> {
        self.call_read(|pool| async move {
            let ids = sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT subject_id FROM decision_holds \
                 WHERE subject_kind = 'question' AND state = 'active' \
                 AND subject_id NOT LIKE 'conversation:%'",
            )
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// Maps each requested task id that exists in `tasks` to its `project_id` in one query,
    /// without loading attempts, sessions, or audit events.
    pub fn task_project_ids(
        &self,
        task_ids: &[String],
    ) -> Result<std::collections::HashMap<String, String>, StoreError> {
        let unique: Vec<String> = task_ids
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique.is_empty() {
            return Ok(std::collections::HashMap::new());
        }
        self.call_read(move |pool| async move {
            let mut out = std::collections::HashMap::with_capacity(unique.len());
            for chunk in unique.chunks(200) {
                let placeholders = std::iter::repeat_n("?", chunk.len())
                    .collect::<Vec<_>>()
                    .join(", ");
                let sql = format!("SELECT id, project_id FROM tasks WHERE id IN ({placeholders})");
                let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
                for id in chunk {
                    query = query.bind(id);
                }
                let rows = query.fetch_all(&pool).await?;
                for row in rows {
                    let id: String = row.try_get("id")?;
                    let project_id: String = row.try_get("project_id")?;
                    out.insert(id, project_id);
                }
            }
            Ok(out)
        })
    }

    fn close_question(
        &self,
        question_id: &str,
        kind: ClosingKind,
        text: &str,
        recorded_by: &'static str,
        audit: Option<&DecisionRecord>,
    ) -> Result<DecisionQuestion, StoreError> {
        check_reply(text).map_err(|_| QuestionError::BadReply)?;
        let (question_id, text) = (question_id.to_owned(), text.to_owned());
        let audit = audit.cloned();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            open_question(&mut transaction, &question_id).await?;
            let record = sqlx::query(
                "INSERT INTO decision_answers (hold_id, kind, text, recorded_by) \
                 VALUES (?, ?, ?, ?)",
            )
            .bind(&question_id)
            .bind(kind.as_str())
            .bind(&text)
            .bind(recorded_by)
            .execute(&mut *transaction)
            .await?
            .last_insert_rowid();
            sqlx::query(
                "UPDATE decision_holds SET state = 'released', released_at = CURRENT_TIMESTAMP \
                 WHERE id = ? AND subject_kind = 'question' AND state = 'active'",
            )
            .bind(&question_id)
            .execute(&mut *transaction)
            .await?;
            if let Some(audit) = &audit {
                crate::sqlite_record::insert_decision(&mut transaction, audit).await?;
            }
            let saved = read_question(&mut transaction, &question_id)
                .await?
                .ok_or_else(|| corrupt("the closed question is missing".to_owned()))?;
            if let Some(task_id) = &saved.task_id {
                // The daemon handles the pr-cap choice itself.
                if saved.key.as_deref() != Some(CAP_QUESTION_KEY) {
                    crate::sqlite_worker_status::queue_question_reply(
                        &mut transaction,
                        task_id,
                        &question_id,
                        kind,
                        recorded_by,
                        None,
                    )
                    .await?;
                }
            } else {
                let to_deliver =
                    (kind == ClosingKind::Answer && recorded_by == "user").then_some(record);
                queue_conversation_revision(&mut transaction, &saved, to_deliver).await?;
            }
            transaction.commit().await?;
            Ok(saved)
        })
    }
}

async fn queue_conversation_revision(
    transaction: &mut Transaction<'_, Sqlite>,
    question: &DecisionQuestion,
    record: Option<i64>,
) -> Result<(), StoreError> {
    let scope = question.subject_id();
    if scope == "conversation:global" || scope.starts_with("conversation:workstream:") {
        let record = if let (Some(record), Some(id)) = (record, scope.strip_prefix("conversation:workstream:")) {
            let writable: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM workstreams WHERE id = ? AND state <> 'archived')",
            )
            .bind(id)
            .fetch_one(&mut **transaction)
            .await?;
            writable.then_some(record)
        } else {
            record
        };
        if let Some(record) = record {
            sqlx::query(
                "INSERT INTO conversation_question_revisions (hold_id, record_id) VALUES (?, ?) \
                 ON CONFLICT(hold_id) DO UPDATE SET record_id = excluded.record_id",
            )
            .bind(&question.id)
            .bind(record)
            .execute(&mut **transaction)
            .await?;
        } else {
            sqlx::query("DELETE FROM conversation_question_revisions WHERE hold_id = ?")
                .bind(&question.id)
                .execute(&mut **transaction)
                .await?;
        }
    }
    Ok(())
}

async fn check_retractable(
    transaction: &mut Transaction<'_, Sqlite>,
    question: &DecisionQuestion,
) -> Result<(), StoreError> {
    if !question.answer_is_revisable() {
        return Err(QuestionError::NotRevisable.into());
    }
    let mut must_stop = false;
    if let Some(task_id) = &question.task_id {
        let (state, cloud, live): (String, bool, bool) = sqlx::query_as(
            "SELECT state, COALESCE(placement, json_extract(contract_json, '$.execution_target')) IS 'cloud', \
             EXISTS (SELECT 1 FROM sessions WHERE task_id = ?1 AND state IN (?2, ?3)) \
             FROM tasks WHERE id = ?1",
        )
        .bind(task_id)
        .bind(encode(&SessionState::Spawning)?)
        .bind(encode(&SessionState::Running)?)
        .fetch_optional(&mut **transaction)
        .await?
        .ok_or_else(|| StoreError::NotFound(task_id.clone()))?;
        if cloud {
            return Err(QuestionError::AnswerDeliveryUnsupported.into());
        }
        match decode(&state)? {
            TaskState::Running => must_stop = true,
            TaskState::Created | TaskState::Queued | TaskState::Waiting => must_stop = live,
            _ => return Err(QuestionError::TaskNotRetractable.into()),
        }
    }
    if let Some(key) = &question.key {
        let duplicate = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
             AND state = 'active' AND subject_id = ? AND question_key = ?)",
        )
        .bind(question.subject_id())
        .bind(key)
        .fetch_one(&mut **transaction)
        .await?;
        if duplicate {
            return Err(QuestionError::IdInUse.into());
        }
    }
    if must_stop {
        return Err(QuestionError::TaskRunning.into());
    }
    Ok(())
}

pub(crate) async fn refuse_open_task_question(
    transaction: &mut Transaction<'_, Sqlite>,
    task_id: &str,
) -> Result<(), StoreError> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM decision_holds WHERE subject_kind = 'question' \
         AND state = 'active' AND subject_id = ?)",
    )
    .bind(task_id)
    .fetch_one(&mut **transaction)
    .await?;
    if open {
        return Err(crate::WaitError::QuestionOpen.into());
    }
    Ok(())
}

/// Whether `task_id` has an open question its worker raised. A scout's report is not relayed
/// while it has one (`mark_task_report_relayed`), and no candidate is recorded while it has one
/// (`apply_task_event_in`, DPES-1108 phase 4).
pub(crate) async fn worker_question_open(
    connection: &mut SqliteConnection,
    task_id: &str,
) -> Result<bool, StoreError> {
    Ok(sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM decision_holds WHERE subject_kind = 'question' AND state = 'active' \
         AND set_by = 'worker' AND subject_id = ? LIMIT 1",
    )
    .bind(task_id)
    .fetch_optional(connection)
    .await?
    .is_some())
}

/// Fails unless `question_id` names an open question: `RecordNotFound` for no question,
/// `Closed` for a closed one.
async fn open_question(
    connection: &mut SqliteConnection,
    question_id: &str,
) -> Result<(), StoreError> {
    match read_question(connection, question_id).await? {
        None => Err(StoreError::RecordNotFound {
            entity: "decision question",
            id: question_id.to_owned(),
        }),
        Some(question) if !question.is_open() => Err(QuestionError::Closed.into()),
        Some(_) => Ok(()),
    }
}

async fn read_questions(
    connection: &mut SqliteConnection,
    ids: Vec<String>,
) -> Result<Vec<DecisionQuestion>, StoreError> {
    let mut questions = Vec::with_capacity(ids.len());
    for id in ids {
        questions.push(
            read_question(connection, &id)
                .await?
                .ok_or_else(|| corrupt("a listed question is missing".to_owned()))?,
        );
    }
    Ok(questions)
}

async fn read_question(
    connection: &mut SqliteConnection,
    question_id: &str,
) -> Result<Option<DecisionQuestion>, StoreError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        // Safe assert: `COLUMNS` is a fixed list of column names; the id is bound.
        "SELECT {COLUMNS} FROM decision_holds WHERE id = ? AND subject_kind = 'question'"
    )))
    .bind(question_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut question = question_from_row(&row)?;
    let closing = sqlx::query(
        "SELECT id, kind, text, recorded_at, recorded_by FROM decision_answers \
         WHERE hold_id = ? AND kind <> 'defer' ORDER BY id DESC LIMIT 1",
    )
    .bind(question_id)
    .fetch_optional(&mut *connection)
    .await?;
    if let Some(row) = closing {
        let record_id = row.try_get("id")?;
        question.revision_record_id = Some(record_id);
        let kind: String = row.try_get("kind")?;
        if kind != "retract" {
            question.closing = Some(QuestionClosing {
                kind: if kind == "reconcile" {
                    ClosingKind::Reconcile
                } else {
                    ClosingKind::Answer
                },
                text: row.try_get("text")?,
                recorded_at: crate::instant::instant(&row, "recorded_at")?,
                recorded_by: row.try_get("recorded_by")?,
                amended: kind == "amend",
                record_id,
            });
        }
    }
    let state: String = row.try_get("state")?;
    if (state == "active") != question.closing.is_none() {
        return Err(corrupt(format!(
            "question {question_id:?} state and record disagree"
        )));
    }
    let deferral = sqlx::query(
        "SELECT until_date, until_ms FROM decision_answers \
         WHERE hold_id = ?1 AND kind = 'defer' AND id > COALESCE((SELECT id FROM decision_answers \
           WHERE hold_id = ?1 AND kind = 'retract' ORDER BY id DESC LIMIT 1), 0) \
         ORDER BY id DESC LIMIT 1",
    )
    .bind(question_id)
    .fetch_optional(&mut *connection)
    .await?;
    question.deferred_until = deferral
        .map(|row| -> Result<(String, i64), StoreError> {
            Ok((row.try_get("until_date")?, row.try_get("until_ms")?))
        })
        .transpose()?;
    Ok(Some(question))
}

fn question_from_row(row: &SqliteRow) -> Result<DecisionQuestion, StoreError> {
    let set_by: String = row.try_get("set_by")?;
    let routing_raw: String = row.try_get("routing")?;
    let stance_raw: String = row.try_get("stance")?;
    let options_json: String = row.try_get("options_json")?;
    let subject_id: String = row.try_get("subject_id")?;
    let question_scope: Option<String> = row.try_get("question_scope")?;
    let question_turn_id: Option<String> = row.try_get("question_turn_id")?;
    let recommended_option: Option<i64> = row.try_get("recommended_option")?;
    let recommended = recommended_option
        .map(|v| usize::try_from(v).map_err(|_| corrupt("negative recommended_option".to_owned())))
        .transpose()?;
    let (task_id, scope) = if subject_id.starts_with("conversation:") {
        (None, question_scope.or(Some(subject_id)))
    } else {
        (Some(subject_id), question_scope)
    };
    Ok(DecisionQuestion {
        id: row.try_get("id")?,
        task_id,
        scope,
        turn_id: question_turn_id,
        question: row.try_get("question")?,
        options: serde_json::from_str(&options_json)
            .map_err(|_| corrupt("question options are not a list of options".to_owned()))?,
        recommended,
        key: row.try_get("question_key")?,
        raised_by: QuestionRaiser::parse(&set_by)
            .ok_or_else(|| corrupt(format!("unknown question raiser {set_by:?}")))?,
        routing: QuestionRouting::parse(&routing_raw)
            .ok_or_else(|| corrupt(format!("unknown question routing {routing_raw:?}")))?,
        stance: QuestionStance::parse(&stance_raw)
            .ok_or_else(|| corrupt(format!("unknown question stance {stance_raw:?}")))?,
        routed_at_ms: row.try_get("routed_at_ms")?,
        created_at: crate::instant::instant(&row, "created_at")?,
        closing: None,
        revision_record_id: None,
        deferred_until: None,
    })
}
