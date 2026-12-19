//! Per-project defaults served and enforced (DPES-1105 phase 4b): `projects.get_defaults`,
//! `projects.set_defaults`, and the envelope a task proposed from chat is checked against.
//!
//! - `projects.get_defaults` takes `{project_id}` and is open to any session with the
//!   `projects` capability. It answers `{defaults: {mode, base_branch, branch_prefix, checks,
//!   focused_checks, merge_method, configured, suggested_checks}}`. Unsaved repositories inherit
//!   the machine policy and allow cloud execution in pull request modes. `configured` is true
//!   once a repository row is saved. A read never stores `suggested_checks`.
//! - `projects.set_defaults` is user-only: the transport refuses a session that did not prove
//!   the approver secret before this handler runs. It takes the whole row plus an
//!   `idempotency_key`. A bad mode, check, focused check, prefix or base branch name is
//!   `invalid_params`; a base branch the repository does not have is `invalid_params` too; an
//!   unknown project is `not_found`; an archived project is `conflict`. Nothing is written on a
//!   refusal. An omitted `focused_checks` keeps the marks whose checks are still configured; an
//!   omitted `cloud_execution` keeps the effective grant, and `cloud_overflow` keeps its consent.
//! - A pull request mode lets chat ask for `PullRequest` delivery only while the global
//!   `chat_pr_delivery` setting is on.
//!
//! No reply, log line or card text holds a path, a branch name, a prefix or a check command.

use std::path::Path;

use orchestrator_core::authorization::Authorization;
use orchestrator_core::contract::{
    DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::orchestrator_action::{
    parse_block_with_delivery, Action, ActionBlock, BlockError, BlockScope, ProposeTask,
};
use orchestrator_core::policy_layers::{
    resolve, resolve_agent, EffectivePolicy, Resolved, TaskChoice,
};
use orchestrator_core::project_mode::{drops, MergeMethod, ProjectDefaults, ProjectMode};
use orchestrator_core::task_envelope::{
    chat_task_envelope, check_task, in_place_envelope, task_envelope_for, Denial,
};
use orchestrator_git::{is_safe_branch_name, BranchPrefix};
use orchestrator_store::{ProjectDefaultsRow, SqliteStore};

use super::project_root::root_denial;
use super::*;

const LOG: &str = "projects";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetParams {
    project_id: String,
}

/// `projects.effective_policy`: the project, and the task's own choices if it made any.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EffectiveParams {
    project_id: String,
    delivery: Option<DeliveryPolicy>,
    verification: Option<VerificationPolicy>,
    agent: Option<String>,
    work_class: Option<String>,
    kind: Option<TaskKind>,
}

