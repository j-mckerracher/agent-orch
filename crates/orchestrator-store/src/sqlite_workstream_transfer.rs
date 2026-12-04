//! Moving work from a workstream to one of its sub-workstreams (sub-workstreams, step I1).
//!
//! What may move is what has done no work yet. A task has done work when it is past `Queued` or
//! has any attempt, so a failed task that was retried and is `Queued` again stays put:
//!
//! * an objective, with its gates intact, together with every task linked to it, when each of
//!   those tasks is `Created` or `Queued`, has no attempt and is bound to no routed request;
//! * a task linked to the source, `Created` or `Queued`, with no attempt, bound to no routed
//!   request, and running in a repository the destination declares.
//!
//! A task that carries a routed request cannot move: `tasks.routed_request_id` is written once
//! (migration 0103), so the request would stay with the source while the task served the
//! destination, and neither would count the task as open work. The source cancels it and routes
//! its work again instead. A gate keeps the task that evidences it: a move that would split a
//! gate from its evidence is refused.
//!
//! [`plan`] decides, from rows already read, and touches no database. [`SqliteStore::transfer_work`]
//! reads the rows, runs the plan and applies it in one transaction, so a refusal writes nothing.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use orchestrator_core::task::TaskState;
use orchestrator_core::workstream::Objective;
use sqlx::Row;

use crate::sqlite_workstreams::{
    decode_objective, load_workstream, record_revision, require_unarchived, WResult,
    WorkstreamStoreError, OBJECTIVE_SELECT_BY_WORKSTREAM,
};
use crate::SqliteStore;

/// Why [`SqliteStore::transfer_work`] moved nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferRefusal {
    /// The request names no objective and no task.
    NothingToTransfer,
    /// The destination is not a direct sub-workstream of the source.
    TargetNotDirectChild,
    ObjectiveNotInSource(String),
    TaskNotInSource(String),
    /// The task is running, waiting, verifying or finished.
    TaskNotUnstarted(String),
    /// A task of the objective is running, waiting, verifying or finished.
    ObjectiveHasStartedWork {
        objective_id: String,
        task_id: String,
    },
    /// The task carries a routed request, which cannot follow it.
    TaskBoundToRoutedRequest(String),
    /// The destination does not declare the repository the task runs in.
    TaskRepositoryOutsideChild {
        task_id: String,
        project_id: String,
    },
    /// A gate of a moving objective cites a task that stays behind.
    GateEvidenceStaysInParent {
        objective_id: String,
        task_id: String,
    },
    /// A gate of an objective that stays cites a task that would move.
    GateEvidenceWouldMove {
        objective_id: String,
        task_id: String,
    },
}

impl TransferRefusal {
    /// Stable code of the refusal.
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NothingToTransfer => "nothing_to_transfer",
            Self::TargetNotDirectChild => "transfer_target_not_direct_child",
            Self::ObjectiveNotInSource(_) => "objective_not_in_source",
            Self::TaskNotInSource(_) => "task_not_in_source",
            Self::TaskNotUnstarted(_) => "task_not_unstarted",
            Self::ObjectiveHasStartedWork { .. } => "objective_has_started_work",
            Self::TaskBoundToRoutedRequest(_) => "task_bound_to_routed_request",
            Self::TaskRepositoryOutsideChild { .. } => "task_repository_outside_child",
            Self::GateEvidenceStaysInParent { .. } => "gate_evidence_stays_in_parent",
            Self::GateEvidenceWouldMove { .. } => "gate_evidence_would_move",
        }
    }
}

impl fmt::Display for TransferRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToTransfer => write!(f, "name an objective or a task to move"),
            Self::TargetNotDirectChild => {
                write!(f, "work moves only to a direct sub-workstream")
            }
            Self::ObjectiveNotInSource(id) => write!(f, "objective {id} is not in the source"),
            Self::TaskNotInSource(id) => write!(f, "task {id} is not linked to the source"),
            Self::TaskNotUnstarted(id) => write!(f, "task {id} has started"),
            Self::ObjectiveHasStartedWork {
                objective_id,
                task_id,
            } => write!(f, "task {task_id} of objective {objective_id} has started"),
            Self::TaskBoundToRoutedRequest(id) => {
                write!(f, "task {id} serves a routed request and cannot move")
            }
            Self::TaskRepositoryOutsideChild {
                task_id,
                project_id,
            } => write!(
                f,
                "task {task_id} runs in {project_id}, which the sub-workstream does not declare"
            ),
            Self::GateEvidenceStaysInParent {
                objective_id,
                task_id,
            } => write!(
                f,
                "a gate of objective {objective_id} cites task {task_id}, which stays behind"
            ),
            Self::GateEvidenceWouldMove {
                objective_id,
                task_id,
            } => write!(
                f,
                "a gate of objective {objective_id}, which stays, cites task {task_id}, which would move"
            ),
        }
    }
}

impl std::error::Error for TransferRefusal {}

