//! Workstream coordinators as domain orchestrators (DPES-1108 phase 7, migration 0071).
//!
//! A coordinator owns the tasks made in its conversation and answers to the global orchestrator
//! only through `coordinator_reports`. Work reaches it as a routed request whose id is the
//! correlation id. The rules the migration's triggers hold are checked here first, so a refusal
//! is a typed [`CoordinatorError`] and not a bare database error:
//!
//! - work is routed only from the conversation that may route it, to an active coordinator;
//! - a coordinator report comes only from that coordinator's own conversation;
//! - a routed request is open until a report with verb `answer` names it, and has one answer;
//! - a task linked to a workstream serves one routed request of that workstream, written once.

use std::fmt;
use std::io;

use orchestrator_core::charter::{self, ReportVerb};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

use crate::sqlite_conversations::{corrupt, ConversationTarget};
use crate::{SqliteStore, StoreError};

/// Task states that count as open work a coordinator owns, as stored (JSON text). A failed task
/// runs nothing until a retry, so it is not open.
pub(crate) const OPEN_TASK_STATES: &str =
    "('\"Created\"', '\"Queued\"', '\"Running\"', '\"Waiting\"', '\"Verifying\"')";

/// Why the store refused a coordinator write. Carried inside a `StoreError::Io` of kind
/// `InvalidInput`; [`CoordinatorError::of`] reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorError {
    /// The workstream has no active coordinator.
    NotActive,
    /// The coordinator owns unfinished tasks or an unanswered routed request.
    OpenWork,
    /// An automatic wake route would add work to a coordinator with an unanswered request.
    RouteRequestStillOpen,
    /// The request is unknown, of another workstream, or already answered.
    RequestNotOpen,
    /// The proposal named as the origin is not an approved proposal of the conversation that may
    /// make this record.
    WrongOrigin,
    /// A text field breaks a rule of `orchestrator_core::charter`.
    BadText,
    /// The task is of another workstream, or already has another owner.
    WrongOwner,
    /// Global routed work to a sub-workstream. Its parent routes to it, so the parent stays in
    /// the loop.
    SubWorkstreamDirectRoute,
}

impl fmt::Display for CoordinatorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotActive => "the workstream has no active coordinator",
            Self::OpenWork => "the coordinator owns unfinished work",
            Self::RouteRequestStillOpen => "the coordinator already has an unanswered request",
            Self::RequestNotOpen => "the routed request is not open in this workstream",
            Self::WrongOrigin => "the record does not come from a conversation that may make it",
            Self::BadText => "a coordinator text field is not accepted",
            Self::WrongOwner => "the task cannot be owned by this coordinator",
            Self::SubWorkstreamDirectRoute => {
                "work is routed to a sub-workstream by its parent workstream, not by Global"
            }
        })
    }
}

impl std::error::Error for CoordinatorError {}

impl From<CoordinatorError> for StoreError {
    fn from(error: CoordinatorError) -> Self {
        StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error))
    }
}

impl CoordinatorError {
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

/// A durable fact the daemon writes for a coordinator-owned task. Never agent text: the daemon
/// renders each from its verb and the task when it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorFact {
    /// The task left a candidate for review.
    TaskReady,
    /// The task left a report.
    ReportReady,
    TaskDone,
    TaskFailed,
    /// The task's worker is blocked and waits for help.
    WorkerBlocked,
    /// A question about the task waits for the user.
    QuestionRaised,
    /// The user answered or settled a question about the task.
    QuestionAnswered,
    /// The task's pull request merged.
    Merged,
}

impl CoordinatorFact {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TaskReady => "task_ready",
            Self::ReportReady => "report_ready",
            Self::TaskDone => "task_done",
            Self::TaskFailed => "task_failed",
            Self::WorkerBlocked => "worker_blocked",
            Self::QuestionRaised => "question_raised",
            Self::QuestionAnswered => "question_answered",
            Self::Merged => "merged",
        }
    }
}

/// Which coordinator owns a routed request, report, or task supervision channel.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CoordinatorTarget {
    Workstream(String),
}

