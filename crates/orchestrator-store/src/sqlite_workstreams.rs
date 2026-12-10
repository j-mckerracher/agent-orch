//! SQLite persistence for workstreams, objectives, and task links (M7-07).
//!
//! Every write runs in one `BEGIN IMMEDIATE` transaction that also appends the
//! new revision snapshot, so a record and its audit row commit together. Writers
//! present the revision they read; a different stored revision is a
//! [`WorkstreamStoreError::Stale`] rejection and nothing is written.
//!
//! Linking a task never changes the task, its contract, or its state. A workstream's declared
//! repositories are stored apart from its task links, and each change to them is a workstream
//! revision. A linked task may touch a project outside the declared list.
//!
//! No durable event is emitted for workstream changes: `durable_events` is
//! task-scoped and this slice does not alter existing tables.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;

use orchestrator_core::task::TaskState;
use orchestrator_core::workstream::{
    AcceptanceGate, CapKind, GateState, Objective, Workstream, WorkstreamRuleError,
    WorkstreamState, INITIAL_REVISION, MAX_REPOSITORIES,
};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, Sqlite, SqliteConnection, SqlitePool, Transaction};

use crate::sqlite_coordinators::OPEN_TASK_STATES;
use crate::sqlite_ops::open_task_from_row;
use crate::sqlite_workstream_transfer::TransferRefusal;
use crate::{OpenTask, SqliteStore, StoreError};

/// A workstream mutation failed.
#[derive(Debug)]
pub enum WorkstreamStoreError {
    /// The domain rules rejected the change.
    Rule(WorkstreamRuleError),
    /// The caller's revision is not the stored revision.
    Stale {
        entity: &'static str,
        id: String,
        expected: i64,
        actual: i64,
    },
    NotFound {
        entity: &'static str,
        id: String,
    },
    AlreadyExists {
        entity: &'static str,
        id: String,
    },
    /// The task already serves a different workstream or objective.
    TaskAlreadyLinked {
        task_id: String,
        workstream_id: String,
        objective_id: Option<String>,
    },
    /// The objective belongs to another workstream.
    ObjectiveMismatch {
        objective_id: String,
        workstream_id: String,
    },
    /// Gate evidence must be a task linked to the same workstream.
    EvidenceNotLinked {
        task_id: String,
    },
    /// A gate cites the task as evidence, so it cannot be unlinked.
    TaskIsGateEvidence {
        task_id: String,
    },
    /// [`SqliteStore::transfer_work`] refused the move and wrote nothing.
    Transfer(TransferRefusal),
    Store(StoreError),
}

impl fmt::Display for WorkstreamStoreError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rule(error) => write!(formatter, "{error}"),
            Self::Stale {
                entity,
                id,
                expected,
                actual,
            } => write!(
                formatter,
                "stale revision for {entity} {id}: expected {expected}, stored {actual}"
            ),
            Self::NotFound { entity, id } => write!(formatter, "{entity} {id} not found"),
            Self::AlreadyExists { entity, id } => {
                write!(formatter, "{entity} {id} already exists")
            }
            Self::TaskAlreadyLinked {
                task_id,
                workstream_id,
                ..
            } => write!(
                formatter,
                "task {task_id} already serves workstream {workstream_id}"
            ),
            Self::ObjectiveMismatch {
                objective_id,
                workstream_id,
            } => write!(
                formatter,
                "objective {objective_id} does not belong to workstream {workstream_id}"
            ),
            Self::EvidenceNotLinked { task_id } => write!(
                formatter,
                "evidence task {task_id} is not linked to this workstream"
            ),
            Self::TaskIsGateEvidence { task_id } => {
                write!(formatter, "task {task_id} is cited as gate evidence")
            }
            Self::Transfer(refusal) => write!(formatter, "{refusal}"),
            Self::Store(error) => write!(formatter, "store: {error}"),
        }
    }
}

impl std::error::Error for WorkstreamStoreError {}

impl From<WorkstreamRuleError> for WorkstreamStoreError {
    fn from(error: WorkstreamRuleError) -> Self {
        Self::Rule(error)
    }
}

impl From<StoreError> for WorkstreamStoreError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<sqlx::Error> for WorkstreamStoreError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

impl From<serde_json::Error> for WorkstreamStoreError {
    fn from(error: serde_json::Error) -> Self {
        Self::Store(error.into())
    }
}

/// Link between one task and the workstream (and optional objective) it serves.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct WorkstreamTask {
    pub task_id: String,
    pub workstream_id: String,
    pub objective_id: Option<String>,
    /// Owning project, read from the task. The task is not modified.
    pub project_id: String,
    /// Current task state, read from the task.
    pub task_state: TaskState,
}

/// Tasks linked to one workstream: counts per state, then the tasks in any state, open ones first
/// and each group newest first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkstreamTasks {
    pub counts: Vec<(TaskState, usize)>,
    pub newest: Vec<OpenTask>,
}

/// One audited revision snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkstreamRevision {
    pub revision: i64,
    pub snapshot: serde_json::Value,
    pub actor: String,
    pub created_at: String,
}

/// The counts and sums [`SqliteStore::snapshot_digest`] reads. Equal digests mean no counted row
/// changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotDigest {
    pub workstreams: i64,
    pub revisions: i64,
    pub priorities: i64,
    pub snapshots: i64,
    pub objective_revisions: i64,
    pub links: i64,
    pub repositories: i64,
    pub proposals: i64,
    pub proposal_updates: String,
}

/// What [`SqliteStore::backfill_workstream_repositories`] declared.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepositoryBackfillReport {
    /// Workstreams that gained at least one declared repository.
    pub workstreams: usize,
    /// Repositories declared, in all.
    pub repositories: usize,
}

/// A refused depth or breadth, as `workstream_cap_hits` keeps it. Ids and numbers only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkstreamCapHit {
    pub kind: CapKind,
    /// The workstream that refused: the one a child would have hung under.
    pub workstream_id: String,
    /// The level or child count the request reached.
    pub observed: usize,
    /// The cap it ran into.
    pub limit: usize,
    /// The conversation turn that asked, when a turn did.
    pub turn_id: Option<String>,
}

/// How often one workstream refused a sub-workstream, by cap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
pub struct CapHitCounts {
    pub depth: u64,
    pub breadth: u64,
    pub last_hit_at_ms: Option<i64>,
}

pub(crate) type WResult<T> = Result<T, WorkstreamStoreError>;

impl SqliteStore {
    /// Runs one workstream operation on the store worker.
    pub(crate) fn wcall<T, F, Fut>(&self, operation: F) -> WResult<T>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = WResult<T>> + Send + 'static,
    {
        self.call(move |pool| async move { Ok(operation(pool).await) })?
    }

    /// Runs one read-only workstream operation on the read pool.
    pub(crate) fn wcall_read<T, F, Fut>(&self, operation: F) -> WResult<T>
    where
        T: Send + 'static,
        F: FnOnce(SqlitePool) -> Fut + Send + 'static,
        Fut: Future<Output = WResult<T>> + Send + 'static,
    {
        self.call_read(move |pool| async move { Ok(operation(pool).await) })?
    }