/// What `projects.effective_policy` returns: the delivery and verification, and the agent.
#[derive(Serialize)]
struct EffectiveView {
    #[serde(flatten)]
    policy: EffectivePolicy,
    agent: Option<Resolved<String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SetParams {
    project_id: String,
    mode: String,
    base_branch: Option<String>,
    branch_prefix: Option<String>,
    checks: Vec<Vec<String>>,
    /// The checks a `small` task runs. Absent keeps the stored marks that are still configured.
    focused_checks: Option<Vec<Vec<String>>>,
    merge_method: String,
    agent: Option<String>,
    #[serde(default)]
    rules: Option<String>,
    /// Whether the project's tasks may run in the cloud (DPES-882). Absent keeps the stored grant.
    #[serde(default)]
    cloud_execution: Option<bool>,
    /// Whether the project consents to cloud overflow (DPES-1296). Absent keeps the stored consent.
    #[serde(default)]
    cloud_overflow: Option<bool>,
    idempotency_key: String,
}

/// Refusal text for a base branch that is not an existing local branch. Names the rule only.
const BASE_BRANCH_REFUSED: &str = "the base branch must name an existing local branch";

/// The canonical agent a project saves. A blank name is no choice. An agent that cannot run
/// tasks is refused here, because every task that named no agent would resolve to it and fail.
fn saved_agent(agent: Option<&str>) -> Result<Option<String>, RpcError> {
    let Some(agent) = agent.map(str::trim).filter(|agent| !agent.is_empty()) else {
        return Ok(None);
    };
    let canonical = canonical_agent_id(agent).ok_or_else(|| {
        RpcError::InvalidParamsDetail("the agent is not one this daemon runs".to_owned())
    })?;
    if !orchestrator_agents::permission::TASK_AGENTS.contains(&canonical) {
        return Err(RpcError::InvalidParamsDetail(format!(
            "the agent {canonical} cannot run tasks; choose one of {}",
            orchestrator_agents::permission::TASK_AGENTS.join(", ")
        )));
    }
    Ok(Some(canonical.to_owned()))
}

/// A save without a cloud setting keeps the saved grant, or the default for the chosen mode.
fn cloud_execution_to_save(
    store: &SqliteStore,
    request: &SetParams,
    mode: ProjectMode,
) -> Result<bool, RpcError> {
    match request.cloud_execution {
        Some(granted) => Ok(granted),
        None => Ok(store
            .effective_project_defaults(&request.project_id)
            .map_err(map_store_error)?
            .is_some_and(|row| {
                row.cloud_execution
                    && (!row.updated_at.is_empty() || mode != ProjectMode::LocalOnly)
            })),
    }
}

/// Refusal text for a bad branch prefix. Names the rule only, never the prefix.
fn branch_prefix_refused(error: &orchestrator_git::Error) -> RpcError {
    RpcError::InvalidParamsDetail(match error {
        orchestrator_git::Error::InvalidBranchPrefix { reason, .. } => {
            format!("the branch prefix is invalid: {reason}")
        }
        _ => "the branch prefix is invalid".to_owned(),
    })
}

/// The envelope a task of `kind` proposed from chat is checked against, for the project
/// `project_id` (`None` when it is unknown). Unsaved repositories inherit the machine policy.
/// Pull request delivery still needs `chat_pr_delivery`. A project that runs in place
/// (the home directory) has no candidate, so only `ReportOnly` is granted.
pub(super) fn envelope_for(
    store: &SqliteStore,
    project_id: Option<&str>,
    kind: TaskKind,
) -> Result<Authorization, StoreError> {
    let Some(project_id) = project_id else {
        return Ok(chat_task_envelope());
    };
    if store
        .get_project(project_id)
        .is_ok_and(|project| project.is_in_place())
    {
        return Ok(in_place_envelope());
    }
    let Some(row) = store.effective_project_defaults(project_id)? else {
        return Ok(chat_task_envelope());
    };
    let defaults = row.typed();
    let settings = store.orchestrator_settings()?;
    let setting = settings.chat_pr_delivery && settings.auto_create_pull_requests;
    Ok(task_envelope_for(Some(&defaults), setting, kind))
}

/// The registered project whose code is `code`, when exactly one matches.
pub(super) fn project_id_for_code(store: &SqliteStore, code: &str) -> Option<String> {
    find_project_id(store, code).ok().flatten()
}

/// As for the actions that use a project code, a collision is not a match. A receipt also
/// requires a project that is still listed. A failed read is not proof of removal.
pub(super) fn listed_project_for_code(
    store: &SqliteStore,
    code: &str,
) -> Result<Option<String>, StoreError> {
    let Some(id) = find_project_id(store, code)? else {
        return Ok(None);
    };
    Ok((!store.project_is_archived(&id)?).then_some(id))
}

fn find_project_id(store: &SqliteStore, code: &str) -> Result<Option<String>, StoreError> {
    let mut matches = store
        .list_projects()?
        .into_iter()
        .filter(|project| project_code(&project.id) == code);
    Ok(match (matches.next(), matches.next()) {
        (Some(project), None) => Some(project.id),
        _ => None,
    })
}

/// Prefer a pull request only when the task's current chat permissions allow one.
pub(super) fn project_default_delivery(
    store: &SqliteStore,
    project_id: &str,
    kind: TaskKind,
) -> Option<DeliveryPolicy> {
    let envelope = envelope_for(store, Some(project_id), kind).ok()?;
    [
        DeliveryPolicy::PullRequest,
        DeliveryPolicy::LocalReview,
        DeliveryPolicy::ReportOnly,
    ]
    .into_iter()
    .find(|delivery| envelope.delivery_grants(*delivery))
}

pub(super) fn parse_proposals(
    store: &SqliteStore,
    held: &str,
    scope: BlockScope<'_>,
) -> Result<ActionBlock, BlockError> {
    parse_block_with_delivery(held, scope, |code| {
        project_id_for_code(store, code)
            .and_then(|id| project_default_delivery(store, &id, TaskKind::Implement))
            .unwrap_or(DeliveryPolicy::LocalReview)
    })
}

/// The envelope's refusal of a `task.propose`, as the reply sink checks it when it stores the
/// block. When the defaults cannot be read it checks against the fixed chat envelope, the
/// least authority.
pub(super) fn denial_of(store: &SqliteStore, propose: &ProposeTask) -> Option<Denial> {
    let project = project_id_for_code(store, &propose.project);
    let envelope = envelope_for(store, project.as_deref(), propose.task_kind)
        .unwrap_or_else(|_| chat_task_envelope());
    check_task(propose, &envelope).err()
}

/// The envelope's refusal of a `task.revise`, as the reply sink checks it when it stores the
/// block: the old task's delivery must still be granted for its own project. A task that is
/// gone is not refused here (execution fails it with `not_found`); an unreadable store
/// refuses, so nothing passes on a guess. The combined objective must fit its bound.
pub(super) fn revise_denial(
    store: &SqliteStore,
    revise: &orchestrator_core::orchestrator_action::ReviseTask,
) -> Option<Denial> {
    let old = match store.get(&revise.task_id) {
        Ok(old) => old,
        Err(StoreError::NotFound(_)) => return None,
        Err(_) => return Some(Denial::Delivery),
    };
    // An over-long objective is refused at the card, not after the user approves.
    let objective =
        super::actions::revised_objective(&old.contract.objective, &revise.added_intent);
    if objective.len() > orchestrator_core::contract::limits::MAX_OBJECTIVE_BYTES {
        return Some(Denial::Contract);
    }
    match envelope_for(store, Some(&old.contract.project_id), old.contract.kind) {
        Ok(envelope) => revise_grant_denial(&envelope, &old.contract),
        Err(_) => Some(Denial::Delivery),
    }
}

/// The refusal of a `task.revise` of `old` under `envelope`: its delivery and its execution target
/// must both still be granted, and a task with no target is refused (DPES-882).
fn revise_grant_denial(envelope: &Authorization, old: &TaskContract) -> Option<Denial> {
    grant_denial(envelope, old.delivery, old.execution_target)
}

/// The refusal of a task that would run with `delivery` on `target` under `envelope`, as
/// `revise_grant_denial` judges one. A plan change that replaces a task meets it too.
pub(super) fn grant_denial(
    envelope: &Authorization,
    delivery: DeliveryPolicy,
    target: Option<ExecutionTarget>,
) -> Option<Denial> {
    if !envelope.delivery_grants(delivery) {
        return Some(Denial::Delivery);
    }
    match target {
        None => Some(Denial::ExecutionTargetMissing),
        Some(target) if !envelope.execution_grants(target) => Some(Denial::Execution),
        Some(_) => None,
    }
}

fn defaults_wire(
    row: &ProjectDefaultsRow,
    cloud_overflow: bool,
    configured: bool,
    suggested_checks: &[Vec<String>],
) -> Value {
    json!({
        "mode": row.mode,
        "base_branch": row.base_branch,
        "branch_prefix": row.branch_prefix,
        "checks": row.checks,
        "focused_checks": row.focused_checks,
        "merge_method": row.merge_method,
        "cloud_execution": row.cloud_execution,
        "cloud_overflow": cloud_overflow,
        "agent": row.agent,
        "rules": row.rules,
        "configured": configured,
        "suggested_checks": suggested_checks,
    })
}

/// A value the store refused is the caller's mistake; any other failure is ours.
fn defaults_store_error(error: StoreError) -> RpcError {
    match error {
        StoreError::Io(io) if io.kind() == std::io::ErrorKind::InvalidInput => {
            RpcError::InvalidParams
        }
        other => map_store_error(other),
    }
}

impl DaemonApi {
    /// `projects.get_defaults`. Reads the effective defaults without saving them.
    pub(super) fn projects_get_defaults(&self, params: Value) -> Result<Value, RpcError> {
        let request: GetParams = parse_params(params)?;
        let project = self
            .store
            .get_project(&request.project_id)
            .map_err(map_store_error)?;
        let row = self
            .store
            .effective_project_defaults(&project.id)
            .map_err(map_store_error)?
            .ok_or(RpcError::Internal)?;
        let configured = !row.updated_at.is_empty();
        let cloud_overflow = self
            .store
            .cloud_overflow(&project.id)
            .map_err(map_store_error)?;
        let root = Path::new(&project.root_path);
        let suggested_checks = crate::suggested_checks::suggest_checks(root);
        let defaults = defaults_wire(&row, cloud_overflow, configured, &suggested_checks);
        Ok(json!({"defaults": defaults}))
    }