impl CoordinatorTarget {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Workstream(_) => "workstream",
        }
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Workstream(id) => id,
        }
    }

    pub fn workstream_id(&self) -> Option<&str> {
        match self {
            Self::Workstream(id) => Some(id.as_str()),
        }
    }

    pub fn conversation_target(&self) -> ConversationTarget {
        match self {
            Self::Workstream(id) => ConversationTarget::Workstream(id.clone()),
        }
    }

    pub fn scope_id(&self) -> String {
        self.conversation_target().id()
    }

    fn decode(kind: &str, id: String) -> Result<Self, StoreError> {
        match kind {
            "workstream" => Ok(Self::Workstream(id)),
            other => Err(corrupt(format!("unknown coordinator target_kind {other}"))),
        }
    }
}

/// One routed request. `answered` is whether a report with verb `answer` names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutedRequest {
    pub id: String,
    pub target: CoordinatorTarget,
    pub work: String,
    pub origin_proposal_id: String,
    pub answered: bool,
    pub created_at: String,
}

/// One report on the parent channel. `author` is `daemon` or `coordinator`; `verb` is a
/// [`CoordinatorFact`] name for the daemon and a [`ReportVerb`] name for the coordinator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoordinatorReport {
    pub id: String,
    pub target: CoordinatorTarget,
    pub author: String,
    pub verb: String,
    pub request_id: Option<String>,
    pub task_id: Option<String>,
    pub key: Option<String>,
    pub note: Option<String>,
    pub detail: Option<String>,
    pub source_transition: Option<i64>,
    pub created_at: String,
}

/// A durable fact to record. `id` is derived from the event that caused it, so recording it
/// again changes nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewCoordinatorFact {
    pub id: String,
    pub target: CoordinatorTarget,
    pub fact: CoordinatorFact,
    pub task_id: String,
    pub key: Option<String>,
    pub detail: Option<String>,
    pub source_transition: Option<i64>,
}

fn decode_request(row: &SqliteRow) -> Result<RoutedRequest, StoreError> {
    let kind: String = row.try_get("target_kind")?;
    let target_id: String = row.try_get("target_id")?;
    let target = CoordinatorTarget::decode(&kind, target_id)?;
    Ok(RoutedRequest {
        id: row.try_get("id")?,
        target,
        work: row.try_get("work")?,
        origin_proposal_id: row.try_get("origin_proposal_id")?,
        answered: row.try_get::<i64, _>("answered")? == 1,
        created_at: crate::instant::instant(&row, "created_at")?,
    })
}

fn decode_report(row: &SqliteRow) -> Result<CoordinatorReport, StoreError> {
    let kind: String = row.try_get("target_kind")?;
    let target_id: String = row.try_get("target_id")?;
    let target = CoordinatorTarget::decode(&kind, target_id)?;
    Ok(CoordinatorReport {
        id: row.try_get("id")?,
        target,
        author: row.try_get("author")?,
        verb: row.try_get("verb")?,
        request_id: row.try_get("request_id")?,
        task_id: row.try_get("task_id")?,
        key: row.try_get("report_key")?,
        note: row.try_get("note")?,
        detail: row.try_get("detail")?,
        source_transition: row.try_get("source_transition")?,
        created_at: crate::instant::instant(&row, "created_at")?,
    })
}

const REQUEST_COLUMNS: &str =
    "r.id, r.target_kind, r.target_id, r.work, r.origin_proposal_id, r.created_at, \
     EXISTS (SELECT 1 FROM coordinator_reports c WHERE c.request_id = r.id AND c.verb = 'answer') \
     AS answered";

const REPORT_COLUMNS: &str =
    "id, target_kind, target_id, author, verb, request_id, task_id, report_key, note, detail, \
     source_transition, created_at";
async fn load_request(
    connection: &mut SqliteConnection,
    id: &str,
) -> Result<Option<RoutedRequest>, StoreError> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM routed_requests r \
         WHERE r.id = ? AND r.target_kind = 'workstream'"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(connection)
        .await?
        .as_ref()
        .map(decode_request)
        .transpose()
}

