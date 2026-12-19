//! Authenticated project, task, session, approval, workspace, and delivery API.
//!
//! Wire parameters are parsed once at the RPC boundary. Results omit repository
//! and worktree paths; durable mutations use the shared idempotency executor.
//! Updated: 2026-11-08T12:21:37-07:00.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use orchestrator_agents::cli_compat::Executable;
use orchestrator_agents::omp::{
    LoginFlowState, LoginProgress, LoginResponse, OmpHandle, OmpRpcResponse,
};
use orchestrator_agents::{
    AgentAdapter, AgentCapabilities, ClaudeCodeAdapter, CodexAdapter, CopilotAdapter, SignInRecord,
    COPILOT_AGENT, OMP_AGENT,
};
use orchestrator_core::approval::{
    Actor, Approval, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::assignment_profile::{AgentSource, AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::cli_permission::CliGuardProjection;
use orchestrator_core::contract::{
    self, AutonomyPolicy, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskContract, TaskKind,
    VerificationPolicy,
};
use orchestrator_core::identity::ProcessClassification;
use orchestrator_core::policy_layers::{resolve_agent, Layer, TaskChoice};
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::retention::StorageUsageReport;
use orchestrator_core::scheduler::{Scheduler, SchedulerLimits, SchedulerSnapshot, TaskSnapshot};
use orchestrator_core::task::{AttemptState, AuditEvent, TaskEvent, TaskState};
use orchestrator_core::verification_selection::select_verification_commands;
use orchestrator_git::delivery::{
    self, ApprovalCheck, CallbackError, DeliveryAction, DeliveryCallbacks, DeliveryOutcome,
    DeliveryRequest, DeliveryStep, VerificationCheck,
};
use orchestrator_git::github::GitHub;
use orchestrator_git::Repository;
use orchestrator_ipc::{CallContext, Capability, IpcEvent, RpcError, RpcHandler};
use orchestrator_runtime::reconcile::observe_owner_process;
use orchestrator_store::{
    ArchiveError, CancellationStatus, DeliveryOutcome as StoredDeliveryOutcome, DeliveryStepRecord,
    MergeState, MessageAuthor, SettingsPatch, SqliteStore, Store, StoreError, WaitError,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use orchestrator_core::permission::PermissionLevel;

use crate::base_resolver::{BaseResolver, GitBaseResolver, BASE_UNSELECTABLE};
use crate::executor::{
    agent_command, log_safe, placeholder_status_dir, serving, submit_channel, ChannelSupport,
    Executor, ExecutorConfig, SlotGate, StopGate, COPILOT_RUNS_DIR,
};
use crate::idempotency;
use crate::retention::RetentionService;
use crate::role_choices;
use crate::verification_readiness::{self, Readiness};
use orchestrator_diagnostics::Level;
use project_root::ProjectRoots;

const MAX_DIFF_BYTES: usize = 512 * 1024;
const EVENT_PAGE_SIZE: usize = 256;
const RECENT_TASK_EVENT_LIMIT: usize = 6;
const LOCAL_USER: &str = orchestrator_store::audit_identity::LOCAL_USER;

/// The local user's approval policy (DPES-882): the actor that requests and decides approvals, and the
/// allowlist that admits it. No other identity may approve.
pub(crate) fn local_approval_policy(
) -> Result<(Actor, ApproverAllowlist), orchestrator_core::approval::ApprovalError> {
    Ok((
        Actor::User(LOCAL_USER.to_owned()),
        ApproverAllowlist::new(LOCAL_USER, std::iter::empty::<String>())?,
    ))
}

/// Bound for the explicit Copilot sign-in check, which is one real model call.
const COPILOT_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(60);
/// Refusal for a submission that names no verification profile; the caller chooses one.
const PROFILE_REQUIRED: &str =
    "The task needs a verification profile: docs-only, small, standard, or high-risk.";
/// Refusals that name the rule and the next step. They travel as `InvalidParamsDetail`, so a
/// refused proposal keeps them as its `error_detail`, where the orchestrator and the user read them.
const IN_PLACE_DELIVERY_REFUSED: &str =
    "A task in the home directory can only report. Set its delivery to ReportOnly, then resubmit.";
const IN_PLACE_GATE_REFUSED: &str = "A task in the home directory has no checkout to test, so it cannot have a verification gate. Remove the gate, then resubmit.";
const DEPENDENCY_UNKNOWN: &str =
    "A dependency names no task. Name a task that exists, or remove the dependency, then resubmit.";
const COMMAND_LINE_TOO_LONG: &str =
    "The objective is too long for the agent's command line. Shorten the objective, then resubmit.";
const NOT_A_WORK_TREE: &str = "The path is not a Git work tree. Register the folder of a Git repository, or a Treehouse slot, which registers its primary checkout.";
const BARE_REPOSITORY: &str = "The repository is bare and has no checkout to register. Register a folder that has a checked-out work tree.";

/// The profile a copy of a task is admitted under: the one the task was admitted with. A task
/// admitted before decisions were recorded has none, so its copy gets the provisional Standard
/// profile, the policy's default when nothing says otherwise.
pub(crate) fn profile_for_copy(assignment: Option<&TaskAssignment>) -> AssignmentProfile {
    assignment.map_or(AssignmentProfile::Standard, TaskAssignment::profile)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CopilotSignInParams {
    #[serde(default)]
    force: bool,
}

pub(crate) struct DaemonApi {
    store: Arc<SqliteStore>,
    /// Launch settings, also used to detect agents for `agents.capabilities`.
    config: ExecutorConfig,
    /// The base commit each admitted task pins (DPES-763). Tests inject a fake one.
    base_resolver: Arc<dyn BaseResolver>,
    /// Reads each project's root folder (DPES-1106). Tests inject a fake that reports every root usable.
    project_roots: Arc<dyn ProjectRoots>,
    /// Absent for API-only use (tests); `main` always starts one.
    executor: Option<Executor>,
    idempotency_gate: Mutex<()>,
    /// The treehouse slots `projects.list` already read. Locked inside the idempotency gate.
    treehouse_slots: Mutex<treehouse_projects::SettledSlots>,
    /// Recent verification readiness results per project (DPES-782).
    readiness_cache: Mutex<verification_readiness::ReadinessCache>,
    approval_actor: Actor,
    approval_allowlist: ApproverAllowlist,
    host: host::HostService,
    /// AI usage from local coding tools (DPES-1105); opt-in, read in the background.
    local_usage: orchestrator_local_usage::LocalUsageService,
    /// M7-08 conversation service (global and per-workstream).
    conversations: conversation_runtime::ConversationService,
    /// Short-lived reuse of definitive agent catalog reads (see `api_models`).
    catalog_cache: Arc<models::CatalogCache>,
    /// Provider sign-ins in flight; each outlives its request (see `OmpLogins`).
    omp_logins: OmpLogins,
    cloud_login_gate: Mutex<()>,
    /// The wake scheduler (DPES-1105 phase 3). Absent without an executor, as in tests that
    /// build their own with a manual clock.
    wake: Option<Arc<wake::WakeService>>,
    /// Stall verdicts for running tasks, read by `tasks.list` and `queue.snapshot`.
    stalls: Arc<wake::StallBoard>,
    /// Writes the `tasks.list` slimming warning once per daemon start (DPES-1106).
    slimming: slimming::SlimmingTrigger,
    /// The standing-grant matcher thread (DPES-1105 phase 5). Started by `main` once the API is
    /// in an `Arc`; stopped by `shutdown`.
    grant_matcher: Mutex<Option<grant_matcher::GrantMatcherHandle>>,
    grant_try_state: Mutex<grant_matcher::TryState>,
    /// The only door to a remote forge (DPES-1105 phase 4c). `GhCli` in the daemon; every test
    /// passes a `FakeGitHub`.
    github: Arc<dyn GitHub>,
    /// The pull request worker's in-memory state: retry windows, repeated refusals and the default
    /// branch of each project. Never held across a remote call.
    pr_create: Mutex<pr_create::PrCreateState>,
    /// The local pull request worker's in-memory state: when each task may be tried again, and the
    /// refusal it last met. Never held across a remote call.
    local_pr: Mutex<HashMap<String, local_pr_create::LocalAttempt>>,
    /// The pull request poller and merge worker: its thread, its signal and its in-memory
    /// schedule. Started by `main`; stopped by `shutdown`.
    landing: landing::LandingState,
    /// Closed by an accepted idle shutdown. Requests, the scheduler and the background passes hold
    /// a read guard while they work, so none can start after it closes.
    stop_gate: StopGate,
    /// Harness checks (DPES-696): one record per harness, and the run in flight for each.
    harness_checks: Arc<harness_check::HarnessChecks>,
    /// The retention passes: the thread that runs them, and the cleanup a `storage.cleanup`
    /// request runs (see `retention`).
    retention: Arc<RetentionService>,
    /// Held while a slot is leased or removed, shared with the executor (see `retention`).
    slot_gate: SlotGate,
    /// The last measured storage report, served until it is stale (see `storage_rpc`).
    usage_cache: Mutex<Option<StorageUsageReport>>,
    /// Cached Copilot capability detection keyed by executable identity, so a
    /// slow `copilot --version` probe does not flip Copilot to not launchable.
    copilot_detected: Mutex<Option<(Executable, AgentCapabilities)>>,
    /// Single-flight background OMP version-gate cache keyed by executable identity.
    /// A slow cold `omp --version` keeps running past `probe_timeout` and caches its
    /// result so the next `agents.capabilities` poll returns launchable immediately.
    omp_probe: Arc<OmpProbeCache>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TaskSubmitParams {
    idempotency_key: String,
    contract: TaskSubmission,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TaskSubmission {
    project_id: String,
    #[serde(default)]
    parent_id: Option<String>,
    objective: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    kind: TaskKind,
    /// Optional when a work class or the saved dispatch defaults set the agent.
    #[serde(default)]
    agent: String,
    /// Where `agent` came from. Admission sets it; a request never does.
    #[serde(skip)]
    agent_source: AgentSource,
    dependencies: Vec<String>,
    /// Absent means inherit: the project's saved defaults, then the machine's (DPES-692).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verification: Option<VerificationPolicy>,
    /// Absent means inherit, as for `verification`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<DeliveryPolicy>,
    autonomy: AutonomyPolicy,
    max_retries: u32,
    max_repairs: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_selection: Option<ModelSelection>,
    /// The permission level (DPES-1105). Absent means the saved default level, and an
    /// absent field is omitted from the request, so its idempotency key is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission: Option<PermissionLevel>,
    /// A work class (DPES-677) whose settings fill in the agent, model and effort the
    /// task leaves unset. Omitted when absent, so its idempotency key is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_class: Option<String>,
    /// The confirmed intake record (DPES-673). Refused unless it has criteria and every
    /// one is confirmed. Omitted when absent, so its idempotency key is unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    work_item: Option<orchestrator_core::work_item::WorkItem>,
    /// The verification profile the task is admitted under (DPES-763). Admission refuses a
    /// submission that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile: Option<AssignmentProfile>,
    /// Where the task runs: `local` or `cloud` (DPES-882). Required: a submission without one is refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_target: Option<ExecutionTarget>,
}

/// A submission that passed every admission check: the contract it makes and the assignment
/// it is admitted under (DPES-763). The two are stored together or not at all.
struct CheckedTask {
    contract: TaskContract,
    assignment: TaskAssignment,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterProjectParams {
    path: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemoveProjectParams {
    project_id: String,
    idempotency_key: String,
}

/// An archived project (`project.remove`) is left out of `projects.list` unless the
/// caller asks for it.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectsListParams {
    #[serde(default)]
    include_archived: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskIdParams {
    task_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CancelParams {
    task_id: String,
    idempotency_key: String,
}

/// A task and an idempotency key: `tasks.discard`, `tasks.force_start`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TaskKeyParams {
    task_id: String,
    idempotency_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum TaskMessageDelivery {
    Queue,
    Steer,
}

/// A task, the user's words for it and an idempotency key: `tasks.message`.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UserMessageParams {
    task_id: String,
    text: String,
    idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<TaskMessageDelivery>,
}

/// `tasks.message`'s params. `images` are the pictures the message sends, in the order sent. Omitted when there are
/// none, so a text-only request is the one an older daemon reads.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TaskMessageParams {
    task_id: String,
    text: String,
    idempotency_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delivery: Option<TaskMessageDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    images: Option<Vec<conversation_images::ImageParam>>,
}

/// The agent a message's pictures reach: the saved session's agent for a waiting or finished task. After a provider
/// failover it can differ from the contract's, and the resume and the reopen run it, so the check reads it too.
fn picture_agent(
    store: &SqliteStore,
    task: &orchestrator_store::TaskRecord,
) -> Result<String, RpcError> {
    let id = task.contract.id.as_str();
    let saved = match task.state {
        TaskState::Waiting => store
            .resume_target(id)
            .map_err(map_store_error)?
            .and_then(|target| target.agent),
        TaskState::Succeeded
        | TaskState::Failed
        | TaskState::VerificationFailed
        | TaskState::Cancelled => store
            .continuable_session(id)
            .map_err(map_store_error)?
            .map(|(_, agent)| agent),
        _ => None,
    };
    Ok(saved.unwrap_or_else(|| task.contract.agent.clone()))
}

/// Checks that `images` can go to `task` now, and decodes them. Pictures travel only to a task waiting for its next
/// message, and only on the agent that will run it, which must be OMP. Each refusal names its rule.
fn task_pictures(
    task: &orchestrator_store::TaskRecord,
    delivery: TaskMessageDelivery,
    run_agent: &str,
    images: &[conversation_images::ImageParam],
) -> Result<Vec<orchestrator_store::TaskMessageImage>, RpcError> {
    let finished = matches!(
        task.state,
        TaskState::Succeeded
            | TaskState::Failed
            | TaskState::VerificationFailed
            | TaskState::Cancelled
    );
    if delivery == TaskMessageDelivery::Steer || !(task.state == TaskState::Waiting || finished) {
        return Err(RpcError::InvalidParamsDetail(
            conversation_images::task_images_not_queueable_message(),
        ));
    }
    if run_agent != orchestrator_agents::omp::OMP_AGENT {
        return Err(RpcError::InvalidParamsDetail(
            conversation_images::task_images_unsupported_message(run_agent),
        ));
    }
    let pictures = conversation_images::validate_task_images(images)?;
    Ok(pictures
        .into_iter()
        .map(|picture| orchestrator_store::TaskMessageImage {
            mime_type: picture.mime_type,
            data: picture.data,
        })
        .collect())
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TaskSteerParams {
    task_id: String,
    text: String,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ArchiveParams {
    task_ids: Vec<String>,
    idempotency_key: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RetryParams {
    task_id: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionsListParams {
    task_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionParams {
    task_id: String,
    session_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionEventsParams {
    task_id: String,
    session_id: String,
    after_sequence: Option<i64>,
    epoch: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResolveApprovalParams {
    approval_id: String,
    decision: String,
    idempotency_key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalsForTaskParams {
    task_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffParams {
    task_id: String,
    workspace_id: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct DeliveryParams {
    task_id: String,
    #[serde(default)]
    workspace_id: Option<String>,
    approval_id: String,
    verification_run_id: String,
    action: String,
    #[serde(default)]
    target_ref: Option<String>,
    idempotency_key: String,
}

impl DaemonApi {
    /// Opens the store without launching anything.
    #[cfg(test)]
    pub(crate) fn new(data_dir: &Path) -> Result<Self, String> {
        Self::with_github(
            data_dir,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        )
    }

    /// [`Self::new`] with the GitHub and base doubles a test scripts. No test builds a real `GhCli` or reads a repository's base.
    #[cfg(test)]
    pub(crate) fn with_github(data_dir: &Path, github: Arc<dyn GitHub>) -> Result<Self, String> {
        Self::with_config(
            data_dir,
            ExecutorConfig::for_data_dir(data_dir),
            github,
            Arc::new(crate::base_resolver::FakeBaseResolver::new()),
            Arc::new(project_root::FakeRoots::new()),
        )
    }

    fn with_config(
        data_dir: &Path,
        config: ExecutorConfig,
        github: Arc<dyn GitHub>,
        base_resolver: Arc<dyn BaseResolver>,
        project_roots: Arc<dyn ProjectRoots>,
    ) -> Result<Self, String> {
        let store = Arc::new(
            SqliteStore::new(&data_dir.join("store.sqlite"))
                .map_err(|_| "cannot open daemon store".to_owned())?,
        );
        home_directory::clear_stale_in_place_flags(&store)
            .map_err(|_| "cannot clear stale in-place flags".to_owned())?;
        let mut treehouse_slots = treehouse_projects::SettledSlots::new();
        treehouse_projects::register_treehouse_projects(
            &store,
            &config.treehouse_pools,
            &mut treehouse_slots,
        )
        .map_err(|_| "cannot register treehouse projects".to_owned())?;
        // The saved limits apply before anything can start a task.
        let settings = store
            .orchestrator_settings()
            .map_err(|_| "cannot read orchestrator settings".to_owned())?;
        config.load.set_limits(settings.load);
        if config.limits.get() == SchedulerLimits::default() {
            let limits = settings
                .worker_limits
                .scheduler_limits()
                .map_err(|_| "cannot read the worker limits".to_owned())?;
            config.limits.set(limits);
        }
        let (approval_actor, approval_allowlist) = local_approval_policy()
            .map_err(|_| "cannot initialize local approval policy".to_owned())?;
        let catalog_cache = Arc::new(models::CatalogCache::for_data_dir(
            data_dir,
            config.catalog_ttl,
        ));
        let runtime = conversation_agent::AgentRuntime::new(
            config.clone(),
            catalog_cache.clone(),
            conversation_agent::ConversationConfig::for_data_dir(data_dir),
            store.clone(),
        );
        let pinned = !runtime.pins().is_empty();
        let runtime = Arc::new(runtime);
        let live_sessions = runtime.clone();
        let conversations = conversation_runtime::ConversationService::new(
            store.clone(),
            project_roots.clone(),
            runtime,
            Arc::new(conversation_agent::StoreWorkstreams(store.clone())),
            pinned,
            config.load.clone(),
            config.provider_limits.clone(),
        )
        .with_cloud_dispatch_hold(config.cloud_dispatch_hold.clone());
        conversations.recover()?;
        // A stage that expired while the daemon was down is removed before any request runs.
        let now = i64::try_from(crate::executor::unix_now_ms()).unwrap_or(i64::MAX);
        if let Err(error) = crate::skill_install::sweep_stale(data_dir, now) {
            config.diagnostics.warn(
                "skills",
                "stage_sweep_failed",
                &[("cause", &format!("{error:?}"))],
            );
        }
        let feed = config.load_feed.then(|| config.load.clone());
        let host = host::HostService::new(data_dir, feed);
        let stop_gate = StopGate::default();
        let slot_gate = SlotGate::default();
        let retention = RetentionService::new(
            store.clone(),
            &config,
            slot_gate.clone(),
            stop_gate.clone(),
            Arc::new(wake::SystemClock),
            Arc::new(move || live_sessions.active_sessions()),
        )
        .map(Arc::new)?;
        let api = Self {
            store,
            config,
            executor: None,
            idempotency_gate: Mutex::new(()),
            treehouse_slots: Mutex::new(treehouse_slots),
            pr_create: Mutex::new(pr_create::PrCreateState::default()),
            local_pr: Mutex::new(HashMap::new()),
            readiness_cache: Mutex::new(verification_readiness::ReadinessCache::default()),
            approval_actor,
            approval_allowlist,
            host,
            local_usage: usage_local::start_local_usage(data_dir),
            conversations,
            catalog_cache,
            omp_logins: Arc::default(),
            cloud_login_gate: Mutex::new(()),
            wake: None,
            stalls: Arc::new(wake::StallBoard::default()),
            slimming: slimming::SlimmingTrigger::default(),
            grant_matcher: Mutex::new(None),
            grant_try_state: Mutex::new(grant_matcher::TryState::default()),
            github,
            landing: landing::LandingState::default(),
            stop_gate,
            harness_checks: Arc::default(),
            base_resolver,
            project_roots,
            slot_gate,
            retention,
            usage_cache: Mutex::new(None),
            copilot_detected: Mutex::new(None),
            omp_probe: Arc::default(),
        };
        // Before the reconcile: an approved autonomous card it runs must see its declarations.
        api.backfill_workstream_repositories();
        // Project memory the repository rules accept becomes repository documents (DPES-1108).
        let migration = api
            .store
            .migrate_project_memory_to_repository_knowledge(crate::executor::unix_now_ms())
            .map_err(|_| "cannot migrate project memory to repository knowledge".to_owned())?;
        if migration.moved > 0 {
            api.config.diagnostics.info(
                "knowledge",
                "project_memory_moved",
                &[("moved", &migration.moved.to_string())],
            );
        }
        for skipped in &migration.skipped {
            api.config.diagnostics.warn(
                "knowledge",
                "project_memory_kept",
                &[
                    ("project_id", &skipped.project_id),
                    ("key", &skipped.key),
                    ("kind", skipped.kind.as_str()),
                    ("reason", &skipped.reason),
                ],
            );
        }
        api.reconcile_actions();
        api.reroute_orchestrator_questions();
        Ok(api)
    }

    /// The executor the daemon started, for a test that acts on its worktree slots.
    #[cfg(test)]
    pub(crate) fn executor(&self) -> Option<&Executor> {
        self.executor.as_ref()
    }

    /// Opens the store and starts the executor, which reconciles the store
    /// with the OS before it launches anything.
    pub(crate) fn with_executor(data_dir: &Path, config: ExecutorConfig) -> Result<Self, String> {
        let github: Arc<dyn GitHub> = Arc::new(orchestrator_git::github::GhCli::from_env());
        Self::with_executor_using(data_dir, config, github)
    }

    /// [`Self::with_executor`] with the GitHub client the caller supplies, so a test can script the
    /// pull requests the watch reads while a real executor runs.
    pub(crate) fn with_executor_using(
        data_dir: &Path,
        config: ExecutorConfig,
        github: Arc<dyn GitHub>,
    ) -> Result<Self, String> {
        // Only the daemon that holds the data-directory lock may do this, and
        // only before it starts any turn of its own.
        conversation_orphans::reap(
            &conversation_agent::ConversationConfig::for_data_dir(data_dir).agents,
        );
        let mut api = Self::with_config(
            data_dir,
            config.clone(),
            github,
            Arc::new(GitBaseResolver),
            Arc::new(project_root::FilesystemRoots),
        )?;
        let executor = Executor::start_gated(
            api.store.clone(),
            config,
            api.stop_gate.clone(),
            api.conversations.board(),
            api.slot_gate.clone(),
        )?;
        // Recovery settles the batches a crash left running before the loop starts, so a
        // restart never makes a second turn for one record.
        let wake = Arc::new(
            wake::WakeService::new(
                api.store.clone(),
                api.conversations.clone(),
                executor.board(),
                Arc::new(wake::SystemClock),
                api.config.load.clone(),
                api.config.diagnostics.clone(),
                api.stalls.clone(),
            )
            .with_stop_gate(api.stop_gate.clone()),
        );
        // A transient store error is logged inside and does not stop startup.
        let _ = wake.recover();
        wake.start();
        api.retention.start();
        api.executor = Some(executor);
        api.wake = Some(wake);
        api.host.start();
        Ok(api)
    }

    pub(crate) fn shutdown(&self) {
        self.stop_landing();
        self.stop_grant_matcher();
        self.omp_probe.shutdown();
        self.conversations.shutdown();
        self.local_usage.shutdown();
        if let Some(wake) = &self.wake {
            wake.stop();
        }
        self.retention.stop();
        if let Some(executor) = &self.executor {
            executor.shutdown();
        }
    }

    fn wake_executor(&self) {
        if let Some(executor) = &self.executor {
            executor.wake();
        }
    }

    /// Runs one request and writes the causes of any unexpected (`Internal`)
    /// failures it hit to the injected diagnostics sink.
    pub(crate) fn report_internal<T>(&self, call: impl FnOnce() -> T) -> T {
        INTERNAL_CAUSES.with(|causes| causes.borrow_mut().clear());
        let output = call();
        let causes = INTERNAL_CAUSES.with(|causes| std::mem::take(&mut *causes.borrow_mut()));
        for (source, cause) in &causes {
            self.config.diagnostics.error(
                "api",
                "internal_error",
                &[("source", source), ("cause", cause)],
            );
        }
        output
    }
}

impl RpcHandler for DaemonApi {
    fn capabilities(&self) -> Vec<Capability> {
        vec![
            Capability::Projects,
            Capability::Tasks,
            Capability::Sessions,
            Capability::Events,
            Capability::Approvals,
            Capability::Workspaces,
            Capability::Delivery,
            Capability::Agents,
            Capability::Coordinator,
            Capability::Review,
            Capability::Host,
            Capability::Queue,
            Capability::Workstreams,
            Capability::ConversationHistory,
            Capability::ConversationSelection,
            Capability::ConversationImages,
            Capability::ConversationLightPages,
            Capability::TaskImages,
            Capability::PermissionLevels,
            Capability::ChatModes,
            Capability::OrchestratorActions,
            Capability::Settings,
            Capability::Monitoring,
            Capability::Holds,
            Capability::StandingApprovals,
            Capability::Landing,
            Capability::CliPermissions,
            Capability::Cloud,
            Capability::Skills,
            Capability::McpServers,
            Capability::Workflows,
        ]
    }

    fn connection_closed(&self, connection: u64) {
        self.config.steer.release_connection(connection);
    }

    fn dispatch(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.dispatch_in(method, params, &CallContext::NONE)
    }

    fn dispatch_in(
        &self,
        method: &str,
        params: Value,
        context: &CallContext<'_>,
    ) -> Result<Value, RpcError> {
        let Some(_serving) = serving(&self.stop_gate) else {
            return Err(RpcError::Conflict);
        };
        let result = self.report_internal(|| match method {
            "projects.list" => self.projects_list(params),
            "projects.register" => self.register_project(params),
            "projects.get_defaults" => self.projects_get_defaults(params),
            "projects.effective_policy" => self.projects_effective_policy(params),
            "projects.set_defaults" => self.projects_set_defaults(params),
            "projects.remove" => self.remove_project(params),
            "intake.normalize" => self.intake_normalize(params),
            "cloud.source_export" => self.cloud_source_export(params),
            "cloud.submit" => self.cloud_submit(params),
            "cloud.work_preview" => self.cloud_work_preview(params),
            "cloud.work_submit" => self.cloud_work_submit(params),
            "cloud.work_status" => self.cloud_work_status(params),
            "cloud.work_result" => self.cloud_work_result(params),
            "cloud.work_save" => self.cloud_work_save(params),
            "cloud.status" => self.cloud_status(params),
            "cloud.logs" => self.cloud_logs(params),
            "cloud.cancel" => self.cloud_cancel(params),
            "cloud.fetch" => self.cloud_fetch(params),
            "cloud.result_import" => self.cloud_result_import(params),
            "cloud.review_checkout" => self.cloud_review_checkout(params),
            "cloud.review_release" => self.cloud_review_release(params),
            "cloud.github.connect" => self.cloud_github_connect(params),
            "cloud.github.poll" => self.cloud_github_poll(params),
            "cloud.github.status" => self.cloud_github_status(params),
            "cloud.github.disconnect" => self.cloud_github_disconnect(params),
            "cloud.check_sign_in" => self.cloud_check_sign_in(params),
            "cloud.login" => self.cloud_login(params),
            "tasks.submit" => self.submit_task(params),
            "tasks.list" => self.list_tasks(params),
            "tasks.get" => self.get_task(params),
            "tasks.recent_events" => self.recent_task_events(params),
            "tasks.cancel" => self.cancel_task(params),
            "tasks.archive" => self.archive_tasks(params),
            "tasks.discard" => self.discard_task(params),
            "tasks.message" => self.message_task(params),
            "tasks.skills" => self.tasks_skills(params),
            "tasks.interrupt" => self.interrupt_task(params),
            "tasks.steer" => self.steer_task(params),
            "tasks.recover" => self.recover_task(params),
            "tasks.retry" => self.retry_task(params),
            "tasks.force_start" => self.force_start_task(params),
            "tasks.force_stop" => self.force_stop_task(params),
            "agents.capabilities" => self.agent_capabilities(params),
            "agents.catalog" => self.agents_catalog(params),
            "agents.validate_selection" => self.agents_validate_selection(params),
            "agents.check_copilot_sign_in" => self.check_copilot_sign_in(params),
            "agents.check_sign_in" => self.check_omp_sign_in(params),
            "agents.login" => self.omp_login(params),
            "agents.harness_check" => self.harness_check(params),
            "agents.harness_check_status" => self.harness_check_status(params),
            "sessions.list" => self.list_sessions(params),
            "sessions.get" => self.get_session(params),
            "sessions.events" => self.session_events(params),
            "sessions.output_tail" => self.session_output_tail(params),
            "sessions.thinking" => self.session_thinking(params),
            "sessions.activity" => self.session_activity(params),
            "sessions.attach" => self.session_attach(params, context),
            "sessions.detach" => self.session_detach(params, context),
            "sessions.steer" => self.session_steer(params, context),
            "approvals.list" => self.list_approvals(params),
            "approvals.for_task" => self.approvals_for_task(params),
            "approvals.resolve" => self.resolve_approval(params),
            "workspaces.diff" => self.workspace_diff(params),
            "delivery.request" => self.request_delivery(params),
            "conversations.send" => {
                self.conversations_send(params, context.negotiated(Capability::OrchestratorActions))
            }
            "conversations.get" => {
                self.conversations_get(params, context.negotiated(Capability::OrchestratorActions))
            }
            "conversations.attachment" => self.conversations_attachment(params),
            "conversations.cancel" => self.conversations_cancel(params),
            "conversations.interrupt" => self.conversations_interrupt(params),
            "conversations.steer" => self
                .conversations_steer(params, context.negotiated(Capability::OrchestratorActions)),
            "conversations.clear" => self.conversations_clear(params),
            "conversations.set_composer" => self.conversations_set_composer(params),
            "conversations.skills" => self.conversations_skills(params),
            "review.request_approval" => self.review_request_approval(params),
            "review.evidence" => self.review_evidence(params),
            "review.request_changes" => self.review_request_changes(params),
            "host.metrics" => self.host_metrics(params),
            "settings.get" => self.settings_get(params),
            "settings.set" => self.settings_set(params),
            "storage.usage" => self.storage_usage(params),
            "storage.usage.refresh" => self.storage_usage_refresh(params),
            "storage.preview" => self.storage_preview(params),
            "storage.cleanup" => self.storage_cleanup(params),
            "monitoring.get" => self.monitoring_get(params),
            "monitoring.set" => self.monitoring_set(params),
            "monitoring.ack" => self.monitoring_ack(params),
            "monitoring.brief" => self.monitoring_brief(params),
            "monitoring.brief_ack" => self.monitoring_brief_ack(params),
            "queue.snapshot" => self.queue_snapshot(params),
            "usage.summary" => self.usage_summary(params),
            "usage.localTools" => self.local_usage_read(params),
            "usage.localTools.setEnabled" => self.local_usage_set_enabled(params),
            "usage.localTools.refresh" => self.local_usage_refresh(params),
            "settings.workClasses.get" => self.work_classes_get(params),
            "settings.workClasses.set" => self.work_classes_set(params),
            "workstreams.create" => self.workstreams_create(params),
            "workstreams.list" => self.workstreams_list(params),
            "workstreams.get" => self.workstreams_get(params),
            "workstreams.update" => self.workstreams_update(params),
            "workstreams.prioritize" => self.workstreams_prioritize(params),
            "workstreams.add_objective" => self.workstreams_add_objective(params),
            "workstreams.revise_objective" => self.workstreams_revise_objective(params),
            "workstreams.set_gate" => self.workstreams_set_gate(params),
            "workstreams.link_task" => self.workstreams_link_task(params),
            "workstreams.unlink_task" => self.workstreams_unlink_task(params),
            "workstreams.add_repository" => self.workstreams_add_repository(params),
            "workstreams.remove_repository" => self.workstreams_remove_repository(params),
            "workstreams.add_task" => self.workstreams_add_task(params),
            "workstreams.split_task" => self.workstreams_split_task(params),
            "workstreams.combine_tasks" => self.workstreams_combine_tasks(params),
            "workstreams.remove_task" => self.workstreams_remove_task(params),
            "workstreams.reassign_task" => self.workstreams_reassign_task(params),
            "workstreams.set_task_policy" => self.workstreams_set_task_policy(params),
            "actions.resolve" => self.actions_resolve(params),
            "actions.pending" => self.actions_pending(params),
            "holds.set" => self.holds_set(params),
            "holds.release" => self.holds_release(params),
            "holds.list" => self.holds_list(params),
            "decisions.list" => self.decisions_list(params),
            "decisions.recent" => self.decisions_recent(params),
            "decisions.answer" => self.decisions_answer(params),
            "decisions.amend" => self.decisions_amend(params),
            "decisions.retract" => self.decisions_retract(params),
            "decisions.defer" => self.decisions_defer(params),
            "decisions.reconcile" => self.decisions_reconcile(params),
            "grants.create" => self.grants_create(params),
            "grants.revoke" => self.grants_revoke(params),
            "grants.delete" => self.grants_delete(params),
            "grants.list" => self.grants_list(params),
            "cli_permissions.list" => self.cli_permissions_list(params),
            "cli_permissions.grant" => self.cli_permissions_grant(params),
            "cli_permissions.revoke" => self.cli_permissions_revoke(params),
            "mcp_servers.list" => self.mcp_servers_list(params),
            "mcp_servers.add" => self.mcp_servers_add(params),
            "mcp_servers.set_enabled" => self.mcp_servers_set_enabled(params),
            "mcp_servers.remove" => self.mcp_servers_remove(params),
            "mcp_servers.discover" => self.mcp_servers_discover(params),
            "memory.list" => self.memory_list(params),
            "memory.set" => self.memory_set(params),
            "memory.remove" => self.memory_remove(params),
            "memory.restore" => self.memory_restore(params),
            "knowledge.list" => self.knowledge_list(params),
            "knowledge.get" => self.knowledge_get(params),
            "knowledge.set" => self.knowledge_set(params),
            "knowledge.confirm" => self.knowledge_confirm(params),
            "knowledge.remove" => self.knowledge_remove(params),
            "knowledge.restore" => self.knowledge_restore(params),
            "reports.list" => self.reports_list(params),
            "reports.get" => self.reports_get(params),
            "reports.inventory" => self.reports_inventory(params),
            "reports.relay" => {
                self.reports_relay(params, context.negotiated(Capability::OrchestratorActions))
            }
            "pulls.list" => self.pulls_list(params),
            "pulls.refresh" => self.pulls_refresh(params),
            "pulls.feedback" => self.pulls_feedback(params),
            "skills.list" => self.skills_list(params),
            "skills.stage" => self.skills_stage(params),
            "skills.install" => self.skills_install(params),
            "skills.uninstall" => self.skills_uninstall(params),
            "skills.discard" => self.skills_discard(params),
            "workflows.jira.projects" => self.workflows_jira_projects(params),
            "workflows.jira.project_metadata" => self.workflows_jira_project_metadata(params),
            "workflows.jira.code_context" => self.workflows_jira_code_context(params),
            "workflows.jira.publish" => self.workflows_jira_publish(params),
            "workflows.capture_lessons.run" => self.workflows_capture_lessons_run(params),
            "workflows.lessons_audit.start" => self.workflows_lessons_audit_start(params),
            "workflows.lessons_audit.pending" => self.workflows_lessons_audit_pending(params),
            "workflows.lessons_audit.apply" => self.workflows_lessons_audit_apply(params),
            _ => Err(RpcError::InvalidParams),
        });
        // Only the method and the error class are reported, never parameters.
        // Caller mistakes (invalid params, unknown ids) stay quiet.
        if let Err(error) = &result {
            let level = match error {
                RpcError::InvalidParams
                | RpcError::InvalidParamsDetail(_)
                | RpcError::InvalidParamsNewRequestId(_)
                | RpcError::NotFound
                | RpcError::ParentNotFound => None,
                RpcError::Internal => Some(Level::Error),
                _ => Some(Level::Warn),
            };
            if let Some(level) = level {
                self.config.diagnostics.emit(
                    level,
                    "api",
                    "rpc_failed",
                    &[("method", method), ("error", &format!("{error:?}"))],
                );
            }
        }
        result
    }

    fn events_after(&self, after_sequence: i64, limit: usize) -> Result<Vec<IpcEvent>, RpcError> {
        self.report_internal(|| {
            self.store
                .stream_events_after(after_sequence, limit)
                .map(|events| events.into_iter().map(stream_event).collect())
                .map_err(map_store_error)
        })
    }

    fn latest_event_sequence(&self) -> Result<i64, RpcError> {
        self.report_internal(|| self.store.latest_event_sequence().map_err(map_store_error))
    }

    fn journal_epoch(&self) -> Result<Option<String>, RpcError> {
        self.report_internal(|| self.store.store_epoch().map(Some).map_err(map_store_error))
    }

    /// Closes the admission gate when nothing runs or can start. `try_write` fails while any
    /// request or acting background pass holds a read guard, which counts as busy; a poisoned
    /// gate is recovered as `serving` does.
    fn try_begin_idle_shutdown(&self) -> bool {
        let mut closed = match self.stop_gate.try_write() {
            Ok(closed) => closed,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        if *closed {
            return true;
        }
        let Ok(active) = self
            .store
            .count_tasks_in_states(&[TaskState::Running, TaskState::Verifying])
        else {
            return false;
        };
        let busy = active > 0
            || self.conversations.has_active_turns()
            || omp_logins_in_flight(&self.omp_logins)
            || self
                .executor
                .as_ref()
                .is_some_and(|executor| executor.has_pending_pass() || executor.has_live_workers())
            || self.battery_holds_queue();
        if busy {
            return false;
        }
        *closed = true;
        true
    }

    fn keep_alive(&self) -> bool {
        if self
            .executor
            .as_ref()
            .is_some_and(|executor| executor.has_pending_pass())
        {
            return true;
        }
        if self.battery_holds_queue() {
            return true;
        }
        self.store
            .count_tasks_in_states(&[TaskState::Running, TaskState::Verifying])
            .map_or(true, |active| active > 0)
    }
}

impl DaemonApi {
    /// True while the low-battery pause holds work the scheduler would start or resume. The pass records what a held pass
    /// would start, and this answers from that record and the queue's counts, so the idle check (which runs under IPC's
    /// activity lock) reads no battery and plans nothing. A queue that a manual pause, a failed dependency or a suspended
    /// workstream holds back does not keep the daemon up (DPES-1273).
    fn battery_holds_queue(&self) -> bool {
        let Some(executor) = self.executor.as_ref() else {
            return false;
        };
        executor.battery_may_hold() && executor.battery_held_work_pending()
    }

    fn projects_list(&self, params: Value) -> Result<Value, RpcError> {
        let request: ProjectsListParams = if params.is_null() {
            ProjectsListParams::default()
        } else {
            parse_params(params)?
        };
        {
            let _guard = self
                .idempotency_gate
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            treehouse_projects::register_treehouse_projects(
                &self.store,
                &self.config.treehouse_pools,
                &mut self
                    .treehouse_slots
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()),
            )
            .map_err(map_store_error)?;
        }
        let archived = if request.include_archived {
            Vec::new()
        } else {
            self.store.archived_project_ids().map_err(map_store_error)?
        };
        let projects = self.store.list_projects().map_err(map_store_error)?;
        // Include the effective repository mode and grant so Settings can show unsaved defaults.
        // The optional flags appear only when true.
        let defaults: std::collections::HashMap<String, (String, bool)> = self
            .store
            .list_project_defaults()
            .map_err(map_store_error)?
            .into_iter()
            .map(|row| (row.project_id, (row.mode, row.cloud_execution)))
            .collect();
        let archived_all = self.store.archived_project_ids().map_err(map_store_error)?;
        Ok(Value::Array(
            projects
                .into_iter()
                .filter(|project| !archived.contains(&project.id))
                .map(|project| {
                    // `code` is the project's `p-xxxxxxxx` name, which an action card gives in place
                    // of its path. It is always present, and no other field depends on it.
                    let mut row = json!({
                        "id": project.id,
                        "code": project_code(&project.id)
                    });
                    if let Some((mode, granted)) = defaults.get(&project.id) {
                        row["mode"] = json!(mode);
                        if *granted && mode != "local-only" {
                            row["cloud_execution"] = json!(true);
                        }
                    }
                    if archived_all.contains(&project.id) {
                        row["archived"] = json!(true);
                    }
                    if project.is_in_place() {
                        row["in_place"] = json!(true);
                    }
                    // `root_state` appears only for a root that cannot take a task as it is, so a
                    // healthy project lists as before. Desktop Settings flags those rows.
                    if let Some(state) = self.project_roots.state(&project).wire_name() {
                        row["root_state"] = json!(state);
                    }
                    row
                })
                .collect(),
        ))
    }

    /// Registers a Git work tree. The id is the canonical work-tree root, the
    /// same identity the CLI uses, so both front ends share one project row.
    /// Re-registering the same root returns the existing project.
    fn register_project(&self, params: Value) -> Result<Value, RpcError> {
        let params: RegisterProjectParams = parse_params(params)?;
        let _guard = self
            .idempotency_gate
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = self.register_repository(&params.path)?;
        Ok(json!({"id": root}))
    }

    /// Archives a registered project. User-only. Clears `home_directory` if it pointed
    /// to the removed project so Settings does not reference an archived directory.
    fn remove_project(&self, params: Value) -> Result<Value, RpcError> {
        let request: RemoveProjectParams = parse_params(params)?;
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "projects.remove",
            &request.idempotency_key,
            &request,
            || {
                let removed = self
                    .store
                    .archive_project(&request.project_id)
                    .map_err(|error| match ArchiveError::of(&error) {
                        Some(_) => RpcError::Conflict,
                        None => map_store_error(error),
                    })?;
                if self
                    .store
                    .orchestrator_settings()
                    .ok()
                    .and_then(|settings| settings.home_directory)
                    .as_deref()
                    == Some(request.project_id.as_str())
                {
                    self.store
                        .update_orchestrator_settings(&SettingsPatch {
                            home_directory: Some(None),
                            ..SettingsPatch::default()
                        })
                        .map_err(map_store_error)?;
                }
                Ok(json!({"id": request.project_id, "removed": removed}))
            },
        )
    }

    /// Registration and interrupted execution recovery must use the same project id.
    fn registration_root(path: &str) -> Result<String, RpcError> {
        let requested = Path::new(path);
        if !requested.is_absolute() {
            return Err(RpcError::InvalidParams);
        }
        let repository = Repository::new(requested).map_err(|error| match error {
            orchestrator_git::Error::NotARepository { .. } => {
                RpcError::InvalidParamsDetail(NOT_A_WORK_TREE.to_owned())
            }
            other => map_git_error(other),
        })?;
        // A linked worktree is a slot, which a Treehouse return deletes. The project is the
        // primary checkout it was made from, so the folder that stays is the one registered.
        let main = repository.main_work_tree().map_err(|error| match error {
            orchestrator_git::Error::BareRepository { .. } => {
                RpcError::InvalidParamsDetail(BARE_REPOSITORY.to_owned())
            }
            other => map_git_error(other),
        })?;
        Ok(main.display().to_string())
    }

    /// Registers the git repository at `path` (or restores it when removed) and returns its root.
    /// It does not take the idempotency gate: the caller holds it (`register_project`, or the
    /// approval of a `project.register` card, which holds it while it runs the action).
    pub(super) fn register_repository(&self, path: &str) -> Result<String, RpcError> {
        let root = Self::registration_root(path)?;
        match self.store.get_project(&root) {
            // Registering a removed project again is the undo of `project.remove`.
            Ok(project) if project.root_path == root => {
                self.store.restore_project(&root).map_err(map_store_error)?;
            }
            Ok(_) => return Err(RpcError::Conflict),
            Err(StoreError::RecordNotFound { .. }) => self
                .store
                .register_project(&Project {
                    id: root.clone(),
                    root_path: root.clone(),
                    settings: json!({}),
                })
                .map_err(map_store_error)?,
            Err(error) => return Err(map_store_error(error)),
        }
        Ok(root)
    }

    fn submit_task(&self, params: Value) -> Result<Value, RpcError> {
        let mut request: TaskSubmitParams = parse_params(params)?;
        // The target is named before anything is read or replayed (DPES-882).
        let target = request
            .contract
            .execution_target
            .ok_or_else(target_required)?;
        if !request.contract.agent.trim().is_empty() {
            request.contract.agent = task_agent_id(&request.contract.agent)?.to_owned();
        }
        let key = request.idempotency_key.clone();
        if let Some(reply) = idempotency::replay(&self.store, "tasks.submit", &key, &request)? {
            return Ok(reply);
        }
        // An unconfirmed work item is invalid regardless of CLI availability.
        if let Some(item) = &request.contract.work_item {
            contract::validate_work_item(item).map_err(|_| RpcError::InvalidParams)?;
        }
        let (resolved, selection_catalog) = self.resolve_submission(&request.contract)?;
        // The fingerprint is the request as sent; the write sees what it resolved to.
        let resolved = TaskSubmitParams {
            idempotency_key: key.clone(),
            contract: resolved,
        };
        // The contract is checked before the cloud guard, as ProposeExec does, so a refused project
        // or dependency is named rather than Forbidden or CapacityExhausted. The guard hands the
        // checked task to the write, so the checks run once.
        let checked = Cell::new(None);
        idempotency::run_guarded(
            &self.store,
            &self.idempotency_gate,
            "tasks.submit",
            &key,
            &request,
            || {
                let task = self.checked_contract(&resolved, &key, selection_catalog.as_ref())?;
                if target == ExecutionTarget::Cloud {
                    let contract = &task.contract;
                    self.cloud_admission(
                        &contract.project_id,
                        contract.kind,
                        &contract.agent,
                        contract.model_selection.as_ref(),
                    )?;
                }
                checked.set(Some(task));
                Ok(())
            },
            || {
                let task = checked.take().ok_or(RpcError::Internal)?;
                self.admit_contract(&task)
            },
        )
    }

    /// Fills in work-class and saved dispatch defaults, and reads the catalog the
    /// selection is checked against. The catalog read can take as long as a CLI probe, so a
    /// caller does this before the idempotency gate is taken: the gate serializes every
    /// mutating request and must not wait on a subprocess.
    fn resolve_submission(
        &self,
        submission: &TaskSubmission,
    ) -> Result<(TaskSubmission, Option<orchestrator_agents::AgentCatalog>), RpcError> {
        // Both metadata reads must fit under the 2 s IPC deadline.
        let deadline = Instant::now() + Duration::from_millis(1700);
        let resolved = self.resolve_dispatch_defaults(submission)?;
        // A cloud task's model and thinking level are checked against the cloud protocol, not the
        // local catalog (DPES-882).
        let selection_catalog = match resolved.execution_target {
            Some(ExecutionTarget::Cloud) => None,
            _ => self
                .selection_catalog(&resolved.agent, resolved.model_selection.as_ref())
                .inspect_err(|_| {
                    if let Some(class) = &resolved.work_class {
                        eprintln!(
                            "orchestrator-daemon: work class {} could not be checked against the catalog",
                            crate::executor::log_safe(class)
                        );
                    }
                })?,
        };
        // A store-only API has no task launcher and does not probe host executables. A cloud task
        // runs in the cloud, so no host CLI gates it (DPES-882).
        if self.executor.is_some() && resolved.execution_target != Some(ExecutionTarget::Cloud) {
            self.check_submission_cli(
                &resolved,
                deadline.saturating_duration_since(Instant::now()),
            )?;
        }
        Ok((resolved, selection_catalog))
    }

    fn check_submission_cli(
        &self,
        submission: &TaskSubmission,
        budget: Duration,
    ) -> Result<(), RpcError> {
        use orchestrator_agents::cli_compat::{CompatibilityError, Executable};
        let permission = match submission.permission {
            Some(level) => level,
            None => self.default_task_permission()?,
        };
        let external = crate::executor::external_mcp_for_task_launch(
            &self.store,
            permission,
            &submission.project_id,
        )
        .map_err(map_store_error)?;
        // An agent without a daemon launcher has no CLI to check, so it is accepted before its
        // executable is looked up or read.
        let status_dir = placeholder_status_dir(&self.config);
        if agent_command(
            &self.config,
            &submission.agent,
            "objective",
            submission.model_selection.as_ref(),
            permission,
            None,
            submit_channel(&status_dir, ChannelSupport::ALL),
            &CliGuardProjection::default(),
            orchestrator_agents::task_session::TaskFlags::default(),
            &external,
        )
        .is_none()
        {
            return Ok(());
        }
        // Keep accepting work while a CLI is not installed. The executor
        // checks again before any launch, including after an update or retry.
        let Some(program) = self.config.locate_agent(&submission.agent) else {
            return Ok(());
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| RpcError::Internal)?;
        let result = match Executable::read(&program) {
            Ok(executable) => runtime.block_on(async {
                tokio::time::timeout(budget, async {
                    // Measures the argv the launch will use, so a CLI without the agent flags is
                    // checked plain, as the launch will run it.
                    let (workflow_agent, _) = self
                        .config
                        .offered_workflow_agent(
                            &submission.agent,
                            &program,
                            &executable,
                            (self.config.locate_workflow_agent)(),
                        )
                        .await;
                    // The channel flags the CLI lacks are left out, as the launch leaves them.
                    let support = self
                        .config
                        .offered_channel(&submission.agent, &program, &executable)
                        .await;
                    let Some((_, args)) = agent_command(
                        &self.config,
                        &submission.agent,
                        "objective",
                        submission.model_selection.as_ref(),
                        permission,
                        workflow_agent.as_ref(),
                        submit_channel(&status_dir, support),
                        &CliGuardProjection::default(),
                        orchestrator_agents::task_session::TaskFlags::default(),
                        &external,
                    ) else {
                        return Ok(());
                    };
                    self.config
                        .check_launch(&submission.agent, &program, &executable, &args)
                        .await
                })
                .await
                .unwrap_or(Err(CompatibilityError::Unconfirmed))
            }),
            Err(_) => Err(CompatibilityError::Unconfirmed),
        };
        result.map_err(|error| {
            self.config.diagnostics.warn(
                "api",
                "task_submit_cli_compatibility_refused",
                &[
                    ("agent", &submission.agent),
                    ("permission", permission.as_str()),
                    ("reason", &error.to_string()),
                ],
            );
            RpcError::Conflict
        })
    }

    /// The registry of agents that reported a provider limit, for tests that set one.
    #[cfg(test)]
    pub(crate) fn provider_limits(&self) -> &crate::provider_limits::ProviderLimits {
        &self.config.provider_limits
    }

    /// Explicit choices and named work classes win. A different explicit model does not
    /// inherit an effort configured for another model.
    fn resolve_dispatch_defaults(
        &self,
        submission: &TaskSubmission,
    ) -> Result<TaskSubmission, RpcError> {
        let work_classes::Resolved {
            agent,
            selection,
            class,
        } = work_classes::resolve(
            &self.config.data_dir,
            submission.work_class.as_deref(),
            &submission.agent,
            submission.model_selection.as_ref(),
        )?;
        let settings = self
            .store
            .orchestrator_settings()
            .map_err(map_store_error)?;
        let defaults = settings.dispatch_defaults;
        let role = role_choices::task_choice(
            &defaults,
            submission.kind,
            &self.config.provider_limits,
            Instant::now(),
        );
        let project_agent = self
            .store
            .project_defaults(&submission.project_id)
            .map_err(map_store_error)?
            .and_then(|row| row.agent);
        let chosen = resolve_agent(
            Some(agent.as_str()),
            project_agent.as_deref(),
            role.as_ref().map(|choice| choice.agent.as_str()),
            defaults.default_agent.as_deref(),
        );
        let from_role = chosen
            .as_ref()
            .is_some_and(|chosen| chosen.layer == Layer::Role);
        // The implementation default is the machine layer, and it is the role's primary too: only a
        // task, work class or project names an agent that never fails over.
        let agent_source = match chosen.as_ref().map(|chosen| chosen.layer) {
            Some(Layer::Role | Layer::Machine) => AgentSource::Role,
            _ => AgentSource::Named,
        };
        let agent = chosen.map_or_else(String::new, |chosen| chosen.value);
        let agent = canonical_agent_id(&agent)
            .ok_or_else(|| match &class {
                Some(class) if agent.trim().is_empty() => RpcError::InvalidParamsDetail(format!(
                    "work class \"{}\" sets no agent and the submission names none",
                    log_safe(class)
                )),
                _ => RpcError::InvalidParams,
            })?
            .to_owned();
        let saved = match role.filter(|_| from_role) {
            Some(role) => role_choices::selection_of(&role),
            None => defaults.providers.get(&agent).cloned(),
        };
        let selection = match (selection, saved) {
            (None, saved) => saved,
            (Some(mut chosen), Some(saved))
                if chosen.model.is_some() || chosen.effort.is_some() =>
            {
                if chosen.model.is_none() {
                    chosen.model = saved.model.clone();
                }
                if chosen.effort.is_none() && chosen.model == saved.model {
                    chosen.effort = saved.effort.clone();
                }
                Some(chosen)
            }
            (chosen, _) => chosen,
        };
        let mut resolved = submission.clone();
        resolved.agent = agent;
        resolved.model_selection = selection;
        resolved.work_class = class;
        resolved.agent_source = agent_source;
        Ok(resolved)
    }

    /// The submit write without the cloud guard, for tests that make a task under the gate.
    /// `key` seeds the task id, and the caller holds the idempotency gate. `selection_catalog`
    /// is the catalog read the caller made before taking the gate; it is `None` when the request
    /// names no model selection.
    #[cfg(test)]
    fn submit_task_inner(
        &self,
        request: &TaskSubmitParams,
        key: &str,
        selection_catalog: Option<&orchestrator_agents::AgentCatalog>,
    ) -> Result<Value, RpcError> {
        let checked = self.checked_contract(request, key, selection_catalog)?;
        self.admit_contract(&checked)
    }

    /// Builds the contract and the assignment a submit request stands for, runs every check a
    /// submit makes, and writes nothing. The caller holds the idempotency gate.
    fn checked_contract(
        &self,
        request: &TaskSubmitParams,
        key: &str,
        selection_catalog: Option<&orchestrator_agents::AgentCatalog>,
    ) -> Result<CheckedTask, RpcError> {
        let checked = self.checked_contract_without_catalog(request, key, false)?;
        let local = checked.contract.execution_target == Some(ExecutionTarget::Local);
        if let Some(selection) = checked.contract.model_selection.as_ref().filter(|_| local) {
            let catalog = selection_catalog.ok_or(RpcError::Internal)?;
            self.check_selection(request.contract.work_class.as_deref(), catalog, selection)?;
        }
        Ok(checked)
    }

    /// `unattended` is set when no user approved the run (an autonomous or grant approval). Its
    /// commands' readiness is then enforced as for any unattended task (DPES-782).
    fn checked_contract_without_catalog(
        &self,
        request: &TaskSubmitParams,
        key: &str,
        unattended: bool,
    ) -> Result<CheckedTask, RpcError> {
        // Every task write comes through here: an absent target is refused before anything is read or
        // written, so no path makes a task without naming where it runs (DPES-882).
        if request.contract.execution_target.is_none() {
            return Err(target_required());
        }
        // The executor always launches a writing agent, so a policy
        // that denies workspace writes cannot be honored. Refuse it
        // rather than run an agent with more access than requested.
        if matches!(request.contract.autonomy, AutonomyPolicy::ReadOnly) {
            return Err(RpcError::Forbidden);
        }
        let agent = self
            .effective_agent(
                Some(request.contract.agent.as_str()),
                &request.contract.project_id,
                request.contract.kind,
            )?
            .map_or_else(String::new, |chosen| chosen.value);
        let permission = match request.contract.permission {
            Some(level) => level,
            None => self.default_task_permission()?,
        };
        // A level the agent has no task mapping for is refused, so no task is
        // created for it. This includes the task default for an agent with no
        // mapping at any level, such as Pi. Restricted always takes the existing
        // path, so an explicit Restricted task for such an agent still fails at launch.
        // A cloud run runs no local task profile, so the cloud protocol alone judges it (DPES-882).
        if request.contract.execution_target != Some(ExecutionTarget::Cloud)
            && permission != PermissionLevel::Restricted
            && orchestrator_agents::permission::task_profile(&agent, permission).is_none()
        {
            self.config.diagnostics.warn(
                "api",
                orchestrator_core::permission::PERMISSION_LEVEL_UNSUPPORTED,
                &[("agent", &agent), ("permission", permission.as_str())],
            );
            return Err(RpcError::InvalidParamsDetail(format!(
                "{agent} has no task at the {} permission level. Choose Auto or another agent, then resubmit.",
                permission.as_str()
            )));
        }
        let project = self
            .store
            .get_project(&request.contract.project_id)
            .map_err(map_store_error)?;
        // A choice the task leaves out inherits (DPES-692). An in-place project clamps what it
        // inherits; an explicit choice is refused below, as before.
        let effective = self.effective_policy(
            TaskChoice {
                delivery: request.contract.delivery,
                verification: request.contract.verification.clone(),
            },
            &request.contract.project_id,
            project.is_in_place(),
        )?;
        let contract = TaskContract {
            cloud_overflow: None,
            id: idempotency::stable_id("task", key),
            project_id: request.contract.project_id.clone(),
            parent_id: request.contract.parent_id.clone(),
            objective: request.contract.objective.clone(),
            kind: request.contract.kind,
            agent,
            dependencies: request.contract.dependencies.clone(),
            verification: effective.verification.value,
            delivery: effective.delivery.value,
            autonomy: request.contract.autonomy,
            max_retries: request.contract.max_retries,
            max_repairs: request.contract.max_repairs,
            model_selection: request.contract.model_selection.clone(),
            permission,
            work_item: request.contract.work_item.clone(),
            execution_target: request.contract.execution_target,
            title: request.contract.title.clone(),
        };
        // A task in the home directory leaves nothing to review or land.
        if project.is_in_place() && contract.delivery != DeliveryPolicy::ReportOnly {
            return Err(RpcError::InvalidParamsDetail(
                IN_PLACE_DELIVERY_REFUSED.to_owned(),
            ));
        }
        // Nor is there a candidate there for a verification gate to run against.
        if project.is_in_place() && contract.verification.clone().has_gate() {
            return Err(RpcError::InvalidParamsDetail(
                IN_PLACE_GATE_REFUSED.to_owned(),
            ));
        }
        // A removed project takes no new task until it is registered again.
        if self
            .store
            .project_is_archived(&contract.project_id)
            .map_err(map_store_error)?
        {
            return Err(RpcError::Conflict);
        }
        contract::validate(&contract).map_err(|error| {
            RpcError::InvalidParamsDetail(format!(
                "The task contract is refused: {error}. Fix the named field, then resubmit."
            ))
        })?;
        if let Some(parent_id) = &contract.parent_id {
            match self.store.get(parent_id) {
                Ok(_) => {}
                Err(StoreError::NotFound(_) | StoreError::InvalidTaskId(_)) => {
                    return Err(RpcError::ParentNotFound);
                }
                Err(error) => return Err(map_store_error(error)),
            }
        }
        // A dependency that names no task would wait forever: the store's foreign key refuses
        // it at write, so refuse it here as a parameter error rather than an internal one.
        for dependency in &contract.dependencies {
            match self.store.get(dependency) {
                Ok(_) => {}
                Err(StoreError::NotFound(_) | StoreError::InvalidTaskId(_)) => {
                    return Err(RpcError::InvalidParamsDetail(DEPENDENCY_UNKNOWN.to_owned()));
                }
                Err(error) => return Err(map_store_error(error)),
            }
        }
        self.check_agent_command_line(&contract)?;
        self.validate_scheduler(&contract)?;
        let assignment = self.admitted_assignment(
            &contract,
            request.contract.profile,
            project.is_in_place(),
            request.contract.agent_source,
        )?;
        self.check_verification_readiness(
            &contract,
            request.contract.profile,
            &project,
            unattended,
        )?;
        Ok(CheckedTask {
            contract,
            assignment,
        })
    }

    /// The decision a submission is admitted under: the profile the caller chose, pinned to the
    /// base commit its project resolves to now. An in-place project has no base to pin, so its
    /// decision pins none (DPES-763).
    pub(crate) fn admitted_assignment(
        &self,
        contract: &TaskContract,
        profile: Option<AssignmentProfile>,
        in_place: bool,
        agent_source: AgentSource,
    ) -> Result<TaskAssignment, RpcError> {
        let profile =
            profile.ok_or_else(|| RpcError::InvalidParamsDetail(PROFILE_REQUIRED.to_owned()))?;
        let mut assignment = if in_place {
            TaskAssignment::provisional_in_place(profile, contract)
                .map_err(|_| RpcError::Internal)?
        } else {
            let base_branch = self
                .store
                .project_defaults(&contract.project_id)
                .map_err(map_store_error)?
                .and_then(|row| row.base_branch);
            let base = if contract.execution_target == Some(ExecutionTarget::Cloud)
                && base_branch.is_none()
            {
                self.base_resolver.resolve_cloud_default(&contract.project_id)
            } else {
                self.base_resolver
                    .resolve(&contract.project_id, base_branch.as_deref())
            }
            .map_err(|_| RpcError::InvalidParamsDetail(BASE_UNSELECTABLE.to_owned()))?;
            TaskAssignment::provisional(profile, contract, &base).map_err(|_| RpcError::Internal)?
        };
        assignment.agent_source = agent_source;
        Ok(assignment)
    }

    /// Refuses an unattended task whose selected verification commands cannot run (DPES-782).
    /// The check is a dry resolve and a `--version` probe, never a run of the project's checks.
    /// An attended task only logs the finding, so the operator can still start it.
    /// `unattended` is the approval's authority: an autonomous or grant approval runs unattended at any level.
    fn check_verification_readiness(
        &self,
        contract: &TaskContract,
        profile: Option<AssignmentProfile>,
        project: &Project,
        unattended: bool,
    ) -> Result<(), RpcError> {
        let VerificationPolicy::Commands { commands } = &contract.verification else {
            return Ok(());
        };
        let focused = self
            .store
            .project_defaults(&contract.project_id)
            .map_err(map_store_error)?
            .map(|row| row.focused_checks)
            .unwrap_or_default();
        let selected = select_verification_commands(profile, commands, &focused).commands;
        if selected.is_empty() {
            return Ok(());
        }
        let now = Instant::now();
        let cached = self
            .readiness_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .fresh(&contract.project_id, &selected, now);
        let readiness = match cached {
            Some(readiness) => readiness,
            None => {
                let readiness = verification_readiness::check(
                    &selected,
                    Path::new(&project.root_path),
                    verification_readiness::launch_path().as_deref(),
                    &verification_readiness::SystemProbe,
                );
                self.readiness_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .store(&contract.project_id, &selected, now, readiness.clone());
                readiness
            }
        };
        let Readiness::NotReady(failures) = readiness else {
            return Ok(());
        };
        // No user watched an autonomous or grant approval, so its readiness is enforced at any level.
        // Restricted and Auto only: the set the flag had before every level could act unattended.
        let unattended = unattended
            || matches!(
                contract.permission,
                PermissionLevel::Restricted | PermissionLevel::Auto
            );
        let detail = verification_readiness::describe(&failures);
        let unattended_flag = if unattended { "true" } else { "false" };
        self.config.diagnostics.warn(
            "api",
            verification_readiness::NOT_READY,
            &[
                ("project", contract.project_id.as_str()),
                ("unattended", unattended_flag),
                ("detail", detail.as_str()),
            ],
        );
        if !unattended {
            return Ok(());
        }
        Err(RpcError::InvalidParamsDetail(format!(
            "verification commands are not ready for an unattended run: {detail}. \
             Fix them, or start the task attended. See docs/verification-profiles.md#unattended-readiness"
        )))
    }

    /// Admits a task a write just made: a cloud task through the journaled admit its guard permits, any
    /// other through the plain admit. The caller ran the cloud guard before the write (DPES-882).
    pub(super) fn admit_written(
        &self,
        task_id: &str,
        target: Option<ExecutionTarget>,
    ) -> Result<(), StoreError> {
        let admitted = if target == Some(ExecutionTarget::Cloud) {
            self.store
                .admit_cloud_task(task_id, orchestrator_core::execution_guard::GUARD_ADMITTED)
        } else {
            self.store.transition(task_id, TaskEvent::Admit)
        };
        admitted.map(|_| ())
    }

    /// Creates and admits a contract `checked_contract` built, then wakes the executor.
    fn admit_contract(&self, checked: &CheckedTask) -> Result<Value, RpcError> {
        let id = &checked.contract.id;
        self.store
            .create(&checked.contract, &checked.assignment)
            .map_err(map_store_error)?;
        self.admit_written(id, checked.contract.execution_target)
            .map_err(map_store_error)?;
        self.wake_executor();
        let record = self.store.get(id).map_err(map_store_error)?;
        self.task_json(&record)
    }

    /// Queues a new attempt for a `Failed` or `VerificationFailed` task. The
    /// failed attempt stays on record; the executor appends the next attempt
    /// when it launches the task. The contract bounds how many attempts a task
    /// may have: `max_retries` for a failed run, `max_repairs` after failed
    /// verification. Exhausting the bound is a `Conflict`.
    fn retry_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: RetryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.retry",
            &key,
            &request,
            || self.retry_task_inner(&request.task_id),
        )
    }

    /// The retry write, shared with action execution. The caller holds the idempotency gate.
    pub(super) fn retry_task_inner(&self, task_id: &str) -> Result<Value, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        // A removed project takes no new work, as `tasks.submit` refuses.
        if self
            .store
            .project_is_archived(&task.contract.project_id)
            .map_err(map_store_error)?
        {
            return Err(RpcError::Conflict);
        }
        let bound = match task.state {
            TaskState::Failed => task.contract.max_retries,
            TaskState::VerificationFailed => task.contract.max_repairs,
            _ => return Err(RpcError::Conflict),
        };
        let attempts = self
            .store
            .retry_budget_attempts(task_id)
            .map_err(map_store_error)?;
        if attempts > bound {
            return Err(RpcError::Conflict);
        }
        // A cloud retry is queued again, so it needs the grant and a queue slot first. A refusal here
        // leaves the task and its attempts as they were (DPES-882).
        if task.contract.execution_target == Some(ExecutionTarget::Cloud) {
            self.cloud_grant(&task.contract.project_id, task.contract.kind)?;
            self.cloud_queue_room(1)?;
            self.store
                .retry_cloud_task(task_id, orchestrator_core::execution_guard::GUARD_ADMITTED)
                .map_err(map_store_error)?;
        } else {
            self.store
                .transition(task_id, TaskEvent::RetryRequested)
                .map_err(map_store_error)?;
        }
        self.wake_executor();
        let record = self.store.get(task_id).map_err(map_store_error)?;
        self.task_json(&record)
    }

    /// `tasks.force_start` (user-only): the user's word that a queued task starts now, past the
    /// worker caps, the load gate and the admission check. The restart gate, dependencies,
    /// open questions, project registration and worktree ownership still hold it back. A task
    /// that is not queued, or that a pass would not start even when forced, is `Conflict`; an
    /// unknown one is `NotFound`. The task leaves `Queued` when the executor launches it.
    fn force_start_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskKeyParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.force_start",
            &key,
            &request,
            || {
                let task = self.store.get(&request.task_id).map_err(map_store_error)?;
                if task.contract.execution_target != Some(ExecutionTarget::Local) {
                    return Err(RpcError::Conflict);
                }
                let executor = self.executor.as_ref().ok_or(RpcError::Conflict)?;
                // Read without the work-pause gate: a provisioning launch holds it for minutes. The pass still
                // enforces the hold under the gate before any launch starts.
                let held = executor
                    .reported_dispatch_hold()
                    .map_err(map_store_error)?
                    .is_some();
                if held
                    || task.state != TaskState::Queued
                    || executor.dispatch_state().1
                    || !self.can_start_forced(&request.task_id)?
                {
                    return Err(RpcError::Conflict);
                }
                executor.force_start(&request.task_id);
                Ok(json!({"task_id": request.task_id, "forced": true}))
            },
        )
    }

    /// Reports each known agent family: whether its executable is installed
    /// and what it supports, plus whether the daemon can launch it. Results
    /// carry no executable paths.
    fn agent_capabilities(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| RpcError::Internal)?;
        let mut codex = CodexAdapter::new();
        if let Some(program) = &self.config.codex_program {
            codex = codex.with_program(program);
        }
        let mut claude = ClaudeCodeAdapter::new();
        if let Some(program) = &self.config.claude_program {
            claude = claude.with_program(program);
        }
        // Probes can run real agent binaries (Copilot's version probe), so they
        // run together and each is bounded. Dropping an unfinished probe drops
        // its `ChildSupervisor`, which SIGKILLs the child's process group by
        // PID (Job Object termination on Windows), so a wedged binary neither
        // blocks the reply nor outlives it.
        let mut copilot = CopilotAdapter::new();
        if let Some(program) = &self.config.copilot_program {
            copilot = copilot.with_program(program);
        }
        let copilot_executable = copilot
            .locate()
            .and_then(|path| Executable::read(&path).ok());
        let cached_copilot = copilot_executable.as_ref().and_then(|executable| {
            self.copilot_detected
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .filter(|(cached, _)| cached == executable)
                .map(|(_, caps)| caps.clone())
        });
        let limit = self.config.probe_timeout;
        let omp = self.config.resolved_omp();
        let (codex, claude, copilot, codex_chat, claude_chat, copilot_chat, omp_chat, omp_probe) =
            runtime.block_on(async {
                tokio::join!(
                    probe(limit, codex.detect()),
                    probe(limit, claude.detect()),
                    async {
                        if let Some(caps) = cached_copilot {
                            Ok(caps)
                        } else {
                            probe(limit, copilot.detect()).await
                        }
                    },
                    conversation_agent::check_chat_provider(&self.config, "codex"),
                    conversation_agent::check_chat_provider(&self.config, "claude-code"),
                    conversation_agent::check_chat_provider(&self.config, COPILOT_AGENT),
                    conversation_agent::check_chat_provider(&self.config, OMP_AGENT),
                    probe_omp(&self.omp_probe, omp.as_ref(), &self.config.data_dir, limit),
                )
            });
        if let (Some(executable), Ok(caps)) = (copilot_executable, &copilot) {
            *self
                .copilot_detected
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = Some((executable, caps.clone()));
        }
        let sign_in = self.config.copilot_sign_in.snapshot();
        Ok(json!([
            with_chat_compatibility(agent_entry("codex", true, codex), "codex", codex_chat),
            with_chat_compatibility(
                agent_entry("claude-code", true, claude),
                "claude-code",
                claude_chat,
            ),
            with_chat_compatibility(
                copilot_entry(copilot, &sign_in),
                COPILOT_AGENT,
                copilot_chat
            ),
            omp_entry(
                omp.as_ref().map(|resolved| resolved.source),
                omp_probe,
                omp_chat,
            ),
        ]))
    }

    /// Runs the one explicit Copilot sign-in check. The check spends one call on
    /// `claude-haiku-4.5`, and its answer is kept for the session unless `force`
    /// asks for a new call. A check whose executable is missing spends nothing.
    fn check_copilot_sign_in(&self, params: Value) -> Result<Value, RpcError> {
        let force = match params {
            Value::Null => false,
            params => {
                serde_json::from_value::<CopilotSignInParams>(params)
                    .map_err(|_| RpcError::InvalidParams)?
                    .force
            }
        };
        // Starts the check on a background thread and returns at once. The
        // thread is not tied to this request, so a client that disconnects or
        // times out cancels nothing. The answer is read with `agents.capabilities`.
        let mut probe = CopilotAdapter::new();
        if let Some(program) = &self.config.copilot_program {
            probe = probe.with_program(program);
        }
        let record = if probe.locate().is_none() {
            // A missing executable is known now, so nothing is started for it.
            SignInRecord::refused("the copilot executable was not found".to_owned())
        } else {
            let program = self.config.copilot_program.clone();
            let runs = self.config.data_dir.join(COPILOT_RUNS_DIR);
            let credit_cap = self.config.copilot_credit_cap;
            self.config.copilot_sign_in.start(force, move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        return SignInRecord::failed(format!(
                            "could not start a runtime for the check: {error}"
                        ));
                    }
                };
                let mut copilot = CopilotAdapter::new();
                if let Some(program) = program {
                    copilot = copilot.with_program(program);
                }
                runtime.block_on(copilot.sign_in_check(&runs, COPILOT_SIGN_IN_TIMEOUT, credit_cap))
            })
        };
        serde_json::to_value(record).map_err(|_| RpcError::Internal)
    }

    /// DPES-1234: Query OMP `get_login_providers` over RPC (optionally filtered to one `provider`).
    fn check_omp_sign_in(&self, params: Value) -> Result<Value, RpcError> {
        let requested_provider = params
            .as_object()
            .and_then(|o| o.get("provider"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let program = self
            .config
            .omp_program
            .clone()
            .or_else(|| orchestrator_agents::omp::locate_omp().map(|r| r.program))
            .ok_or(RpcError::Internal)?;
        let cwd = self.config.data_dir.clone();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| RpcError::Internal)?;
        let data = runtime
            .block_on(async move {
                tokio::time::timeout(
                    OMP_PROVIDERS_TIMEOUT,
                    crate::executor::omp_login_providers(program, cwd),
                )
                .await
            })
            .map_err(|_| RpcError::Internal)?
            .map_err(|_| RpcError::Internal)?;
        let mut providers = data
            .as_ref()
            .and_then(orchestrator_agents::omp::parse_login_providers)
            .unwrap_or_default();
        let signed_in = crate::executor::omp_signed_in_ids(&providers);
        let wanted = requested_provider.as_deref();
        if let Some(wanted) = wanted {
            providers.retain(|p| p.id == wanted);
        }
        let logins: Vec<LoginResponse> = lock_omp_logins(&self.omp_logins)
            .iter()
            .filter(|(provider, _)| wanted.is_none_or(|wanted| wanted == provider.as_str()))
            .filter_map(|(_, slot)| slot.clone())
            .collect();
        // Dropping the catalog makes the next read start over, and an OMP read can outlast the picker's
        // retries, so only sign-ins that differ from the ones the cached catalog was read with drop it.
        let unchanged = self
            .config
            .omp_signed_in
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            == Some(&signed_in);
        if !unchanged {
            self.catalog_cache.forget(OMP_AGENT);
        }
        serde_json::to_value(orchestrator_agents::omp::CheckSignInResponse { providers, logins })
            .map_err(|_| RpcError::Internal)
    }

    /// DPES-1234: Starts an OMP RPC `login` for a provider and answers with its first step. The
    /// browser step can outlast this request, so the flow runs on its own thread (`run_omp_login`).
    /// OMP stores the credentials in its own agent.db.
    fn omp_login(&self, params: Value) -> Result<Value, RpcError> {
        let provider = params
            .as_object()
            .and_then(|o| o.get("provider"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or(RpcError::InvalidParams)?
            .to_owned();
        let Some(program) = self
            .config
            .omp_program
            .clone()
            .or_else(|| orchestrator_agents::omp::locate_omp().map(|r| r.program))
        else {
            let detail = "OMP is not installed, so the sign-in cannot start.";
            return omp_login_answer(login_failure(&provider, detail));
        };
        let (answer, first) = mpsc::channel();
        {
            let mut logins = lock_omp_logins(&self.omp_logins);
            match logins.get(&provider).cloned() {
                Some(Some(pending)) if pending.state == LoginFlowState::Pending => {
                    return omp_login_answer(pending);
                }
                Some(None) => {
                    return omp_login_answer(LoginResponse {
                        provider: provider.clone(),
                        state: LoginFlowState::Pending,
                        verification_url: None,
                        user_code: None,
                        detail: Some("OMP is already starting this sign-in.".to_owned()),
                    });
                }
                _ => {
                    logins.insert(provider.clone(), None);
                }
            }
        }
        let logins = Arc::clone(&self.omp_logins);
        let catalog = Arc::clone(&self.catalog_cache);
        let cwd = self.config.data_dir.clone();
        let worker_provider = provider.clone();
        let spawned = std::thread::Builder::new()
            .name("omp-login".to_owned())
            .spawn(move || {
                let flow = catch_unwind(AssertUnwindSafe(|| {
                    run_omp_login(program, cwd, &worker_provider, &logins, &catalog, &answer)
                }));
                if flow.is_err() {
                    lock_omp_logins(&logins).remove(&worker_provider);
                }
            });
        if let Err(error) = spawned {
            lock_omp_logins(&self.omp_logins).remove(&provider);
            let detail = format!("could not start the sign-in: {error}");
            return omp_login_answer(login_failure(&provider, detail));
        }
        let response = match first.recv_timeout(OMP_LOGIN_START_TIMEOUT) {
            Ok(response) => response,
            Err(RecvTimeoutError::Timeout) => {
                login_failure(&provider, "OMP did not open the sign-in in time.")
            }
            Err(RecvTimeoutError::Disconnected) => {
                login_failure(&provider, "The sign-in stopped before OMP answered.")
            }
        };
        omp_login_answer(response)
    }

    /// Refuses an objective the operating system could not pass to the agent CLI. The refusal
    /// names the fix; the diagnostics log keeps the program's own error for the operator.
    fn check_agent_command_line(&self, contract: &TaskContract) -> Result<(), RpcError> {
        let workflow_agent = (self.config.locate_workflow_agent)();
        let status_dir = placeholder_status_dir(&self.config);
        let external = crate::executor::external_mcp_for_task_launch(
            &self.store,
            contract.permission,
            &contract.project_id,
        )
        .map_err(map_store_error)?;
        let Some((program, args)) = agent_command(
            &self.config,
            &contract.agent,
            &contract.objective,
            contract.model_selection.as_ref(),
            contract.permission,
            workflow_agent.as_ref(),
            submit_channel(&status_dir, ChannelSupport::ALL),
            &CliGuardProjection::default(),
            orchestrator_agents::task_session::TaskFlags {
                owns_pull_request: crate::executor::worker_environment::owns_pull_request_for(
                    &self.store,
                    contract,
                    &contract.agent,
                ),
                babysit: false,
            },
            &external,
        ) else {
            return Ok(());
        };
        orchestrator_runtime::check_command_line(&program, &args).map_err(|error| {
            self.config.diagnostics.warn(
                "api",
                "task_submit_command_line_too_long",
                &[("agent", &contract.agent), ("error", &error.to_string())],
            );
            RpcError::InvalidParamsDetail(COMMAND_LINE_TOO_LONG.to_owned())
        })
    }

    fn validate_scheduler(&self, candidate: &TaskContract) -> Result<(), RpcError> {
        // Reads only the closure: a stored task cannot depend on a new candidate, so no cycle reaches it.
        let mut closure = Vec::new();
        let mut seen = HashSet::new();
        let mut pending = candidate.dependencies.clone();
        while let Some(id) = pending.pop() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let task = match self.store.get(&id) {
                Ok(task) => task,
                Err(StoreError::NotFound(_) | StoreError::InvalidTaskId(_)) => continue,
                Err(error) => return Err(map_store_error(error)),
            };
            pending.extend(task.contract.dependencies.iter().cloned());
            let workspace = self
                .store
                .latest_workspace_for_task(&id)
                .map_err(map_store_error)?;
            closure.push((task, workspace));
        }
        let snapshots: Vec<_> = closure
            .iter()
            .map(|(task, workspace)| TaskSnapshot {
                contract: &task.contract,
                state: task.state,
                workspace: workspace.as_ref(),
            })
            .chain(std::iter::once(TaskSnapshot {
                contract: candidate,
                state: TaskState::Created,
                workspace: None,
            }))
            .collect();
        Scheduler::new(
            SchedulerSnapshot {
                tasks: &snapshots,
                last_started_project: None,
            },
            SchedulerLimits::default(),
        )
        .map_err(|_| RpcError::Conflict)?;
        Ok(())
    }

    fn list_tasks(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        // Archived tasks are left out, as archived projects are left out of `projects.list`.
        let archived = self.store.archived_task_ids().map_err(map_store_error)?;
        let tasks: Vec<_> = self
            .store
            .list_newest_first()
            .map_err(map_store_error)?
            .into_iter()
            .filter(|task| !archived.contains(&task.contract.id))
            .collect();
        self.slimming.note(&self.config.diagnostics, tasks.len());
        let task_ids: Vec<String> = tasks.iter().map(|task| task.contract.id.clone()).collect();
        let correlation_ids = self
            .store
            .correlation_ids_by_attempt(&task_ids)
            .map_err(map_store_error)?;
        let placement_waits = self.store.placement_waits().map_err(map_store_error)?;
        let rows = tasks
            .iter()
            .map(|task| {
                let mut row = self.task_json_with(task, &correlation_ids, &placement_waits)?;
                if let Some(stall) = self.stalls.get(&task.contract.id) {
                    row["stalled"] = serde_json::to_value(stall).map_err(|_| RpcError::Internal)?;
                }
                Ok(row)
            })
            .collect::<Result<Vec<Value>, RpcError>>()?;
        Ok(Value::Array(rows))
    }

    /// A task as the desktop reads it: the stored record with its permission and notices, and the
    /// words the user asked with when the user started it (DPES-1220).
    fn task_json(&self, record: &orchestrator_store::TaskRecord) -> Result<Value, RpcError> {
        let correlation_ids = self
            .store
            .correlation_ids_by_attempt(std::slice::from_ref(&record.contract.id))
            .map_err(map_store_error)?;
        let placement_waits = self.store.placement_waits().map_err(map_store_error)?;
        self.task_json_with(record, &correlation_ids, &placement_waits)
    }

    /// As [`Self::task_json`], with the correlation ids and placement waits already read, so a list reads them once.
    fn task_json_with(
        &self,
        record: &orchestrator_store::TaskRecord,
        correlation_ids: &HashMap<String, HashMap<String, String>>,
        placement_waits: &std::collections::BTreeMap<String, String>,
    ) -> Result<Value, RpcError> {
        let mut value = crate::task_view::task_view(record).map_err(|_| RpcError::Internal)?;
        let request = self
            .store
            .task_origin(&record.contract.id)
            .map_err(map_store_error)?
            .and_then(|origin| origin.request_text);
        value["request_text"] = json!(request);
        value["waiting_on"] = self.waiting_on(record)?;
        let placement = self
            .store
            .cloud_placement(&record.contract.id)
            .map_err(map_store_error)?;
        let targets_cloud =
            placement.is_some() || record.contract.execution_target == Some(ExecutionTarget::Cloud);
        value["cloud_run"] = if targets_cloud {
            json!(self
                .store
                .task_cloud_run(&record.contract.id)
                .map_err(map_store_error)?)
        } else {
            Value::Null
        };
        value["placement"] = json!(placement.as_ref().map(|_| "cloud"));
        value["placement_reason"] = placement
            .as_ref()
            .and_then(|placed| serde_json::from_str::<Value>(&placed.reason_json).ok())
            .unwrap_or(Value::Null);
        value["placement_target"] = placement
            .as_ref()
            .and_then(|placed| {
                orchestrator_store::CloudPlacement::consent(
                    Some(&placed.reason_json),
                    record.contract.cloud_overflow.as_ref(),
                )
            })
            .map_or(Value::Null, |consent| json!(consent));
        let delivery = self
            .store
            .delivery_record(&record.contract.id)
            .map_err(map_store_error)?;
        value["delivery_check"] = match delivery {
            Some(delivery) => json!({
                "state": delivery.check.as_str(),
                "branch": delivery.branch,
                "pushed_sha": delivery.pushed_sha,
            }),
            None => Value::Null,
        };
        value["placement_wait"] = json!(placement_waits.get(&record.contract.id));
        let workstream_bytes = self
            .store
            .workstream_bytes_by_attempt(&record.contract.id)
            .map_err(map_store_error)?;
        for attempt in value["attempts"].as_array_mut().into_iter().flatten() {
            let measured = attempt["id"]
                .as_str()
                .and_then(|id| workstream_bytes.get(id));
            attempt["workstream_context_bytes"] = json!(measured);
        }
        let by_attempt = correlation_ids.get(&record.contract.id);
        for attempt in value["attempts"].as_array_mut().into_iter().flatten() {
            let correlation = attempt["id"]
                .as_str()
                .and_then(|id| by_attempt.and_then(|attempts| attempts.get(id)));
            attempt["correlation_id"] = json!(correlation);
        }
        Ok(value)
    }

    /// What a waiting task waits for, as the desktop names it (DPES-1108): the pull request its worker
    /// opened, with its number once MCAO has adopted it. Null for every other task, and for a waiting
    /// task whose last wait is a question or a blocker, which the wait reason already names.
    fn waiting_on(&self, record: &orchestrator_store::TaskRecord) -> Result<Value, RpcError> {
        let last_wait = record.events.iter().rev().find(|event| {
            matches!(
                event,
                AuditEvent::WorkerNeedsDecision
                    | AuditEvent::WorkerBlocked
                    | AuditEvent::WorkerAwaitingPullRequest
                    | AuditEvent::FollowUpQueued
                    | AuditEvent::ExecutionParked
            )
        });
        if record.state != TaskState::Waiting
            || last_wait != Some(&AuditEvent::WorkerAwaitingPullRequest)
        {
            return Ok(Value::Null);
        }
        let number = self
            .store
            .pull_request(&record.contract.id)
            .map_err(map_store_error)?
            .filter(|row| row.adopted && row.state == orchestrator_core::landing::PrState::Open)
            .map(|row| row.number);
        Ok(json!({"kind": "pull_request", "number": number}))
    }

    fn get_task(&self, params: Value) -> Result<Value, RpcError> {
        let params: TaskIdParams = parse_params(params)?;
        let record = self.store.get(&params.task_id).map_err(map_store_error)?;
        self.task_json(&record)
    }

    fn recent_task_events(&self, params: Value) -> Result<Value, RpcError> {
        let params: TaskIdParams = parse_params(params)?;
        let events = self
            .store
            .recent_task_events(&params.task_id, RECENT_TASK_EVENT_LIMIT)
            .map_err(map_store_error)?;
        serde_json::to_value(events).map_err(|_| RpcError::Internal)
    }
}

/// Sign-ins by provider. `None` while OMP starts the flow, so a second request cannot start
/// a second OMP on the same OAuth callback. `Some(Pending)` is the browser step the user must
/// finish. `Some(Failed)` is a browser step that failed; a success leaves no entry.
type OmpLogins = Arc<Mutex<HashMap<String, Option<LoginResponse>>>>;

/// How long `agents.login` waits for OMP to open a sign-in page, or to finish without one.
const OMP_LOGIN_START_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a browser sign-in may wait for the user before its OMP child is stopped.
const OMP_LOGIN_FLOW_TIMEOUT: Duration = Duration::from_secs(600);
/// How long `agents.check_sign_in` waits for OMP to list its login providers.
const OMP_PROVIDERS_TIMEOUT: Duration = Duration::from_secs(20);

fn lock_omp_logins(logins: &OmpLogins) -> MutexGuard<'_, HashMap<String, Option<LoginResponse>>> {
    logins.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a sign-in still needs the daemon: one is starting, or one waits on the browser. A
/// failure that is only listed must not keep the daemon up.
fn omp_logins_in_flight(logins: &OmpLogins) -> bool {
    lock_omp_logins(logins).values().any(|slot| {
        slot.as_ref()
            .is_none_or(|login| login.state == LoginFlowState::Pending)
    })
}

/// Ends a browser sign-in. A failure stays listed until the provider's next `agents.login`.
fn settle_login(logins: &OmpLogins, provider: &str, outcome: LoginResponse) {
    let mut logins = lock_omp_logins(logins);
    if outcome.state == LoginFlowState::Failed {
        logins.insert(provider.to_owned(), Some(outcome));
    } else {
        logins.remove(provider);
    }
}

fn omp_login_answer(response: LoginResponse) -> Result<Value, RpcError> {
    serde_json::to_value(response).map_err(|_| RpcError::Internal)
}

/// A sign-in that failed. `detail` is the sentence the user sees.
fn login_failure(provider: &str, detail: impl Into<String>) -> LoginResponse {
    LoginResponse {
        provider: provider.to_owned(),
        state: LoginFlowState::Failed,
        verification_url: None,
        user_code: None,
        detail: Some(detail.into()),
    }
}

/// The answer for a sign-in that OMP finished without a browser step.
fn login_finished(provider: &str, response: OmpRpcResponse) -> LoginResponse {
    let (state, detail) = if response.success {
        (LoginFlowState::Authenticated, None)
    } else {
        let detail = response
            .error
            .unwrap_or_else(|| "OMP reported that the sign-in failed.".to_owned());
        (LoginFlowState::Failed, Some(detail))
    };
    LoginResponse {
        provider: provider.to_owned(),
        state,
        verification_url: None,
        user_code: None,
        detail,
    }
}

/// Frees the provider's slot, then answers. Freeing first means a request sent on the answer starts
/// a new flow instead of meeting this one.
fn answer_login(
    logins: &OmpLogins,
    provider: &str,
    answer: &mpsc::Sender<LoginResponse>,
    response: LoginResponse,
) {
    lock_omp_logins(logins).remove(provider);
    let _ = answer.send(response);
}

/// Starts OMP for one sign-in and asks it for the first step. The error is what the user sees.
async fn start_omp_login(
    program: PathBuf,
    cwd: PathBuf,
    provider: &str,
) -> Result<(OmpHandle, String, LoginProgress), String> {
    let adapter = orchestrator_agents::OmpAdapter::with_program(program.clone());
    let launch = orchestrator_agents::AgentLaunchRequest {
        program,
        args: vec!["--approval-mode".to_owned(), "always-ask".to_owned()],
        working_dir: cwd,
        git_guard: orchestrator_runtime::GitGuard::None,
    };
    let mut handle = adapter
        .spawn_omp(launch, orchestrator_agents::OmpMode::RpcUi)
        .await
        .map_err(|error| format!("OMP could not start the sign-in: {error}"))?;
    let (id, progress) = handle
        .start_login(provider)
        .await
        .map_err(|error| format!("OMP could not start the sign-in: {error}"))?;
    Ok((handle, id, progress))
}

/// One sign-in, on the thread `omp_login` starts. It answers the request with the first step; for a
/// browser step it keeps the OMP child running until the user finishes or the flow times out.
fn run_omp_login(
    program: PathBuf,
    cwd: PathBuf,
    provider: &str,
    logins: &OmpLogins,
    catalog: &models::CatalogCache,
    answer: &mpsc::Sender<LoginResponse>,
) {
    use orchestrator_agents::AgentHandle;
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            let detail = format!("could not start the sign-in: {error}");
            return answer_login(logins, provider, answer, login_failure(provider, detail));
        }
    };
    runtime.block_on(async {
        let started = tokio::time::timeout(
            OMP_LOGIN_START_TIMEOUT,
            start_omp_login(program, cwd, provider),
        )
        .await;
        let (mut handle, id, progress) = match started {
            Ok(Ok(started)) => started,
            Ok(Err(detail)) => {
                return answer_login(logins, provider, answer, login_failure(provider, detail));
            }
            Err(_) => {
                let detail = "OMP did not open the sign-in in time.";
                return answer_login(logins, provider, answer, login_failure(provider, detail));
            }
        };
        match progress {
            LoginProgress::Done(response) => {
                catalog.forget(OMP_AGENT);
                answer_login(logins, provider, answer, login_finished(provider, response));
                let _ = handle.cancel().await;
                let _ = handle.wait().await;
            }
            LoginProgress::Open { url, instructions } => {
                let pending = LoginResponse {
                    provider: provider.to_owned(),
                    state: LoginFlowState::Pending,
                    verification_url: Some(url),
                    user_code: None,
                    detail: instructions,
                };
                lock_omp_logins(logins).insert(provider.to_owned(), Some(pending.clone()));
                let _ = answer.send(pending);
                // The browser step finishes after this answer, so the child must outlive it.
                let waited =
                    tokio::time::timeout(OMP_LOGIN_FLOW_TIMEOUT, handle.wait_for_response(&id))
                        .await;
                let outcome = match waited {
                    Ok(Ok(response)) => login_finished(provider, response),
                    Ok(Err(error)) => login_failure(provider, error.to_string()),
                    Err(_) => {
                        login_failure(provider, "The sign-in was not finished within 10 minutes.")
                    }
                };
                catalog.forget(OMP_AGENT);
                settle_login(logins, provider, outcome);
                let _ = handle.cancel().await;
                let _ = handle.wait().await;
            }
        }
    });
}

/// The daemon launches only canonical identifiers. Case-insensitive display
/// names are accepted at the boundary and persisted as the launcher's ID.
fn canonical_agent_id(agent: &str) -> Option<&'static str> {
    match agent.trim().to_ascii_lowercase().as_str() {
        "omp" => Some("omp"),
        "codex" => Some("codex"),
        "claude-code" | "claude code" => Some("claude-code"),
        "github-copilot" | "github copilot" => Some("github-copilot"),
        "deepagents" => Some("deepagents"),
        "pi" => Some("pi"),
        _ => None,
    }
}

/// The launcher ID a task names. An unknown name is refused with the task agents, the choices a
/// task can actually take (DPES-1128).
fn task_agent_id(agent: &str) -> Result<&'static str, RpcError> {
    canonical_agent_id(agent).ok_or_else(|| {
        RpcError::InvalidParamsDetail(format!(
            "the agent is not one this daemon runs for a task; choose one of {}",
            orchestrator_agents::permission::TASK_AGENTS.join(", ")
        ))
    })
}

/// The states of open work, which `task.cancel_open` cancels. A failed task runs nothing until a retry, so
/// it is not open.
const OPEN_STATES: [TaskState; 5] = [
    TaskState::Created,
    TaskState::Queued,
    TaskState::Running,
    TaskState::Waiting,
    TaskState::Verifying,
];

/// The method a `task.cancel_open` batch is stored under (see `idempotency::stored_batch`).
const CANCEL_BATCH_METHOD: &str = "tasks.cancel_open.batch";

/// What `cancel_task_record_if_state` did with a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CancelOutcome {
    Cancelled,
    /// The task is no longer in a state the caller allowed: it moved on since the caller listed it.
    StateChanged,
}

/// The agent a task's worker resumes as: the adapter of its last session, or the task's own agent before any
/// session ran.
fn resume_agent_of(task: &orchestrator_store::TaskRecord) -> &str {
    task.sessions
        .last()
        .map_or(task.contract.agent.as_str(), |session| {
            session.adapter.as_str()
        })
}

/// Whether `state` is the one a `task.cancel_open` names by its wire name.
fn named_state(state: TaskState, name: &str) -> bool {
    match name {
        "created" => state == TaskState::Created,
        "queued" => state == TaskState::Queued,
        "running" => state == TaskState::Running,
        "waiting" => state == TaskState::Waiting,
        "verifying" => state == TaskState::Verifying,
        _ => false,
    }
}

impl DaemonApi {
    /// Archives finished tasks, all or none. An unknown id is `NotFound`; a task that is not
    /// finished is `Conflict`, and nothing is written. Replies with the ids this call archived.
    fn archive_tasks(&self, params: Value) -> Result<Value, RpcError> {
        let request: ArchiveParams = parse_params(params)?;
        if request.task_ids.is_empty() {
            return Err(RpcError::InvalidParams);
        }
        let key = request.idempotency_key.clone();
        // Only the tasks this call archived. A replayed reply archives nothing again.
        let mut archived_now = Vec::new();
        let reply = idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.archive",
            &key,
            &request,
            || {
                let archived = self.archive_tasks_locked(&request.task_ids)?;
                archived_now.clone_from(&archived);
                Ok(json!({"archived": archived}))
            },
        )?;
        self.release_task_slots(&archived_now);
        Ok(reply)
    }

    /// `tasks.discard` (DPES-1108 phase 5, user-only): the user's word that a finished task's
    /// committed work is not wanted. It only records that word, which lets the task be archived
    /// and its slot returned; the task's branch stays in the repository. A task that is not
    /// finished is `Conflict`, an unknown one `NotFound`. Replies with whether this call
    /// recorded it.
    fn discard_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskKeyParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.discard",
            &key,
            &request,
            || {
                let discarded = self.discard_task_locked(&request.task_id)?;
                Ok(json!({"task_id": request.task_id, "discarded": discarded}))
            },
        )
    }

    /// Records the user's word that a finished task's work is not wanted, without the gate.
    pub(super) fn discard_task_locked(&self, task_id: &str) -> Result<bool, RpcError> {
        self.store
            .discard_task_candidate(task_id)
            .map_err(|error| match ArchiveError::of(&error) {
                Some(_) => RpcError::Conflict,
                None => map_store_error(error),
            })
    }

    /// `tasks.message` (DPES-1106, user-only): the user's own words to a task. They queue as
    /// the user's, not the orchestrator's, and a waiting task is resumed with them. Queued and
    /// running tasks keep them for their next run. `delivery: steer` steers a running task
    /// instead (`tasks.steer`'s path). An unknown task is `NotFound`. A finished
    /// task is `Conflict` unless its saved conversation can follow it to a new slot. So is a
    /// task with an open question, a full queue of the user's messages, or a state that cannot
    /// take a message. Text the reply rules refuse is `InvalidParams`.
    fn message_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskMessageParams = parse_params(params)?;
        let delivery = request.delivery.unwrap_or(TaskMessageDelivery::Queue);
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.message",
            &key,
            &request,
            || {
                let task = self.store.get(&request.task_id).map_err(map_store_error)?;
                let pictures = match request.images.as_deref() {
                    Some(images) => {
                        let run_agent = picture_agent(&self.store, &task)?;
                        Some(task_pictures(&task, delivery, &run_agent, images)?)
                    }
                    None => None,
                };
                if delivery == TaskMessageDelivery::Steer {
                    return self.steer_running_task(
                        &task,
                        &request.idempotency_key,
                        &request.text,
                        MessageAuthor::User,
                    );
                }
                let finished = matches!(
                    task.state,
                    TaskState::Succeeded
                        | TaskState::Failed
                        | TaskState::VerificationFailed
                        | TaskState::Cancelled
                );
                let mut slot_returned = false;
                if finished {
                    // Refused here, not at the resume: a resume that cannot run fails the task. The
                    // resume runs the agent its saved session ran as, which may be a role's backup.
                    let continuable = self
                        .store
                        .continuable_session(&request.task_id)
                        .map_err(map_store_error)?;
                    let run_agent = continuable
                        .as_ref()
                        .map_or(task.contract.agent.as_str(), |(_, agent)| agent.as_str());
                    if orchestrator_agents::resume_refusal(run_agent, task.contract.permission)
                        .is_some()
                    {
                        return Err(RpcError::Conflict);
                    }
                    slot_returned = self.slot_returned(&request.task_id)?;
                    if slot_returned {
                        let session = continuable;
                        let workspace = self
                            .store
                            .list_workspaces()
                            .map_err(map_store_error)?
                            .into_iter()
                            .rev()
                            .find(|workspace| workspace.task_id == request.task_id);
                        // A saved conversation that cannot follow the task to a new slot is
                        // refused now, so the finished task stays as it is.
                        let followable = match (session, workspace) {
                            (Some((session, agent)), Some(workspace)) => {
                                workspace.is_in_place()
                                    || crate::executor::session_transcript::has_transcript(
                                        &agent,
                                        Path::new(&workspace.path),
                                        &session,
                                    )
                            }
                            _ => false,
                        };
                        if !followable {
                            return Err(RpcError::Conflict);
                        }
                    }
                }
                // A message with pictures may be blank: its pictures are its content.
                let text = match pictures {
                    Some(_) if request.text.trim().is_empty() => "",
                    _ => request.text.as_str(),
                };
                match pictures {
                    Some(pictures) => self.store.queue_message_with_images(
                        &request.task_id,
                        &request.idempotency_key,
                        text,
                        MessageAuthor::User,
                        slot_returned,
                        pictures,
                        orchestrator_agents::omp::IMAGE_TEXT_BUDGET,
                    ),
                    None => self.store.queue_message(
                        &request.task_id,
                        &request.idempotency_key,
                        text,
                        MessageAuthor::User,
                        slot_returned,
                    ),
                }
                .map_err(map_wait_error)?;
                self.wake_resumes();
                Ok(json!({"task_id": request.task_id, "queued": true}))
            },
        )
    }

    fn interrupt_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskKeyParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.interrupt",
            &key,
            &request,
            || self.interrupt_task_inner(&request.task_id),
        )
    }

    /// The interrupt write, shared with action execution. The caller holds the idempotency gate.
    pub(super) fn interrupt_task_inner(&self, task_id: &str) -> Result<Value, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        if task.state != TaskState::Running {
            return Err(RpcError::Conflict);
        }
        let Some(executor) = &self.executor else {
            return Err(RpcError::Conflict);
        };
        executor.interrupt_task(task_id)?;
        Ok(json!({"task_id": task_id, "interrupted": true}))
    }

    fn steer_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: TaskSteerParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.steer",
            &key,
            &request,
            || {
                self.steer_task_inner(
                    &request.task_id,
                    &request.idempotency_key,
                    &request.text,
                    MessageAuthor::User,
                )
            },
        )
    }

    /// The steer write, shared with action execution. The author is who the text is attributed to:
    /// the user for `tasks.steer`, the orchestrator for `task.steer`. The caller holds the gate.
    pub(super) fn steer_task_inner(
        &self,
        task_id: &str,
        key: &str,
        text: &str,
        author: MessageAuthor,
    ) -> Result<Value, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        self.steer_running_task(&task, key, text, author)
    }

    fn steer_running_task(
        &self,
        task: &orchestrator_store::TaskRecord,
        key: &str,
        text: &str,
        author: MessageAuthor,
    ) -> Result<Value, RpcError> {
        if task.state != TaskState::Running {
            return Err(RpcError::Conflict);
        }
        let Some(executor) = &self.executor else {
            return Err(RpcError::Conflict);
        };
        // A steer stops the worker and resumes it, so an agent that cannot resume at its level is refused
        // before anything is written, as `recover` refuses it.
        if orchestrator_agents::resume_refusal(resume_agent_of(task), task.contract.permission)
            .is_some()
        {
            return Err(RpcError::Conflict);
        }
        // The text queues only once the executor can take the steer, so a refused steer leaves none behind.
        if !executor.accepts_turn_command(&task.contract.id) {
            return Err(RpcError::Conflict);
        }
        self.store
            .queue_message(&task.contract.id, key, text, author, false)
            .map_err(map_wait_error)?;
        executor.steer_task(&task.contract.id, text.to_owned())?;
        self.wake_resumes();
        Ok(json!({"task_id": task.contract.id, "steered": true}))
    }

    /// Recovers a live or stalled worker without discarding its worktree or uncommitted
    /// changes (firstmate cutover step 5): rejects agents that cannot resume at their current
    /// permission level before touching process/task state, queues the recovery instruction, and
    /// requests an interrupt through the executor when live (or parks directly when no executor
    /// owns the task in store-only mode).
    fn recover_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: UserMessageParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.recover",
            &key,
            &request,
            || {
                self.recover_task_inner(
                    &request.task_id,
                    &request.idempotency_key,
                    &request.text,
                    MessageAuthor::User,
                )
            },
        )
    }

    /// The recover write, shared with action execution. The author is the user for `tasks.recover`
    /// and the orchestrator for `task.recover`. The caller holds the idempotency gate.
    pub(super) fn recover_task_inner(
        &self,
        task_id: &str,
        key: &str,
        text: &str,
        author: MessageAuthor,
    ) -> Result<Value, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        if task.state != TaskState::Running && task.state != TaskState::Waiting {
            return Err(RpcError::Conflict);
        }
        if orchestrator_agents::resume_refusal(resume_agent_of(&task), task.contract.permission)
            .is_some()
        {
            return Err(RpcError::Conflict);
        }
        let mut parked = false;
        if task.state == TaskState::Running {
            if let Some(executor) = &self.executor {
                // As `steer_running_task`: the text queues only once the executor can take the interrupt.
                if !executor.accepts_turn_command(task_id) {
                    return Err(RpcError::Conflict);
                }
                self.store
                    .queue_message(task_id, key, text, author, false)
                    .map_err(map_wait_error)?;
                executor.interrupt_task(task_id)?;
                self.wake_resumes();
                let workspaces = self
                    .store
                    .workspaces_for_task(task_id)
                    .map_err(map_store_error)?;
                return Ok(json!({
                    "task_id": task_id,
                    "recovered": true,
                    "parked_from_running": false,
                    "interrupt_requested": true,
                    "preserved_workspaces": workspaces.len(),
                }));
            }
            let attempt_id = task
                .attempts
                .iter()
                .rev()
                .find(|a| a.state == AttemptState::Running)
                .or_else(|| task.attempts.last())
                .map(|a| a.id.clone())
                .ok_or(RpcError::Conflict)?;
            let session_id = task
                .sessions
                .iter()
                .rev()
                .find(|s| s.attempt_id == attempt_id)
                .map(|s| s.id.clone())
                .ok_or(RpcError::Conflict)?;
            self.store
                .interrupt_running_to_waiting(task_id, &attempt_id, &session_id, None)
                .map_err(map_store_error)?;
            parked = true;
        }
        self.store
            .queue_message(task_id, key, text, author, false)
            .map_err(map_wait_error)?;
        self.wake_resumes();
        let workspaces = self
            .store
            .workspaces_for_task(task_id)
            .map_err(map_store_error)?;
        Ok(json!({
            "task_id": task_id,
            "recovered": true,
            "parked_from_running": parked,
            "preserved_workspaces": workspaces.len(),
        }))
    }

    /// Archives the finished tasks in one store transaction, without the idempotency gate (the
    /// caller holds it). Returns the ids this call archived.
    pub(super) fn archive_tasks_locked(
        &self,
        task_ids: &[String],
    ) -> Result<Vec<String>, RpcError> {
        for task_id in task_ids {
            if self
                .store
                .report_needs_current_inventory(task_id)
                .map_err(map_store_error)?
            {
                return Err(RpcError::Conflict);
            }
        }
        self.store
            .archive_tasks(task_ids)
            .map_err(|error| match ArchiveError::of(&error) {
                Some(_) => RpcError::Conflict,
                None => map_store_error(error),
            })
    }

    /// Returns the treehouse slots of finished tasks to the pool. Called after the
    /// write, outside the gate, since each return runs treehouse. A failure is logged
    /// and never fails the RPC that finished the task. A task whose committed work is not
    /// landed or discarded keeps its slot (DPES-1108 phase 5): archive refuses such a task
    /// first, so this is the second guard.
    fn release_task_slots(&self, task_ids: &[String]) {
        let Some(executor) = &self.executor else {
            return;
        };
        for task_id in task_ids {
            match self.store.has_unlanded_candidate(task_id) {
                Ok(false) => {}
                Ok(true) => {
                    self.config.diagnostics.warn(
                        "api",
                        "worktree_kept_unlanded",
                        &[("task_id", task_id)],
                    );
                    continue;
                }
                Err(error) => {
                    self.config.diagnostics.error(
                        "api",
                        "unlanded_check_failed",
                        &[("task_id", task_id), ("error", &error.to_string())],
                    );
                    continue;
                }
            }
            match self.store.workspaces_for_task(task_id) {
                Ok(workspaces) => executor.release_workspaces(&workspaces),
                Err(error) => self.config.diagnostics.error(
                    "api",
                    "workspaces_unread_for_release",
                    &[("task_id", task_id), ("error", &error.to_string())],
                ),
            }
        }
    }

    fn cancel_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: CancelParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "tasks.cancel",
            &key,
            &request,
            || self.cancel_task_inner(&request.task_id),
        )
    }

    /// The cancel write, shared with action execution. The caller holds the idempotency gate.
    /// A running task only has its cancellation requested; the owner confirms later. A
    /// verifying task is cancelled at once, and its verification run is interrupted. A waiting
    /// task is cancelled at once; its worktree stays as any cancelled task's does.
    /// A running cloud task is refused unless overflow placed it: a placed run is cancelled here (DPES-1296), and any
    /// other cloud run is cancelled with `cloud.cancel` (DPES-882).
    pub(super) fn cancel_task_inner(&self, task_id: &str) -> Result<Value, RpcError> {
        self.cancel_task_record(task_id)?;
        let record = self.store.get(task_id).map_err(map_store_error)?;
        self.task_json(&record)
    }

    /// The bulk cancel `task.cancel_open` runs, shared with action execution. The caller holds the idempotency
    /// gate. It cancels the open tasks the filters keep, in task-id order. The set is stored under `key` before
    /// the first cancel, so a run resumed after a crash cancels that set and no task submitted since. A task
    /// that cannot be cancelled now (it finished or moved on, or a cloud run needs `cloud.cancel`) is skipped
    /// and logged, so one refusal does not stop the rest. Replies with the counts.
    pub(super) fn cancel_open_tasks_inner(
        &self,
        project_id: Option<&str>,
        workstream_id: Option<&str>,
        states: Option<&[String]>,
        key: &str,
    ) -> Result<String, RpcError> {
        let open: Vec<TaskState> = OPEN_STATES
            .into_iter()
            .filter(|state| {
                states.is_none_or(|names| names.iter().any(|name| named_state(*state, name)))
            })
            .collect();
        let params = json!({
            "project_id": project_id,
            "workstream_id": workstream_id,
            "states": states,
        });
        let batch = idempotency::stored_batch(
            &self.store,
            CANCEL_BATCH_METHOD,
            &idempotency::stable_id("cancel-batch", key),
            &params,
            || {
                let archived = self.store.archived_task_ids().map_err(map_store_error)?;
                let in_workstream = match workstream_id {
                    Some(workstream_id) => Some(
                        self.store
                            .list_workstream_tasks(workstream_id)
                            .map_err(workstreams::map_workstream_error)?
                            .into_iter()
                            .map(|link| link.task_id)
                            .collect::<HashSet<String>>(),
                    ),
                    None => None,
                };
                Ok(self
                    .store
                    .task_summaries()
                    .map_err(map_store_error)?
                    .into_iter()
                    .filter(|summary| {
                        open.contains(&summary.state)
                            && !archived.contains(&summary.task_id)
                            && project_id.is_none_or(|project| project == summary.project_id)
                            && in_workstream
                                .as_ref()
                                .is_none_or(|tasks| tasks.contains(&summary.task_id))
                    })
                    .map(|summary| summary.task_id)
                    .collect())
            },
        )?;
        let mut cancelled = 0;
        let mut skipped = 0;
        for task_id in &batch {
            match self.cancel_task_record_if_state(task_id, Some(&open)) {
                Ok(CancelOutcome::Cancelled) => cancelled += 1,
                Ok(CancelOutcome::StateChanged) => {
                    skipped += 1;
                    self.config.diagnostics.warn(
                        "api",
                        "cancel_open_state_changed",
                        &[("task_id", task_id)],
                    );
                }
                Err(error) => {
                    skipped += 1;
                    let reason = format!("{error:?}");
                    self.config.diagnostics.warn(
                        "api",
                        "cancel_open_skipped",
                        &[("task_id", task_id), ("error", &reason)],
                    );
                }
            }
        }
        Ok(match skipped {
            0 => format!("cancelled={cancelled}"),
            _ => format!("cancelled={cancelled},skipped={skipped}"),
        })
    }

    fn cancel_task_record(&self, task_id: &str) -> Result<(), RpcError> {
        self.cancel_task_record_if_state(task_id, None).map(|_| ())
    }

    /// Cancels `task_id` as `tasks.cancel` does. With `allowed` states, the task is cancelled only while it is in
    /// one of them, as read again under the uploads lock. A task that moved on since the caller listed it is left
    /// alone and reported as `StateChanged`.
    fn cancel_task_record_if_state(
        &self,
        task_id: &str,
        allowed: Option<&[TaskState]>,
    ) -> Result<CancelOutcome, RpcError> {
        let task = self.store.get(task_id).map_err(map_store_error)?;
        // A cloud task that may still be queued is cancelled under the uploads lock, which its claim takes too
        // (DPES-882). The state is read again under the lock: a worker may have moved it on since the read above.
        let _uploads = self.cloud_cancel_guard([&task])?;
        let task = if _uploads.is_some() {
            self.store.get(task_id).map_err(map_store_error)?
        } else {
            task
        };
        if allowed.is_some_and(|states| !states.contains(&task.state)) {
            return Ok(CancelOutcome::StateChanged);
        }
        self.apply_cancel(task_id, &task)?;
        Ok(CancelOutcome::Cancelled)
    }

    /// The cancel of a task as read: how it is cancelled depends on its state (DPES-882, DPES-1296). The caller
    /// holds the uploads lock where one applies.
    fn apply_cancel(
        &self,
        task_id: &str,
        task: &orchestrator_store::TaskRecord,
    ) -> Result<(), RpcError> {
        match task.state {
            TaskState::Running => {
                // A placed task's run is cancelled in the cloud. Its cancelled answer settles the task as Cancelled
                // (DPES-1296).
                if self.cancel_placed_task(task_id)? {
                    return Ok(());
                }
                // A cloud run has no local cancellation owner; its cancel is the remote one.
                if task.contract.execution_target == Some(ExecutionTarget::Cloud) {
                    return Err(RpcError::InvalidParamsDetail(
                        "a running cloud task is cancelled with cloud.cancel, not tasks.cancel"
                            .to_owned(),
                    ));
                }
                self.require_live_cancellation_owner(task_id)?;
                return match self
                    .store
                    .request_cancellation_for_task(task_id)
                    .map_err(map_store_error)?
                {
                    CancellationStatus::Pending | CancellationStatus::Confirmed => Ok(()),
                    CancellationStatus::Rejected | CancellationStatus::Failed => {
                        Err(RpcError::Conflict)
                    }
                };
            }
            TaskState::Created | TaskState::Queued => {
                if task
                    .sessions
                    .iter()
                    .any(|session| !session.state.is_terminal())
                {
                    return Err(RpcError::Conflict);
                }
                for attempt in task
                    .attempts
                    .iter()
                    .filter(|attempt| !attempt.state.is_terminal())
                {
                    self.store
                        .update_attempt_state(task_id, &attempt.id, AttemptState::Cancelled)
                        .map_err(map_store_error)?;
                }
            }
            TaskState::Verifying => {
                // The store cancels the attempt and records the cancel in one transaction.
                self.store
                    .cancel_verifying_task(task_id)
                    .map_err(map_store_error)?;
                if let Some(executor) = &self.executor {
                    executor.cancel_verification(task_id);
                }
                return Ok(());
            }
            // A waiting worker has no process, so the cancel needs no owner (DPES-1108 phase 4).
            TaskState::Waiting => {
                return self
                    .store
                    .cancel_waiting_task(task_id)
                    .map_err(map_store_error);
            }
            _ => return Err(RpcError::Conflict),
        };
        self.store
            .transition(task_id, TaskEvent::CancelRequested)
            .map_err(map_store_error)?;
        Ok(())
    }

    /// Refuses to queue a cancellation that no live run owner can consume.
    ///
    /// The daemon holds the data-directory lock for its whole lifetime (see
    /// `main`), so no CLI command that takes the lock can reconcile owners
    /// concurrently. A live run owner takes no lock while it finishes, and
    /// confirms or closes its own record in one generation-fenced store
    /// transaction, so it can race this method safely. An owner
    /// whose exact recorded process has exited is retired for that exact
    /// generation, which marks its request `Failed`. An owner that is not
    /// provably alive (missing or inconclusive identity) is left untouched.
    /// Both return `Conflict` before any request is created. `Conflict` carries
    /// no detail, so recovery guidance goes to the diagnostics log.
    fn require_live_cancellation_owner(&self, task_id: &str) -> Result<(), RpcError> {
        let owners = self
            .store
            .open_cancellation_owners()
            .map_err(map_store_error)?;
        for owner in owners.into_iter().filter(|owner| owner.task_id == task_id) {
            let classification = owner.exact_process_identity().map(observe_owner_process);
            if classification == Some(ProcessClassification::Alive) {
                continue;
            }
            if classification == Some(ProcessClassification::Exited) {
                self.store
                    .retire_stale_cancellation_owner(&owner)
                    .map_err(map_store_error)?;
                self.config.diagnostics.warn(
                    "api",
                    "cancellation_owner_exited",
                    &[
                        ("task_id", task_id),
                        ("generation", owner.generation()),
                        (
                            "recovery",
                            &format!(
                                "request marked Failed and the task remains Running. Stop the \
                                 daemon and use `agent-orch inspect {task_id}` to review the \
                                 preserved state"
                            ),
                        ),
                    ],
                );
            } else {
                self.config.diagnostics.warn(
                    "api",
                    "cancellation_owner_not_provably_alive",
                    &[
                        ("task_id", task_id),
                        ("generation", owner.generation()),
                        ("classification", &format!("{classification:?}")),
                        (
                            "recovery",
                            &format!(
                                "no cancellation was requested. Stop the daemon, confirm the \
                                 owner and agent processes have exited, then run `agent-orch \
                                 recover-owner {task_id} --attempt-id {} --session-id {} \
                                 --generation {} --confirm-processes-exited --reason \"<reason>\"`. \
                                 This Conflict is cached for the idempotency key, so retry \
                                 cancellation with a new key after recovery",
                                owner.attempt_id,
                                owner.session_id,
                                owner.generation()
                            ),
                        ),
                    ],
                );
            }
            return Err(RpcError::Conflict);
        }
        Ok(())
    }

    fn list_sessions(&self, params: Value) -> Result<Value, RpcError> {
        let params: SessionsListParams = parse_params(params)?;
        let tasks = match params.task_id {
            Some(task_id) => vec![self.store.get(&task_id).map_err(map_store_error)?],
            None => self.store.list().map_err(map_store_error)?,
        };
        let mut sessions = Vec::new();
        for task in tasks {
            let task_id = task.contract.id.clone();
            let launches = self
                .store
                .session_launches(&task_id)
                .map_err(map_store_error)?;
            for session in task.sessions {
                let selected = launches
                    .iter()
                    .find(|(id, _)| *id == session.id)
                    .map(|(_, selection)| selection);
                sessions.push(json!({
                    "task_id": &task_id,
                    "effective_configuration": models::effective_run_configuration(&session.adapter, selected),
                    "session": session,
                }));
            }
        }
        Ok(Value::Array(sessions))
    }

    fn get_session(&self, params: Value) -> Result<Value, RpcError> {
        let params: SessionParams = parse_params(params)?;
        let task = self.store.get(&params.task_id).map_err(map_store_error)?;
        let launches = self
            .store
            .session_launches(&params.task_id)
            .map_err(map_store_error)?;
        let session = task
            .sessions
            .into_iter()
            .find(|session| session.id == params.session_id)
            .ok_or(RpcError::NotFound)?;
        let selected = launches
            .iter()
            .find(|(id, _)| *id == session.id)
            .map(|(_, selection)| selection);
        let effective = models::effective_run_configuration(&session.adapter, selected);
        Ok(json!({
            "task_id": params.task_id,
            "session": session,
            "effective_configuration": effective,
        }))
    }

    fn session_events(&self, params: Value) -> Result<Value, RpcError> {
        let params: SessionEventsParams = parse_params(params)?;
        let epoch = self.store.store_epoch().map_err(map_store_error)?;
        if params.epoch.as_ref().is_some_and(|given| *given != epoch) {
            return Err(RpcError::EpochMismatch);
        }
        let cursor = params.after_sequence.unwrap_or(0);
        let latest = self
            .store
            .latest_event_sequence()
            .map_err(map_store_error)?;
        if cursor < 0 {
            return Err(RpcError::InvalidParams);
        }
        if cursor > latest {
            return Err(RpcError::ReplayGap);
        }
        let mut events = self
            .store
            .session_events_after(
                &params.task_id,
                &params.session_id,
                cursor,
                EVENT_PAGE_SIZE + 1,
            )
            .map_err(map_store_error)?;
        let more = events.len() > EVENT_PAGE_SIZE;
        events.truncate(EVENT_PAGE_SIZE);
        let next_after_sequence = events.last().map_or(cursor, |event| event.sequence);
        Ok(json!({
            "task_id": params.task_id,
            "session_id": params.session_id,
            "events": events.into_iter().map(stream_event).collect::<Vec<_>>(),
            "more": more,
            "next_after_sequence": next_after_sequence,
            "epoch": epoch
        }))
    }

    fn list_approvals(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        serde_json::to_value(self.store.pending_approvals().map_err(map_approval_error)?)
            .map_err(|_| RpcError::Internal)
    }

    fn approvals_for_task(&self, params: Value) -> Result<Value, RpcError> {
        let request: ApprovalsForTaskParams = parse_params(params)?;
        let decisions = self
            .store
            .approval_decisions_for_task(&request.task_id)
            .map_err(map_approval_error)?;
        serde_json::to_value(decisions).map_err(|_| RpcError::Internal)
    }

    fn resolve_approval(&self, params: Value) -> Result<Value, RpcError> {
        let request: ResolveApprovalParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "approvals.resolve",
            &key,
            &request,
            || {
                let result: Approval = match request.decision.as_str() {
                    "approve" => self
                        .store
                        .approve_reviewed_approval(
                            &request.approval_id,
                            &self.approval_actor,
                            &self.approval_allowlist,
                        )
                        .map_err(map_review_error)?,
                    "reject" => self
                        .store
                        .reject_approval(
                            &request.approval_id,
                            &self.approval_actor,
                            &self.approval_allowlist,
                        )
                        .map_err(map_approval_error)?,
                    _ => return Err(RpcError::InvalidParams),
                };
                serde_json::to_value(result).map_err(|_| RpcError::Internal)
            },
        )
    }
}

