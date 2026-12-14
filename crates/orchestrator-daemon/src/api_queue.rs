//! Read-only capacity and queue snapshot (`queue.snapshot`).
//!
//! Contract (plan: `docs/technical-implementation-plan.md`, board item M7-05;
//! full description in `docs/queue-snapshot.md`):
//!
//! * Method `queue.snapshot`, capability `queue`, authenticated like every
//!   other method. Params: none (`null` or `{}`); anything else is
//!   `InvalidParams`.
//! * Result:
//!   `{ as_of_sequence, epoch, limits{max_concurrent_workers,
//!   max_workers_per_project}, dispatch_blocked, running[{task_id, project_id,
//!   agent, placement, placement_reason, placement_target}], queued[{task_id, project_id, position|null,
//!   waiting_reason, waiting_on|null, waiting_detail|null, load?, placement, placement_reason, placement_target}] }`.
//! * `waiting_reason` is `dependency`, `decision`, `global_cap`, `project_cap`,
//!   `approval`, `load` or `other`. `decision` means the task has a question open for the
//!   user (`waiting_detail` `open_question`). `load` means the machine load gate is closed; the entry
//!   then also carries `load: {meter, mean_percent, limit_percent,
//!   reopen_percent}` (whole percents, no path). It comes from a real scheduler pass over the same task
//!   records and the daemon's real limits, so it matches what the executor
//!   decides. Only `Queued` tasks appear; `Created` tasks are not admitted. A `Waiting` task
//!   (its worker ended its turn to wait for a reply) is in neither list; one with a reply to
//!   deliver resumes under the same caps, so it can take a slot a queued task would get.
//! * Cloud-target tasks that overflow did not place are in neither list. `cloud` counts every cloud-target task
//!   that is running or queued and reports the configured `max_concurrent_runs`. A task overflow placed on
//!   the cloud (DPES-1296) is listed in `running` or `queued` with
//!   `placement: "cloud"`, its stored `placement_reason`, and the `placement_target` agent, model and thinking
//!   level that runs it. A placed queued entry has no local position and waits as `cloud_pending`.
//! * `position` is the 1-based "up next" order: tasks the scheduler starts on
//!   the next pass come first, then capacity-blocked tasks in the fair
//!   (round-robin over projects, continuing from the executor's fairness
//!   cursor) order a pass without capacity limits would start them. Tasks that
//!   cannot start for a reason other than capacity have `position: null`.
//!   `queued` is sorted by position (nulls last), then task id. Placed entries come after every
//!   local entry.
//! * `as_of_sequence` is the latest event sequence the snapshot reflects. The
//!   task list is read between two reads of that sequence and retried when it
//!   moved, so `tasks.list` read at the same sequence agrees with it. If the
//!   journal keeps moving, the earlier sequence is reported: the snapshot then
//!   reflects at least every event up to `as_of_sequence`.
//! * Results omit worktree paths. The scheduler's capacity is the only slot
//!   model; no fixed slot count is invented.

use std::collections::{BTreeMap, BTreeSet};

use std::time::Instant;

use crate::executor::{local_scheduler_records, local_scheduler_state, DispatchHold};
use orchestrator_core::contract::CloudOverflowConsent;
use orchestrator_core::load_gate::LoadHold;
use orchestrator_core::scheduler::{
    RejectionReason, SchedulerLimits, SchedulerSnapshot, StartGate, WaitingReason,
};
use orchestrator_store::{CloudPlacement, PlacedTask, TaskRecord};

use super::*;

const CONSISTENT_READ_ATTEMPTS: usize = 4;

#[derive(Serialize)]
struct QueueLimits {
    max_concurrent_workers: usize,
    max_workers_per_project: usize,
}

#[derive(Serialize)]
struct RunningEntry {
    task_id: String,
    project_id: String,
    agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    stalled: Option<super::wake::TaskStall>,
    #[serde(flatten)]
    placement: PlacementView,
}

#[derive(Serialize)]
struct QueuedEntry {
    task_id: String,
    project_id: String,
    position: Option<usize>,
    waiting_reason: &'static str,
    waiting_on: Option<String>,
    waiting_detail: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    load: Option<LoadWait>,
    #[serde(flatten)]
    placement: PlacementView,
}

/// What a placed task adds to its queue entry (DPES-1296). A local task carries the default: every field is `null`.
#[derive(Serialize, Default)]
struct PlacementView {
    /// `"cloud"` for a task overflow placed on the cloud, `null` for a local one.
    placement: Option<&'static str>,
    /// The reason the task was placed with, as the daemon recorded it. `null` when the row holds none.
    placement_reason: Option<Value>,
    /// The cloud agent, model and thinking level that run the task.
    placement_target: Option<PlacementTarget>,
    /// The GitHub connection a queued local task waits for before overflow can place it (DPES-1292), else `null`.
    placement_wait: Option<String>,
}