async fn open_request_id(
    connection: &mut SqliteConnection,
    target: &CoordinatorTarget,
) -> Result<Option<String>, StoreError> {
    Ok(sqlx::query_scalar(
        "SELECT r.id FROM routed_requests r \
         JOIN workstreams w ON w.id = r.target_id \
         WHERE r.target_kind = ? AND r.target_id = ? AND w.state <> 'archived' \
           AND NOT EXISTS (SELECT 1 FROM coordinator_reports c \
                           WHERE c.request_id = r.id AND c.verb = 'answer') \
         ORDER BY r.rowid LIMIT 1",
    )
    .bind(target.kind())
    .bind(target.id())
    .fetch_optional(connection)
    .await?)
}

/// The conversation that may route work to `target`: Global for a top-level workstream, and the
/// parent workstream's own conversation for a sub-workstream. A target that does not exist
/// reads as Global, so the caller's active check names it.
async fn route_origin_scope(
    connection: &mut SqliteConnection,
    target: &CoordinatorTarget,
) -> Result<String, StoreError> {
    let global = ConversationTarget::Global.id();
    let CoordinatorTarget::Workstream(workstream_id) = target;
    let parent: Option<Option<String>> =
        sqlx::query_scalar("SELECT parent_id FROM workstreams WHERE id = ?")
            .bind(workstream_id)
            .fetch_optional(&mut *connection)
            .await?;
    Ok(match parent.flatten() {
        Some(parent_id) => ConversationTarget::Workstream(parent_id).id(),
        None => global,
    })
}

/// Refuses unless `proposal_id` is an approved or executed proposal of `kind` in `scope`.
async fn require_origin(
    connection: &mut SqliteConnection,
    proposal_id: &str,
    kind: &str,
    scope: &str,
) -> Result<(), StoreError> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM action_proposals WHERE id = ? AND kind = ? AND scope = ? \
         AND state IN ('approved', 'executed')",
    )
    .bind(proposal_id)
    .bind(kind)
    .bind(scope)
    .fetch_optional(&mut *connection)
    .await?;
    found
        .map(|_| ())
        .ok_or_else(|| CoordinatorError::WrongOrigin.into())
}

async fn require_active_target(
    connection: &mut SqliteConnection,
    target: &CoordinatorTarget,
) -> Result<(), StoreError> {
    let CoordinatorTarget::Workstream(workstream_id) = target;
    let state: Option<String> = sqlx::query_scalar("SELECT state FROM workstreams WHERE id = ?")
        .bind(workstream_id)
        .fetch_optional(&mut *connection)
        .await?;
    match state.as_deref() {
        Some("archived") => Err(CoordinatorError::NotActive.into()),
        Some(_) => Ok(()),
        None => Err(StoreError::NotFound(workstream_id.clone())),
    }
}

/// Associates `task_id`, linked to `workstream_id`, with the open routed request `request_id` of that
/// workstream, within the caller's transaction. Idempotent on the same request; another is refused.
pub(crate) async fn set_task_request_in(
    connection: &mut SqliteConnection,
    task_id: &str,
    workstream_id: &str,
    request_id: &str,
) -> Result<(), StoreError> {
    let linked: Option<String> =
        sqlx::query_scalar("SELECT workstream_id FROM workstream_tasks WHERE task_id = ?")
            .bind(task_id)
            .fetch_optional(&mut *connection)
            .await?;
    if linked.as_deref() != Some(workstream_id) {
        return Err(CoordinatorError::WrongOwner.into());
    }
    let current: Option<Option<String>> =
        sqlx::query_scalar("SELECT routed_request_id FROM tasks WHERE id = ?")
            .bind(task_id)
            .fetch_optional(&mut *connection)
            .await?;
    let current = current.ok_or_else(|| StoreError::NotFound(task_id.to_owned()))?;
    if current.as_deref() == Some(request_id) {
        return Ok(());
    }
    if current.is_some() {
        return Err(CoordinatorError::WrongOwner.into());
    }
    let target = CoordinatorTarget::Workstream(workstream_id.to_owned());
    require_active_target(connection, &target).await?;
    let open = load_request(connection, request_id)
        .await?
        .is_some_and(|found| found.target == target && !found.answered);
    if !open {
        return Err(CoordinatorError::RequestNotOpen.into());
    }
    sqlx::query("UPDATE tasks SET routed_request_id = ? WHERE id = ?")
        .bind(request_id)
        .bind(task_id)
        .execute(&mut *connection)
        .await?;
    Ok(())
}