impl DaemonApi {
    fn workspace_diff(&self, params: Value) -> Result<Value, RpcError> {
        let params: DiffParams = parse_params(params)?;
        let task = self.store.get(&params.task_id).map_err(map_store_error)?;
        let workspace = self.selected_workspace(&params.task_id, params.workspace_id.as_deref())?;
        let scoped_path =
            validate_workspace_diff_path(Path::new(&workspace.path), params.path.as_deref())?;
        let project = self
            .store
            .get_project(&task.contract.project_id)
            .map_err(map_store_error)?;
        let (_primary, worktree) = task_repositories(&project, &workspace)?;
        let diff = worktree
            .diff_from(
                &workspace.base_commit,
                scoped_path.as_deref().map(Path::new),
            )
            .map_err(map_git_error)?;
        if diff.len() > MAX_DIFF_BYTES {
            return Err(RpcError::ResultTooLarge);
        }
        Ok(json!({
            "task_id": params.task_id,
            "workspace_id": workspace.id,
            "diff": diff
        }))
    }

    /// Whether the task's treehouse slot has been returned to the pool (the task is archived or
    /// its pull request is merged). The recorded path may then be leased to another task, so it
    /// is not read.
    pub(super) fn slot_returned(&self, task_id: &str) -> Result<bool, RpcError> {
        let archived = self.store.task_archived(task_id).map_err(map_store_error)?;
        let merged = self
            .store
            .latest_pull_request_merge(task_id)
            .map_err(map_store_error)?
            .is_some_and(|merge| merge.state == MergeState::Merged);
        Ok(merged || archived)
    }