#[derive(Serialize)]
struct PlacementTarget {
    agent: String,
    model: String,
    thinking: String,
}

impl PlacementView {
    fn of(placed: &PlacedTask) -> Self {
        Self::cloud(
            placed.record.contract.cloud_overflow.as_ref(),
            placed.reason_json.as_deref(),
        )
    }

    /// The view of a task placed on the cloud: the stored reason as JSON, which is `null` when it does not parse,
    /// and the cloud agent, model and thinking level its consent names.
    fn cloud(consent: Option<&CloudOverflowConsent>, reason_json: Option<&str>) -> Self {
        Self {
            placement_wait: None,
            placement: Some("cloud"),
            placement_reason: reason_json.and_then(|json| serde_json::from_str(json).ok()),
            placement_target: CloudPlacement::consent(reason_json, consent).map(|consent| {
                PlacementTarget {
                    agent: consent.agent,
                    model: consent.model,
                    thinking: consent.thinking,
                }
            }),
        }
    }

    /// The view of a queued local task: no placement, and the GitHub connection it waits for, if any (DPES-1292).
    fn waiting(wait: Option<&String>) -> Self {
        Self {
            placement_wait: wait.cloned(),
            ..Self::default()
        }
    }
}

/// The meter that holds new starts back, in whole percents.
#[derive(Serialize)]
struct LoadWait {
    meter: &'static str,
    mean_percent: u8,
    limit_percent: u8,
    reopen_percent: u8,
}

impl From<LoadHold> for LoadWait {
    fn from(hold: LoadHold) -> Self {
        Self {
            meter: hold.meter.as_str(),
            mean_percent: hold.mean_percent,
            limit_percent: hold.limit_percent,
            reopen_percent: hold.reopen_percent(),
        }
    }
}

#[derive(Serialize)]
pub(super) struct QueueSnapshot {
    as_of_sequence: i64,
    epoch: String,
    limits: QueueLimits,
    dispatch_blocked: bool,
    running: Vec<RunningEntry>,
    queued: Vec<QueuedEntry>,
    cloud: CloudQueue,
}

/// Cloud-target task counts and run capacity (DPES-882).
#[derive(Clone, Copy, Serialize)]
struct CloudQueue {
    running: usize,
    queued: usize,
    max_concurrent_runs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    wait_reason: Option<&'static str>,
}

pub(super) struct Reading {
    pub(super) sequence: i64,
    /// Local tasks, and the cloud tasks a local task depends on (`local_scheduler_records`).
    pub(super) tasks: Vec<TaskRecord>,
    /// Placed tasks (DPES-1296) that are queued or running. The local scheduler never reads them.
    pub(super) placed: Vec<PlacedTask>,
    pub(super) workspaces: Vec<Workspace>,
    projects: Vec<Project>,
    /// Tasks with a question open for the user; the scheduler holds them back.
    pub(super) open_questions: BTreeSet<String>,
    /// Tasks of a suspended workstream; the scheduler holds them back.
    pub(super) suspended: BTreeSet<String>,
    /// Waiting tasks with a reply to deliver: a pass resumes them under the same caps.
    pub(super) resumable: BTreeSet<String>,
    /// Queued local tasks an overflow placement waits to put on the cloud, by the GitHub code they wait for (DPES-1292).
    pub(super) placement_waits: BTreeMap<String, String>,
    cloud: CloudQueue,
}

impl DaemonApi {
    pub(super) fn queue_snapshot(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let reading = self.consistent_reading()?;
        let (cursor, dispatch_blocked) = self
            .executor
            .as_ref()
            .map_or((None, false), |executor| executor.dispatch_state());
        let registered: BTreeSet<&str> = reading
            .projects
            .iter()
            .map(|project| project.id.as_str())
            .collect();
        // Same rule as the executor: a task may start while its project is registered.
        let authorization = |project_id: &str, _task_id: &str| registered.contains(project_id);
        let hold = match self.executor.as_ref() {
            Some(executor) => executor.reported_dispatch_hold().map_err(map_store_error)?,
            None => self
                .store
                .orchestrator_settings()
                .map_err(map_store_error)?
                .work_paused
                .then_some(DispatchHold::Manual),
        };
        let mut snapshot = build_snapshot(
            &reading,
            self.store.store_epoch().map_err(map_store_error)?,
            self.config.limits.get(),
            cursor.as_deref(),
            dispatch_blocked,
            hold,
            self.config.load.start_gate(Instant::now()),
            &authorization,
        )?;
        for entry in &mut snapshot.running {
            entry.stalled = self.stalls.get(&entry.task_id);
        }
        if snapshot.cloud.queued > 0 {
            snapshot.cloud.wait_reason = self.config.cloud_dispatch_hold.code();
        }
        serde_json::to_value(snapshot).map_err(|_| RpcError::Internal)
    }