/// What [`SqliteStore::transfer_work`] moved, sorted. `task_ids` includes the tasks that went
/// with their objective.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransferOutcome {
    pub objective_ids: Vec<String>,
    pub task_ids: Vec<String>,
}

/// One task linked to the source, as the plan reads it.
struct LinkedTask {
    task_id: String,
    objective_id: Option<String>,
    project_id: String,
    state: TaskState,
    bound_to_request: bool,
    /// An attempt exists. A failed task that was retried is `Queued` again but has run.
    has_attempts: bool,
}

impl LinkedTask {
    fn unstarted(&self) -> bool {
        matches!(self.state, TaskState::Created | TaskState::Queued) && !self.has_attempts
    }
}

/// A transfer that passed every rule.
struct Plan {
    objectives: Vec<Objective>,
    /// Each moving task with the objective it keeps in the destination, if its objective moves.
    tasks: BTreeMap<String, Option<String>>,
}

fn plan(
    objectives: &[Objective],
    tasks: &[LinkedTask],
    destination_repositories: &[String],
    objective_ids: &BTreeSet<&str>,
    task_ids: &BTreeSet<&str>,
) -> Result<Plan, TransferRefusal> {
    let mut moving_objectives = Vec::new();
    let mut moving_tasks: BTreeMap<String, Option<String>> = BTreeMap::new();
    for id in objective_ids {
        let objective = objectives
            .iter()
            .find(|objective| objective.id == *id)
            .ok_or_else(|| TransferRefusal::ObjectiveNotInSource((*id).to_owned()))?;
        for task in tasks
            .iter()
            .filter(|task| task.objective_id.as_deref() == Some(*id))
        {
            if !task.unstarted() {
                return Err(TransferRefusal::ObjectiveHasStartedWork {
                    objective_id: objective.id.clone(),
                    task_id: task.task_id.clone(),
                });
            }
            if task.bound_to_request {
                return Err(TransferRefusal::TaskBoundToRoutedRequest(
                    task.task_id.clone(),
                ));
            }
            moving_tasks.insert(task.task_id.clone(), Some(objective.id.clone()));
        }
        moving_objectives.push(objective.clone());
    }
    for id in task_ids {
        let task = tasks
            .iter()
            .find(|task| task.task_id == *id)
            .ok_or_else(|| TransferRefusal::TaskNotInSource((*id).to_owned()))?;
        if !task.unstarted() {
            return Err(TransferRefusal::TaskNotUnstarted(task.task_id.clone()));
        }
        if task.bound_to_request {
            return Err(TransferRefusal::TaskBoundToRoutedRequest(
                task.task_id.clone(),
            ));
        }
        moving_tasks.entry(task.task_id.clone()).or_insert(None);
    }
    for task in tasks
        .iter()
        .filter(|task| moving_tasks.contains_key(&task.task_id))
    {
        if !destination_repositories.contains(&task.project_id) {
            return Err(TransferRefusal::TaskRepositoryOutsideChild {
                task_id: task.task_id.clone(),
                project_id: task.project_id.clone(),
            });
        }
    }
    for objective in objectives {
        let moves = objective_ids.contains(objective.id.as_str());
        for task_id in objective
            .gates
            .iter()
            .filter_map(|gate| gate.evidence_task_id.as_ref())
        {
            let task_moves = moving_tasks.contains_key(task_id);
            let (objective_id, task_id) = (objective.id.clone(), task_id.clone());
            if moves && !task_moves {
                return Err(TransferRefusal::GateEvidenceStaysInParent {
                    objective_id,
                    task_id,
                });
            }
            if !moves && task_moves {
                return Err(TransferRefusal::GateEvidenceWouldMove {
                    objective_id,
                    task_id,
                });
            }
        }
    }
    Ok(Plan {
        objectives: moving_objectives,
        tasks: moving_tasks,
    })
}