    fn selected_workspace(
        &self,
        task_id: &str,
        requested_id: Option<&str>,
    ) -> Result<Workspace, RpcError> {
        if self.slot_returned(task_id)? {
            return Err(RpcError::NotFound);
        }
        // A task that ran in place has no checkout of its own to diff, review or land.
        let workspaces: Vec<Workspace> = self
            .store
            .workspaces_for_task(task_id)
            .map_err(map_store_error)?
            .into_iter()
            .filter(|workspace| !workspace.is_in_place())
            .collect();
        match requested_id {
            Some(id) => workspaces
                .into_iter()
                .find(|workspace| workspace.id == id)
                .ok_or(RpcError::NotFound),
            None => match workspaces.len() {
                0 => Err(RpcError::NotFound),
                1 => Ok(workspaces.into_iter().next().expect("one workspace")),
                _ => Err(RpcError::Conflict),
            },
        }
    }
}

fn task_repositories(
    project: &Project,
    workspace: &Workspace,
) -> Result<(Repository, Repository), RpcError> {
    let primary = Repository::new(Path::new(&project.root_path)).map_err(map_git_error)?;
    let worktree = Repository::new(Path::new(&workspace.path)).map_err(map_git_error)?;
    let primary_common =
        std::fs::canonicalize(primary.git_common_dir()).map_err(|_| RpcError::Internal)?;
    let worktree_common =
        std::fs::canonicalize(worktree.git_common_dir()).map_err(|_| RpcError::Internal)?;
    if primary.path() == worktree.path() || primary_common != worktree_common {
        return Err(RpcError::Forbidden);
    }
    Ok((primary, worktree))
}