    /// The delivery and verification a task gets (DPES-692): its own choice, else the project's
    /// saved defaults, else the machine default. An in-place project clamps what it inherits.
    pub(super) fn effective_policy(
        &self,
        task: TaskChoice,
        project_id: &str,
        in_place: bool,
    ) -> Result<EffectivePolicy, RpcError> {
        let stored = self
            .store
            .project_defaults(project_id)
            .map_err(map_store_error)?
            .as_ref()
            .map(ProjectDefaultsRow::typed);
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?;
        let mut policy = resolve(&task, stored.as_ref(), &settings.policy_defaults, in_place);
        if task.delivery.is_none()
            && !settings.auto_create_pull_requests
            && policy.delivery.value == DeliveryPolicy::PullRequest
        {
            policy.delivery.value = DeliveryPolicy::LocalReview;
        }
        Ok(policy)
    }

    /// `projects.effective_policy` (DPES-692). Reads only: the delivery, verification and agent a
    /// task would get, each with the layer that decides it.
    pub(super) fn projects_effective_policy(&self, params: Value) -> Result<Value, RpcError> {
        let request: EffectiveParams = parse_params(params)?;
        let project = self
            .store
            .get_project(&request.project_id)
            .map_err(map_store_error)?;
        let task = TaskChoice {
            delivery: request.delivery,
            verification: request.verification,
        };
        let policy = self.effective_policy(task, &request.project_id, project.is_in_place())?;
        let task_agent = work_classes::resolve(
            &self.config.data_dir,
            request.work_class.as_deref(),
            request.agent.as_deref().unwrap_or(""),
            None,
        )?
        .agent;
        let kind = request.kind.unwrap_or(TaskKind::Implement);
        let agent = self.effective_agent(Some(task_agent.as_str()), &request.project_id, kind)?;
        Ok(json!(EffectiveView { policy, agent }))
    }