impl SqliteStore {
    /// Moves objectives and unstarted tasks from `from_id` to `to_id`, a direct sub-workstream of
    /// it, in one transaction. The rules are in the module docs. A refusal is
    /// [`WorkstreamStoreError::Transfer`] and writes nothing.
    ///
    /// Gates move with their objective and stay as they were. Each moved objective gets a new
    /// revision snapshot. Both workstreams get one too, and it carries a `transfer` entry with
    /// the source, the destination, and the moved objective and task ids, so the history shows
    /// what moved even when only tasks did.
    pub fn transfer_work(
        &self,
        from_id: &str,
        to_id: &str,
        objective_ids: &[String],
        task_ids: &[String],
        actor: &str,
    ) -> WResult<TransferOutcome> {
        let (from_id, to_id, actor) = (from_id.to_owned(), to_id.to_owned(), actor.to_owned());
        let (objective_ids, task_ids) = (objective_ids.to_vec(), task_ids.to_vec());
        self.wcall(move |pool| async move {
            let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
            let from = load_workstream(&mut transaction, &from_id).await?;
            let to = load_workstream(&mut transaction, &to_id).await?;
            if to.parent_id.as_deref() != Some(from.id.as_str()) {
                return Err(TransferRefusal::TargetNotDirectChild.into());
            }
            require_unarchived(&from)?;
            require_unarchived(&to)?;
            let wanted_objectives: BTreeSet<&str> =
                objective_ids.iter().map(String::as_str).collect();
            let wanted_tasks: BTreeSet<&str> = task_ids.iter().map(String::as_str).collect();
            if wanted_objectives.is_empty() && wanted_tasks.is_empty() {
                return Err(TransferRefusal::NothingToTransfer.into());
            }

            let objectives = sqlx::query(OBJECTIVE_SELECT_BY_WORKSTREAM)
                .bind(&from_id)
                .fetch_all(&mut *transaction)
                .await?
                .iter()
                .map(decode_objective)
                .collect::<WResult<Vec<_>>>()?;
            let mut tasks = Vec::new();
            for row in sqlx::query(
                "SELECT l.task_id, l.objective_id, t.project_id, t.state, \
                 t.routed_request_id IS NOT NULL AS bound, \
                 EXISTS (SELECT 1 FROM attempts a WHERE a.task_id = t.id) AS ran \
                 FROM workstream_tasks l JOIN tasks t ON t.id = l.task_id \
                 WHERE l.workstream_id = ? ORDER BY l.task_id",
            )
            .bind(&from_id)
            .fetch_all(&mut *transaction)
            .await?
            {
                tasks.push(LinkedTask {
                    task_id: row.try_get("task_id")?,
                    objective_id: row.try_get("objective_id")?,
                    project_id: row.try_get("project_id")?,
                    state: serde_json::from_str(&row.try_get::<String, _>("state")?)?,
                    bound_to_request: row.try_get("bound")?,
                    has_attempts: row.try_get("ran")?,
                });
            }
            let plan = plan(
                &objectives,
                &tasks,
                &to.repositories,
                &wanted_objectives,
                &wanted_tasks,
            )?;

            // The composite key (objective, workstream) of a task link must hold at every
            // statement, so the links let go of their objective, the objectives move, and the
            // links follow.
            for task_id in plan.tasks.keys() {
                sqlx::query("UPDATE workstream_tasks SET objective_id = NULL WHERE task_id = ?")
                    .bind(task_id)
                    .execute(&mut *transaction)
                    .await?;
            }
            for objective in &plan.objectives {
                let mut next = objective.clone();
                next.workstream_id = to_id.clone();
                next.revision += 1;
                sqlx::query(
                    "UPDATE objectives SET workstream_id = ?, revision = ?, \
                     updated_at = CURRENT_TIMESTAMP WHERE id = ? AND revision = ?",
                )
                .bind(&next.workstream_id)
                .bind(next.revision)
                .bind(&next.id)
                .bind(objective.revision)
                .execute(&mut *transaction)
                .await?;
                record_revision(
                    &mut transaction,
                    "objective",
                    &next.id,
                    next.revision,
                    &serde_json::to_string(&next)?,
                    &actor,
                )
                .await?;
            }
            for (task_id, objective_id) in &plan.tasks {
                sqlx::query(
                    "UPDATE workstream_tasks SET workstream_id = ?, objective_id = ? \
                     WHERE task_id = ? AND workstream_id = ?",
                )
                .bind(&to_id)
                .bind(objective_id)
                .bind(task_id)
                .bind(&from_id)
                .execute(&mut *transaction)
                .await?;
            }
            let transfer = serde_json::json!({
                "from": from_id,
                "to": to_id,
                "objective_ids": plan.objectives.iter().map(|o| &o.id).collect::<Vec<_>>(),
                "task_ids": plan.tasks.keys().collect::<Vec<_>>(),
            });
            for workstream in [&from, &to] {
                let next = workstream.apply_update(None, None, None)?;
                sqlx::query(
                    "UPDATE workstreams SET revision = ?, updated_at = CURRENT_TIMESTAMP \
                     WHERE id = ? AND revision = ?",
                )
                .bind(next.revision)
                .bind(&next.id)
                .bind(workstream.revision)
                .execute(&mut *transaction)
                .await?;
                record_revision(
                    &mut transaction,
                    "workstream",
                    &next.id,
                    next.revision,
                    &{
                        let mut snapshot = serde_json::to_value(&next)?;
                        snapshot["transfer"] = transfer.clone();
                        snapshot.to_string()
                    },
                    &actor,
                )
                .await?;
            }
            transaction.commit().await?;
            Ok(TransferOutcome {
                objective_ids: plan.objectives.into_iter().map(|o| o.id).collect(),
                task_ids: plan.tasks.into_keys().collect(),
            })
        })
    }
}

impl From<TransferRefusal> for WorkstreamStoreError {
    fn from(refusal: TransferRefusal) -> Self {
        Self::Transfer(refusal)
    }
}