fn validate_workspace_diff_path(
    worktree_root: &Path,
    path: Option<&str>,
) -> Result<Option<String>, RpcError> {
    let Some(path) = path else {
        return Ok(None);
    };
    let path_components = Path::new(path);
    if path.is_empty()
        || path.starts_with('-')
        || path_components.is_absolute()
        || path_components.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(RpcError::InvalidParams);
    }
    let canonical_root = std::fs::canonicalize(worktree_root).map_err(|_| RpcError::NotFound)?;
    let canonical_path = std::fs::canonicalize(canonical_root.join(path_components))
        .map_err(|_| RpcError::InvalidParams)?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err(RpcError::InvalidParams);
    }
    Ok(Some(path.to_owned()))
}

impl DaemonApi {
    fn request_delivery(&self, params: Value) -> Result<Value, RpcError> {
        let request: DeliveryParams = parse_params(params)?;
        let key = request.idempotency_key.clone();
        idempotency::run(
            &self.store,
            &self.idempotency_gate,
            "delivery.request",
            &key,
            &request,
            || self.perform_delivery(&request),
        )
    }

    fn perform_delivery(&self, request: &DeliveryParams) -> Result<Value, RpcError> {
        let task = self.store.get(&request.task_id).map_err(map_store_error)?;
        let action = match (task.contract.delivery, request.action.as_str()) {
            (DeliveryPolicy::ReportOnly, "report_only") => DeliveryAction::ReportOnly,
            (DeliveryPolicy::LocalReview, "local_review") => DeliveryAction::LocalReview,
            _ => return Err(RpcError::Forbidden),
        };
        let target_ref = match (action, request.target_ref.as_deref()) {
            (DeliveryAction::ReportOnly, None) => None,
            (DeliveryAction::LocalReview, Some(target_ref)) if !target_ref.is_empty() => {
                Some(target_ref)
            }
            _ => return Err(RpcError::InvalidParams),
        };
        let workspace =
            self.selected_workspace(&request.task_id, request.workspace_id.as_deref())?;
        let project = self
            .store
            .get_project(&task.contract.project_id)
            .map_err(map_store_error)?;
        let (primary, _) = task_repositories(&project, &workspace)?;
        let verification = self
            .store
            .verification_runs_for_task(&request.task_id)
            .map_err(map_store_error)?
            .into_iter()
            .find(|run| run.id == request.verification_run_id)
            .ok_or(RpcError::NotFound)?;
        let action_kind = match action {
            DeliveryAction::ReportOnly => ActionKind::ReportPublish,
            DeliveryAction::LocalReview => ActionKind::LocalReviewMerge,
        };
        let destination = primary.path().to_string_lossy().into_owned();
        let digest = delivery_digest(action, &destination, &workspace.base_commit, target_ref)?;
        let approval_action = ApprovalAction::new(
            ApprovalActionKind::Delivery(action_kind),
            ParameterDigest::from_sha256(digest),
            &verification.commit,
            &request.task_id,
        )
        .map_err(map_approval_error)?;
        let step_id = idempotency::stable_id("delivery", &request.idempotency_key);
        let delivery_request = DeliveryRequest {
            step_id: &step_id,
            task_id: &request.task_id,
            candidate_sha: &verification.commit,
            base_sha: &workspace.base_commit,
            approval_id: &request.approval_id,
            verification_run_id: &request.verification_run_id,
            parameter_digest: digest,
            worktree_path: Path::new(&workspace.path),
        };
        let step = self.execute_delivery(
            &primary,
            delivery_request,
            action,
            target_ref,
            &approval_action,
            &destination,
        )?;
        if step.outcome == DeliveryOutcome::Refused {
            return Err(RpcError::Forbidden);
        }
        Ok(json!({
            "task_id": request.task_id,
            "step_id": step.id,
            "outcome": step.outcome.as_str()
        }))
    }
}