    /// The agent a task of `kind` with `task_agent` runs in `project_id`, and the layer that names
    /// it. `None` when no layer names one.
    pub(super) fn effective_agent(
        &self,
        task_agent: Option<&str>,
        project_id: &str,
        kind: TaskKind,
    ) -> Result<Option<Resolved<String>>, RpcError> {
        let project_agent = self
            .store
            .project_defaults(project_id)
            .map_err(map_store_error)?
            .and_then(|row| row.agent);
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?;
        let role = role_choices::task_choice(
            &settings.dispatch_defaults,
            kind,
            &self.config.provider_limits,
            Instant::now(),
        );
        Ok(resolve_agent(
            task_agent,
            project_agent.as_deref(),
            role.as_ref().map(|choice| choice.agent.as_str()),
            settings.dispatch_defaults.default_agent.as_deref(),
        ))
    }

    /// `projects.set_defaults`: replaces one project's defaults. User-only (routed in the ipc
    /// crate). Idempotent by key.
    pub(super) fn projects_set_defaults(&self, params: Value) -> Result<Value, RpcError> {
        let request: SetParams = parse_params(params)?;
        let mode = ProjectMode::parse(&request.mode).ok_or_else(|| {
            RpcError::InvalidParamsDetail(
                "the project mode must be local-only, direct-pr or no-mistakes".to_owned(),
            )
        })?;
        let merge_method = MergeMethod::parse(&request.merge_method).ok_or_else(|| {
            RpcError::InvalidParamsDetail(
                "the merge method must be merge, squash or rebase".to_owned(),
            )
        })?;
        let agent = saved_agent(request.agent.as_deref())?;
        // The prefix is stored as `BranchPrefix::parse_for_project` reads it, and never as `orchestrator/`.
        let branch_prefix = match &request.branch_prefix {
            Some(value) => Some(
                BranchPrefix::parse_for_project(value)
                    .map_err(|error| branch_prefix_refused(&error))?
                    .as_str()
                    .to_owned(),
            ),
            None => None,
        };
        if matches!(&request.base_branch, Some(branch) if !is_safe_branch_name(branch)) {
            return Err(RpcError::InvalidParamsDetail(
                BASE_BRANCH_REFUSED.to_owned(),
            ));
        }
        let rules = request
            .rules
            .as_deref()
            .and_then(orchestrator_core::rules::normalize_rules);
        if let Some(text) = &rules {
            orchestrator_core::rules::validate_rules(text).map_err(|_| RpcError::InvalidParams)?;
        }
        let key = request.idempotency_key.clone();
        idempotency::run_guarded(
            &self.store,
            &self.idempotency_gate,
            "projects.set_defaults",
            &key,
            &request,
            || {
                let defaults = ProjectDefaults {
                    cloud_execution: cloud_execution_to_save(&self.store, &request, mode)?,
                    mode,
                    base_branch: request.base_branch.clone(),
                    branch_prefix: request.branch_prefix.clone(),
                    checks: request.checks.clone(),
                    merge_method,
                };
                defaults
                    .validate()
                    .map_err(|error| RpcError::InvalidParamsDetail(error.to_string()))
            },
            || {
                let project = self
                    .store
                    .get_project(&request.project_id)
                    .map_err(map_store_error)?;
                if self
                    .store
                    .project_is_archived(&project.id)
                    .map_err(map_store_error)?
                {
                    return Err(RpcError::Conflict);
                }
                if let Some(branch) = &request.base_branch {
                    // A local branch only: a tag or a commit id is not a base branch.
                    let repository =
                        Repository::new(Path::new(&project.root_path)).map_err(map_git_error)?;
                    match repository.resolve_base_ref(&format!("refs/heads/{branch}")) {
                        Ok(_) => {}
                        Err(orchestrator_git::Error::InvalidBaseRef { .. }) => {
                            return Err(RpcError::InvalidParamsDetail(
                                BASE_BRANCH_REFUSED.to_owned(),
                            ))
                        }
                        Err(other) => return Err(map_git_error(other)),
                    }
                }
                let focused_checks = match &request.focused_checks {
                    Some(focused) => focused.clone(),
                    None => self
                        .store
                        .project_defaults(&project.id)
                        .map_err(map_store_error)?
                        .map(|stored| stored.focused_checks)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|check| request.checks.contains(check))
                        .collect(),
                };
                let row = ProjectDefaultsRow {
                    project_id: project.id.clone(),
                    mode: mode.as_str().to_owned(),
                    base_branch: request.base_branch.clone(),
                    branch_prefix: branch_prefix.clone(),
                    checks: request.checks.clone(),
                    focused_checks,
                    merge_method: merge_method.as_str().to_owned(),
                    agent: agent.clone(),
                    rules: rules.clone(),
                    cloud_execution: cloud_execution_to_save(&self.store, &request, mode)?,
                    updated_at: String::new(),
                };
                self.store
                    .set_project_defaults(&row)
                    .map_err(defaults_store_error)?;
                if let Some(enabled) = request.cloud_overflow {
                    self.store
                        .set_cloud_overflow(&project.id, enabled)
                        .map_err(defaults_store_error)?;
                }
                let saved = self
                    .store
                    .project_defaults_or_local(&project.id)
                    .map_err(map_store_error)?;
                self.config.diagnostics.info(
                    LOG,
                    "defaults_changed",
                    &[
                        ("project", &project_code(&project.id)),
                        ("mode", mode.as_str()),
                    ],
                );
                let cloud_overflow = self
                    .store
                    .cloud_overflow(&project.id)
                    .map_err(map_store_error)?;
                let root = Path::new(&project.root_path);
                let suggested_checks = crate::suggested_checks::suggest_checks(root);
                let defaults = defaults_wire(&saved, cloud_overflow, true, &suggested_checks);
                Ok(json!({"defaults": defaults}))
            },
        )
    }

