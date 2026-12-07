//! Workstream and objective methods (M7-07, working names `workstreams.*`).
//!
//! The method names and shapes are proposed, not frozen: they are the backend
//! for the post-release workstream entity of UI gap decision D-4. All methods
//! sit behind the `workstreams` capability and the authenticated session.
//! Mutations carry an idempotency key, and a write presents the
//! `expected_revision` it read; a stale revision is rejected as `Conflict`
//! with nothing written (the wire error carries no payload, so a client
//! re-reads with `workstreams.get`).
//!
//! Linking a task never changes the task or its contract; `tasks.submit` is
//! unchanged. `suspended` is advisory: the scheduler does not consult it.

use orchestrator_core::workstream::{
    AcceptanceGate, GateState, Objective, Workstream, WorkstreamRuleError, WorkstreamState,
};
use orchestrator_store::{WorkstreamStoreError, WorkstreamTask};

use super::*;

/// Refusal for an archive while the workstream owns open work. It names the rule and the next step and
/// travels as `InvalidParamsDetail`, so the operator is not told to refresh a state that will not change.
const ARCHIVE_OPEN_WORK: &str = "A workstream with open work cannot be archived. Open work is a request routed to it that its coordinator has not answered, an unfinished task started for a routed request, or a sub-workstream that is not archived. Have the coordinator answer the request and finish its tasks, or archive the sub-workstream, then archive again.";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GateParams {
    pub(super) description: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CreateParams {
    pub(super) title: String,
    #[serde(default)]
    pub(super) summary: String,
    /// Declared repositories (project ids). Left out of the serialized request when empty, so a
    /// stored create without the field replays under the same idempotency fingerprint.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) repositories: Vec<String>,
    /// The workstream a new sub-workstream hangs under. Set only by a top-level workstream's
    /// `workstream.create` action; no request carries it, so the RPC makes top-level workstreams
    /// only. Left out of the serialized request when absent, so a stored create replays under the
    /// same idempotency fingerprint.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub(super) parent_id: Option<String>,
    pub(super) idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListParams {
    #[serde(default)]
    state: Option<WorkstreamState>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    workstream_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PrioritizeParams {
    workstream_id: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UpdateParams {
    pub(super) workstream_id: String,
    pub(super) expected_revision: i64,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) summary: Option<String>,
    #[serde(default)]
    pub(super) state: Option<WorkstreamState>,
    pub(super) idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddObjectiveParams {
    pub(super) workstream_id: String,
    pub(super) title: String,
    #[serde(default)]
    pub(super) description: String,
    #[serde(default)]
    pub(super) gates: Vec<GateParams>,
    pub(super) idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReviseObjectiveParams {
    pub(super) objective_id: String,
    pub(super) expected_revision: i64,
    #[serde(default)]
    pub(super) title: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) add_gates: Vec<GateParams>,
    pub(super) idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetGateParams {
    objective_id: String,
    expected_revision: i64,
    gate_id: String,
    state: GateState,
    #[serde(default)]
    evidence_task_id: Option<String>,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkTaskParams {
    pub(super) workstream_id: String,
    pub(super) task_id: String,
    #[serde(default)]
    pub(super) objective_id: Option<String>,
    pub(super) idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UnlinkTaskParams {
    workstream_id: String,
    task_id: String,
    idempotency_key: String,
}

/// `workstreams.add_repository` and `workstreams.remove_repository`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RepositoryParams {
    pub(super) workstream_id: String,
    pub(super) project_id: String,
    pub(super) expected_revision: i64,
    pub(super) idempotency_key: String,
}

impl UpdateParams {
    /// Refused before the idempotency claim, so an empty patch is never cached.
    pub(super) fn is_empty_patch(&self) -> bool {
        self.title.is_none() && self.summary.is_none() && self.state.is_none()
    }
}

impl ReviseObjectiveParams {
    /// Refused before the idempotency claim, so an empty patch is never cached.
    pub(super) fn is_empty_patch(&self) -> bool {
        self.title.is_none() && self.description.is_none() && self.add_gates.is_empty()
    }
}

/// A workstream as `workstreams.list` shows it: the record, plus how many of its
/// sub-workstreams are not archived.
#[derive(Serialize)]
struct WorkstreamView<'a> {
    #[serde(flatten)]
    workstream: &'a Workstream,
    active_children: usize,
}

/// Seeds the stable id of the workstream that holds the tasks the global conversation
/// proposes without naming a workstream, so every run finds the one it made.
const GLOBAL_TASKS_KEY: &str = "default:global-tasks";
const GLOBAL_TASKS_TITLE: &str = "Global tasks";
const GLOBAL_TASKS_SUMMARY: &str =
    "Tasks the global orchestrator proposed without naming a workstream.";

impl DaemonApi {
    /// The default workstream for tasks proposed in the global conversation. It is made on
    /// first use and found by its stable id afterwards, so a rename keeps it. The caller
    /// holds the workstream gate.
    pub(super) fn global_tasks_workstream(&self) -> Result<Workstream, WorkstreamStoreError> {
        let id = idempotency::stable_id("workstream", GLOBAL_TASKS_KEY);
        match self.store.get_workstream(&id) {
            Err(WorkstreamStoreError::NotFound { .. }) => self.create_inner(
                &CreateParams {
                    title: GLOBAL_TASKS_TITLE.to_owned(),
                    summary: GLOBAL_TASKS_SUMMARY.to_owned(),
                    repositories: Vec::new(),
                    parent_id: None,
                    idempotency_key: GLOBAL_TASKS_KEY.to_owned(),
                },
                "daemon",
            ),
            found => found,
        }
    }

    pub(super) fn workstreams_create(&self, params: Value) -> Result<Value, RpcError> {
        let request: CreateParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.create",
            &key,
            &request,
            || {
                self.create_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|stored| to_json(&stored))
            },
        )
    }

    /// The create write, shared with action execution. Returns the typed store error.
    pub(super) fn create_inner(
        &self,
        request: &CreateParams,
        actor: &str,
    ) -> Result<Workstream, WorkstreamStoreError> {
        let id = idempotency::stable_id("workstream", &request.idempotency_key);
        let mut workstream = Workstream::new(id, &request.title, &request.summary)?;
        if let Some(parent_id) = &request.parent_id {
            workstream = workstream.with_parent(parent_id)?;
        }
        let workstream = workstream.with_repositories(request.repositories.clone())?;
        self.store.create_workstream(&workstream, actor)
    }

    pub(super) fn workstreams_list(&self, params: Value) -> Result<Value, RpcError> {
        let request: ListParams = parse_params(params)?;
        // The child counts cover every workstream, so the state filter is applied here.
        let workstreams = self
            .store
            .list_workstreams(None)
            .map_err(map_workstream_error)?;
        let mut active_children: HashMap<&str, usize> = HashMap::new();
        for child in workstreams
            .iter()
            .filter(|child| child.state != WorkstreamState::Archived)
        {
            if let Some(parent_id) = &child.parent_id {
                *active_children.entry(parent_id).or_default() += 1;
            }
        }
        let views: Vec<_> = workstreams
            .iter()
            .filter(|workstream| request.state.is_none_or(|state| workstream.state == state))
            .map(|workstream| WorkstreamView {
                workstream,
                active_children: active_children
                    .get(workstream.id.as_str())
                    .copied()
                    .unwrap_or(0),
            })
            .collect();
        to_json(&views)
    }

    pub(super) fn workstreams_get(&self, params: Value) -> Result<Value, RpcError> {
        let request: GetParams = parse_params(params)?;
        let workstream = self
            .store
            .get_workstream(&request.workstream_id)
            .map_err(map_workstream_error)?;
        let objectives = self
            .store
            .list_objectives(&request.workstream_id)
            .map_err(map_workstream_error)?;
        // Links to archived tasks are left out of the view. The store query keeps them, so the
        // gates and the scheduler still see every link.
        let archived = self.store.archived_task_ids().map_err(map_store_error)?;
        let tasks: Vec<_> = self
            .store
            .list_workstream_tasks(&request.workstream_id)
            .map_err(map_workstream_error)?
            .into_iter()
            .filter(|task| !archived.contains(&task.task_id))
            .collect();
        let mut project_ids: Vec<&str> =
            tasks.iter().map(|task| task.project_id.as_str()).collect();
        project_ids.sort_unstable();
        project_ids.dedup();
        let active_children = self
            .store
            .list_child_workstreams(&request.workstream_id)
            .map_err(map_workstream_error)?
            .iter()
            .filter(|child| child.state != WorkstreamState::Archived)
            .count();
        let cap_hits = self
            .store
            .workstream_cap_hit_counts(&request.workstream_id)
            .map_err(map_workstream_error)?;
        let mut detail = json!({
            "workstream": to_json(&workstream)?,
            "objectives": to_json(&objectives)?,
            "tasks": to_json(&tasks)?,
            "project_ids": project_ids,
            "active_children": active_children,
            "cap_hits": to_json(&cap_hits)?,
        });
        // A sub-workstream's open requests and newest reports are what its parent's view lists, in the
        // shape `conversations.get` gives a workstream conversation. A top-level workstream has no
        // parent to report to, so it carries none.
        if workstream.parent_id.is_some() {
            detail["coordinator"] = self.workstream_coordinator_wire(&request.workstream_id)?;
        }
        Ok(detail)
    }

    pub(super) fn workstreams_update(&self, params: Value) -> Result<Value, RpcError> {
        let request: UpdateParams = parse_params(params)?;
        if request.is_empty_patch() {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.update",
            &key,
            &request,
            || {
                self.update_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|updated| to_json(&updated))
            },
        )
    }

    /// Moves a workstream to the top of the priority order. Advisory: the scheduler does not
    /// consult it.
    pub(super) fn workstreams_prioritize(&self, params: Value) -> Result<Value, RpcError> {
        let request: PrioritizeParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.prioritize",
            &key,
            &request,
            || {
                self.prioritize_workstream_locked(&request.workstream_id)
                    .and_then(|workstream| to_json(&workstream))
            },
        )
    }

    /// Moves a workstream to the top of the priority order, without the idempotency gate (the
    /// caller holds it).
    pub(super) fn prioritize_workstream_locked(
        &self,
        workstream_id: &str,
    ) -> Result<Workstream, RpcError> {
        self.store
            .prioritize_workstream(workstream_id)
            .map_err(map_workstream_error)
    }

    /// The update write, shared with action execution. Returns the typed store error. It holds the
    /// work-pause gate, so a launch that rechecks suspension under the gate sees the new state.
    pub(super) fn update_inner(
        &self,
        request: &UpdateParams,
        actor: &str,
    ) -> Result<Workstream, WorkstreamStoreError> {
        let _pause = self
            .config
            .work_pause_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.store.update_workstream(
            &request.workstream_id,
            request.expected_revision,
            request.title.as_deref(),
            request.summary.as_deref(),
            request.state,
            actor,
        )
    }

    pub(super) fn workstreams_add_repository(&self, params: Value) -> Result<Value, RpcError> {
        let request: RepositoryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.add_repository",
            &key,
            &request,
            || {
                self.add_repository_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|updated| to_json(&updated))
            },
        )
    }

    /// The add-repository write, shared with action execution. Returns the typed store error.
    pub(super) fn add_repository_inner(
        &self,
        request: &RepositoryParams,
        actor: &str,
    ) -> Result<Workstream, WorkstreamStoreError> {
        self.store.add_workstream_repository(
            &request.workstream_id,
            request.expected_revision,
            &request.project_id,
            actor,
        )
    }

    pub(super) fn workstreams_remove_repository(&self, params: Value) -> Result<Value, RpcError> {
        let request: RepositoryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.remove_repository",
            &key,
            &request,
            || {
                self.remove_repository_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|updated| to_json(&updated))
            },
        )
    }

    /// The remove-repository write, shared with action execution. Returns the typed store error.
    pub(super) fn remove_repository_inner(
        &self,
        request: &RepositoryParams,
        actor: &str,
    ) -> Result<Workstream, WorkstreamStoreError> {
        self.store.remove_workstream_repository(
            &request.workstream_id,
            request.expected_revision,
            &request.project_id,
            actor,
        )
    }

    pub(super) fn workstreams_add_objective(&self, params: Value) -> Result<Value, RpcError> {
        let request: AddObjectiveParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.add_objective",
            &key,
            &request,
            || {
                self.add_objective_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|stored| to_json(&stored))
            },
        )
    }

    /// The add-objective write, shared with action execution. Returns the typed store error.
    pub(super) fn add_objective_inner(
        &self,
        request: &AddObjectiveParams,
        actor: &str,
    ) -> Result<Objective, WorkstreamStoreError> {
        let id = idempotency::stable_id("objective", &request.idempotency_key);
        let objective = Objective::new(
            id,
            &request.workstream_id,
            &request.title,
            &request.description,
            new_gates(0, &request.gates),
        )?;
        self.store.add_objective(&objective, actor)
    }

    pub(super) fn workstreams_revise_objective(&self, params: Value) -> Result<Value, RpcError> {
        let request: ReviseObjectiveParams = parse_params(params)?;
        if request.is_empty_patch() {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.revise_objective",
            &key,
            &request,
            || {
                self.revise_objective_inner(&request, LOCAL_USER)
                    .map_err(map_workstream_error)
                    .and_then(|revised| to_json(&revised))
            },
        )
    }

    /// The revise write, shared with action execution. Returns the typed store error.
    pub(super) fn revise_objective_inner(
        &self,
        request: &ReviseObjectiveParams,
        actor: &str,
    ) -> Result<Objective, WorkstreamStoreError> {
        let current = self.store.get_objective(&request.objective_id)?;
        let gates = new_gates(current.gates.len(), &request.add_gates);
        self.store.revise_objective(
            &request.objective_id,
            request.expected_revision,
            request.title.as_deref(),
            request.description.as_deref(),
            &gates,
            actor,
        )
    }

    pub(super) fn workstreams_set_gate(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetGateParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.set_gate",
            &key,
            &request,
            || {
                let updated = self
                    .store
                    .set_gate_state(
                        &request.objective_id,
                        request.expected_revision,
                        &request.gate_id,
                        request.state,
                        request.evidence_task_id.as_deref(),
                        LOCAL_USER,
                    )
                    .map_err(map_workstream_error)?;
                to_json(&updated)
            },
        )
    }

    pub(super) fn workstreams_link_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: LinkTaskParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.link_task",
            &key,
            &request,
            || {
                self.link_task_inner(&request)
                    .map_err(map_workstream_error)
                    .and_then(|link| to_json(&link))
            },
        )
    }

    /// The link write, shared with action execution. Returns the typed store error. It holds the
    /// work-pause gate, as [`Self::update_inner`] does, so linking a task to a suspended
    /// workstream holds it back from a launch already planned.
    pub(super) fn link_task_inner(
        &self,
        request: &LinkTaskParams,
    ) -> Result<WorkstreamTask, WorkstreamStoreError> {
        let _pause = self
            .config
            .work_pause_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.store.link_task(
            &request.workstream_id,
            &request.task_id,
            request.objective_id.as_deref(),
        )
    }

    pub(super) fn workstreams_unlink_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: UnlinkTaskParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "workstreams.unlink_task",
            &key,
            &request,
            || {
                let removed = self.unlink_task_locked(&request.workstream_id, &request.task_id)?;
                Ok(json!({"removed": removed}))
            },
        )
    }

    /// Takes a task out of a workstream, without the idempotency gate (the caller holds it).
    pub(super) fn unlink_task_locked(
        &self,
        workstream_id: &str,
        task_id: &str,
    ) -> Result<bool, RpcError> {
        self.store
            .unlink_task(workstream_id, task_id)
            .map_err(map_workstream_error)
    }
}