    /// Creates a workstream at its initial revision.
    pub fn create_workstream(&self, workstream: &Workstream, actor: &str) -> WResult<Workstream> {
        workstream.validate()?;
        if workstream.revision != INITIAL_REVISION {
            return Err(stale_new("workstream", &workstream.id, workstream.revision));
        }
        let (workstream, actor) = (workstream.clone(), actor.to_owned());
        self.wcall(move |pool| async move {
            let created = create_in(&pool, &workstream, &actor).await;
            // The refused create rolled back, so the cap-hit row is its own transaction after it.
            if let (Err(WorkstreamStoreError::Rule(rule)), Some(parent_id)) =
                (&created, &workstream.parent_id)
            {
                if let Some((kind, observed, limit)) = rule.cap_hit() {
                    let hit = WorkstreamCapHit {
                        kind,
                        workstream_id: parent_id.clone(),
                        observed,
                        limit,
                        turn_id: None,
                    };
                    insert_cap_hit(&mut *pool.acquire().await?, &hit).await?;
                }
            }
            created
        })
    }

    /// Records a refused depth or breadth. [`Self::create_workstream`] records its own refusals;
    /// this is for a refusal made before any create runs.
    pub fn record_workstream_cap_hit(&self, hit: &WorkstreamCapHit) -> WResult<()> {
        let hit = hit.clone();
        self.wcall(
            move |pool| async move { insert_cap_hit(&mut *pool.acquire().await?, &hit).await },
        )
    }

    /// How often `workstream_id` refused a sub-workstream, by cap, and when it last did.
    pub fn workstream_cap_hit_counts(&self, workstream_id: &str) -> WResult<CapHitCounts> {
        let workstream_id = workstream_id.to_owned();
        self.wcall_read(move |pool| async move {
            let rows: Vec<(String, i64, i64)> = sqlx::query_as(
                "SELECT cap_kind, COUNT(*), MAX(recorded_at_ms) FROM workstream_cap_hits \
                 WHERE workstream_id = ? GROUP BY cap_kind",
            )
            .bind(&workstream_id)
            .fetch_all(&pool)
            .await?;
            Ok(Self::tally_cap_hits(rows))
        })
    }

    /// How often any workstream refused a sub-workstream since `since_ms`, by cap.
    pub fn workstream_cap_hits_since(&self, since_ms: u64) -> WResult<CapHitCounts> {
        let since = i64::try_from(since_ms).unwrap_or(i64::MAX);
        self.wcall_read(move |pool| async move {
            let rows: Vec<(String, i64, i64)> = sqlx::query_as(
                "SELECT cap_kind, COUNT(*), MAX(recorded_at_ms) FROM workstream_cap_hits \
                 WHERE recorded_at_ms >= ? GROUP BY cap_kind",
            )
            .bind(since)
            .fetch_all(&pool)
            .await?;
            Ok(Self::tally_cap_hits(rows))
        })
    }

    /// The counts of each cap kind, from grouped `workstream_cap_hits` rows.
    fn tally_cap_hits(rows: Vec<(String, i64, i64)>) -> CapHitCounts {
        let mut counts = CapHitCounts::default();
        for (kind, count, last) in rows {
            let count = u64::try_from(count).unwrap_or(0);
            match kind.as_str() {
                "depth" => counts.depth = count,
                _ => counts.breadth = count,
            }
            counts.last_hit_at_ms = counts.last_hit_at_ms.max(Some(last));
        }
        counts
    }