impl DaemonApi {
    fn execute_delivery(
        &self,
        repository: &Repository,
        request: DeliveryRequest<'_>,
        action: DeliveryAction,
        target_ref: Option<&str>,
        approval_action: &ApprovalAction,
        destination: &str,
    ) -> Result<DeliveryStep, RpcError> {
        let check_approval = |check: &ApprovalCheck<'_>| -> Result<(), CallbackError> {
            let action_kind = match check.action {
                DeliveryAction::ReportOnly => ActionKind::ReportPublish,
                DeliveryAction::LocalReview => ActionKind::LocalReviewMerge,
            };
            self.store
                .check_delivery_approval(
                    check.approval_id,
                    check.task_id,
                    action_kind,
                    ParameterDigest::from_sha256(*check.parameter_digest),
                    check.candidate_sha,
                )
                .map_err(|_| callback_failure())
        };
        let check_verification = |check: &VerificationCheck<'_>| -> Result<(), CallbackError> {
            let verified = self
                .store
                .delivery_verification_matches(check.task_id, check.run_id, check.candidate_sha)
                .map_err(|_| callback_failure())?;
            if verified {
                Ok(())
            } else {
                Err(callback_failure())
            }
        };
        let persist_step = |step: &DeliveryStep| -> Result<(), CallbackError> {
            let outcome = match step.outcome {
                DeliveryOutcome::Reported => StoredDeliveryOutcome::Reported,
                DeliveryOutcome::ReviewRefCreated => StoredDeliveryOutcome::ReviewRefCreated,
                DeliveryOutcome::ReviewRefAlreadyMatches => {
                    StoredDeliveryOutcome::ReviewRefAlreadyMatches
                }
                DeliveryOutcome::Refused => StoredDeliveryOutcome::Refused {
                    detail: step
                        .detail
                        .clone()
                        .unwrap_or_else(|| "delivery refused".to_owned()),
                },
            };
            self.store
                .record_delivery_step(&DeliveryStepRecord {
                    id: &step.id,
                    approval_id: &step.approval_id,
                    verification_run_id: &step.verification_run_id,
                    action: approval_action,
                    destination,
                    target_ref: step.target_ref.as_deref(),
                    outcome,
                    diff_summary: step.diff_summary.as_deref(),
                })
                .map_err(|_| callback_failure())
        };
        let callbacks = DeliveryCallbacks {
            check_approval: &check_approval,
            check_verification: &check_verification,
            persist_step: &persist_step,
        };
        match action {
            DeliveryAction::ReportOnly => delivery::report_only(repository, request, &callbacks),
            DeliveryAction::LocalReview => delivery::local_review(
                repository,
                request,
                target_ref.ok_or(RpcError::InvalidParams)?,
                &callbacks,
            ),
        }
        .map_err(map_delivery_error)
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, RpcError> {
    serde_json::from_value(params).map_err(|_| RpcError::InvalidParams)
}