    pub(super) fn consistent_reading(&self) -> Result<Reading, RpcError> {
        settle(
            CONSISTENT_READ_ATTEMPTS,
            || self.store.latest_event_sequence().map_err(map_store_error),
            |sequence| {
                Ok(Reading {
                    sequence,
                    tasks: local_scheduler_records(&self.store).map_err(map_store_error)?,
                    placed: self
                        .store
                        .placed_tasks_in(&[TaskState::Queued, TaskState::Running])
                        .map_err(map_store_error)?,
                    workspaces: self.store.list_workspaces().map_err(map_store_error)?,
                    projects: self.store.list_projects().map_err(map_store_error)?,
                    open_questions: self
                        .store
                        .tasks_with_open_questions()
                        .map_err(map_store_error)?,
                    suspended: self
                        .store
                        .tasks_in_suspended_workstreams()
                        .map_err(map_store_error)?,
                    resumable: self
                        .store
                        .tasks_ready_to_resume()
                        .map_err(map_store_error)?,
                    placement_waits: self.store.placement_waits().map_err(map_store_error)?,
                    cloud: CloudQueue {
                        running: self
                            .store
                            .count_cloud_tasks(
                                TaskState::Running,
                                self.config.cloud_caps.max_concurrent,
                            )
                            .map_err(map_store_error)?,
                        queued: self
                            .store
                            .count_cloud_tasks(TaskState::Queued, self.config.cloud_caps.max_queued)
                            .map_err(map_store_error)?,
                        max_concurrent_runs: self.config.cloud_caps.max_concurrent,
                        wait_reason: None,
                    },
                })
            },
        )
    }

    /// Whether a pass would start `task_id` if the user forced it: the task is queued and its
    /// dependencies, open questions, project registration and worktree allow it. Only the worker
    /// caps and the load gate are what a force skips.
    pub(super) fn can_start_forced(&self, task_id: &str) -> Result<bool, RpcError> {
        let reading = self.consistent_reading()?;
        let registered: BTreeSet<&str> = reading
            .projects
            .iter()
            .map(|project| project.id.as_str())
            .collect();
        let authorization = |project_id: &str, _task_id: &str| registered.contains(project_id);
        let cursor = self
            .executor
            .as_ref()
            .and_then(|executor| executor.dispatch_state().0);
        let snapshots = task_snapshots(&reading);
        let forced = BTreeSet::from([task_id.to_owned()]);
        let plan = Scheduler::new(
            SchedulerSnapshot {
                tasks: &snapshots,
                last_started_project: cursor.as_deref(),
            },
            self.config.limits.get(),
        )
        .map_err(|_| RpcError::Internal)?
        .with_open_questions(&reading.open_questions)
        .with_suspended(&reading.suspended)
        .with_resumable(&reading.resumable)
        .with_forced(&forced)
        .schedule(Some(&authorization));
        Ok(plan.started.iter().any(|started| started == task_id))
    }
}

/// Reads with `read(sequence_before)` until the journal sequence is the same
/// before and after, at most `attempts` times; if it never settles, the last
/// reading is returned with the sequence it started at.
pub(super) fn settle<T>(
    attempts: usize,
    mut latest_sequence: impl FnMut() -> Result<i64, RpcError>,
    mut read: impl FnMut(i64) -> Result<T, RpcError>,
) -> Result<T, RpcError> {
    let mut last = None;
    for _ in 0..attempts {
        let before = latest_sequence()?;
        let reading = read(before)?;
        if before == latest_sequence()? {
            return Ok(reading);
        }
        last = Some(reading);
    }
    last.ok_or(RpcError::Internal)
}

fn task_snapshots(reading: &Reading) -> Vec<TaskSnapshot<'_>> {
    reading
        .tasks
        .iter()
        .map(|task| TaskSnapshot {
            contract: &task.contract,
            state: local_scheduler_state(task),
            workspace: reading
                .workspaces
                .iter()
                .rev()
                .find(|workspace| workspace.task_id == task.contract.id),
        })
        .collect()
}