    /// Loads one workstream. Its row and its repositories are read in one transaction, so they
    /// come from one revision even while another writer commits.
    pub fn get_workstream(&self, id: &str) -> WResult<Workstream> {
        let id = id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let workstream = load_workstream(&mut transaction, &id).await?;
            Ok(workstream)
        })
    }

    /// Lists workstreams in priority order, highest first, optionally of one
    /// state. A new workstream goes last; [`Self::prioritize_workstream`]
    /// moves one to the top.
    pub fn list_workstreams(&self, state: Option<WorkstreamState>) -> WResult<Vec<Workstream>> {
        self.wcall_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let rows = sqlx::query(
                "SELECT id, title, summary, state, revision, parent_id FROM workstreams \
                 WHERE (?1 IS NULL OR state = ?1) ORDER BY priority, sequence",
            )
            .bind(state.map(WorkstreamState::tag))
            .fetch_all(&mut *transaction)
            .await?;
            let mut declared = declared_repositories(&mut transaction, None, false).await?;
            rows.iter()
                .map(|row| {
                    let mut workstream = decode_workstream(row)?;
                    workstream.repositories = declared.remove(&workstream.id).unwrap_or_default();
                    Ok(workstream)
                })
                .collect()
        })
    }

    /// Lists the sub-workstreams of `parent_id` in every state, in priority order. A parent that
    /// does not exist is [`WorkstreamStoreError::NotFound`].
    pub fn list_child_workstreams(&self, parent_id: &str) -> WResult<Vec<Workstream>> {
        self.child_workstreams(parent_id, false)
    }

    /// Lists the sub-workstreams of `parent_id` that are not archived, in priority order. An archived
    /// one is left out by the query itself, so neither its record nor its repositories are read. A
    /// parent that does not exist is [`WorkstreamStoreError::NotFound`].
    pub fn list_active_child_workstreams(&self, parent_id: &str) -> WResult<Vec<Workstream>> {
        self.child_workstreams(parent_id, true)
    }

    /// The sub-workstreams of `parent_id` in priority order: all of them, or only those not archived.
    fn child_workstreams(&self, parent_id: &str, active_only: bool) -> WResult<Vec<Workstream>> {
        let parent_id = parent_id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            load_workstream(&mut transaction, &parent_id).await?;
            let rows = sqlx::query(
                "SELECT id, title, summary, state, revision, parent_id FROM workstreams \
                 WHERE parent_id = ?1 AND (?2 = 0 OR state <> 'archived') \
                 ORDER BY priority, sequence",
            )
            .bind(&parent_id)
            .bind(active_only)
            .fetch_all(&mut *transaction)
            .await?;
            let mut declared =
                declared_repositories(&mut transaction, Some(&parent_id), active_only).await?;
            rows.iter()
                .map(|row| {
                    let mut workstream = decode_workstream(row)?;
                    workstream.repositories = declared.remove(&workstream.id).unwrap_or_default();
                    Ok(workstream)
                })
                .collect()
        })
    }

    /// Updates a workstream's title, summary, and/or state.
    pub fn update_workstream(
        &self,
        id: &str,
        expected_revision: i64,
        title: Option<&str>,
        summary: Option<&str>,
        state: Option<WorkstreamState>,
        actor: &str,
    ) -> WResult<Workstream> {
        let (id, actor) = (id.to_owned(), actor.to_owned());
        let title = title.map(str::to_owned);
        let summary = summary.map(str::to_owned);
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = load_workstream(&mut transaction, &id).await?;
            if current.revision != expected_revision {
                return Err(WorkstreamStoreError::Stale {
                    entity: "workstream",
                    id,
                    expected: expected_revision,
                    actual: current.revision,
                });
            }
            let next = current.apply_update(title.as_deref(), summary.as_deref(), state)?;
            if next.state == WorkstreamState::Archived
                && current.state != WorkstreamState::Archived
                && crate::sqlite_coordinators::workstream_has_open_work(&mut transaction, &id)
                    .await?
            {
                return Err(WorkstreamStoreError::Store(
                    crate::CoordinatorError::OpenWork.into(),
                ));
            }
            sqlx::query(
                "UPDATE workstreams SET title = ?, summary = ?, state = ?, revision = ?, \
                 updated_at = CURRENT_TIMESTAMP WHERE id = ? AND revision = ?",
            )
            .bind(&next.title)
            .bind(&next.summary)
            .bind(next.state.tag())
            .bind(next.revision)
            .bind(&next.id)
            .bind(current.revision)
            .execute(&mut *transaction)
            .await?;
            if next.state == WorkstreamState::Archived {
                let scope = format!("conversation:workstream:{}", next.id);
                crate::sqlite_wake::skip_archived_workstream_wakes(&mut transaction, &scope)
                    .await?;
            }
            record_revision(
                &mut transaction,
                "workstream",
                &next.id,
                next.revision,
                &serde_json::to_string(&next)?,
                &actor,
            )
            .await?;
            transaction.commit().await?;
            Ok(next)
        })
    }

    /// Declares `project_id` on an unarchived workstream. The project must be registered and not
    /// removed. Declaring one already declared, or past [`MAX_REPOSITORIES`], is refused and
    /// writes nothing, so a retry never bumps the revision. A stale `expected_revision` is
    /// refused as for [`Self::update_workstream`].
    ///
    /// [`MAX_REPOSITORIES`]: orchestrator_core::workstream::MAX_REPOSITORIES
    pub fn add_workstream_repository(
        &self,
        id: &str,
        expected_revision: i64,
        project_id: &str,
        actor: &str,
    ) -> WResult<Workstream> {
        self.change_repository(
            id,
            expected_revision,
            project_id,
            RepositoryChange::Add,
            actor,
        )
    }

    /// Stops declaring `project_id` on an unarchived workstream. Removing one that is not
    /// declared is refused and writes nothing. Linked tasks stay linked.
    pub fn remove_workstream_repository(
        &self,
        id: &str,
        expected_revision: i64,
        project_id: &str,
        actor: &str,
    ) -> WResult<Workstream> {
        self.change_repository(
            id,
            expected_revision,
            project_id,
            RepositoryChange::Remove,
            actor,
        )
    }

    fn change_repository(
        &self,
        id: &str,
        expected_revision: i64,
        project_id: &str,
        change: RepositoryChange,
        actor: &str,
    ) -> WResult<Workstream> {
        let (id, project_id, actor) = (id.to_owned(), project_id.to_owned(), actor.to_owned());
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = load_workstream(&mut transaction, &id).await?;
            if current.revision != expected_revision {
                return Err(WorkstreamStoreError::Stale {
                    entity: "workstream",
                    id,
                    expected: expected_revision,
                    actual: current.revision,
                });
            }
            let next = match change {
                RepositoryChange::Add => {
                    let next = current.apply_add_repository(&project_id)?;
                    if let Some(parent_id) = &current.parent_id {
                        load_workstream(&mut transaction, parent_id)
                            .await?
                            .require_declares(&project_id)?;
                    }
                    require_registered_project(&mut transaction, &project_id).await?;
                    insert_repository(&mut transaction, &id, &project_id).await?;
                    next
                }
                RepositoryChange::Remove => {
                    let next = current.apply_remove_repository(&project_id)?;
                    let children: Vec<String> = sqlx::query_scalar(
                        "SELECT c.id FROM workstreams c \
                         JOIN workstream_repositories r ON r.workstream_id = c.id \
                         WHERE c.parent_id = ? AND c.state <> 'archived' AND r.project_id = ? \
                         ORDER BY c.id",
                    )
                    .bind(&id)
                    .bind(&project_id)
                    .fetch_all(&mut *transaction)
                    .await?;
                    if !children.is_empty() {
                        return Err(WorkstreamRuleError::RepositoryInUseByChild {
                            repository: project_id,
                            children,
                        }
                        .into());
                    }
                    sqlx::query(
                        "DELETE FROM workstream_repositories \
                         WHERE workstream_id = ? AND project_id = ?",
                    )
                    .bind(&id)
                    .bind(&project_id)
                    .execute(&mut *transaction)
                    .await?;
                    next
                }
            };
            sqlx::query(
                "UPDATE workstreams SET revision = ?, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ? AND revision = ?",
            )
            .bind(next.revision)
            .bind(&next.id)
            .bind(current.revision)
            .execute(&mut *transaction)
            .await?;
            record_revision(
                &mut transaction,
                "workstream",
                &next.id,
                next.revision,
                &serde_json::to_string(&next)?,
                &actor,
            )
            .await?;
            transaction.commit().await?;
            Ok(next)
        })
    }

    /// Declares, once per store, each repository that an unarchived workstream's linked tasks run in
    /// and that it does not declare yet (migration 0135). Each declaration is a workstream change: a
    /// revision bump and a snapshot with `actor`. A repository past [`MAX_REPOSITORIES`] is skipped,
    /// not an error. The marker row commits with the changes, so a later run does nothing, even
    /// after the person removed a declaration.
    pub fn backfill_workstream_repositories(
        &self,
        actor: &str,
    ) -> WResult<RepositoryBackfillReport> {
        let actor = actor.to_owned();
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let marked: Option<i64> =
                sqlx::query_scalar("SELECT 1 FROM workstream_repository_backfill")
                    .fetch_optional(&mut *transaction)
                    .await?;
            if marked.is_some() {
                return Ok(RepositoryBackfillReport::default());
            }
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM workstreams WHERE state <> 'archived' \
                 ORDER BY parent_id IS NOT NULL, id",
            )
            .fetch_all(&mut *transaction)
            .await?;
            let mut report = RepositoryBackfillReport::default();
            for id in ids {
                // The projects of every linked task, registered and not removed, as a declaration
                // requires. A task whose project was removed keeps its link and stays undeclared.
                let projects: Vec<String> = sqlx::query_scalar(
                    "SELECT DISTINCT t.project_id FROM workstream_tasks l \
                     JOIN tasks t ON t.id = l.task_id \
                     JOIN projects p ON p.id = t.project_id \
                     WHERE l.workstream_id = ? AND p.archived_at IS NULL \
                     ORDER BY t.project_id",
                )
                .bind(&id)
                .fetch_all(&mut *transaction)
                .await?;
                let mut current = load_workstream(&mut transaction, &id).await?;
                // A sub-workstream declares only what its parent declares, and the parent was
                // read above it, so a repository the parent lacks stays undeclared on the child.
                let parent = match &current.parent_id {
                    Some(parent_id) => Some(load_workstream(&mut transaction, parent_id).await?),
                    None => None,
                };
                let mut declared = 0;
                for project_id in projects {
                    if parent
                        .as_ref()
                        .is_some_and(|parent| parent.require_declares(&project_id).is_err())
                    {
                        continue;
                    }
                    if current.repositories.len() >= MAX_REPOSITORIES
                        || current.repositories.contains(&project_id)
                    {
                        continue;
                    }
                    let next = current.apply_add_repository(&project_id)?;
                    insert_repository(&mut transaction, &next.id, &project_id).await?;
                    sqlx::query(
                        "UPDATE workstreams SET revision = ?, updated_at = CURRENT_TIMESTAMP \
                         WHERE id = ? AND revision = ?",
                    )
                    .bind(next.revision)
                    .bind(&next.id)
                    .bind(current.revision)
                    .execute(&mut *transaction)
                    .await?;
                    record_revision(
                        &mut transaction,
                        "workstream",
                        &next.id,
                        next.revision,
                        &serde_json::to_string(&next)?,
                        &actor,
                    )
                    .await?;
                    current = next;
                    declared += 1;
                }
                if declared > 0 {
                    report.workstreams += 1;
                    report.repositories += declared;
                }
            }
            sqlx::query("INSERT INTO workstream_repository_backfill (id) VALUES (1)")
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(report)
        })
    }

    /// Moves an unarchived workstream to the top of the priority order. One
    /// already on top is left as it is. Priority is list order, not workstream
    /// content, so no revision is bumped. Advisory: the scheduler does not
    /// consult it.
    pub fn prioritize_workstream(&self, id: &str) -> WResult<Workstream> {
        let id = id.to_owned();
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let workstream = load_workstream(&mut transaction, &id).await?;
            require_unarchived(&workstream)?;
            let (own, top): (i64, Option<i64>) = sqlx::query_as(
                "SELECT priority, (SELECT MIN(priority) FROM workstreams WHERE id != ?1) \
                 FROM workstreams WHERE id = ?1",
            )
            .bind(&id)
            .fetch_one(&mut *transaction)
            .await?;
            if let Some(top) = top.filter(|top| own >= *top) {
                sqlx::query("UPDATE workstreams SET priority = ? WHERE id = ?")
                    .bind(top - 1)
                    .bind(&id)
                    .execute(&mut *transaction)
                    .await?;
            }
            transaction.commit().await?;
            Ok(workstream)
        })
    }

    /// Adds an objective to an unarchived workstream.
    pub fn add_objective(&self, objective: &Objective, actor: &str) -> WResult<Objective> {
        objective.validate()?;
        if objective.revision != INITIAL_REVISION {
            return Err(stale_new("objective", &objective.id, objective.revision));
        }
        let (objective, actor) = (objective.clone(), actor.to_owned());
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let workstream = load_workstream(&mut transaction, &objective.workstream_id).await?;
            require_unarchived(&workstream)?;
            if objective_exists(&mut transaction, &objective.id).await? {
                return Err(WorkstreamStoreError::AlreadyExists {
                    entity: "objective",
                    id: objective.id,
                });
            }
            sqlx::query(
                "INSERT INTO objectives \
                 (id, workstream_id, title, description, gates_json, revision) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(&objective.id)
            .bind(&objective.workstream_id)
            .bind(&objective.title)
            .bind(&objective.description)
            .bind(serde_json::to_string(&objective.gates)?)
            .bind(objective.revision)
            .execute(&mut *transaction)
            .await?;
            record_revision(
                &mut transaction,
                "objective",
                &objective.id,
                objective.revision,
                &serde_json::to_string(&objective)?,
                &actor,
            )
            .await?;
            transaction.commit().await?;
            Ok(objective)
        })
    }

    /// Loads one objective.
    pub fn get_objective(&self, id: &str) -> WResult<Objective> {
        let id = id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            load_objective(&mut connection, &id).await
        })
    }

    /// Lists one workstream's objectives in creation order.
    pub fn list_objectives(&self, workstream_id: &str) -> WResult<Vec<Objective>> {
        let workstream_id = workstream_id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            load_workstream(&mut connection, &workstream_id).await?;
            let rows = sqlx::query(OBJECTIVE_SELECT_BY_WORKSTREAM)
                .bind(&workstream_id)
                .fetch_all(&mut *connection)
                .await?;
            rows.iter().map(decode_objective).collect()
        })
    }

    /// Retitles an objective and/or appends gates. Existing gates are kept.
    pub fn revise_objective(
        &self,
        id: &str,
        expected_revision: i64,
        title: Option<&str>,
        description: Option<&str>,
        new_gates: &[AcceptanceGate],
        actor: &str,
    ) -> WResult<Objective> {
        let (id, actor) = (id.to_owned(), actor.to_owned());
        let title = title.map(str::to_owned);
        let description = description.map(str::to_owned);
        let new_gates = new_gates.to_vec();
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = load_objective(&mut transaction, &id).await?;
            check_objective_revision(&current, expected_revision)?;
            let workstream = load_workstream(&mut transaction, &current.workstream_id).await?;
            require_unarchived(&workstream)?;
            let next =
                current.apply_revision(title.as_deref(), description.as_deref(), &new_gates)?;
            for gate in &next.gates[current.gates.len()..] {
                if let Some(task_id) = &gate.evidence_task_id {
                    require_linked(&mut transaction, task_id, &next.workstream_id).await?;
                }
            }
            save_objective(&mut transaction, &current, &next, &actor).await?;
            transaction.commit().await?;
            Ok(next)
        })
    }

    /// Moves one gate to a new state, optionally citing a linked task.
    pub fn set_gate_state(
        &self,
        objective_id: &str,
        expected_revision: i64,
        gate_id: &str,
        state: GateState,
        evidence_task_id: Option<&str>,
        actor: &str,
    ) -> WResult<Objective> {
        let (objective_id, gate_id, actor) = (
            objective_id.to_owned(),
            gate_id.to_owned(),
            actor.to_owned(),
        );
        let evidence_task_id = evidence_task_id.map(str::to_owned);
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let current = load_objective(&mut transaction, &objective_id).await?;
            check_objective_revision(&current, expected_revision)?;
            let workstream = load_workstream(&mut transaction, &current.workstream_id).await?;
            require_unarchived(&workstream)?;
            let next = current.apply_gate_state(&gate_id, state, evidence_task_id.as_deref())?;
            if let Some(task_id) = &evidence_task_id {
                require_linked(&mut transaction, task_id, &next.workstream_id).await?;
            }
            save_objective(&mut transaction, &current, &next, &actor).await?;
            transaction.commit().await?;
            Ok(next)
        })
    }

    /// Links a task to a workstream, optionally to one of its objectives.
    ///
    /// Repeating the same link is a no-op. A task serves at most one target;
    /// moving it requires [`Self::unlink_task`] first. Does not bump any
    /// revision and never touches the task.
    pub fn link_task(
        &self,
        workstream_id: &str,
        task_id: &str,
        objective_id: Option<&str>,
    ) -> WResult<WorkstreamTask> {
        let (workstream_id, task_id) = (workstream_id.to_owned(), task_id.to_owned());
        let objective_id = objective_id.map(str::to_owned);
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let link = link_task_in(
                &mut transaction,
                &workstream_id,
                &task_id,
                objective_id.as_deref(),
            )
            .await?;
            transaction.commit().await?;
            Ok(link)
        })
    }

    /// Removes a task's link. Returns whether a link was removed; an absent
    /// link is not an error so a retry is harmless.
    pub fn unlink_task(&self, workstream_id: &str, task_id: &str) -> WResult<bool> {
        let (workstream_id, task_id) = (workstream_id.to_owned(), task_id.to_owned());
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let workstream = load_workstream(&mut transaction, &workstream_id).await?;
            match load_link(&mut transaction, &task_id).await? {
                Some(link) if link.workstream_id == workstream_id => {}
                _ => return Ok(false),
            }
            require_unarchived(&workstream)?;
            let rows = sqlx::query(OBJECTIVE_SELECT_BY_WORKSTREAM)
                .bind(&workstream_id)
                .fetch_all(&mut *transaction)
                .await?;
            for row in &rows {
                let objective = decode_objective(row)?;
                if objective
                    .gates
                    .iter()
                    .any(|gate| gate.evidence_task_id.as_deref() == Some(task_id.as_str()))
                {
                    return Err(WorkstreamStoreError::TaskIsGateEvidence { task_id });
                }
            }
            sqlx::query("DELETE FROM workstream_tasks WHERE task_id = ?")
                .bind(&task_id)
                .execute(&mut *transaction)
                .await?;
            transaction.commit().await?;
            Ok(true)
        })
    }

    /// Lists a workstream's linked tasks with their owning project and state.
    pub fn list_workstream_tasks(&self, workstream_id: &str) -> WResult<Vec<WorkstreamTask>> {
        let workstream_id = workstream_id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            load_workstream(&mut connection, &workstream_id).await?;
            let rows = sqlx::query(LINK_SELECT_BY_WORKSTREAM)
                .bind(&workstream_id)
                .fetch_all(&mut *connection)
                .await?;
            rows.iter().map(decode_link).collect()
        })
    }

    /// The distinct projects of the live (unarchived) tasks linked to each workstream, sorted.
    /// One workstream's when `workstream` is given, every workstream's otherwise. A workstream
    /// with no live linked task is absent.
    pub fn workstream_touched_projects(
        &self,
        workstream: Option<&str>,
    ) -> WResult<HashMap<String, Vec<String>>> {
        let workstream = workstream.map(str::to_owned);
        self.wcall_read(move |pool| async move {
            let rows: Vec<(String, String)> = sqlx::query_as(
                "SELECT DISTINCT l.workstream_id, t.project_id FROM workstream_tasks l \
                 JOIN tasks t ON t.id = l.task_id \
                 WHERE t.archived_at IS NULL AND (?1 IS NULL OR l.workstream_id = ?1) \
                 ORDER BY l.workstream_id, t.project_id",
            )
            .bind(workstream)
            .fetch_all(&pool)
            .await?;
            let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
            for (workstream_id, project_id) in rows {
                grouped.entry(workstream_id).or_default().push(project_id);
            }
            Ok(grouped)
        })
    }

    /// Counts a workstream's linked tasks by state and reads its `limit` tasks in any state, open
    /// ones first and then the rest, each group newest first. Open first so a short view never hides
    /// open work behind finished tasks. Terminal tasks are included, so a finished task still shows in
    /// its workstream. Archived tasks are left out. Reads task rows only; an unknown workstream is
    /// empty.
    pub fn workstream_task_overview(
        &self,
        workstream_id: &str,
        limit: usize,
    ) -> WResult<WorkstreamTasks> {
        let workstream_id = workstream_id.to_owned();
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.wcall_read(move |pool| async move {
            let mut transaction = pool.begin().await?;
            let counts = task_counts(&mut *transaction, &workstream_id).await?;
            let mut newest = Vec::new();
            let sql = format!(
                "SELECT t.id, t.project_id, t.state, \
                 COALESCE(json_extract(t.contract_json, '$.objective'), '') AS objective, \
                 l.workstream_id, latest.failure_reason, latest.changed_files, \
                 CAST(MAX(0, (julianday('now') - julianday((SELECT e.created_at FROM durable_events e \
                 WHERE e.task_id = t.id AND e.kind IN ('task.created', 'task.transition') \
                 ORDER BY e.sequence DESC LIMIT 1))) * 1440) AS INTEGER) AS minutes_in_state, \
                 CASE WHEN r.task_id IS NULL THEN NULL ELSE r.relayed_at IS NOT NULL END AS report_relayed \
                 FROM workstream_tasks l JOIN tasks t ON t.id = l.task_id \
                 LEFT JOIN attempts latest ON latest.task_id = t.id \
                 AND latest.attempt_number = (SELECT MAX(a.attempt_number) FROM attempts a WHERE a.task_id = t.id) \
                 LEFT JOIN task_reports r ON r.task_id = t.id \
                 WHERE l.workstream_id = ? AND t.archived_at IS NULL \
                 ORDER BY t.state IN {OPEN_TASK_STATES} DESC, t.rowid DESC LIMIT ?"
            );
            for row in sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(&workstream_id)
                .bind(limit)
                .fetch_all(&mut *transaction)
                .await?
            {
                newest.push(open_task_from_row(&row)?);
            }
            transaction.commit().await?;
            Ok(WorkstreamTasks { counts, newest })
        })
    }

    /// Counts a workstream's linked, unarchived tasks by state, as [`Self::workstream_task_overview`]
    /// does, without reading any task row. An unknown workstream is empty.
    pub fn workstream_task_counts(&self, workstream_id: &str) -> WResult<Vec<(TaskState, usize)>> {
        let workstream_id = workstream_id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            task_counts(&mut connection, &workstream_id).await
        })
    }

    /// Finds the workstream a task serves, if any.
    pub fn workstream_task_link(&self, task_id: &str) -> WResult<Option<WorkstreamTask>> {
        let task_id = task_id.to_owned();
        self.wcall_read(move |pool| async move {
            let mut connection = pool.acquire().await?;
            load_link(&mut connection, &task_id).await
        })
    }

    /// Ids of the queued and waiting tasks linked to a suspended workstream: the ones a scheduler
    /// pass could otherwise start or resume, so the set grows with open work, not with history.
    pub fn tasks_in_suspended_workstreams(
        &self,
    ) -> Result<std::collections::BTreeSet<String>, StoreError> {
        self.call_read(|pool| async move {
            let ids = sqlx::query_scalar::<_, String>(
                "SELECT l.task_id FROM workstream_tasks l \
                 JOIN workstreams w ON w.id = l.workstream_id \
                 LEFT JOIN workstreams p ON p.id = w.parent_id \
                 JOIN tasks t ON t.id = l.task_id \
                 WHERE (w.state = 'suspended' OR p.state = 'suspended') \
                 AND t.state IN ('\"Queued\"', '\"Waiting\"')",
            )
            .fetch_all(&pool)
            .await?;
            Ok(ids.into_iter().collect())
        })
    }

    /// Whether `task_id` is linked to a suspended workstream. The launch paths read it again
    /// under the work-pause gate, which workstream state and link writes also hold.
    pub fn task_in_suspended_workstream(&self, task_id: &str) -> Result<bool, StoreError> {
        let task_id = task_id.to_owned();
        self.call_read(move |pool| async move {
            Ok(sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (SELECT 1 FROM workstream_tasks l \
                 JOIN workstreams w ON w.id = l.workstream_id \
                 LEFT JOIN workstreams p ON p.id = w.parent_id \
                 WHERE l.task_id = ? AND (w.state = 'suspended' OR p.state = 'suspended'))",
            )
            .bind(task_id)
            .fetch_one(&pool)
            .await?
                != 0)
        })
    }

    /// Lists the audit snapshots of one workstream or objective, oldest first.
    pub fn workstream_revisions(
        &self,
        entity_kind: &str,
        entity_id: &str,
    ) -> WResult<Vec<WorkstreamRevision>> {
        let (entity_kind, entity_id) = (entity_kind.to_owned(), entity_id.to_owned());
        self.wcall_read(move |pool| async move {
            let rows = sqlx::query(
                "SELECT revision, snapshot_json, actor, created_at FROM workstream_revisions \
                 WHERE entity_kind = ? AND entity_id = ? ORDER BY revision",
            )
            .bind(entity_kind)
            .bind(entity_id)
            .fetch_all(&pool)
            .await?;
            rows.iter()
                .map(|row| {
                    Ok(WorkstreamRevision {
                        revision: row.try_get("revision")?,
                        snapshot: serde_json::from_str(
                            &row.try_get::<String, _>("snapshot_json")?,
                        )?,
                        actor: row.try_get("actor")?,
                        created_at: crate::instant::instant(&row, "created_at")?,
                    })
                })
                .collect()
        })
    }

    /// A digest of the workstream rows a conversation snapshot lists and that no durable event
    /// records: workstreams, their revisions, priorities, objectives, task links, declared
    /// repositories, and the conversation proposals' last change. A mutation moves at least one
    /// field, so two equal digests show that none of these rows changed.
    pub fn snapshot_digest(&self) -> WResult<SnapshotDigest> {
        self.wcall_read(move |pool| async move {
            let row = sqlx::query(
                "SELECT \
                 (SELECT COUNT(*) FROM workstreams) AS workstreams, \
                 (SELECT COALESCE(SUM(revision), 0) FROM workstreams) AS revisions, \
                 (SELECT COALESCE(SUM(priority), 0) FROM workstreams) AS priorities, \
                 (SELECT COUNT(*) FROM workstream_revisions) AS snapshots, \
                 (SELECT COALESCE(SUM(revision), 0) FROM objectives) AS objective_revisions, \
                 (SELECT COUNT(*) FROM workstream_tasks) AS links, \
                 (SELECT COUNT(*) FROM workstream_repositories) AS repositories, \
                 (SELECT COUNT(*) FROM action_proposals) AS proposals, \
                 (SELECT COALESCE(MAX(updated_at), '') FROM action_proposals) AS proposal_updates",
            )
            .fetch_one(&pool)
            .await?;
            Ok(SnapshotDigest {
                workstreams: row.try_get("workstreams")?,
                revisions: row.try_get("revisions")?,
                priorities: row.try_get("priorities")?,
                snapshots: row.try_get("snapshots")?,
                objective_revisions: row.try_get("objective_revisions")?,
                links: row.try_get("links")?,
                repositories: row.try_get("repositories")?,
                proposals: row.try_get("proposals")?,
                proposal_updates: row.try_get("proposal_updates")?,
            })
        })
    }
}