fn map_wait_error(error: StoreError) -> RpcError {
    match WaitError::of(&error) {
        Some(
            WaitError::NotWaiting
            | WaitError::QueueFull
            | WaitError::QuestionOpen
            | WaitError::NoSession
            | WaitError::TaskPruned,
        ) => RpcError::Conflict,
        Some(WaitError::BadLine) => RpcError::InvalidParams,
        Some(error @ WaitError::CloudSubmitting) => RpcError::InvalidParamsDetail(error.to_string()),
        Some(WaitError::PicturesNotQueueable) => {
            RpcError::InvalidParamsDetail(conversation_images::task_images_not_queueable_message())
        }
        Some(WaitError::PicturesFull) => {
            RpcError::InvalidParamsDetail(conversation_images::task_images_full_message())
        }
        _ => map_store_error(error),
    }
}

fn require_empty_params(params: &Value) -> Result<(), RpcError> {
    if params.is_null() || params.as_object().is_some_and(|object| object.is_empty()) {
        Ok(())
    } else {
        Err(RpcError::InvalidParams)
    }
}

fn stream_event(event: orchestrator_store::StreamEvent) -> IpcEvent {
    IpcEvent {
        sequence: event.sequence,
        task_id: event.task_id,
        session_id: event.session_id,
        kind: event.kind,
        payload: event.payload,
        created_at: event.created_at,
    }
}