pub(super) fn build_snapshot(
    reading: &Reading,
    epoch: String,
    limits: SchedulerLimits,
    cursor: Option<&str>,
    dispatch_blocked: bool,
    hold: Option<DispatchHold>,
    gate: StartGate,
    authorization: &dyn Fn(&str, &str) -> bool,
) -> Result<QueueSnapshot, RpcError> {
    let snapshots = task_snapshots(reading);
    let plan_with = |limits: SchedulerLimits, gate: StartGate| {
        Scheduler::new(
            SchedulerSnapshot {
                tasks: &snapshots,
                last_started_project: cursor,
            },
            limits,
        )
        .map(|scheduler| {
            scheduler
                .with_start_gate(gate)
                .with_open_questions(&reading.open_questions)
                .with_suspended(&reading.suspended)
                .with_resumable(&reading.resumable)
                .schedule(Some(&authorization))
        })
        .map_err(|_| RpcError::Internal)
    };
    let real = plan_with(limits, gate)?;
    let unbounded =
        SchedulerLimits::new(Some(usize::MAX), Some(usize::MAX)).map_err(|_| RpcError::Internal)?;
    // Positions stay the fair order while the load gate is closed.
    let order = plan_with(unbounded, StartGate::Open)?;

    // Tasks that start now come first; capacity-blocked ones follow in the
    // fair order they would start once capacity frees up.
    let upcoming = real.started.iter().chain(
        order
            .started
            .iter()
            .filter(|task_id| !real.started.contains(task_id)),
    );
    let positions: BTreeMap<&str, usize> = upcoming
        .enumerate()
        .map(|(index, task_id)| (task_id.as_str(), index + 1))
        .collect();
    let rejections: BTreeMap<&str, &RejectionReason> = real
        .rejected
        .iter()
        .map(|rejection| (rejection.task_id.as_str(), &rejection.reason))
        .collect();
    let pending: BTreeSet<&str> = real.started.iter().map(String::as_str).collect();

    let mut running: Vec<RunningEntry> = reading
        .tasks
        .iter()
        .filter(|task| local_scheduler_state(task) == TaskState::Running)
        .map(|task| RunningEntry {
            task_id: task.contract.id.clone(),
            project_id: task.contract.project_id.clone(),
            agent: task.sessions.last().map_or_else(
                || task.contract.agent.clone(),
                |session| session.adapter.clone(),
            ),
            stalled: None,
            placement: PlacementView::default(),
        })
        .chain(
            reading
                .placed
                .iter()
                .filter(|placed| placed.record.state == TaskState::Running)
                .map(|placed| {
                    let placement = PlacementView::of(placed);
                    RunningEntry {
                        task_id: placed.record.contract.id.clone(),
                        project_id: placed.record.contract.project_id.clone(),
                        agent: placement.placement_target.as_ref().map_or_else(
                            || placed.record.contract.agent.clone(),
                            |target| target.agent.clone(),
                        ),
                        stalled: None,
                        placement,
                    }
                }),
        )
        .collect();
    running.sort_by(|left, right| left.task_id.cmp(&right.task_id));

    let mut queued: Vec<QueuedEntry> = reading
        .tasks
        .iter()
        .filter(|task| local_scheduler_state(task) == TaskState::Queued)
        .map(|task| {
            let task_id = task.contract.id.as_str();
            let (reason, waiting_on, detail, load) = match rejections.get(task_id).copied() {
                // A held dispatch starts nothing, so a capacity rejection is the hold's to report.
                Some(
                    RejectionReason::GlobalLimitReached | RejectionReason::ProjectLimitReached,
                ) if hold.is_some() => (
                    WaitingReason::Other,
                    None,
                    hold.map(DispatchHold::waiting_detail),
                    None,
                ),
                Some(rejection) => explain(rejection),
                None if pending.contains(task_id) && dispatch_blocked => {
                    (WaitingReason::Other, None, Some("dispatch_blocked"), None)
                }
                None if pending.contains(task_id) && hold.is_some() => (
                    WaitingReason::Other,
                    None,
                    hold.map(DispatchHold::waiting_detail),
                    None,
                ),
                None => (WaitingReason::Other, None, Some("dispatch_pending"), None),
            };
            QueuedEntry {
                task_id: task.contract.id.clone(),
                project_id: task.contract.project_id.clone(),
                position: positions.get(task_id).copied(),
                waiting_reason: reason.as_str(),
                waiting_on,
                waiting_detail: detail,
                load,
                placement: PlacementView::waiting(reading.placement_waits.get(task_id)),
            }
        })
        .chain(
            reading
                .placed
                .iter()
                .filter(|placed| placed.record.state == TaskState::Queued)
                .map(|placed| QueuedEntry {
                    task_id: placed.record.contract.id.clone(),
                    project_id: placed.record.contract.project_id.clone(),
                    position: None,
                    waiting_reason: WaitingReason::Other.as_str(),
                    waiting_on: None,
                    waiting_detail: Some("cloud_pending"),
                    load: None,
                    placement: PlacementView::of(placed),
                }),
        )
        .collect();
    queued.sort_by(|left, right| {
        // A task overflow placed on the cloud sorts after every local queued task (DPES-1296).
        let key = |entry: &QueuedEntry| {
            (
                entry.placement.placement.is_some(),
                entry.position.unwrap_or(usize::MAX),
                entry.task_id.clone(),
            )
        };
        key(left).cmp(&key(right))
    });

    Ok(QueueSnapshot {
        as_of_sequence: reading.sequence,
        epoch,
        limits: QueueLimits {
            max_concurrent_workers: limits.max_concurrent_workers(),
            max_workers_per_project: limits.max_workers_per_project(),
        },
        dispatch_blocked,
        running,
        queued,
        cloud: reading.cloud,
    })
}