const OBJECTIVE_SELECT_BY_ID: &str =
    "SELECT id, workstream_id, title, description, gates_json, revision FROM objectives \
     WHERE id = ?";
pub(crate) const OBJECTIVE_SELECT_BY_WORKSTREAM: &str =
    "SELECT id, workstream_id, title, description, gates_json, revision FROM objectives \
     WHERE workstream_id = ? ORDER BY sequence";
const LINK_SELECT_BY_TASK: &str = "SELECT l.task_id, l.workstream_id, l.objective_id, \
     t.project_id, t.state AS task_state FROM workstream_tasks l \
     JOIN tasks t ON t.id = l.task_id WHERE l.task_id = ?";
const LINK_SELECT_BY_WORKSTREAM: &str = "SELECT l.task_id, l.workstream_id, l.objective_id, \
     t.project_id, t.state AS task_state FROM workstream_tasks l \
     JOIN tasks t ON t.id = l.task_id WHERE l.workstream_id = ? ORDER BY l.task_id";

fn stale_new(entity: &'static str, id: &str, revision: i64) -> WorkstreamStoreError {
    WorkstreamStoreError::Stale {
        entity,
        id: id.to_owned(),
        expected: INITIAL_REVISION,
        actual: revision,
    }
}

pub(crate) fn require_unarchived(workstream: &Workstream) -> WResult<()> {
    if workstream.state == WorkstreamState::Archived {
        return Err(WorkstreamRuleError::WorkstreamArchived.into());
    }
    Ok(())
}