fn delivery_digest(
    action: DeliveryAction,
    destination: &str,
    base_sha: &str,
    target_ref: Option<&str>,
) -> Result<[u8; 32], RpcError> {
    let parameters = json!({
        "action": action.as_str(),
        "destination": destination,
        "base_sha": base_sha,
        "target_ref": target_ref,
    });
    let encoded = serde_json::to_vec(&parameters).map_err(|_| RpcError::Internal)?;
    Ok(Sha256::digest(encoded).into())
}

fn callback_failure() -> CallbackError {
    Box::new(std::io::Error::other("delivery policy check failed"))
}

/// Bounds one capability probe; an unfinished probe is dropped, which kills
/// the child it supervises, and is reported as not installed.
async fn probe<T>(
    limit: std::time::Duration,
    detect: impl std::future::Future<Output = orchestrator_agents::Result<T>>,
) -> orchestrator_agents::Result<T> {
    match tokio::time::timeout(limit, detect).await {
        Ok(result) => result,
        Err(_) => Err(orchestrator_agents::AgentError::Protocol(
            "capability probe timed out".into(),
        )),
    }
}

/// Records the failed permission options: `mode_compatibility` by option id, and
/// `chat_compatibility` by the level each option replaced, kept for one release.
fn with_chat_compatibility(
    mut entry: Value,
    agent: &str,
    result: Option<
        Vec<(
            &'static str,
            Result<(), orchestrator_agents::cli_compat::CompatibilityError>,
        )>,
    >,
) -> Value {
    if let Some(options) = result {
        use orchestrator_agents::cli_compat::CompatibilityError;
        entry["installed"] = json!(true);
        let failures: serde_json::Map<String, Value> = options
            .into_iter()
            .filter_map(|(id, answer)| {
                let error = answer.err()?;
                Some((
                    id.to_owned(),
                    json!({
                        "retryable": error == CompatibilityError::Unconfirmed,
                        "reason": error.to_string(),
                    }),
                ))
            })
            .collect();
        let levels: serde_json::Map<String, Value> = [
            PermissionLevel::Restricted,
            PermissionLevel::Auto,
            PermissionLevel::Full,
        ]
        .into_iter()
        .filter_map(|level| {
            let id = orchestrator_agents::modes::legacy_option(agent, level)?;
            Some((level.as_str().to_owned(), failures.get(id)?.clone()))
        })
        .collect();
        if !failures.is_empty() {
            entry["mode_compatibility"] = json!(failures);
        }
        if !levels.is_empty() {
            entry["chat_compatibility"] = json!(levels);
        }
    }
    entry
}

#[derive(Default)]
struct OmpProbeCache {
    state: Mutex<OmpProbeState>,
    cancelled: std::sync::atomic::AtomicBool,
    workers: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

const OMP_TRANSIENT_FAILURE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
enum CachedOmpOutcome {
    Ready(String, AgentCapabilities),
    Failed {
        reason: String,
        expires_at: Option<std::time::Instant>,
    },
}

impl CachedOmpOutcome {
    fn deterministic_failure(reason: String) -> Self {
        Self::Failed {
            reason,
            expires_at: None,
        }
    }

    fn transient_failure(reason: String, now: std::time::Instant) -> Self {
        Self::Failed {
            reason,
            expires_at: Some(now + OMP_TRANSIENT_FAILURE_TTL),
        }
    }

    fn is_fresh(&self, now: std::time::Instant) -> bool {
        match self {
            Self::Ready(_, _) => true,
            Self::Failed { expires_at, .. } => expires_at.is_none_or(|deadline| now < deadline),
        }
    }
}

#[derive(Default)]
struct OmpProbeState {
    cached: Option<(Executable, CachedOmpOutcome)>,
    in_flight: Option<(u64, Executable)>,
    next_flight: u64,
}

impl OmpProbeCache {
    fn shutdown(&self) {
        self.cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        let workers = std::mem::take(
            &mut *self
                .workers
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        );
        for handle in workers {
            let _ = handle.join();
        }
    }
}

enum OmpProbeResult {
    Ready(String, AgentCapabilities),
    Pending,
    Failed(orchestrator_agents::AgentError),
}

fn outcome_to_probe_result(outcome: &CachedOmpOutcome) -> OmpProbeResult {
    match outcome {
        CachedOmpOutcome::Ready(version, caps) => {
            OmpProbeResult::Ready(version.clone(), caps.clone())
        }
        CachedOmpOutcome::Failed { reason, .. } => {
            OmpProbeResult::Failed(orchestrator_agents::AgentError::Unavailable(reason.clone()))
        }
    }
}

/// Runs OMP's version gate on a single-flight background thread bounded by `check_version`'s
/// 10 s timeout, while awaiting at most `limit` so `agents.capabilities` stays under the
/// client I/O timeout without killing a slow cold `omp --version`.
async fn probe_omp(
    cache: &Arc<OmpProbeCache>,
    resolved: Option<&orchestrator_agents::omp::ResolvedOmp>,
    cwd: &Path,
    limit: Duration,
) -> OmpProbeResult {
    let Some(resolved) = resolved else {
        return OmpProbeResult::Failed(orchestrator_agents::AgentError::NotFound(
            "the omp executable was not found".to_owned(),
        ));
    };
    let Some(located) = orchestrator_agents::locate_program(&resolved.program) else {
        return OmpProbeResult::Failed(orchestrator_agents::AgentError::NotFound(
            "the omp executable was not found".to_owned(),
        ));
    };
    let program = if located.is_absolute() {
        located
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(&located))
            .unwrap_or(located)
    };
    let Ok(executable) = Executable::read(&program) else {
        return OmpProbeResult::Failed(orchestrator_agents::AgentError::NotFound(
            "the omp executable was not found".to_owned(),
        ));
    };
    if cache.cancelled.load(std::sync::atomic::Ordering::Acquire) {
        return OmpProbeResult::Failed(orchestrator_agents::AgentError::Unavailable(
            "daemon is shutting down".to_owned(),
        ));
    }
    let now = std::time::Instant::now();
    let (flight_id, should_spawn) = {
        let mut state = cache
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((cached, outcome)) = &state.cached {
            if cached == &executable && outcome.is_fresh(now) {
                return outcome_to_probe_result(outcome);
            }
        }
        if let Some((active_id, active_exe)) = &state.in_flight {
            if active_exe == &executable {
                (*active_id, false)
            } else {
                state.next_flight = state.next_flight.wrapping_add(1);
                let id = state.next_flight;
                state.in_flight = Some((id, executable.clone()));
                (id, true)
            }
        } else {
            state.next_flight = state.next_flight.wrapping_add(1);
            let id = state.next_flight;
            state.in_flight = Some((id, executable.clone()));
            (id, true)
        }
    };