type Explained = (
    WaitingReason,
    Option<String>,
    Option<&'static str>,
    Option<LoadWait>,
);

fn explain(reason: &RejectionReason) -> Explained {
    let category = reason.waiting_reason();
    match reason {
        RejectionReason::DependencyNotSucceeded { dependency_id } => {
            (category, Some(dependency_id.clone()), None, None)
        }
        RejectionReason::Unauthorized => (category, None, Some("project_not_registered"), None),
        RejectionReason::AwaitingDecision => (category, None, Some("open_question"), None),
        RejectionReason::WorkstreamSuspended => {
            (category, None, Some("workstream_suspended"), None)
        }
        RejectionReason::WorktreeOwned { owner_task_id, .. } => (
            category,
            Some(owner_task_id.clone()),
            Some("worktree_owned"),
            None,
        ),
        RejectionReason::TaskNotQueued { .. } => (category, None, Some("not_queued"), None),
        RejectionReason::GlobalLimitReached | RejectionReason::ProjectLimitReached => {
            (category, None, None, None)
        }
        RejectionReason::LoadGateClosed(hold) => (category, None, None, Some((*hold).into())),
    }
}

#[cfg(test)]
mod placement_view_tests {
    use super::*;
    use serde_json::json;

    const REASON: &str = r#"{"source":"load","reason_code":"cpu_over_threshold","observed":96.4,"limit":90.0,"held_ms":130000}"#;

    #[test]
    fn a_local_entry_serializes_every_placement_field_as_null() {
        let value = serde_json::to_value(PlacementView::default()).unwrap();
        assert_eq!(
            value,
            json!({"placement": null, "placement_reason": null, "placement_target": null, "placement_wait": null})
        );
    }

    #[test]
    fn a_placed_task_names_its_reason_and_the_cloud_agent_that_runs_it() {
        let standing = CloudOverflowConsent::standing();
        let value =
            serde_json::to_value(PlacementView::cloud(Some(&standing), Some(REASON))).unwrap();
        assert_eq!(value["placement"], json!("cloud"));
        assert_eq!(
            value["placement_reason"]["reason_code"],
            json!("cpu_over_threshold")
        );
        assert_eq!(value["placement_reason"]["observed"], json!(96.4));
        assert_eq!(value["placement_reason"]["held_ms"], json!(130000));
        assert_eq!(value["placement_target"]["agent"], json!(standing.agent));
        assert_eq!(value["placement_target"]["model"], json!(standing.model));
        assert_eq!(
            value["placement_target"]["thinking"],
            json!(standing.thinking)
        );
    }

    #[test]
    fn a_reason_that_does_not_parse_is_null_not_an_invented_reason() {
        let standing = CloudOverflowConsent::standing();
        let value =
            serde_json::to_value(PlacementView::cloud(Some(&standing), Some("{not json"))).unwrap();
        assert_eq!(value["placement"], json!("cloud"));
        assert_eq!(value["placement_reason"], json!(null));
    }

    #[test]
    fn a_placed_task_without_consent_names_no_agent() {
        let value = serde_json::to_value(PlacementView::cloud(None, Some(REASON))).unwrap();
        assert_eq!(value["placement_target"], json!(null));
        assert_eq!(value["placement_reason"]["source"], json!("load"));
    }
}