fn check_objective_revision(current: &Objective, expected: i64) -> WResult<()> {
    if current.revision != expected {
        return Err(WorkstreamStoreError::Stale {
            entity: "objective",
            id: current.id.clone(),
            expected,
            actual: current.revision,
        });
    }
    Ok(())
}

async fn workstream_exists(connection: &mut SqliteConnection, id: &str) -> WResult<bool> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM workstreams WHERE id = ?")
        .bind(id)
        .fetch_one(connection)
        .await?;
    Ok(count > 0)
}

async fn objective_exists(connection: &mut SqliteConnection, id: &str) -> WResult<bool> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM objectives WHERE id = ?")
        .bind(id)
        .fetch_one(connection)
        .await?;
    Ok(count > 0)
}

/// Links `task_id` to `workstream_id` inside the caller's transaction. Applies the rules of
/// [`SqliteStore::link_task`]: a repeated identical link returns the stored row without writing.
pub(crate) async fn link_task_in(
    transaction: &mut Transaction<'_, Sqlite>,
    workstream_id: &str,
    task_id: &str,
    objective_id: Option<&str>,
) -> WResult<WorkstreamTask> {
    let workstream = load_workstream(transaction, workstream_id).await?;
    let task_exists: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tasks WHERE id = ?")
        .bind(task_id)
        .fetch_one(&mut **transaction)
        .await?;
    if task_exists == 0 {
        return Err(WorkstreamStoreError::NotFound {
            entity: "task",
            id: task_id.to_owned(),
        });
    }
    if let Some(existing) = load_link(transaction, task_id).await? {
        if existing.workstream_id == workstream_id
            && existing.objective_id.as_deref() == objective_id
        {
            return Ok(existing);
        }
        return Err(WorkstreamStoreError::TaskAlreadyLinked {
            task_id: task_id.to_owned(),
            workstream_id: existing.workstream_id,
            objective_id: existing.objective_id,
        });
    }
    require_unarchived(&workstream)?;
    if let Some(objective_id) = objective_id {
        let objective = load_objective(transaction, objective_id).await?;
        if objective.workstream_id != workstream_id {
            return Err(WorkstreamStoreError::ObjectiveMismatch {
                objective_id: objective_id.to_owned(),
                workstream_id: workstream_id.to_owned(),
            });
        }
    }
    sqlx::query(
        "INSERT INTO workstream_tasks (task_id, workstream_id, objective_id) \
         VALUES (?, ?, ?)",
    )
    .bind(task_id)
    .bind(workstream_id)
    .bind(objective_id)
    .execute(&mut **transaction)
    .await?;
    load_link(transaction, task_id)
        .await?
        .ok_or_else(|| WorkstreamStoreError::NotFound {
            entity: "task link",
            id: task_id.to_owned(),
        })
}