    if should_spawn {
        let cache_bg = Arc::clone(cache);
        let cwd_bg = cwd.to_path_buf();
        let exe_bg = executable.clone();
        let spawned = std::thread::Builder::new()
            .name("omp-version-probe".to_owned())
            .spawn(move || {
                let adapter = orchestrator_agents::OmpAdapter::with_program(program);
                let outcome = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt.block_on(async {
                        let check = adapter.probe_version(&cwd_bg);
                        let cancelled = async {
                            while !cache_bg
                                .cancelled
                                .load(std::sync::atomic::Ordering::Acquire)
                            {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                        };
                        tokio::select! {
                            res = check => Some(match res {
                                orchestrator_agents::omp::OmpVersionCheck::Supported(version) => {
                                    CachedOmpOutcome::Ready(version, adapter.capabilities())
                                }
                                orchestrator_agents::omp::OmpVersionCheck::BelowMinimum(reason) => {
                                    CachedOmpOutcome::deterministic_failure(reason)
                                }
                                orchestrator_agents::omp::OmpVersionCheck::Transient(reason)
                                | orchestrator_agents::omp::OmpVersionCheck::NotFound(reason) => {
                                    CachedOmpOutcome::transient_failure(
                                        reason,
                                        std::time::Instant::now(),
                                    )
                                }
                            }),
                            _ = cancelled => None,
                        }
                    }),
                    Err(error) => Some(CachedOmpOutcome::transient_failure(
                        error.to_string(),
                        std::time::Instant::now(),
                    )),
                };
                let mut state = cache_bg
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if state.in_flight.as_ref().map(|(id, exe)| (*id, exe))
                    == Some((flight_id, &exe_bg))
                {
                    if let Some(outcome) = outcome {
                        state.cached = Some((exe_bg, outcome));
                    }
                    state.in_flight = None;
                }
            });
        match spawned {
            Ok(handle) => {
                let mut workers = cache
                    .workers
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if cache.cancelled.load(std::sync::atomic::Ordering::Acquire) {
                    drop(workers);
                    let _ = handle.join();
                    return OmpProbeResult::Failed(orchestrator_agents::AgentError::Unavailable(
                        "daemon is shutting down".to_owned(),
                    ));
                }
                workers.retain(|worker| !worker.is_finished());
                workers.push(handle);
            }
            Err(_) => {
                let mut state = cache
                    .state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if state.in_flight.as_ref().map(|(id, exe)| (*id, exe))
                    == Some((flight_id, &executable))
                {
                    state.in_flight = None;
                }
                return OmpProbeResult::Failed(orchestrator_agents::AgentError::Unavailable(
                    "could not start omp version probe".to_owned(),
                ));
            }
        }
    }

    let deadline = tokio::time::Instant::now() + limit;
    loop {
        {
            let state = cache
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some((cached, outcome)) = &state.cached {
                if cached == &executable && outcome.is_fresh(std::time::Instant::now()) {
                    return outcome_to_probe_result(outcome);
                }
            }
            if state.in_flight.as_ref().map(|(id, exe)| (*id, exe)) != Some((flight_id, &executable))
            {
                return OmpProbeResult::Failed(orchestrator_agents::AgentError::Unavailable(
                    "omp version probe failed".to_owned(),
                ));
            }
        }
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return OmpProbeResult::Pending;
        }
        tokio::time::sleep(Duration::from_millis(10).min(deadline - now)).await;
    }
}

/// The OMP row. It is launchable only where its binary passed the version gate, and it names the binary's
/// source and the version it read, which the desktop shows. Its mode checks count only past that gate, so
/// a failed gate is never reported as installed.
fn omp_entry(
    source: Option<orchestrator_agents::OmpSource>,
    probed: OmpProbeResult,
    chat: Option<
        Vec<(
            &'static str,
            Result<(), orchestrator_agents::cli_compat::CompatibilityError>,
        )>,
    >,
) -> Value {
    let (launchable, pending, version, detected) = match probed {
        OmpProbeResult::Ready(version, caps) => (true, false, Some(version), Ok(caps)),
        OmpProbeResult::Pending => (
            false,
            true,
            None,
            Err(orchestrator_agents::AgentError::Protocol(
                "capability probe timed out".into(),
            )),
        ),
        OmpProbeResult::Failed(error) => (false, false, None, Err(error)),
    };
    let mut entry = agent_entry(OMP_AGENT, launchable, detected);
    if launchable {
        entry = with_chat_compatibility(entry, OMP_AGENT, chat);
    }
    if pending {
        entry["probe_pending"] = json!(true);
    }
    entry["source"] = json!(source);
    entry["version"] = json!(version);
    entry
}

/// Copilot additionally carries the cached sign-in record.
fn copilot_entry(
    detected: orchestrator_agents::Result<orchestrator_agents::AgentCapabilities>,
    sign_in: &SignInRecord,
) -> Value {
    let mut entry = agent_entry(COPILOT_AGENT, detected.is_ok(), detected);
    // The whole record: state, reason, time, and the counts a check reported.
    entry["sign_in"] = serde_json::to_value(sign_in).unwrap_or(Value::Null);
    entry
}

fn agent_entry(
    agent: &str,
    launchable: bool,
    detected: orchestrator_agents::Result<orchestrator_agents::AgentCapabilities>,
) -> Value {
    match detected {
        Ok(caps) => json!({
            "agent": agent,
            "installed": true,
            "launchable": launchable,
            "capabilities": {
                "streaming": caps.streaming,
                "interactive_input": caps.interactive_input,
                "structured_output": caps.structured_output,
                "cancellation": caps.cancellation,
                "session_resumption": caps.session_resumption,
                "approvals": caps.approvals,
                "model_selection": caps.model_selection,
            },
        }),
        Err(_) => json!({
            "agent": agent,
            "installed": false,
            "launchable": launchable,
            "capabilities": Value::Null,
        }),
    }
}

/// The refusal for a task write that names no execution target: `local` or `cloud` is required (DPES-882).
fn target_required() -> RpcError {
    RpcError::InvalidParamsDetail(contract::EXECUTION_TARGET_REQUIRED.to_owned())
}

fn map_store_error(error: StoreError) -> RpcError {
    match error {
        StoreError::NotFound(_)
        | StoreError::RecordNotFound { .. }
        | StoreError::NoAttempt { .. }
        | StoreError::NoSession { .. } => RpcError::NotFound,
        StoreError::InvalidContract(_)
        | StoreError::InvalidTaskId(_)
        | StoreError::InvalidEventCursor
        | StoreError::InvalidEventLimit
        | StoreError::InvalidIdempotencyKey => RpcError::InvalidParams,
        StoreError::AlreadyExists(_)
        | StoreError::IllegalTransition(_)
        | StoreError::NoActiveCancellationOwner { .. }
        | StoreError::CancellationConflict { .. } => RpcError::Conflict,
        StoreError::CloudRunRecorded { .. } => RpcError::InvalidParamsDetail(
            "the cloud task has a recorded run; reconcile that run before retrying the task"
                .to_owned(),
        ),
        other => internal("store", &other),
    }
}

fn map_approval_error(error: orchestrator_core::approval::ApprovalError) -> RpcError {
    use orchestrator_core::approval::ApprovalError;
    match error {
        ApprovalError::InvalidApprovalId
        | ApprovalError::InvalidTaskId
        | ApprovalError::InvalidCandidateCommit
        | ApprovalError::InvalidActor => RpcError::InvalidParams,
        ApprovalError::NotFound { .. } => RpcError::NotFound,
        ApprovalError::UnauthorizedActor { .. }
        | ApprovalError::UnauthorizedPolicyChange { .. }
        | ApprovalError::AgentCannotDecide { .. }
        | ApprovalError::NotApproved { .. }
        | ApprovalError::ActionMismatch(_) => RpcError::Forbidden,
        ApprovalError::IllegalTransition { .. } => RpcError::Conflict,
        ApprovalError::Persistence(cause) => internal("approval", &cause),
    }
}

fn map_git_error(error: orchestrator_git::Error) -> RpcError {
    match error {
        orchestrator_git::Error::DiffPathOutsideWorktree => RpcError::Forbidden,
        orchestrator_git::Error::InvalidDiffPath | orchestrator_git::Error::InvalidDiffBase => {
            RpcError::InvalidParams
        }
        orchestrator_git::Error::InvalidBaseRef { .. } => RpcError::InvalidParams,
        other => internal("git", &other),
    }
}

fn map_delivery_error(error: orchestrator_git::delivery::DeliveryError) -> RpcError {
    use orchestrator_git::delivery::DeliveryError;
    match error {
        DeliveryError::Approval(_) | DeliveryError::Verification(_) => RpcError::Forbidden,
        DeliveryError::InvalidRequest
        | DeliveryError::InvalidCandidateSha(_)
        | DeliveryError::InvalidBaseSha(_)
        | DeliveryError::InvalidBaseRef(_)
        | DeliveryError::InvalidReviewRef(_) => RpcError::InvalidParams,
        DeliveryError::ReviewRefConflict { .. } => RpcError::Conflict,
        DeliveryError::DifferentRepository { .. } | DeliveryError::PrimaryCheckoutCandidate => {
            RpcError::Forbidden
        }
        other => internal("delivery", &other),
    }
}

/// An unexpected failure reaches the client as a bare `Internal`, so its cause
/// is queued here and written by [`DaemonApi::report_internal`] to the injected
/// diagnostics sink (redacted) or it would be lost.
pub(crate) fn internal(source: &str, cause: &dyn std::fmt::Display) -> RpcError {
    record_internal_cause(source, cause);
    RpcError::Internal
}

/// Queues `cause` for [`DaemonApi::report_internal`], for a failure whose cause
/// the client does not see in full.
pub(crate) fn record_internal_cause(source: &str, cause: &dyn std::fmt::Display) {
    INTERNAL_CAUSES.with(|causes| {
        causes
            .borrow_mut()
            .push((source.to_owned(), cause.to_string()));
    });
}

thread_local! {
    // Requests are handled synchronously on one thread, so the causes queued
    // by the error mappers belong to the request being reported.
    static INTERNAL_CAUSES: std::cell::RefCell<Vec<(String, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[path = "api_actions.rs"]
mod actions;
pub(crate) use actions::project_code;
#[path = "api_activity.rs"]
mod activity_rpc;
#[path = "admission.rs"]
pub(crate) mod admission;
#[path = "api_authority.rs"]
mod authority;
#[path = "api_brief.rs"]
mod brief;
#[path = "api_cli_grants.rs"]
mod cli_grants;
#[path = "api_cloud.rs"]
mod cloud;
#[cfg(test)]
#[path = "api_cloud_execution_tests.rs"]
mod cloud_execution_tests;
#[path = "api_cloud_github.rs"]
mod cloud_github;
#[cfg(test)]
#[path = "api_cloud_github_tests.rs"]
mod cloud_github_tests;
#[cfg(test)]
#[path = "api_cloud_profile_tests.rs"]
mod cloud_profile_tests;
#[path = "api_cloud_source.rs"]
pub(crate) mod cloud_source;
#[path = "api_cloud_work.rs"]
mod cloud_work;
#[path = "api_conversation_agent.rs"]
pub(crate) mod conversation_agent;
#[path = "conversation_files.rs"]
pub(crate) mod conversation_files;
#[path = "conversation_images.rs"]
pub(crate) mod conversation_images;
#[path = "api_conversation_orphans.rs"]
mod conversation_orphans;
#[path = "api_conversation_runtime.rs"]
mod conversation_runtime;
#[path = "api_conversation_session.rs"]
mod conversation_session;
#[path = "api_conversation_snapshot.rs"]
mod conversation_snapshot;
#[path = "api_conversations.rs"]
mod conversations;
#[path = "api_coordinator.rs"]
mod coordinator;
#[path = "api_decisions.rs"]
mod decisions;
#[path = "api_force_stop.rs"]
mod force_stop;
#[path = "grant_matcher.rs"]
mod grant_matcher;
#[path = "api_grants.rs"]
mod grants;
#[path = "api_holds.rs"]
mod holds;
#[path = "api_home_directory.rs"]
mod home_directory;
#[path = "api_host.rs"]
mod host;
#[path = "api_intake.rs"]
mod intake;
#[path = "api_knowledge.rs"]
mod knowledge;
#[path = "cloud_pr_repair.rs"]
mod cloud_pr_repair;
#[path = "landing.rs"]
mod landing;
#[path = "api_landing.rs"]
pub(crate) mod landing_api;
#[path = "landing_feedback.rs"]
mod landing_feedback;
#[path = "landing_reverts.rs"]
mod landing_reverts;
#[path = "api_load.rs"]
pub(crate) mod load;
#[path = "local_pr_create.rs"]
mod local_pr_create;
#[path = "mcp_discover.rs"]
mod mcp_discover;
#[path = "api_mcp_servers.rs"]
mod mcp_servers;
#[path = "api_memory.rs"]
mod memory;
#[path = "api_models.rs"]
mod models;
#[path = "api_monitoring.rs"]
mod monitoring;
#[path = "api_output.rs"]
mod output;
#[path = "pr_adopt.rs"]
mod pr_adopt;
#[path = "api_pr_create.rs"]
mod pr_create;
#[path = "pr_hold.rs"]
mod pr_hold;
#[path = "api_pr_settle.rs"]
mod pr_settle;
#[path = "pr_watch.rs"]
pub(crate) mod pr_watch;
#[path = "api_projects_defaults.rs"]
mod projects_defaults;
#[path = "api_queue.rs"]
mod queue;
#[path = "report.rs"]
pub(crate) mod report;
#[path = "api_reports.rs"]
mod reports;
#[path = "api_review.rs"]
mod review;
#[path = "api_steer.rs"]
mod steer;
#[path = "api_thinking.rs"]
mod thinking;
use review::map_review_error;
#[path = "project_root.rs"]
pub(crate) mod project_root;
#[path = "api_settings.rs"]
mod settings;
#[path = "api_skills.rs"]
pub(crate) mod skills;
#[path = "api_skills_manage.rs"]
mod skills_manage;
#[path = "api_slimming.rs"]
mod slimming;
#[path = "split_nudge.rs"]
mod split_nudge;
#[path = "api_storage.rs"]
mod storage_rpc;
#[path = "api_treehouse_projects.rs"]
mod treehouse_projects;
#[path = "api_usage.rs"]
mod usage;
#[path = "api_usage_local.rs"]
mod usage_local;
#[path = "wake.rs"]
pub(crate) mod wake;
#[path = "wake_events.rs"]
pub(crate) mod wake_events;

#[path = "harness_check.rs"]
pub(crate) mod harness_check;
#[cfg(test)]
#[path = "api_project_root_tests.rs"]
mod project_root_tests;
#[cfg(test)]
#[path = "api_treehouse_projects_tests.rs"]
mod treehouse_projects_tests;
#[cfg(test)]
#[path = "api_usage_tests.rs"]
mod usage_tests;

#[cfg(test)]
#[path = "api_queue_tests.rs"]
mod queue_tests;

#[cfg(test)]
#[path = "api_settings_tests.rs"]
mod settings_tests;

#[cfg(test)]
#[path = "api_omp_provider_tests.rs"]
mod omp_provider_tests;

#[cfg(test)]
#[path = "api_storage_tests.rs"]
mod storage_tests;
#[path = "api_work_classes.rs"]
mod work_classes;
#[path = "api_workstream_plan.rs"]
mod workstream_plan;
#[path = "api_workflows.rs"]
mod workflows;
#[path = "api_workstreams.rs"]
mod workstreams;

#[cfg(test)]
#[path = "api_review_tests.rs"]
mod review_tests;

#[cfg(test)]
#[path = "api_actions_phase4_tests.rs"]
mod actions_phase4_tests;
#[cfg(test)]
#[path = "api_actions_task_tests.rs"]
mod actions_task_tests;
#[cfg(test)]
#[path = "api_actions_tests.rs"]
mod actions_tests;
#[cfg(test)]
#[path = "api_approvals_view_tests.rs"]
mod approvals_view_tests;
#[cfg(test)]
#[path = "api_authority_tests.rs"]
mod authority_tests;
#[cfg(test)]
#[path = "api_cli_grants_tests.rs"]
mod cli_grants_tests;
#[cfg(test)]
#[path = "api_coordinator_tests.rs"]
mod coordinator_tests;
#[cfg(test)]
#[path = "api_decisions_tests.rs"]
mod decisions_tests;
#[cfg(test)]
#[path = "grant_matcher_tests.rs"]
mod grant_matcher_tests;
#[cfg(test)]
#[path = "api_grants_tests.rs"]
mod grants_tests;
#[cfg(test)]
#[path = "api_home_directory_tests.rs"]
mod home_directory_tests;
#[cfg(test)]
#[path = "api_knowledge_tests.rs"]
mod knowledge_tests;
#[cfg(test)]
#[path = "landing_feedback_tests.rs"]
mod landing_feedback_tests;
#[cfg(test)]
#[path = "api_landing_merge_tests.rs"]
mod landing_merge_tests;
#[cfg(test)]
#[path = "landing_reverts_tests.rs"]
mod landing_reverts_tests;
#[cfg(test)]
#[path = "api_landing_tests.rs"]
mod landing_tests;
#[cfg(test)]
#[path = "api_local_pr_create_tests.rs"]
mod local_pr_create_tests;
#[cfg(test)]
#[path = "api_mcp_servers_tests.rs"]
mod mcp_servers_tests;
#[cfg(test)]
#[path = "api_memory_tests.rs"]
mod memory_tests;
#[cfg(test)]
#[path = "pr_adopt_tests.rs"]
mod pr_adopt_tests;
#[cfg(test)]
#[path = "api_pr_create_tests.rs"]
mod pr_create_tests;
#[cfg(test)]
#[path = "pr_watch_tests.rs"]
mod pr_watch_tests;
#[cfg(test)]
#[path = "api_projects_defaults_tests.rs"]
mod projects_defaults_tests;
#[cfg(test)]
#[path = "api_reports_tests.rs"]
mod reports_tests;
#[cfg(test)]
#[path = "api_routing_tests.rs"]
mod routing_tests;
#[cfg(test)]
#[path = "api_steer_tests.rs"]
mod steer_tests;
#[cfg(test)]
#[path = "api_sub_workstream_snapshot_tests.rs"]
mod sub_workstream_snapshot_tests;
#[cfg(test)]
#[path = "api_sub_workstream_tests.rs"]
mod sub_workstream_tests;
#[cfg(test)]
#[path = "api_workstream_plan_tests.rs"]
mod workstream_plan_tests;
#[cfg(test)]
#[path = "api_workflows_tests.rs"]
mod workflows_tests;
#[cfg(test)]
#[path = "api_workstreams_tests.rs"]
mod workstreams_tests;

#[cfg(test)]
#[path = "api_archive_tests.rs"]
mod archive_tests;

#[cfg(test)]
#[path = "api_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "api_readiness_tests.rs"]
mod readiness_tests;