    /// The refusal a pending `task.propose` or `task.revise` meets against the project's
    /// CURRENT defaults and `chat_pr_delivery`, for `resolve_as` to apply on approve. `None`
    /// for every other kind, and when the project or task is gone (execution fails then, with
    /// its own code). Local reads only. A store failure is an error, so nothing is approved
    /// on a guess.
    pub(super) fn recheck_task_denial(
        &self,
        proposal: &orchestrator_store::ActionProposal,
    ) -> Result<Option<Denial>, RpcError> {
        let Ok(action) = serde_json::from_str::<Action>(&proposal.params_json) else {
            return Ok(None);
        };
        match action {
            Action::TaskPropose(propose) => {
                if let Some(denial) =
                    root_denial(&self.store, self.project_roots.as_ref(), &propose.project)
                {
                    return Ok(Some(denial));
                }
                let Some(project_id) = project_id_for_code(&self.store, &propose.project) else {
                    return Ok(None);
                };
                let envelope = envelope_for(&self.store, Some(&project_id), propose.task_kind)
                    .map_err(map_store_error)?;
                Ok(check_task(&propose, &envelope).err())
            }
            Action::TaskRevise(revise) => {
                let old = match self.store.get(&revise.task_id) {
                    Ok(old) => old,
                    Err(StoreError::NotFound(_)) => return Ok(None),
                    Err(error) => return Err(map_store_error(error)),
                };
                let envelope = envelope_for(
                    &self.store,
                    Some(&old.contract.project_id),
                    old.contract.kind,
                )
                .map_err(map_store_error)?;
                Ok(revise_grant_denial(&envelope, &old.contract))
            }
            _ => Ok(None),
        }
    }

    /// The mode of the project when a `task.propose` asks for less delivery than the mode's
    /// default, for the card's "below the project default" line. Investigations and local-only
    /// repositories have no warning.
    pub(super) fn below_project_default(&self, propose: &ProposeTask) -> Option<ProjectMode> {
        if propose.task_kind != TaskKind::Implement {
            return None;
        }
        let project_id = project_id_for_code(&self.store, &propose.project)?;
        let row = self.store.effective_project_defaults(&project_id).ok()??;
        let defaults = row.typed();
        if defaults.mode == ProjectMode::LocalOnly {
            return None;
        }
        let envelope = envelope_for(&self.store, Some(&project_id), propose.task_kind).ok()?;
        let below = !drops(&defaults, propose.delivery, &envelope.verification).is_empty();
        below.then_some(defaults.mode)
    }
}