pub(crate) async fn load_workstream(
    connection: &mut SqliteConnection,
    id: &str,
) -> WResult<Workstream> {
    let row = sqlx::query(
        "SELECT id, title, summary, state, revision, parent_id FROM workstreams WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or_else(|| WorkstreamStoreError::NotFound {
        entity: "workstream",
        id: id.to_owned(),
    })?;
    let mut workstream = decode_workstream(&row)?;
    workstream.repositories = sqlx::query_scalar(
        "SELECT project_id FROM workstream_repositories WHERE workstream_id = ? \
         ORDER BY project_id",
    )
    .bind(id)
    .fetch_all(connection)
    .await?;
    Ok(workstream)
}

/// The declared repositories, grouped by workstream and sorted: every workstream's, or only the
/// sub-workstreams of `parent_id`. With `active_only`, those of an archived sub-workstream are left out.
async fn declared_repositories(
    connection: &mut SqliteConnection,
    parent_id: Option<&str>,
    active_only: bool,
) -> WResult<HashMap<String, Vec<String>>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT workstream_id, project_id FROM workstream_repositories \
         WHERE ?1 IS NULL OR workstream_id IN \
           (SELECT id FROM workstreams WHERE parent_id = ?1 AND (?2 = 0 OR state <> 'archived')) \
         ORDER BY workstream_id, project_id",
    )
    .bind(parent_id)
    .bind(active_only)
    .fetch_all(connection)
    .await?;
    let mut grouped: HashMap<String, Vec<String>> = HashMap::new();
    for (workstream_id, project_id) in rows {
        grouped.entry(workstream_id).or_default().push(project_id);
    }
    Ok(grouped)
}