/// Builds pending gates with ids that continue after `existing` gates. Gates
/// are never removed, so `gate-N` stays unique.
fn new_gates(existing: usize, gates: &[GateParams]) -> Vec<AcceptanceGate> {
    gates
        .iter()
        .enumerate()
        .map(|(offset, gate)| AcceptanceGate {
            id: format!("gate-{}", existing + offset + 1),
            description: gate.description.clone(),
            state: GateState::Pending,
            evidence_task_id: None,
        })
        .collect()
}

fn to_json<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::Internal)
}

pub(super) fn map_workstream_error(error: WorkstreamStoreError) -> RpcError {
    match error {
        WorkstreamStoreError::Rule(rule) => match rule {
            WorkstreamRuleError::IllegalWorkstreamTransition { .. }
            | WorkstreamRuleError::IllegalGateTransition { .. }
            | WorkstreamRuleError::RepositoryAlreadyDeclared(_)
            | WorkstreamRuleError::RepositoryNotDeclared(_)
            | WorkstreamRuleError::DepthCapReached { .. }
            | WorkstreamRuleError::ChildCapReached { .. }
            | WorkstreamRuleError::ParentUnavailable(_)
            | WorkstreamRuleError::RepositoryNotInParent(_)
            | WorkstreamRuleError::RepositoryInUseByChild { .. }
            | WorkstreamRuleError::WorkstreamArchived => RpcError::Conflict,
            WorkstreamRuleError::UnknownGate(_) => RpcError::NotFound,
            _ => RpcError::InvalidParams,
        },
        WorkstreamStoreError::Stale { .. }
        | WorkstreamStoreError::AlreadyExists { .. }
        | WorkstreamStoreError::TaskAlreadyLinked { .. }
        | WorkstreamStoreError::TaskIsGateEvidence { .. } => RpcError::Conflict,
        WorkstreamStoreError::NotFound { .. } => RpcError::NotFound,
        WorkstreamStoreError::Transfer(_) => RpcError::Conflict,
        WorkstreamStoreError::ObjectiveMismatch { .. }
        | WorkstreamStoreError::EvidenceNotLinked { .. } => RpcError::InvalidParams,
        WorkstreamStoreError::Store(error) => {
            if orchestrator_store::CoordinatorError::of(&error)
                == Some(orchestrator_store::CoordinatorError::OpenWork)
            {
                RpcError::InvalidParamsDetail(ARCHIVE_OPEN_WORK.to_owned())
            } else {
                map_store_error(error)
            }
        }
    }
}

impl DaemonApi {
    /// Declares, once per store, the repositories each workstream's linked tasks already run in
    /// (migration 0135). A workstream's grants and autonomous cards cover only its declared
    /// repositories, so this keeps what they covered before. Logs counts only, never a name or a
    /// path.
    pub(super) fn backfill_workstream_repositories(&self) {
        match self.store.backfill_workstream_repositories("migration") {
            Ok(report) if report.workstreams > 0 || report.repositories > 0 => {
                self.config.diagnostics.info(
                    "workstreams",
                    "workstream_repositories_backfilled",
                    &[
                        ("workstreams", &report.workstreams.to_string()),
                        ("repositories", &report.repositories.to_string()),
                    ],
                )
            }
            Ok(_) => {}
            Err(_) => self.config.diagnostics.warn(
                "workstreams",
                "workstream_repositories_backfill_failed",
                &[],
            ),
        }
    }
}