/// Whether `workstream_id` owns unfinished routed tasks or a sub-workstream that is not archived.
/// The same test as the archive trigger.
pub(crate) async fn workstream_has_open_work(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> Result<bool, StoreError> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 FROM workstream_tasks wt \
                          JOIN tasks t ON t.id = wt.task_id \
                          JOIN routed_requests r ON r.id = t.routed_request_id \
                          WHERE wt.workstream_id = ?1 \
                            AND r.target_kind = 'workstream' AND r.target_id = ?1 \
                            AND t.state IN {OPEN_TASK_STATES}) \
             OR EXISTS (SELECT 1 FROM workstreams c \
                          WHERE c.parent_id = ?1 AND c.state <> 'archived')"
    );
    let open: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(workstream_id)
        .fetch_one(connection)
        .await?;
    Ok(open == 1)
}

impl SqliteStore {
    /// Records work routed to a workstream coordinator. `origin_proposal_id` must be an
    /// approved `coordinator.route` proposal of the global conversation, or, for a sub-workstream,
    /// of its parent workstream's conversation. Idempotent on `id`.
    pub fn create_routed_request_for_target(
        &self,
        id: &str,
        target: &CoordinatorTarget,
        work: &str,
        origin_proposal_id: &str,
    ) -> Result<RoutedRequest, StoreError> {
        if !charter::is_request_id(id) || !charter::check_routed_work(work) {
            return Err(CoordinatorError::BadText.into());
        }
        let (id, target, work, origin) = (
            id.to_owned(),
            target.clone(),
            work.to_owned(),
            origin_proposal_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            if let Some(found) = load_request(&mut transaction, &id).await? {
                transaction.commit().await?;
                return Ok(found);
            }
            let scope = route_origin_scope(&mut transaction, &target).await?;
            if let Err(refusal) =
                require_origin(&mut transaction, &origin, "coordinator.route", &scope).await
            {
                // Global's own route to a sub-workstream has a code of its own.
                let global = ConversationTarget::Global.id();
                if scope != global
                    && require_origin(&mut transaction, &origin, "coordinator.route", &global)
                        .await
                        .is_ok()
                {
                    return Err(CoordinatorError::SubWorkstreamDirectRoute.into());
                }
                return Err(refusal);
            }
            require_active_target(&mut transaction, &target).await?;
            let approved_by_wake: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM action_proposal_events \
                 WHERE proposal_id = ? AND to_state = 'approved' AND actor = 'wake')",
            )
            .bind(&origin)
            .fetch_one(&mut *transaction)
            .await?;
            if approved_by_wake && open_request_id(&mut transaction, &target).await?.is_some() {
                return Err(CoordinatorError::RouteRequestStillOpen.into());
            }
            sqlx::query(
                "INSERT INTO routed_requests \
                 (id, target_kind, target_id, work, origin_proposal_id) \
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(target.kind())
            .bind(target.id())
            .bind(&work)
            .bind(&origin)
            .execute(&mut *transaction)
            .await?;
            let stored = load_request(&mut transaction, &id)
                .await?
                .ok_or_else(|| corrupt("routed request missing after insert".to_owned()))?;
            transaction.commit().await?;
            Ok(stored)
        })
    }

    /// One routed request, or `None`.
    pub fn routed_request(&self, id: &str) -> Result<Option<RoutedRequest>, StoreError> {
        let id = id.to_owned();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            load_request(&mut connection, &id).await
        })
    }

    /// The newest `limit` routed requests of a project or workstream coordinator, newest first.
    pub fn routed_requests_for_target(
        &self,
        target: &CoordinatorTarget,
        limit: usize,
    ) -> Result<Vec<RoutedRequest>, StoreError> {
        let target = target.clone();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REQUEST_COLUMNS} FROM routed_requests r \
                 WHERE r.target_kind = ? AND r.target_id = ? \
                 ORDER BY r.rowid DESC LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(target.kind())
                .bind(target.id())
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_request)
                .collect()
        })
    }

    /// Associates a task already linked to `workstream_id` with an open routed request of that
    /// workstream. Idempotent on the same request; another request is refused.
    pub fn set_task_workstream_request(
        &self,
        task_id: &str,
        workstream_id: &str,
        request_id: &str,
    ) -> Result<(), StoreError> {
        let (task_id, workstream_id, request_id) = (
            task_id.to_owned(),
            workstream_id.to_owned(),
            request_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            set_task_request_in(&mut transaction, &task_id, &workstream_id, &request_id).await?;
            transaction.commit().await?;
            Ok(())
        })
    }

    /// The supervising workstream of a task and the routed request it serves, if any. `None` for a
    /// task with no workstream: the global orchestrator supervises it.
    pub fn task_supervisor(
        &self,
        task_id: &str,
    ) -> Result<Option<(CoordinatorTarget, Option<String>)>, StoreError> {
        let task_id = task_id.to_owned();
        self.call(move |pool| async move {
            let row: Option<(
                Option<String>,
                Option<String>,
                Option<String>,
                Option<String>,
            )> = sqlx::query_as(
                "SELECT ws.workstream_id, \
                        t.routed_request_id, \
                        r.target_kind, \
                        r.target_id \
                 FROM tasks t \
                 LEFT JOIN workstream_tasks ws ON ws.task_id = t.id \
                 LEFT JOIN routed_requests r ON r.id = t.routed_request_id \
                 WHERE t.id = ?",
            )
            .bind(&task_id)
            .fetch_optional(&pool)
            .await?;
            Ok(row.and_then(|(ws, req, req_kind, req_target)| {
                // Global supervises a task with no workstream. There is no project fallback.
                let workstream_id = ws?;
                let matching_req = (req_kind.as_deref() == Some("workstream")
                    && req_target.as_deref() == Some(workstream_id.as_str()))
                .then_some(req)
                .flatten();
                Some((CoordinatorTarget::Workstream(workstream_id), matching_req))
            }))
        })
    }

    /// Records durable facts for workstream-owned tasks. Each id is derived from its cause, so a
    /// replay inserts nothing. A fact for a task not linked to the named workstream is skipped:
    /// only the daemon writes facts, from the task's own record. Returns how many were inserted.
    pub fn record_coordinator_facts(
        &self,
        facts: &[NewCoordinatorFact],
    ) -> Result<usize, StoreError> {
        let facts = facts.to_vec();
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let mut inserted = 0;
            for fact in &facts {
                let CoordinatorTarget::Workstream(workstream_id) = &fact.target;
                let added = sqlx::query(
                    "INSERT INTO coordinator_reports \
                     (id, target_kind, target_id, author, verb, request_id, task_id, report_key, detail, source_transition) \
                     SELECT ?, 'workstream', wt.workstream_id, 'daemon', ?, \
                            (SELECT r.id FROM routed_requests r WHERE r.id = t.routed_request_id \
                               AND r.target_kind = 'workstream' AND r.target_id = wt.workstream_id), \
                            t.id, ?, ?, ? \
                     FROM tasks t JOIN workstream_tasks wt ON wt.task_id = t.id \
                     WHERE t.id = ? AND wt.workstream_id = ? \
                     ON CONFLICT DO NOTHING",
                )
                .bind(&fact.id)
                .bind(fact.fact.as_str())
                .bind(&fact.key)
                .bind(&fact.detail)
                .bind(fact.source_transition)
                .bind(&fact.task_id)
                .bind(workstream_id)
                .execute(&mut *transaction)
                .await?;
                inserted += usize::try_from(added.rows_affected()).unwrap_or(0);
            }
            transaction.commit().await?;
            Ok(inserted)
        })
    }

    /// Records a workstream coordinator's own report. `origin_proposal_id` must be an
    /// approved `coordinator.report` proposal of that coordinator's conversation. An `answer`
    /// needs an open request of the same target; it closes the request. Idempotent on `id`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_coordinator_report_for_target(
        &self,
        id: &str,
        target: &CoordinatorTarget,
        verb: ReportVerb,
        request_id: Option<&str>,
        key: Option<&str>,
        note: &str,
        origin_proposal_id: &str,
    ) -> Result<CoordinatorReport, StoreError> {
        if !charter::check_report_note(note)
            || request_id.is_some_and(|request| !charter::is_request_id(request))
            || (verb == ReportVerb::Answer && request_id.is_none())
        {
            return Err(CoordinatorError::BadText.into());
        }
        let (id, target, request_id, key, note, origin) = (
            id.to_owned(),
            target.clone(),
            request_id.map(str::to_owned),
            key.map(str::to_owned),
            note.to_owned(),
            origin_proposal_id.to_owned(),
        );
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let sql = format!("SELECT {REPORT_COLUMNS} FROM coordinator_reports WHERE id = ?");
            if let Some(row) = sqlx::query(sqlx::AssertSqlSafe(sql.clone()))
                .bind(&id)
                .fetch_optional(&mut *transaction)
                .await?
            {
                transaction.commit().await?;
                return decode_report(&row);
            }
            let scope = target.scope_id();
            require_origin(&mut transaction, &origin, "coordinator.report", &scope).await?;
            require_active_target(&mut transaction, &target).await?;
            if let Some(request) = &request_id {
                let found = load_request(&mut transaction, request).await?;
                let usable = found.is_some_and(|found| {
                    found.target == target && !(verb == ReportVerb::Answer && found.answered)
                });
                if !usable {
                    return Err(CoordinatorError::RequestNotOpen.into());
                }
            }
            sqlx::query(
                "INSERT INTO coordinator_reports \
                 (id, target_kind, target_id, author, verb, request_id, report_key, note, origin_proposal_id) \
                 VALUES (?, ?, ?, 'coordinator', ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(target.kind())
            .bind(target.id())
            .bind(verb.as_str())
            .bind(&request_id)
            .bind(&key)
            .bind(&note)
            .bind(&origin)
            .execute(&mut *transaction)
            .await?;
            let row = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(&id)
                .fetch_one(&mut *transaction)
                .await?;
            transaction.commit().await?;
            decode_report(&row)
        })
    }

    /// One report, or `None`.
    pub fn coordinator_report(&self, id: &str) -> Result<Option<CoordinatorReport>, StoreError> {
        let id = id.to_owned();
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REPORT_COLUMNS} FROM coordinator_reports \
                 WHERE id = ? AND target_kind = 'workstream'"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(&id)
                .fetch_optional(&pool)
                .await?
                .as_ref()
                .map(decode_report)
                .transpose()
        })
    }

    /// The newest `limit` reports of a project or workstream coordinator, newest first.
    pub fn coordinator_reports_for_target(
        &self,
        target: &CoordinatorTarget,
        limit: usize,
    ) -> Result<Vec<CoordinatorReport>, StoreError> {
        let target = target.clone();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REPORT_COLUMNS} FROM coordinator_reports \
                 WHERE target_kind = ? AND target_id = ? \
                 ORDER BY rowid DESC LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(target.kind())
                .bind(target.id())
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_report)
                .collect()
        })
    }

    /// Reports whose global wake record is not written yet, oldest first, at most `limit`.
    pub fn unwoken_coordinator_reports(
        &self,
        limit: usize,
    ) -> Result<Vec<CoordinatorReport>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REPORT_COLUMNS} FROM coordinator_reports \
                 WHERE woken = 0 AND target_kind = 'workstream' ORDER BY rowid LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_report)
                .collect()
        })
    }

    /// Routed requests for unarchived workstreams whose wake record is not written yet, oldest first.
    pub fn unwoken_routed_requests(&self, limit: usize) -> Result<Vec<RoutedRequest>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REQUEST_COLUMNS} FROM routed_requests r \
                 JOIN workstreams w ON w.id = r.target_id \
                 WHERE r.woken = 0 AND r.target_kind = 'workstream' AND w.state <> 'archived' \
                 ORDER BY r.rowid LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_request)
                .collect()
        })
    }

    /// Marks reports and requests as having their wake records. Called after the records are
    /// written, which is idempotent, so a crash between the two only writes nothing twice.
    pub fn mark_coordinator_wakes_written(
        &self,
        report_ids: &[String],
        request_ids: &[String],
    ) -> Result<(), StoreError> {
        let (reports, requests) = (report_ids.to_vec(), request_ids.to_vec());
        self.call(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            for id in &reports {
                sqlx::query("UPDATE coordinator_reports SET woken = 1 WHERE id = ? AND woken = 0")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?;
            }
            for id in &requests {
                sqlx::query("UPDATE routed_requests SET woken = 1 WHERE id = ? AND woken = 0")
                    .bind(id)
                    .execute(&mut *transaction)
                    .await?;
            }
            transaction.commit().await?;
            Ok(())
        })
    }

    /// Total unanswered requests for an unarchived target, not bounded by the display limit.
    pub fn open_routed_request_count(
        &self,
        target: &CoordinatorTarget,
    ) -> Result<usize, StoreError> {
        let kind = target.kind().to_owned();
        let id = target.id().to_owned();
        self.call(move |pool| async move {
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM routed_requests r \
                 JOIN workstreams w ON w.id = r.target_id \
                 WHERE r.target_kind = ? AND r.target_id = ? \
                   AND w.state <> 'archived' \
                   AND NOT EXISTS (SELECT 1 FROM coordinator_reports c \
                                   WHERE c.request_id = r.id AND c.verb = 'answer')",
            )
            .bind(&kind)
            .bind(&id)
            .fetch_one(&pool)
            .await?;
            Ok(usize::try_from(count).unwrap_or(0))
        })
    }

    /// The oldest unanswered request for an unarchived target, if one exists.
    pub fn open_routed_request_for_target(
        &self,
        target: &CoordinatorTarget,
    ) -> Result<Option<String>, StoreError> {
        let target = target.clone();
        self.call(move |pool| async move {
            let mut connection = pool.acquire().await?;
            open_request_id(&mut connection, &target).await
        })
    }

    /// Newest coordinator reports across the top-level workstream coordinators, newest first, up to
    /// `limit`. A sub-workstream's reports are left out: its parent's snapshot lists them.
    pub fn workstream_coordinator_reports(
        &self,
        limit: usize,
    ) -> Result<Vec<CoordinatorReport>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REPORT_COLUMNS} FROM coordinator_reports \
                 WHERE target_kind = 'workstream' \
                 AND target_id NOT IN (SELECT id FROM workstreams WHERE parent_id IS NOT NULL) \
                 ORDER BY created_at DESC, rowid DESC LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_report)
                .collect()
        })
    }

    /// Newest coordinator reports across the sub-workstreams of `workstream_id` that are not archived,
    /// newest first, up to `limit`. Ordered by append order (`created_at`, then `rowid`), so a report
    /// written later in the same second still comes first. Read in one query, so a limit never cuts a
    /// sibling's newer report.
    pub fn active_child_coordinator_reports(
        &self,
        workstream_id: &str,
        limit: usize,
    ) -> Result<Vec<CoordinatorReport>, StoreError> {
        let workstream_id = workstream_id.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.call(move |pool| async move {
            let sql = format!(
                "SELECT {REPORT_COLUMNS} FROM coordinator_reports \
                 WHERE target_kind = 'workstream' AND target_id IN \
                   (SELECT id FROM workstreams WHERE parent_id = ? AND state <> 'archived') \
                 ORDER BY created_at DESC, rowid DESC LIMIT ?"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(workstream_id)
                .bind(limit)
                .fetch_all(&pool)
                .await?
                .iter()
                .map(decode_report)
                .collect()
        })
    }
}