/// The linked tasks of `workstream_id` that are not archived, counted by state in state order. Reads
/// no task row.
async fn task_counts(
    connection: &mut SqliteConnection,
    workstream_id: &str,
) -> WResult<Vec<(TaskState, usize)>> {
    let mut counts = Vec::new();
    for row in sqlx::query(
        "SELECT t.state AS state, COUNT(*) AS n FROM workstream_tasks l \
         JOIN tasks t ON t.id = l.task_id WHERE l.workstream_id = ? AND t.archived_at IS NULL \
         GROUP BY t.state",
    )
    .bind(workstream_id)
    .fetch_all(connection)
    .await?
    {
        let state: TaskState = serde_json::from_str(&row.try_get::<String, _>("state")?)?;
        let n: i64 = row.try_get("n")?;
        counts.push((state, usize::try_from(n).unwrap_or(0)));
    }
    counts.sort_by_key(|(state, _)| *state);
    Ok(counts)
}

/// A declared repository must be a registered project that was not removed.
async fn require_registered_project(
    connection: &mut SqliteConnection,
    project_id: &str,
) -> WResult<()> {
    let registered: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM projects WHERE id = ? AND archived_at IS NULL")
            .bind(project_id)
            .fetch_optional(connection)
            .await?;
    registered
        .map(|_| ())
        .ok_or_else(|| WorkstreamStoreError::NotFound {
            entity: "project",
            id: project_id.to_owned(),
        })
}

async fn insert_repository(
    connection: &mut SqliteConnection,
    workstream_id: &str,
    project_id: &str,
) -> WResult<()> {
    sqlx::query("INSERT INTO workstream_repositories (workstream_id, project_id) VALUES (?, ?)")
        .bind(workstream_id)
        .bind(project_id)
        .execute(connection)
        .await?;
    Ok(())
}

#[derive(Clone, Copy)]
enum RepositoryChange {
    Add,
    Remove,
}

pub(crate) async fn load_objective(
    connection: &mut SqliteConnection,
    id: &str,
) -> WResult<Objective> {
    let row = sqlx::query(OBJECTIVE_SELECT_BY_ID)
        .bind(id)
        .fetch_optional(connection)
        .await?
        .ok_or_else(|| WorkstreamStoreError::NotFound {
            entity: "objective",
            id: id.to_owned(),
        })?;
    decode_objective(&row)
}

async fn load_link(
    connection: &mut SqliteConnection,
    task_id: &str,
) -> WResult<Option<WorkstreamTask>> {
    let row = sqlx::query(LINK_SELECT_BY_TASK)
        .bind(task_id)
        .fetch_optional(connection)
        .await?;
    row.as_ref().map(decode_link).transpose()
}

async fn require_linked(
    connection: &mut SqliteConnection,
    task_id: &str,
    workstream_id: &str,
) -> WResult<()> {
    match load_link(connection, task_id).await? {
        Some(link) if link.workstream_id == workstream_id => Ok(()),
        _ => Err(WorkstreamStoreError::EvidenceNotLinked {
            task_id: task_id.to_owned(),
        }),
    }
}

async fn save_objective(
    connection: &mut SqliteConnection,
    current: &Objective,
    next: &Objective,
    actor: &str,
) -> WResult<()> {
    sqlx::query(
        "UPDATE objectives SET title = ?, description = ?, gates_json = ?, revision = ?, \
         updated_at = CURRENT_TIMESTAMP WHERE id = ? AND revision = ?",
    )
    .bind(&next.title)
    .bind(&next.description)
    .bind(serde_json::to_string(&next.gates)?)
    .bind(next.revision)
    .bind(&next.id)
    .bind(current.revision)
    .execute(&mut *connection)
    .await?;
    record_revision(
        connection,
        "objective",
        &next.id,
        next.revision,
        &serde_json::to_string(next)?,
        actor,
    )
    .await
}

pub(crate) async fn record_revision(
    connection: &mut SqliteConnection,
    kind: &str,
    id: &str,
    revision: i64,
    snapshot: &str,
    actor: &str,
) -> WResult<()> {
    sqlx::query(
        "INSERT INTO workstream_revisions (entity_kind, entity_id, revision, snapshot_json, actor) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(kind)
    .bind(id)
    .bind(revision)
    .bind(snapshot)
    .bind(actor)
    .execute(connection)
    .await?;
    Ok(())
}

/// The create transaction of [`SqliteStore::create_workstream`]. A refusal drops the transaction,
/// which rolls it back.
async fn create_in(pool: &SqlitePool, workstream: &Workstream, actor: &str) -> WResult<Workstream> {
    let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
    if workstream_exists(&mut transaction, &workstream.id).await? {
        return Err(WorkstreamStoreError::AlreadyExists {
            entity: "workstream",
            id: workstream.id.clone(),
        });
    }
    let parent = match &workstream.parent_id {
        Some(parent_id) => {
            let parent = match load_workstream(&mut transaction, parent_id).await {
                Err(WorkstreamStoreError::NotFound { .. }) => {
                    return Err(WorkstreamRuleError::ParentUnavailable(parent_id.clone()).into())
                }
                loaded => loaded?,
            };
            let children: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM workstreams WHERE parent_id = ? AND state <> 'archived'",
            )
            .bind(parent_id)
            .fetch_one(&mut *transaction)
            .await?;
            parent.require_can_parent(usize::try_from(children).unwrap_or(usize::MAX))?;
            Some(parent)
        }
        None => None,
    };
    sqlx::query(
        "INSERT INTO workstreams (id, title, summary, state, revision, parent_id, priority) \
         VALUES (?, ?, ?, ?, ?, ?, (SELECT COALESCE(MAX(priority), 0) + 1 FROM workstreams))",
    )
    .bind(&workstream.id)
    .bind(&workstream.title)
    .bind(&workstream.summary)
    .bind(workstream.state.tag())
    .bind(workstream.revision)
    .bind(&workstream.parent_id)
    .execute(&mut *transaction)
    .await?;
    for project_id in &workstream.repositories {
        require_registered_project(&mut transaction, project_id).await?;
        if let Some(parent) = &parent {
            parent.require_declares(project_id)?;
        }
        insert_repository(&mut transaction, &workstream.id, project_id).await?;
    }
    record_revision(
        &mut transaction,
        "workstream",
        &workstream.id,
        workstream.revision,
        &serde_json::to_string(workstream)?,
        actor,
    )
    .await?;
    transaction.commit().await?;
    Ok(workstream.clone())
}

async fn insert_cap_hit(connection: &mut SqliteConnection, hit: &WorkstreamCapHit) -> WResult<()> {
    sqlx::query(
        "INSERT INTO workstream_cap_hits \
         (cap_kind, workstream_id, observed_value, cap_limit, turn_id, recorded_at_ms) \
         VALUES (?, ?, ?, ?, ?, CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER))",
    )
    .bind(hit.kind.tag())
    .bind(&hit.workstream_id)
    .bind(i64::try_from(hit.observed).unwrap_or(i64::MAX))
    .bind(i64::try_from(hit.limit).unwrap_or(i64::MAX))
    .bind(&hit.turn_id)
    .execute(connection)
    .await?;
    Ok(())
}

fn corrupt(detail: String) -> WorkstreamStoreError {
    sqlx::Error::Decode(detail.into()).into()
}

fn decode_workstream(row: &SqliteRow) -> WResult<Workstream> {
    let state: String = row.try_get("state")?;
    Ok(Workstream {
        id: row.try_get("id")?,
        title: row.try_get("title")?,
        summary: row.try_get("summary")?,
        state: WorkstreamState::from_tag(&state)
            .ok_or_else(|| corrupt(format!("unknown workstream state {state:?}")))?,
        revision: row.try_get("revision")?,
        repositories: Vec::new(),
        parent_id: row.try_get("parent_id")?,
    })
}

pub(crate) fn decode_objective(row: &SqliteRow) -> WResult<Objective> {
    Ok(Objective {
        id: row.try_get("id")?,
        workstream_id: row.try_get("workstream_id")?,
        title: row.try_get("title")?,
        description: row.try_get("description")?,
        gates: serde_json::from_str(&row.try_get::<String, _>("gates_json")?)?,
        revision: row.try_get("revision")?,
    })
}

fn decode_link(row: &SqliteRow) -> WResult<WorkstreamTask> {
    Ok(WorkstreamTask {
        task_id: row.try_get("task_id")?,
        workstream_id: row.try_get("workstream_id")?,
        objective_id: row.try_get("objective_id")?,
        project_id: row.try_get("project_id")?,
        task_state: serde_json::from_str(&row.try_get::<String, _>("task_state")?)?,
    })
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use orchestrator_core::contract::{
        AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
    };
    use sqlx::migrate::Migrator;
    use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};

    use super::*;
    use crate::Store;

    /// Version of the migration that introduced workstreams.
    const WORKSTREAMS_MIGRATION: i64 = 30;

    static ALL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

    /// Builds a data directory exactly as a pre-M7-07 build left it: only the
    /// migrations below 0030 applied, populated through raw SQL.
    fn legacy_database(path: &std::path::Path) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let options = SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Wal)
                .foreign_keys(true);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap();
            let legacy = Migrator {
                migrations: Cow::Owned(
                    ALL_MIGRATIONS
                        .iter()
                        .filter(|migration| migration.version < WORKSTREAMS_MIGRATION)
                        .cloned()
                        .collect(),
                ),
                ..Migrator::DEFAULT
            };
            legacy.run(&pool).await.unwrap();
            sqlx::query(
                "INSERT INTO projects (id, root_path, settings) VALUES ('p1', '/work/p1', '{}')",
            )
            .execute(&pool)
            .await
            .unwrap();
            for (id, parent) in [("t1", None), ("t2", Some("t1"))] {
                let contract = TaskContract {
                    cloud_overflow: None,
                    id: id.into(),
                    project_id: "p1".into(),
                    parent_id: parent.map(str::to_owned),
                    objective: format!("legacy {id}"),
                    kind: TaskKind::Implement,
                    agent: "codex".into(),
                    dependencies: Vec::new(),
                    verification: VerificationPolicy::None,
                    delivery: DeliveryPolicy::LocalReview,
                    autonomy: AutonomyPolicy::WorkspaceWrites,
                    max_retries: 0,
                    max_repairs: 0,
                    model_selection: None,
                    permission: Default::default(),
                    work_item: None,
                    execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
                    title: None,
                };
                sqlx::query(
                    "INSERT INTO tasks (id, project_id, parent_id, state, contract_json, version) \
                     VALUES (?, 'p1', ?, '\"Created\"', ?, 1)",
                )
                .bind(id)
                .bind(parent)
                .bind(serde_json::to_string(&contract).unwrap())
                .execute(&pool)
                .await
                .unwrap();
            }
            sqlx::query(
                "INSERT INTO coordinator_entries (id, project_id, kind, author, body) \
                 VALUES ('e1', 'p1', 'message', 'user', 'hello')",
            )
            .execute(&pool)
            .await
            .unwrap();
            let applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
                .fetch_one(&pool)
                .await
                .unwrap();
            let legacy_count = ALL_MIGRATIONS
                .iter()
                .filter(|migration| migration.version < WORKSTREAMS_MIGRATION)
                .count();
            assert_eq!(applied as usize, legacy_count);
            pool.close().await;
        });
    }

    #[test]
    fn existing_data_directory_migrates_without_loss() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("store.sqlite");
        legacy_database(&path);

        let store = SqliteStore::new(&path).unwrap();
        let versions: Vec<i64> = store
            .call(|pool| async move {
                Ok(sqlx::query_scalar(
                    "SELECT version FROM _sqlx_migrations WHERE success = 1 ORDER BY version",
                )
                .fetch_all(&pool)
                .await?)
            })
            .unwrap();
        assert!(versions.contains(&WORKSTREAMS_MIGRATION));
        assert_eq!(
            versions,
            ALL_MIGRATIONS
                .iter()
                .map(|migration| migration.version)
                .collect::<Vec<_>>()
        );

        assert_eq!(store.get_project("p1").unwrap().root_path, "/work/p1");
        let tasks = store.list().unwrap();
        assert_eq!(tasks.len(), 2);
        let child = store.get("t2").unwrap();
        assert_eq!(child.contract.objective, "legacy t2");
        assert_eq!(child.contract.parent_id.as_deref(), Some("t1"));
        // The one intended loss: 0053 made coordinators opt-in and removed every
        // coordinator that existed, with its notes.
        let entries: i64 = store
            .call(|pool| async move {
                Ok(
                    sqlx::query_scalar("SELECT COUNT(*) FROM coordinator_entries")
                        .fetch_one(&pool)
                        .await?,
                )
            })
            .unwrap();
        assert_eq!(entries, 0);
        assert!(store.list_workstreams(None).unwrap().is_empty());

        store
            .create_workstream(&Workstream::new("w1", "Initiative", "").unwrap(), "user")
            .unwrap();
        let link = store.link_task("w1", "t2", None).unwrap();
        assert_eq!(link.project_id, "p1");
        assert_eq!(store.get("t2").unwrap(), child);
    }
}
