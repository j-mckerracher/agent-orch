//! Daemon-owned task execution.
//!
//! One scheduler thread owns every launch decision. It first reconciles the
//! store with the OS (the same gate the CLI runs, from `orchestrator-engine`),
//! then repeatedly asks the core [`Scheduler`] which `Queued` tasks may start
//! and launches them. Each launched task gets its own supervisor thread that
//! owns the agent handle until the process is reaped, so a client disconnect
//! never affects running work. An operator steer reaches a session only as a message on
//! its steer route, which the thread that owns the agent answers (DPES-1095).
//!
//! Every state change goes through a store operation, and each of those
//! operations appends its durable journal event in the same transaction, so
//! the event stream a client resumes from already contains every transition
//! this module performs.
//!
//! Crash and restart: the daemon holds the data-directory lock for its whole
//! life, so at startup any agent whose owning daemon is gone is an orphan that
//! nobody can monitor or cancel. On Unix an orphan is terminated only after its
//! exact recorded identity (pid, start time, process group) is observed alive,
//! and then the shared reconcile gate records the interrupted attempt. On
//! Windows the Job Object that supervises each agent kills the tree when the
//! daemon process dies, so no orphan survives and the gate alone suffices.
//!
//! Known limits (see the M5-02b report): a panicking supervisor thread leaves
//! its task `Running` until the next daemon start reconciles it, and agent
//! output is consumed but not persisted beyond the lifecycle events.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock, RwLockReadGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::activity::{ActivityBoard, Coalescer, Phase, ToolEnd, ToolStart};
use crate::api::admission::{AdmissionConfig, AdmissionGate};
use crate::api::skills::{project_dir, skill_roots, worker_message, STAGED_SKILLS_DIR};
use crate::battery::{self, BatterySource, LowBatteryMonitor};
use crate::health_audit::HealthBeat;
use crate::provider_limits::{provider_limit, ProviderLimits};
use crate::role_choices;
use crate::steer::{bounded_reason, SteerAnswer, SteerRequest, SteerRoutes, STEER_ANSWER_TIMEOUT};
use crate::tool_audit::ToolAudit;
use orchestrator_agents::cli_compat::{
    CliHelp, CompatibilityCache, CompatibilityError, Executable,
};
use orchestrator_agents::copilot_adapter::FUSION_TIER_FLAG;
use orchestrator_agents::omp::{
    build_omp_catalog, locate_omp, parse_login_providers, probe_omp_models, ResolvedOmp,
};
use orchestrator_agents::workflow_agent::{self, WorkflowAgent};
use orchestrator_agents::{
    locate_program, pi_catalog, resume_refusal, task_session, AgentAdapter, AgentCatalog,
    AgentError, AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest, ClaudeCodeAdapter,
    CodexAdapter, CopilotAdapter, CopilotRun, CopilotSignIn, TaskSession, COPILOT_AGENT,
};
use orchestrator_agents::{OmpSource, OMP_AGENT};
use orchestrator_cloud::limits::{
    CLOUD_MAX_CONCURRENT_RUNS, CLOUD_MAX_QUEUED_TASKS, CLOUD_OVERRIDE_CEILING_FACTOR,
    CLOUD_SOURCE_MAX_BYTES,
};
use orchestrator_cloud::submit::{is_target, is_toolchain_profile};
use orchestrator_core::assignment_profile::AgentSource;
use orchestrator_core::battery::{BatteryReading, LowBatteryThreshold};
use orchestrator_core::cli_permission::{CliGuardPolicy, CliGuardProjection, CliRole};
use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget, ModelSelection, TaskKind};
use orchestrator_core::mcp_server::McpServerRecord;
use orchestrator_core::permission::{PermissionLevel, TASK_DEFAULT_PERMISSION};
use orchestrator_core::records::Workspace;
use orchestrator_core::scheduler::{Scheduler, SchedulerLimits, SchedulerSnapshot, TaskSnapshot};
use orchestrator_core::task::{
    Attempt, AttemptState, Session, SessionState, TaskEvent, TaskState, WaitReason,
};
use orchestrator_core::worker_status::{
    self as status_rules, pull_request_report, Progress, PullRequestReport, Settlement, StatusLine,
    StatusVerb, MAX_QUESTIONS_PER_WAIT,
};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_engine::candidate_stamp::{stamp_worktree_candidate, StampError};
use orchestrator_engine::reconcile::reconcile_before_scheduling_with;
use orchestrator_engine::verify::{pending_verifications, verify_attempt_bound, Verified};
use orchestrator_git::commit_trailers::{require_branch, CandidateTrailers, TrailerError};
use orchestrator_git::{
    create_task_worktree, release_task_worktree, reopen_task_worktree, slot_attached_to,
    BranchPrefix, Error as GitError, Released, Repository, SlotDirs, Treehouse,
};
use orchestrator_runtime::process_tree::{kill_tree, KillReport, RunMarker, RUN_MARKER_ENV};
use orchestrator_runtime::reconcile::{
    capture_exact_process_identity, capture_process_identity, ProcessIdentity,
};
use orchestrator_store::{
    CancellationOwner, CancellationStatus, SqliteStore, Store, StoreError, TaskRecord,
    UsageReceipt, UsageSource, WaitError, WorkerQuestion,
};
use output_ring::{EndOnDrop, OutputStore, Stream};
use worker_status::StatusTail;

use crate::api::harness_check::Scratch;
use crate::api::load::LoadHandle;
use crate::base_resolver::base_refspec;
use crate::turn_command::TurnCommand;
use orchestrator_ipc::RpcError;

const CODEX_AGENT: &str = "codex";

/// How long shutdown waits for interrupted verification runs to unregister.
const VERIFICATION_SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
/// How long shutdown waits for supervisor threads after their processes are stopped.
const SHUTDOWN_WORKER_WAIT: Duration = Duration::from_secs(5);
/// SIGTERM grace for one session's process tree before it is SIGKILLed.
pub(crate) const SESSION_STOP_GRACE: Duration = Duration::from_secs(3);
/// SIGTERM grace for a finished verification's leftover descendants.
const VERIFICATION_SWEEP_GRACE: Duration = Duration::from_secs(1);
const CLAUDE_AGENT: &str = "claude-code";
const BLOCKED_RETRY: Duration = Duration::from_secs(5);
const LOG: &str = "executor";
/// Under the data directory, one private directory per Copilot run.
pub(crate) const COPILOT_RUNS_DIR: &str = "copilot-runs";

/// The scheduler's worker limits, shared by every copy of the launch settings so `settings.set` changes
/// the limit the executor enforces at its next pass (DPES-1105). The saved pair is read at startup in
/// `DaemonApi::with_config`.
#[derive(Clone)]
pub(crate) struct WorkerLimits(Arc<Mutex<SchedulerLimits>>);

impl Default for WorkerLimits {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(SchedulerLimits::default())))
    }
}

impl WorkerLimits {
    pub(crate) fn get(&self) -> SchedulerLimits {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn set(&self, limits: SchedulerLimits) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = limits;
    }
}

/// The instant a scheduling pass reads for the load gate and the overflow dwell (DPES-1296). Production reads the system
/// clock; a test supplies its own instant.
#[derive(Clone)]
pub(crate) struct PassClock(Arc<dyn Fn() -> Instant + Send + Sync>);

impl PassClock {
    pub(crate) fn system() -> Self {
        Self(Arc::new(Instant::now))
    }

    /// A clock that reads `now`. Tests move the dwell by hand (DPES-1296).
    #[cfg(test)]
    pub(crate) fn from_fn(now: impl Fn() -> Instant + Send + Sync + 'static) -> Self {
        Self(Arc::new(now))
    }

    pub(crate) fn now(&self) -> Instant {
        (self.0)()
    }
}

/// The machine hold an admission deferral names, for the four causes overflow covers (DPES-1296).
fn admission_hold(
    decision: &orchestrator_host_metrics::Decision,
) -> Option<orchestrator_core::overflow::MachineHold> {
    use orchestrator_core::overflow::{MachineHold, OverflowCause};
    use orchestrator_host_metrics::ReasonCode;
    let cause = match decision.reason_code {
        ReasonCode::CpuOverThreshold => OverflowCause::CpuOverThreshold,
        ReasonCode::MemoryOverThreshold => OverflowCause::MemoryOverThreshold,
        ReasonCode::DiskOverThreshold => OverflowCause::DiskOverThreshold,
        ReasonCode::RunningAgentsAtLimit => OverflowCause::RunningAgentsAtLimit,
        ReasonCode::Admitted | ReasonCode::AdmittedMetricUnknown => return None,
    };
    let breach = decision
        .breaches
        .iter()
        .find(|breach| breach.reason_code == decision.reason_code)?;
    Some(MachineHold {
        cause,
        observed: breach.observed,
        limit: breach.threshold,
    })
}

/// Launch settings. `*_program` overrides the executable resolved from PATH.
#[derive(Clone)]
pub(crate) struct ExecutorConfig {
    pub(crate) worktrees_root: PathBuf,
    /// Data directory holding `config/branch-prefix`, read at every launch.
    pub(crate) data_dir: PathBuf,
    /// The `user.id` the audit export carries for the home's user, read once at daemon start. `None` when
    /// export is off. A delivery names this identity, so the body matches what the running exporter emits.
    pub(crate) export_user_id: Option<String>,
    pub(crate) codex_program: Option<PathBuf>,
    pub(crate) claude_program: Option<PathBuf>,
    #[allow(dead_code)]
    pub(crate) pi_program: Option<PathBuf>,
    pub(crate) copilot_program: Option<PathBuf>,
    pub(crate) omp_program: Option<PathBuf>,
    /// The bundled treehouse program that leases each task's worktree.
    pub(crate) treehouse_program: PathBuf,
    /// Pool directories (`<pool>/<repo>-<hex>/<slot>/<repo>`) whose work trees are registered as
    /// projects: the app's own pool and the user's `~/.treehouse`.
    pub(crate) treehouse_pools: Vec<PathBuf>,
    /// Whether Copilot runs pass `--max-ai-credits`, a soft cap. Off unless the
    /// daemon starts with `AGENT_ORCH_COPILOT_CREDIT_CAP=1` (DPES-1105 O2).
    pub(crate) copilot_credit_cap: bool,
    /// Copilot sign-in state for this daemon session. Shared by the catalog,
    /// the explicit check, and every Copilot run.
    pub(crate) copilot_sign_in: Arc<CopilotSignIn>,
    /// The OMP providers signed in when the last definitive OMP catalog was read, so a sign-in check
    /// that finds the same ones keeps that catalog. `None` until such a read.
    pub(crate) omp_signed_in: Arc<Mutex<Option<BTreeSet<String>>>>,
    pub(crate) compatibility: Arc<CompatibilityCache>,
    pub(crate) limits: WorkerLimits,
    /// Serializes `work_paused` updates against local launches/resumes and cloud claims.
    pub(crate) work_pause_gate: Arc<Mutex<()>>,
    /// Host-resource thresholds checked before each start; all off by default.
    pub(crate) admission: AdmissionConfig,
    /// The battery the low-battery pause reads. `None` reads this machine's battery (see `battery`).
    pub(crate) battery_source: Option<BatterySource>,
    /// How long one battery reading serves the scheduler's decisions. Tests set it to zero to read on every decision.
    pub(crate) battery_sample_ttl: Duration,
    pub(crate) poll: Duration,
    #[cfg(test)]
    pub(crate) wait_for_exit_before_identity: bool,
    /// Upper bound for one `agents.capabilities` probe of an agent binary.
    pub(crate) probe_timeout: Duration,
    /// Upper bound for one harness check's run. Its agent is cancelled when this passes.
    pub(crate) harness_check_timeout: Duration,
    /// Parent of each harness check's scratch directory. The check removes it before it reports.
    pub(crate) harness_check_scratch_root: PathBuf,
    /// Where failures and recovery actions are reported (stderr in the daemon).
    pub(crate) diagnostics: Diagnostics,
    /// Upper bound for each CLI probe of a catalog read. Reads run in the
    /// background, so a slow CLI gets the launch bound and its catalog is cached.
    pub(crate) catalog_timeout: Duration,
    /// How long a caller waits for a catalog read before it is told the
    /// catalog is not known yet. Must stay well under the 2 s client I/O
    /// timeout. The read itself continues in the background and fills the
    /// cache for the retry.
    pub(crate) catalog_wait: Duration,
    /// How long a definitive catalog read is considered fresh before a
    /// background refresh is started. Stale entries are still served while the
    /// refresh runs.
    pub(crate) catalog_ttl: Duration,
    /// The machine load gate the scheduler pass asks before it starts a task.
    pub(crate) load: Arc<LoadHandle>,
    /// Whether the host sampler feeds `load`. Off in unit tests, and off when the
    /// daemon starts with `AGENT_ORCH_LOAD_GATE=off`, so a spawned test daemon
    /// does not read the real machine's load.
    pub(crate) load_feed: bool,
    /// The clock a scheduling pass reads for the load gate and the overflow dwell. Tests replace it.
    pub(crate) clock: PassClock,
    /// Finds the bundled pstack workflow agent each attempt runs as. Tests inject a fixture.
    pub(crate) locate_workflow_agent: fn() -> Option<WorkflowAgent>,
    /// Fetches a pull request branch from its endpoint and returns the commit it resolves to. Tests inject a
    /// fixture, since the real fetch needs the network (DPES-1295).
    pub(crate) fetch_pull_request_branch:
        fn(&orchestrator_git::Repository, &str, &str) -> Result<String, orchestrator_git::Error>,
    /// Agents that reported a provider limit, so a role's backup takes over (DPES-1106).
    pub(crate) provider_limits: Arc<ProviderLimits>,
    /// Steer routes of the running sessions. The API takes their writer claims and sends steers;
    /// each session's monitor answers them (DPES-1095).
    pub(crate) steer: Arc<SteerRoutes>,
    /// The one motif-mcao-cloud service the `cloud.*` methods may reach (DPES-881).
    pub(crate) cloud: CloudConfig,
    /// The cloud run settings a run needs beyond the origin and invoker. Until the daemon sets them, a
    /// cloud task fails before any upload (DPES-882).
    pub(crate) cloud_run: Result<CloudRunSettings, CloudRunSettingsError>,
    /// Operator permission to send prepared dependency bundles with explicit GitHub reference runs.
    pub(crate) cloud_reference_dependencies: bool,
    /// The cloud caps in effect (DPES-882).
    pub(crate) cloud_caps: CloudCaps,
    /// Cloud tasks an upload holds (DPES-882), from a dispatch worker or a manual submit. Every clone of
    /// this config shares the set, so both paths count the same uploads against the bound.
    pub(crate) cloud_uploads: Arc<Mutex<BTreeSet<String>>>,
    /// Daemon-wide cloud dispatch hold recorded on retryable sign-in or reachability refusals
    /// (`cloud_sign_in_required`, `github_unreachable`) so dispatch backs off instead of running
    /// `gcloud` every tick and callers can see why cloud tasks stay queued.
    pub(crate) cloud_dispatch_hold: Arc<CloudDispatchHold>,
}

/// How long cloud dispatch backs off after a daemon-wide retryable refusal (`cloud_sign_in_required`,
/// `github_unreachable`), matching `GITHUB_SOURCE_RETRY`.
pub(crate) const CLOUD_DISPATCH_RETRY_BACKOFF: Duration = Duration::from_secs(60);

/// Daemon-wide cloud dispatch hold shared across `ExecutorConfig` clones.
#[derive(Debug, Default)]
pub(crate) struct CloudDispatchHold(Mutex<CloudDispatchHoldState>);

#[derive(Debug, Default)]
struct CloudDispatchHoldState {
    sign_in_revision: u64,
    entry: Option<CloudDispatchHoldEntry>,
    repair_entry: Option<CloudDispatchHoldEntry>,
}

#[derive(Clone, Copy, Debug)]
struct CloudDispatchHoldEntry {
    code: &'static str,
    recorded_at: Instant,
}

impl CloudDispatchHold {
    pub(crate) fn record(&self, code: &'static str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).entry =
            Some(CloudDispatchHoldEntry {
                code,
                recorded_at: Instant::now(),
            });
    }

    #[cfg(test)]
    pub(crate) fn record_at(&self, code: &'static str, recorded_at: Instant) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).entry =
            Some(CloudDispatchHoldEntry { code, recorded_at });
    }

    pub(crate) fn clear(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).entry = None;
    }

    pub(crate) fn clear_after_success(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Self::advance_sign_in_revision(&mut state);
        state.entry = None;
    }

    pub(crate) fn verified_sign_in(&self) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Self::advance_sign_in_revision(&mut state);
        if state
            .entry
            .is_some_and(|entry| entry.code == "cloud_sign_in_required")
        {
            state.entry = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn sign_in_revision(&self) -> u64 {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sign_in_revision
    }

    pub(crate) fn record_sign_in_required_if_revision(&self, revision: u64) -> bool {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.sign_in_revision != revision {
            return false;
        }
        state.entry = Some(CloudDispatchHoldEntry {
            code: "cloud_sign_in_required",
            recorded_at: Instant::now(),
        });
        true
    }

    fn advance_sign_in_revision(state: &mut CloudDispatchHoldState) {
        state.sign_in_revision = state
            .sign_in_revision
            .checked_add(1)
            .expect("cloud sign-in revision exhausted");
    }

    pub(crate) fn record_repair(&self, code: &'static str) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).repair_entry =
            Some(CloudDispatchHoldEntry { code, recorded_at: Instant::now() });
    }

    pub(crate) fn clear_repair(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).repair_entry = None;
    }

    pub(crate) fn code(&self) -> Option<&'static str> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.entry.or_else(|| state.repair_entry.filter(|entry| {
            entry.recorded_at.elapsed() < CLOUD_DISPATCH_RETRY_BACKOFF
        })).map(|entry| entry.code)
    }

    pub(crate) fn repair_is_backing_off(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).repair_entry
            .is_some_and(|entry| entry.recorded_at.elapsed() < CLOUD_DISPATCH_RETRY_BACKOFF)
    }

    pub(crate) fn is_backing_off(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry
            .is_some_and(|entry| entry.recorded_at.elapsed() < CLOUD_DISPATCH_RETRY_BACKOFF)
    }
}

/// The cloud control origin, the invoker service account, and the storage bucket, each read once
/// from the daemon's own environment, which an agent process cannot set. An unset origin refuses every
/// `cloud.*` call. An unset invoker mints each token from the caller's gcloud sign-in. An unset bucket refuses
/// every signed upload and download.
#[derive(Clone, Debug, Default)]
pub(crate) struct CloudConfig {
    pub(crate) origin: Option<String>,
    pub(crate) invoker: Option<String>,
    pub(crate) bucket: Option<String>,
}

impl CloudConfig {
    fn from_env() -> Self {
        let read = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        Self {
            origin: read("AGENT_ORCH_CLOUD_ORIGIN"),
            invoker: read("AGENT_ORCH_CLOUD_INVOKER"),
            bucket: read("AGENT_ORCH_CLOUD_BUCKET"),
        }
    }
}

/// The cloud run settings a run needs beyond the origin and invoker: the target, an optional toolchain profile, and
/// whether a run names its requester (DPES-741). The daemon reads them from its environment at startup and a caller
/// never sets them. A value that is missing or invalid is kept as its error, which refuses each launch by name (DPES-882).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloudRunSettings {
    pub(crate) target: String,
    /// The profile every run is submitted with. Unset, each run derives its profile from the tree it runs (DPES-1032).
    pub(crate) toolchain_profile: Option<String>,
    /// Whether each run names the home requester and its request id, which the worker writes as commit trailers. Only a
    /// controller that accepts those fields may run with it on.
    pub(crate) attribution: bool,
}

/// A cloud run setting the daemon's environment does not supply, or supplies invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CloudRunSettingsError {
    Missing(&'static str),
    Invalid(&'static str),
}

const CLOUD_TARGET_ENV: &str = "AGENT_ORCH_CLOUD_TARGET";
const CLOUD_TOOLCHAIN_PROFILE_ENV: &str = "AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE";
/// `1` turns attribution on; unset or `0` leaves it off; any other value refuses every cloud launch by name.
const CLOUD_ATTRIBUTION_ENV: &str = "AGENT_ORCH_CLOUD_ATTRIBUTION";

impl CloudRunSettings {
    /// Reads and validates the settings with the client's rules. Nothing here panics: the daemon starts whether or not
    /// they are set, and each launch is refused until the target and attribution are valid. An unset toolchain profile
    /// is not an error: each run derives its own.
    pub(crate) fn from_env() -> Result<Self, CloudRunSettingsError> {
        let read = |name: &'static str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .ok_or(CloudRunSettingsError::Missing(name))
        };
        let target = read(CLOUD_TARGET_ENV)?;
        if !is_target(&target) {
            return Err(CloudRunSettingsError::Invalid(CLOUD_TARGET_ENV));
        }
        let toolchain_profile = match std::env::var(CLOUD_TOOLCHAIN_PROFILE_ENV) {
            Err(std::env::VarError::NotPresent) => None,
            Ok(value) if value.is_empty() => None,
            Ok(value) if is_toolchain_profile(&value) => Some(value),
            Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
                return Err(CloudRunSettingsError::Invalid(CLOUD_TOOLCHAIN_PROFILE_ENV))
            }
        };
        let attribution = match std::env::var(CLOUD_ATTRIBUTION_ENV) {
            Err(std::env::VarError::NotPresent) => false,
            Ok(value) if value == "0" => false,
            Ok(value) if value == "1" => true,
            Ok(_) | Err(std::env::VarError::NotUnicode(_)) => {
                return Err(CloudRunSettingsError::Invalid(CLOUD_ATTRIBUTION_ENV))
            }
        };
        Ok(Self {
            target,
            toolchain_profile,
            attribution,
        })
    }
}

/// The cloud caps in effect (DPES-882): the named defaults, with the two counts overridable from the
/// daemon's environment. The source limit is not overridable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CloudCaps {
    pub(crate) max_concurrent: usize,
    pub(crate) max_queued: usize,
    pub(crate) source_max_bytes: u64,
}

impl Default for CloudCaps {
    fn default() -> Self {
        Self {
            max_concurrent: CLOUD_MAX_CONCURRENT_RUNS,
            max_queued: CLOUD_MAX_QUEUED_TASKS,
            source_max_bytes: CLOUD_SOURCE_MAX_BYTES,
        }
    }
}

impl CloudCaps {
    /// Reads the count overrides from the daemon environment. An unset name keeps its default; any
    /// other value must be a whole number from 1 to the default times `CLOUD_OVERRIDE_CEILING_FACTOR`,
    /// or the daemon refuses to start.
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::from_vars(|name| std::env::var(name))
    }

    /// [`Self::from_env`] over any variable reader, so validation needs no process environment.
    pub(crate) fn from_vars(
        read: impl Fn(&str) -> Result<String, std::env::VarError>,
    ) -> Result<Self, String> {
        let defaults = Self::default();
        Ok(Self {
            max_concurrent: count_override(
                &read,
                "AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS",
                defaults.max_concurrent,
            )?,
            max_queued: count_override(
                &read,
                "AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS",
                defaults.max_queued,
            )?,
            ..defaults
        })
    }
}

/// One count override: unset keeps `default`; a set value is accepted only in `1..=default * CEILING`.
fn count_override(
    read: &impl Fn(&str) -> Result<String, std::env::VarError>,
    name: &str,
    default: usize,
) -> Result<usize, String> {
    let ceiling = default * CLOUD_OVERRIDE_CEILING_FACTOR;
    let refused = || format!("{name} must be a whole number from 1 to {ceiling}");
    match read(name) {
        Err(std::env::VarError::NotPresent) => Ok(default),
        Ok(text) => text
            .parse::<usize>()
            .ok()
            .filter(|value| (1..=ceiling).contains(value))
            .ok_or_else(refused),
        Err(std::env::VarError::NotUnicode(_)) => Err(refused()),
    }
}

/// Where a task reads for the local scheduler (DPES-882). Only a local task keeps its state. A cloud
/// task reads as `Created`: never startable, never counted against a local worker, and unsatisfied as
/// a dependency until it succeeds, which keeps `Succeeded` so its dependents can start.
pub(crate) fn local_scheduler_state(task: &TaskRecord) -> TaskState {
    match task.contract.execution_target {
        Some(ExecutionTarget::Local) => task.state,
        _ if task.state == TaskState::Succeeded => TaskState::Succeeded,
        _ => TaskState::Created,
    }
}

/// The tasks the scheduler may continue this pass: each waiting task with a reply to deliver
/// (DPES-1108 phase 4), and each finished task whose pull request a babysit session keeps (DPES-1295).
fn continuable_tasks(store: &SqliteStore) -> Result<BTreeSet<String>, StoreError> {
    let mut ids = store.tasks_ready_to_resume()?;
    ids.extend(store.tasks_ready_to_babysit()?);
    Ok(ids)
}

/// The records the local scheduler reads (DPES-882): every local task, each cloud task a local task depends on,
/// and each cloud task whose babysit is ready or live (DPES-1295), looked up by id, so the cloud backlog is never
/// loaded. A dependency with no record cannot satisfy its task, so it is left out.
pub(crate) fn local_scheduler_records(store: &SqliteStore) -> Result<Vec<TaskRecord>, StoreError> {
    let mut records = store.list_local_tasks()?;
    let local: BTreeSet<String> = records
        .iter()
        .map(|task| task.contract.id.clone())
        .collect();
    // A finished cloud task has no local dependent, yet its babysit needs its record (DPES-1295).
    let mut babysits = store.tasks_ready_to_babysit()?;
    babysits.extend(store.finished_tasks_with_live_session()?);
    let cloud_dependencies: BTreeSet<String> = records
        .iter()
        .flat_map(|task| task.contract.dependencies.iter())
        .chain(babysits.iter())
        .filter(|id| !local.contains(id.as_str()))
        .cloned()
        .collect();
    for id in cloud_dependencies {
        match store.get(&id) {
            Ok(mut record) => {
                if record.state != TaskState::Succeeded {
                    record.state = TaskState::Created;
                }
                records.push(record);
            }
            Err(StoreError::NotFound(_) | StoreError::InvalidTaskId(_)) => {}
            Err(error) => return Err(error),
        }
    }
    records.sort_by(|left, right| left.contract.id.cmp(&right.contract.id));
    Ok(records)
}

/// No client waits on a launch, so its catalog check can wait for a slow CLI.
const LAUNCH_CATALOG_TIMEOUT: Duration = Duration::from_secs(120);

/// A harness check's run is cancelled after this long. A trivial task finishes in minutes, so
/// this only bounds a stuck run.
pub(crate) const HARNESS_CHECK_TIMEOUT: Duration = Duration::from_secs(600);

/// Replaces control characters in text taken from a request so it cannot
/// forge or hide log lines.
pub(crate) fn log_safe(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

impl ExecutorConfig {
    pub(crate) fn locate_agent(&self, agent: &str) -> Option<PathBuf> {
        match agent {
            CODEX_AGENT => CodexAdapter::new()
                .with_program(self.codex_program.as_deref().unwrap_or(Path::new("codex")))
                .locate(),
            CLAUDE_AGENT => ClaudeCodeAdapter::new()
                .with_program(
                    self.claude_program
                        .as_deref()
                        .unwrap_or(Path::new("claude")),
                )
                .locate(),
            COPILOT_AGENT => CopilotAdapter::new()
                .with_program(
                    self.copilot_program
                        .as_deref()
                        .unwrap_or(Path::new("copilot")),
                )
                .locate(),
            OMP_AGENT => self.omp_executable(),
            _ => None,
        }
    }

    pub(crate) async fn help_for(
        &self,
        agent: &str,
        program: &Path,
        executable: &Executable,
    ) -> Option<Arc<CliHelp>> {
        self.compatibility
            .help(agent, program, executable, self.probe_timeout)
            .await
    }

    pub(crate) async fn help_for_launch(
        &self,
        agent: &str,
        program: &Path,
        executable: &Executable,
        fusion: bool,
    ) -> Option<Arc<CliHelp>> {
        if fusion {
            self.compatibility
                .fusion_help(program, executable, self.probe_timeout)
                .await
        } else {
            self.help_for(agent, program, executable).await
        }
    }

    pub(crate) async fn check_launch(
        &self,
        agent: &str,
        program: &Path,
        executable: &Executable,
        args: &[String],
    ) -> Result<(), CompatibilityError> {
        let fusion = agent == COPILOT_AGENT && args.iter().any(|arg| arg == FUSION_TIER_FLAG);
        self.help_for_launch(agent, program, executable, fusion)
            .await
            .ok_or(CompatibilityError::Unconfirmed)?
            .check(agent, args)
    }

    /// The workflow agent the installed CLI for `agent` can take, and the flag it lacks when it
    /// cannot. A CLI whose help lacks one of these flags cannot run the agent, so the attempt
    /// launches plain. Codex takes the agent through `-c`, which every Codex CLI offers. Without
    /// help (the probe failed) the agent is kept, and the launch check refuses the CLI.
    pub(crate) async fn offered_workflow_agent(
        &self,
        agent: &str,
        program: &Path,
        executable: &Executable,
        workflow_agent: Option<WorkflowAgent>,
    ) -> (Option<WorkflowAgent>, Option<&'static str>) {
        let Some(workflow_agent) = workflow_agent else {
            return (None, None);
        };
        if !matches!(agent, CLAUDE_AGENT | COPILOT_AGENT) {
            return (Some(workflow_agent), None);
        }
        let Some(help) = self.help_for(agent, program, executable).await else {
            return (Some(workflow_agent), None);
        };
        let required: &[&str] = if agent == COPILOT_AGENT {
            &["--add-dir", "--agent"]
        } else {
            &["--plugin-dir", "--agent"]
        };
        match required.iter().copied().find(|flag| !help.offers(flag)) {
            Some(flag) => (None, Some(flag)),
            None => (Some(workflow_agent), None),
        }
    }

    /// The OMP program the daemon runs, with where it came from.
    pub(crate) fn resolved_omp(&self) -> Option<ResolvedOmp> {
        resolve_omp_program(self.omp_program.as_deref(), locate_omp())
    }

    /// The OMP program the daemon runs, when its file exists.
    fn omp_executable(&self) -> Option<PathBuf> {
        self.resolved_omp()
            .map(|resolved| resolved.program)
            .filter(|program| program.is_file())
    }

    /// Reads OMP's models and sign-in state. The models come only from providers that are signed in.
    async fn omp_catalog(&self, working_dir: &Path, limit: Duration) -> AgentCatalog {
        let Some(program) = self.omp_executable() else {
            return AgentCatalog::unknown(OMP_AGENT, "the omp executable was not found");
        };
        let login = async {
            let answer = tokio::time::timeout(
                limit,
                omp_login_providers(program.clone(), working_dir.to_owned()),
            )
            .await;
            answer.ok()?.ok()?.as_ref().and_then(parse_login_providers)
        };
        let (models, providers) =
            tokio::join!(probe_omp_models(&program, working_dir, limit), login);
        let signed_in = providers.as_deref().map(omp_signed_in_ids);
        let catalog = build_omp_catalog(models, providers);
        // Only a definitive catalog is cached, so only its sign-ins describe the cached one.
        if catalog.is_definitive() {
            *self
                .omp_signed_in
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = signed_in;
        }
        catalog
    }

    /// Reads one agent's catalog from its installed CLI. An agent the daemon
    /// cannot launch with a selection is reported `unsupported`.
    pub(crate) async fn read_catalog(
        &self,
        agent: &str,
        working_dir: &Path,
        limit: Duration,
    ) -> AgentCatalog {
        match agent {
            CODEX_AGENT => {
                let mut adapter = CodexAdapter::new();
                if let Some(program) = &self.codex_program {
                    adapter = adapter.with_program(program);
                }
                adapter.catalog(working_dir, limit).await
            }
            CLAUDE_AGENT => {
                let mut adapter = ClaudeCodeAdapter::new();
                if let Some(program) = &self.claude_program {
                    adapter = adapter.with_program(program);
                }
                adapter.catalog(working_dir, limit).await
            }
            "pi" => pi_catalog(),
            COPILOT_AGENT => {
                let mut adapter = CopilotAdapter::new();
                if let Some(program) = &self.copilot_program {
                    adapter = adapter.with_program(program);
                }
                adapter
                    .catalog(limit, &self.copilot_sign_in.snapshot())
                    .await
            }
            OMP_AGENT => self.omp_catalog(working_dir, limit).await,
            other => AgentCatalog::unsupported_agent(
                other,
                "the daemon has no launcher for this agent, so selection is unsupported",
            ),
        }
    }
}

/// The OMP program that runs and where it came from. `configured` is the daemon's `omp_program`, which
/// already folds in the `AGENT_ORCH_OMP_PROGRAM` override and the located binary. It keeps the source
/// `located` reports only when both name the same file; any other program is an override.
pub(crate) fn resolve_omp_program(
    configured: Option<&Path>,
    located: Option<ResolvedOmp>,
) -> Option<ResolvedOmp> {
    match (configured, located) {
        (None, located) => located,
        (Some(program), Some(found)) if found.program.as_path() == program => Some(found),
        (Some(program), _) => Some(ResolvedOmp {
            program: program.to_path_buf(),
            source: OmpSource::Override,
        }),
    }
}

/// The ids of the signed-in providers among `providers`.
pub(crate) fn omp_signed_in_ids(
    providers: &[orchestrator_agents::omp::LoginProviderStatus],
) -> BTreeSet<String> {
    providers
        .iter()
        .filter(|provider| provider.authenticated)
        .map(|provider| provider.id.clone())
        .collect()
}

/// Asks an OMP program for its login providers over RPC and returns the response data. The sign-in
/// check and the catalog read both use it, so they report the same providers.
pub(crate) async fn omp_login_providers(
    program: PathBuf,
    working_dir: PathBuf,
) -> orchestrator_agents::Result<Option<serde_json::Value>> {
    let adapter = orchestrator_agents::OmpAdapter::with_program(program.clone());
    let mut handle = adapter
        .spawn_omp(
            AgentLaunchRequest {
                program,
                args: vec!["--approval-mode".to_owned(), "always-ask".to_owned()],
                working_dir,
                git_guard: orchestrator_runtime::GitGuard::None,
            },
            orchestrator_agents::OmpMode::RpcUi,
        )
        .await?;
    let response = handle
        .send_command(serde_json::json!({ "type": "get_login_providers" }))
        .await?;
    // Close stdin and wait briefly for OMP to exit cleanly before falling back to
    // SIGTERM/SIGKILL so the probe does not pay CANCEL_GRACE + EXIT_SWEEP_GRACE on every read.
    if !matches!(
        tokio::time::timeout(Duration::from_millis(500), handle.wait()).await,
        Ok(Ok(_))
    ) {
        let _ = handle.cancel().await;
        let _ = handle.wait().await;
    }
    Ok(response.data)
}

/// Whether the host sampler feeds the load gate. Read once, from the daemon's own
/// environment, which an agent process cannot set (DPES-1105 Q17).
pub(crate) fn load_feed_enabled(setting: Option<&str>, under_test: bool) -> bool {
    !under_test && setting != Some("off")
}

impl ExecutorConfig {
    pub(crate) fn for_data_dir(data_dir: &Path) -> Self {
        let diagnostics = Diagnostics::stderr();
        let load_setting = std::env::var("AGENT_ORCH_LOAD_GATE").ok();
        let load_feed = load_feed_enabled(load_setting.as_deref(), cfg!(test));
        if !cfg!(test) && !load_feed {
            diagnostics.warn(LOG, "load_gate_feed_disabled", &[("source", "environment")]);
        }
        Self {
            worktrees_root: data_dir.join("worktrees"),
            data_dir: data_dir.to_path_buf(),
            export_user_id: None,
            codex_program: std::env::var_os("AGENT_ORCH_CODEX_PROGRAM").map(PathBuf::from),
            claude_program: std::env::var_os("AGENT_ORCH_CLAUDE_PROGRAM").map(PathBuf::from),
            pi_program: std::env::var_os("AGENT_ORCH_PI_PROGRAM").map(PathBuf::from),
            copilot_program: std::env::var_os("AGENT_ORCH_COPILOT_PROGRAM").map(PathBuf::from),
            // Release builds ignore the override, as `locate_omp` does (see `resolve_omp_for_mode`).
            omp_program: std::env::var_os("AGENT_ORCH_OMP_PROGRAM")
                .filter(|v| !v.is_empty() && cfg!(debug_assertions))
                .map(PathBuf::from)
                .or_else(|| orchestrator_agents::omp::locate_omp().map(|r| r.program)),
            treehouse_program: treehouse_program(),
            treehouse_pools: treehouse_pools(data_dir),
            copilot_credit_cap: std::env::var("AGENT_ORCH_COPILOT_CREDIT_CAP").as_deref()
                == Ok("1"),
            copilot_sign_in: Arc::default(),
            omp_signed_in: Arc::default(),
            limits: WorkerLimits::default(),
            // The daemon sets this from the validated environment at startup (main.rs).
            admission: AdmissionConfig::default(),
            battery_source: None,
            battery_sample_ttl: battery::SAMPLE_TTL,
            poll: Duration::from_millis(500),
            compatibility: Arc::default(),
            #[cfg(test)]
            wait_for_exit_before_identity: false,
            // Leaves headroom under the 2 s client I/O timeout.
            probe_timeout: Duration::from_millis(1500),
            harness_check_timeout: HARNESS_CHECK_TIMEOUT,
            harness_check_scratch_root: std::env::temp_dir(),
            diagnostics,
            catalog_timeout: LAUNCH_CATALOG_TIMEOUT,
            catalog_wait: Duration::from_millis(1100),
            catalog_ttl: Duration::from_secs(5 * 60),
            load: Arc::default(),
            load_feed,
            clock: PassClock::system(),
            locate_workflow_agent: workflow_agent::locate,
            fetch_pull_request_branch: orchestrator_git::branch_push::fetch_branch,
            provider_limits: Arc::default(),
            steer: Arc::default(),
            cloud: CloudConfig::from_env(),
            cloud_caps: CloudCaps::default(),
            cloud_uploads: Arc::default(),
            cloud_dispatch_hold: Arc::default(),
            cloud_run: CloudRunSettings::from_env(),
            cloud_reference_dependencies: std::env::var_os("AGENT_ORCH_CLOUD_REFERENCE_DEPENDENCIES")
                .as_deref() == Some(std::ffi::OsStr::new("1")),
            work_pause_gate: Arc::default(),
        }
    }
}

/// The bundled treehouse beside the daemon executable. Debug builds first honor
/// `AGENT_ORCH_TREEHOUSE_PROGRAM` and then PATH, as the agent programs do. Release
/// builds never run a path taken from the environment or PATH.
pub(crate) fn treehouse_program() -> PathBuf {
    let name = if cfg!(windows) {
        "treehouse.exe"
    } else {
        "treehouse"
    };
    if cfg!(debug_assertions) {
        if let Some(path) =
            std::env::var_os("AGENT_ORCH_TREEHOUSE_PROGRAM").filter(|v| !v.is_empty())
        {
            return PathBuf::from(path);
        }
        if let Some(found) = locate_program(Path::new(name)) {
            return found;
        }
    }
    // An empty path never spawns, so a missing sidecar fails the lease, never falls back to PATH.
    std::env::current_exe().map_or_else(|_| PathBuf::new(), |exe| exe.with_file_name(name))
}

/// The pools registered as projects. A reset profile does not re-import the old manual projects,
/// and unit tests never discover the developer's own pools.
fn treehouse_pools(data_dir: &Path) -> Vec<PathBuf> {
    if cfg!(test) {
        return Vec::new();
    }
    let app = data_dir.join("worktrees").join(".treehouse");
    if crate::factory_reset::has_completed(data_dir) {
        return vec![app];
    }
    let user = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".treehouse"));
    std::iter::once(app).chain(user).collect()
}

/// The treehouse binary the tests lease worktrees with, from `AGENT_ORCH_TREEHOUSE_PROGRAM`.
#[cfg(test)]
pub(crate) fn test_treehouse_program() -> PathBuf {
    std::env::var_os("AGENT_ORCH_TREEHOUSE_PROGRAM")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            panic!(
                "AGENT_ORCH_TREEHOUSE_PROGRAM is not set; fetch treehouse with \
                 `node apps/desktop/scripts/prepare-treehouse-sidecar.mjs --dest target/treehouse` \
                 and point the variable at the binary"
            )
        })
}

/// Admission gate for an idle shutdown: `false` while the daemon serves, `true` once an accepted
/// shutdown closed it. Work holds a read guard while it runs, and the shutdown decision takes the
/// write lock, so work either began before the decision (and vetoes it) or never begins.
pub(crate) type StopGate = Arc<RwLock<bool>>;

/// A read guard while the daemon still serves; `None` once the gate is closed.
pub(crate) fn serving(gate: &RwLock<bool>) -> Option<RwLockReadGuard<'_, bool>> {
    let guard = gate.read().unwrap_or_else(PoisonError::into_inner);
    (!*guard).then_some(guard)
}

/// Held while a task leases or reopens a slot, and while the retention pass checks and removes one,
/// so a slot is never leased in the middle of its removal.
pub(crate) type SlotGate = Arc<Mutex<()>>;

pub(crate) struct Executor {
    inner: Arc<Inner>,
    scheduler: Mutex<Option<JoinHandle<()>>>,
}

/// The scheduler thread holds its own reference to `inner`, so without this it would outlive the
/// executor and keep running passes against a store that may be gone. It is told to stop and not
/// joined: the drop may run on any thread, and the pass in progress ends on its own.
/// [`Executor::shutdown`] is still the full stop, which also ends sessions and waits for workers.
impl Drop for Executor {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.request_pass();
    }
}

/// The cloud reconciler's pass state (DPES-882 D3): one pass at a time, spaced by its interval,
/// the rowid the next pass starts after, and the import claims its workers hold.
#[derive(Default)]
pub(crate) struct CloudReconcile {
    pub(crate) polling: AtomicBool,
    pub(crate) delivery_checking: AtomicBool,
    pub(crate) last_started: Mutex<Option<Instant>>,
    pub(crate) cursor: Mutex<i64>,
    /// The `Verifying` cloud candidate the next pass reads after (DPES-882 approval gate).
    pub(crate) verifying: Mutex<i64>,
    pub(crate) imports: Arc<Mutex<BTreeSet<String>>>,
    /// Approved candidates whose checks run now, by task id (DPES-882 approval gate).
    pub(crate) checks: Arc<Mutex<BTreeSet<String>>>,
    /// Succeeded runs whose import has not started, in the order they were found (DPES-882).
    pub(crate) import_queue: Mutex<VecDeque<(String, String)>>,
    /// Granted candidates whose checks have not started, in the order they were granted (DPES-882).
    pub(crate) check_queue: Mutex<VecDeque<(String, String)>>,
    /// Import retries in a row per run, by task id. A run that keeps failing to import fails after a bound (DPES-882).
    pub(crate) import_retries: Mutex<BTreeMap<String, u32>>,
    /// The owner's GitHub source, read at most once per TTL by the overflow pass (DPES-1292).
    pub(crate) github_source: crate::api::cloud_source::GithubSourceCache,
}

pub(crate) struct Inner {
    pub(crate) store: Arc<SqliteStore>,
    pub(crate) config: ExecutorConfig,
    /// Cloud reconciler state (DPES-882 D3).
    pub(crate) cloud_reconcile: CloudReconcile,
    /// Leases every task worktree from the bundled pool.
    treehouse: Treehouse,
    /// True from a wake request until the next scheduling pass begins.
    dirty: Mutex<bool>,
    wake: Condvar,
    stop: AtomicBool,
    /// Why scheduling is blocked by the restart gate, if it is.
    blocked: Mutex<Option<String>>,
    /// Project that received the last start; mirrors the loop's fairness
    /// cursor so read models order the queue as the next pass would.
    cursor: Mutex<Option<String>>,
    /// Tasks the user forced to start. One pass takes them all, so a force is a one-shot: the
    /// task starts in that pass or stays queued for its real reason.
    forced: Mutex<BTreeSet<String>>,
    /// What running sessions are doing, updated by `monitor_agent`. Shared with the chat turns
    /// and the wake scheduler's stall check.
    board: Arc<ActivityBoard>,
    admission: AdmissionGate,
    /// Dwell clocks of the tasks a machine hold keeps local, across passes (DPES-1296).
    pub(crate) overflow: Mutex<orchestrator_core::overflow::HeldClocks>,
    low_battery: LowBatteryMonitor,
    /// What the last battery-held pass would start: whether queued work would start, the queue's pending count, and the
    /// journal sequence both were read at. None when no held pass recorded it (see `Inner::record_battery_work`).
    battery_work: Mutex<Option<(bool, usize, i64)>>,
    output: Arc<OutputStore>,
    /// Cancel flags of the verification runs in flight, keyed by task id.
    verifying: Mutex<BTreeMap<String, (Arc<AtomicBool>, RunMarker)>>,
    /// Control channels for resumable worker turns and active PR babysits.
    turn_commands: TurnCommandRegistry,
    /// Supervisor and resumed-verification threads that have started and not ended.
    workers: AtomicUsize,
    /// Babysits whose preparation runs on a worker thread and has not ended (DPES-1295). The scheduler counts each
    /// as holding a slot, and a babysit already here is not prepared again.
    babysit_claims: Mutex<BTreeSet<String>>,
    stop_gate: StopGate,
    /// Held while a slot is leased, and while the retention pass removes one (see `SlotGate`).
    slot_gate: SlotGate,
}

type TurnCommandRegistry = Mutex<HashMap<String, tokio::sync::mpsc::Sender<TurnCommand>>>;

struct WorkerTurnCommands<'a> {
    registry: &'a TurnCommandRegistry,
    sender: Option<tokio::sync::mpsc::Sender<TurnCommand>>,
    receiver: tokio::sync::mpsc::Receiver<TurnCommand>,
}

impl WorkerTurnCommands<'_> {
    fn register(&mut self, task_id: &str) {
        if let Some(sender) = self.sender.take() {
            lock(self.registry).insert(task_id.to_owned(), sender);
        }
    }
}

/// Counts one supervisor or verification thread in `Inner::workers` from before it is spawned
/// until it ends, so an idle shutdown never sees a gap between the hand-off and the thread.
struct WorkerSlot(Arc<Inner>);

impl WorkerSlot {
    fn new(inner: &Arc<Inner>) -> Self {
        inner.workers.fetch_add(1, Ordering::AcqRel);
        Self(inner.clone())
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.workers.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Executor {
    /// [`Self::start_gated`] with a gate nothing closes.
    #[cfg(test)]
    pub(crate) fn start(store: Arc<SqliteStore>, config: ExecutorConfig) -> Result<Self, String> {
        Self::start_gated(
            store,
            config,
            StopGate::default(),
            Arc::default(),
            SlotGate::default(),
        )
    }

    pub(crate) fn start_gated(
        store: Arc<SqliteStore>,
        config: ExecutorConfig,
        stop_gate: StopGate,
        board: Arc<ActivityBoard>,
        slot_gate: SlotGate,
    ) -> Result<Self, String> {
        let admission = AdmissionGate::new(
            config.admission.clone(),
            config.data_dir.clone(),
            config.diagnostics.clone(),
        );
        let low_battery = LowBatteryMonitor::new(
            config
                .battery_source
                .clone()
                .unwrap_or_else(battery::platform_source),
            config.diagnostics.clone(),
            config.battery_sample_ttl,
        );
        let treehouse = Treehouse::new(&config.treehouse_program, &config.data_dir)
            .map_err(|error| format!("cannot prepare treehouse: {error}"))?;
        let inner = Arc::new(Inner {
            store,
            config,
            treehouse,
            admission,
            overflow: Mutex::default(),
            low_battery,
            battery_work: Mutex::default(),
            dirty: Mutex::new(true),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            blocked: Mutex::new(None),
            cursor: Mutex::new(None),
            cloud_reconcile: CloudReconcile::default(),
            forced: Mutex::default(),
            board,
            output: Arc::default(),
            verifying: Mutex::default(),
            turn_commands: Mutex::default(),
            workers: AtomicUsize::new(0),
            babysit_claims: Mutex::default(),
            stop_gate,
            slot_gate,
        });
        // A weak reference: the gate outlives the executor and must not keep it alive.
        let weak = Arc::downgrade(&inner);
        inner.config.load.on_open(move || {
            if let Some(inner) = weak.upgrade() {
                inner.request_pass();
            }
        });
        let worker = inner.clone();
        let handle = thread::Builder::new()
            .name("executor-scheduler".into())
            .spawn(move || worker.run())
            .map_err(|error| format!("cannot start executor thread: {error}"))?;
        Ok(Self {
            inner,
            scheduler: Mutex::new(Some(handle)),
        })
    }

    /// The registry the wake scheduler's stall check reads.
    pub(crate) fn board(&self) -> Arc<ActivityBoard> {
        self.inner.board.clone()
    }

    /// The executor's shared state, for the daemon's own tests.
    #[cfg(test)]
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }

    /// Asks the scheduler to run a pass now (task admitted, retried, finished).
    pub(crate) fn wake(&self) {
        self.inner.request_pass();
    }

    /// Starts `task_id` in the next pass past the worker caps, the load gate and the admission
    /// check. The caller has checked that the task is queued and could start.
    pub(crate) fn force_start(&self, task_id: &str) {
        lock(&self.inner.forced).insert(task_id.to_owned());
        self.inner.request_pass();
    }

    /// Returns the treehouse slots of finished tasks to the pool. An in-place workspace
    /// holds no slot and is skipped. A dirty slot stays leased for inspection. Every
    /// outcome is logged; none reaches the caller.
    pub(crate) fn release_workspaces(&self, workspaces: &[Workspace]) {
        self.inner.release_workspaces(workspaces);
    }

    /// Interrupts the verification run of `task_id`, if one is in flight. The
    /// run records nothing; the caller settles the cancellation.
    pub(crate) fn cancel_verification(&self, task_id: &str) {
        if let Some((flag, _)) = lock(&self.inner.verifying).get(task_id) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    /// Sends a graceful mid-turn interrupt to a running task.
    pub(crate) fn interrupt_task(&self, task_id: &str) -> Result<(), RpcError> {
        let tx = lock(&self.inner.turn_commands).get(task_id).cloned();
        let Some(tx) = tx else {
            return Err(RpcError::Conflict);
        };
        tx.try_send(TurnCommand::Interrupt)
            .map_err(|_| RpcError::Conflict)
    }

    /// Sends a steer command to a running task; caller already queued the message.
    pub(crate) fn steer_task(&self, task_id: &str, _text: String) -> Result<(), RpcError> {
        let tx = lock(&self.inner.turn_commands).get(task_id).cloned();
        let Some(tx) = tx else {
            return Err(RpcError::Conflict);
        };
        tx.try_send(TurnCommand::Steer)
            .map_err(|_| RpcError::Conflict)
    }

    /// Whether the turn can take a command now. Ordinary workers register after their
    /// resumable session is known, so the caller can check before queuing a message.
    pub(crate) fn accepts_turn_command(&self, task_id: &str) -> bool {
        lock(&self.inner.turn_commands)
            .get(task_id)
            .is_some_and(|tx| !tx.is_closed() && tx.capacity() > 0)
    }

    /// True while a requested pass has not started, so the daemon cannot idle
    /// out between an admission and its launch.
    pub(crate) fn has_pending_pass(&self) -> bool {
        *lock(&self.inner.dirty)
    }

    /// True while a supervisor or verification thread is running.
    pub(crate) fn has_live_workers(&self) -> bool {
        self.inner.workers.load(Ordering::Acquire) != 0
    }

    /// The next scheduling pass's fairness cursor and whether the restart gate
    /// currently blocks every launch. Read-only; for the queue snapshot.
    pub(crate) fn dispatch_state(&self) -> (Option<String>, bool) {
        (
            lock(&self.inner.cursor).clone(),
            lock(&self.inner.blocked).is_some(),
        )
    }

    /// `admission` object for `host.metrics`: thresholds, last decision and
    /// deferred task ids.
    pub(crate) fn admission_json(&self) -> serde_json::Value {
        self.inner.admission.to_json()
    }

    /// Whether the host gate admits one more local delivery now, as it admits a launch. `None` when
    /// the running work cannot be counted, so the gate cannot say. Unknown configured resource
    /// readings are treated as not admitted so unknown never becomes a safe verdict.
    pub(crate) fn delivery_admitted(&self) -> Option<bool> {
        let inner = &*self.inner;
        let running = running_task_ids(&inner.store, &inner.config.diagnostics, "delivery")?;
        let decision = inner.admission.check(running.len());
        Some(decision.admitted && decision.unknown.is_empty())
    }
    /// Why new dispatch is held, given settings already read (see `Inner::dispatch_hold_for`).
    pub(crate) fn dispatch_hold_for(
        &self,
        settings: &orchestrator_store::OrchestratorSettings,
    ) -> Option<DispatchHold> {
        self.inner.dispatch_hold_for(settings)
    }

    /// The battery reading and whether the automatic low-battery pause would hold for `threshold`, for reporting. Takes
    /// no work-pause gate and moves no pause (DPES-1273).
    pub(crate) fn low_battery_readout(
        &self,
        threshold: Option<LowBatteryThreshold>,
    ) -> (BatteryReading, bool) {
        self.inner.low_battery.readout(threshold, Instant::now())
    }

    /// Why new dispatch is held, for reporting. Takes no work-pause gate and moves no pause, so a report never waits
    /// behind a launch that holds the gate while provisioning (see `Inner::reported_dispatch_hold`).
    pub(crate) fn reported_dispatch_hold(&self) -> Result<Option<DispatchHold>, StoreError> {
        self.inner.reported_dispatch_hold()
    }

    /// Whether a battery pause holds work the scheduler would start, as the last held pass recorded it. Answers from the
    /// record and the queue's counts only, never from the battery or the planner (see `Inner::battery_held_work_pending`).
    pub(crate) fn battery_held_work_pending(&self) -> bool {
        self.inner.battery_held_work_pending()
    }

    /// Whether the automatic low-battery pause holds, or may hold, for the current threshold. A manual pause is not the
    /// battery's to hold, so it answers false. Reads the settings, never the battery, and never waits on a read in
    /// progress; see `LowBatteryMonitor::may_hold`.
    pub(crate) fn battery_may_hold(&self) -> bool {
        self.inner
            .store
            .orchestrator_settings()
            .map_or(true, |settings| {
                !settings.work_paused
                    && self
                        .inner
                        .low_battery
                        .may_hold(settings.low_battery_threshold, Instant::now())
            })
    }

    /// Recent output of a session, read-only; see `output_ring.rs`.
    pub(crate) fn output(&self) -> &OutputStore {
        &self.inner.output
    }

    /// The restart-gate refusal currently blocking all launches, if any.
    /// Only the Unix-only executor tests read it.
    #[cfg(all(test, unix))]
    pub(crate) fn blocked_reason(&self) -> Option<String> {
        lock(&self.inner.blocked).clone()
    }

    /// Stops the daemon's work. Sets `stop`, ends the process tree of every
    /// unfinished session of a running task, interrupts verifications, and waits
    /// for the supervisor threads. Stopped sessions keep their records: the next
    /// start's reconcile gate records the interruption once their processes are gone.
    pub(crate) fn shutdown(&self) {
        let diag = &self.inner.config.diagnostics;
        match running_task_ids(&self.inner.store, diag, "shutdown") {
            Some(running) if running.is_empty() => {}
            running => {
                // An unreadable store is reported as unknown, never as no agents.
                let task_ids = running.map_or_else(|| "unknown".to_owned(), |ids| ids.join(","));
                diag.warn(
                    LOG,
                    "shutdown_with_running_agents",
                    &[
                        ("task_ids", &task_ids),
                        (
                            "recovery",
                            "agents are stopped before the daemon exits; the next start records the interruption and keeps their worktrees",
                        ),
                    ],
                );
            }
        }
        self.inner.stop.store(true, Ordering::SeqCst);
        self.inner.request_pass();
        // The scheduler stops launching once it sees `stop`. Joining it first means no session
        // can appear after the sweep below takes its snapshot.
        if let Some(handle) = lock(&self.scheduler).take() {
            let _ = handle.join();
        }
        self.inner.stop_running_agents();
        self.inner.interrupt_verifications();
        self.inner.wait_for_workers();
    }
}

/// Tasks whose cancellation owner is a live process other than this daemon, such
/// as a CLI run that holds its own agent. The daemon's own runs register their
/// owner with the daemon's PID, so they are not foreign. `None` when the owners
/// cannot be read, so nothing is stopped blind.
fn foreign_owned_tasks(store: &SqliteStore) -> Option<BTreeSet<String>> {
    use orchestrator_core::identity::ProcessClassification;
    use orchestrator_runtime::reconcile::observe_owner_process;

    let owners = store.open_cancellation_owners().ok()?;
    let own_pid = std::process::id();
    Some(
        owners
            .into_iter()
            .filter(|owner| {
                owner.exact_process_identity().is_some_and(|identity| {
                    identity.identity.pid != own_pid
                        && observe_owner_process(identity) == ProcessClassification::Alive
                })
            })
            .map(|owner| owner.task_id)
            .collect(),
    )
}

/// Ends one session's process tree from its recorded identity and run marker.
/// Returns `None` when the session recorded no process, so there was nothing to stop.
fn stop_session_tree(
    store: &SqliteStore,
    task_id: &str,
    session_id: &str,
) -> Option<(ProcessIdentity, KillReport)> {
    let Ok(Some((identity, marker))) = store.session_process(task_id, session_id) else {
        return None;
    };
    // A stored marker that does not parse is treated as no marker: the leader rule applies.
    let marker = marker.as_deref().and_then(RunMarker::parse);
    let report = kill_tree(marker.as_ref(), Some(identity), SESSION_STOP_GRACE);
    Some((identity, report))
}

/// Ids of local tasks recorded as Running, or `None` after logging why the store
/// could not be listed. Callers must not treat `None` as "nothing running".
fn running_task_ids(
    store: &SqliteStore,
    diagnostics: &Diagnostics,
    context: &str,
) -> Option<Vec<String>> {
    running_ids_from(store.list_local_tasks(), diagnostics, context)
}

fn running_ids_from(
    listing: Result<Vec<TaskRecord>, StoreError>,
    diagnostics: &Diagnostics,
    context: &str,
) -> Option<Vec<String>> {
    match listing {
        Ok(tasks) => Some(
            tasks
                .into_iter()
                .filter(|task| task.state == TaskState::Running)
                .map(|task| task.contract.id)
                .collect(),
        ),
        Err(error) => {
            diagnostics.error(
                LOG,
                "running_tasks_unreadable",
                &[
                    ("context", context),
                    ("error", &error.to_string()),
                    (
                        "effect",
                        "running agents cannot be listed; their state is reported as unknown",
                    ),
                ],
            );
            None
        }
    }
}

/// Ids in `before` that are no longer in `after`, or `None` when either
/// listing failed.
fn interrupted_between(before: Option<&[String]>, after: Option<&[String]>) -> Option<Vec<String>> {
    let (before, after) = (before?, after?);
    Some(
        before
            .iter()
            .filter(|id| !after.contains(id))
            .cloned()
            .collect(),
    )
}

fn join_or_unknown(ids: Option<&[String]>) -> String {
    ids.map_or_else(|| "unknown".to_owned(), |ids| ids.join(","))
}

/// Why new dispatch is held. A manual pause is reported ahead of a low battery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DispatchHold {
    Manual,
    LowBattery,
}

impl DispatchHold {
    /// The queue's `waiting_detail` for a task this hold keeps waiting.
    pub(crate) fn waiting_detail(self) -> &'static str {
        match self {
            Self::Manual => "work_paused",
            Self::LowBattery => "battery_low",
        }
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// A verification run registered in `Inner::verifying`. Dropping it ends the
/// run's leftover processes and then removes the entry, so a run that panics
/// cannot leave either behind, and shutdown waiting on the entry waits for the kill.
pub(crate) struct VerificationSlot<'a> {
    inner: &'a Inner,
    task_id: String,
    pub(crate) cancel: Arc<AtomicBool>,
    run_marker: RunMarker,
}

impl Drop for VerificationSlot<'_> {
    fn drop(&mut self) {
        kill_tree(Some(&self.run_marker), None, VERIFICATION_SWEEP_GRACE);
        // A failed clear leaves a row the next start sweeps again, which is harmless.
        let _ = self.inner.store.clear_verification_marker(&self.task_id);
        lock(&self.inner.verifying).remove(&self.task_id);
    }
}

impl Inner {
    pub(crate) fn request_pass(&self) {
        *lock(&self.dirty) = true;
        self.wake.notify_all();
    }

    /// Registers a verification run for `task_id`, or returns `None` when one is already in flight or shutdown has
    /// begun. The entry exists before the run reads any state. Shutdown sets `stop` and then sweeps the map under the
    /// same lock, so a claim taken after that sweep is refused; the attempt stays `CandidateReady` and the next start
    /// resumes it.
    pub(crate) fn claim_verification(&self, task_id: &str) -> Option<VerificationSlot<'_>> {
        self.register_verification(task_id, true)
    }

    /// [`Inner::claim_verification`] for a cloud candidate's checks (DPES-882). Both refuse a claim once shutdown
    /// has begun.
    pub(crate) fn claim_candidate_verification(
        &self,
        task_id: &str,
    ) -> Option<VerificationSlot<'_>> {
        self.register_verification(task_id, true)
    }

    fn register_verification(
        &self,
        task_id: &str,
        refuse_when_stopping: bool,
    ) -> Option<VerificationSlot<'_>> {
        let mut verifying = lock(&self.verifying);
        if refuse_when_stopping && self.stop.load(Ordering::SeqCst) {
            return None;
        }
        if verifying.contains_key(task_id) {
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let run_marker = RunMarker::new_unique();
        // Recorded before any command starts, so a daemon killed mid-run leaves the marker for the next start.
        if let Err(error) = self
            .store
            .record_verification_marker(task_id, run_marker.as_str())
        {
            self.config.diagnostics.error(
                LOG,
                "verification_marker_unrecorded",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return None;
        }
        verifying.insert(task_id.to_owned(), (cancel.clone(), run_marker.clone()));
        Some(VerificationSlot {
            inner: self,
            task_id: task_id.to_owned(),
            cancel,
            run_marker,
        })
    }

    /// Starts verification for every candidate a stopped daemon left `Verifying`.
    /// Runs once, when the restart gate first opens: no supervisor of this
    /// process exists yet, so nothing else settles those attempts.
    fn resume_verifications(self: &Arc<Self>) {
        // Runs a stopped daemon left in flight may still hold the worktree. Their processes end before
        // any resumed run starts, so two verifications never share a checkout.
        match self.store.take_verification_run_markers() {
            Ok(markers) => {
                for marker in markers.iter().filter_map(|marker| RunMarker::parse(marker)) {
                    kill_tree(Some(&marker), None, SESSION_STOP_GRACE);
                }
            }
            Err(error) => self.config.diagnostics.error(
                LOG,
                "verification_markers_unreadable",
                &[("error", &error.to_string())],
            ),
        }
        let pending = match pending_verifications(&self.store) {
            Ok(pending) => pending,
            Err(error) => {
                self.config.diagnostics.error(
                    LOG,
                    "verification_resume_unreadable",
                    &[("error", &error)],
                );
                return;
            }
        };
        for (task_id, attempt_id) in pending {
            let slot = WorkerSlot::new(self);
            let name = format!("verify-{task_id}");
            let spawned = thread::Builder::new()
                .name(name.clone())
                .spawn(move || slot.0.verify_candidate(&task_id, &attempt_id));
            if let Err(error) = spawned {
                self.config.diagnostics.error(
                    LOG,
                    "verification_resume_failed",
                    &[
                        ("thread", &name),
                        ("error", &error.to_string()),
                        (
                            "recovery",
                            "task stays Verifying; the next daemon start resumes verification",
                        ),
                    ],
                );
            }
        }
    }

    /// Runs and settles the verification of one candidate attempt. Blocks for
    /// as long as the checks run, so it is never called on the async runtime.
    pub(crate) fn verify_candidate(&self, task_id: &str, attempt_id: &str) {
        let Some(slot) = self.claim_verification(task_id) else {
            return;
        };
        self.verify_claimed(slot, task_id, attempt_id, None);
    }

    /// [`Inner::verify_candidate`] under the `slot` the caller already holds, so the cancellation flag the caller
    /// registered is the one the checks observe (DPES-882). The checks run only on `approved`, the commit a grant bound.
    pub(crate) fn verify_claimed(
        &self,
        slot: VerificationSlot<'_>,
        task_id: &str,
        attempt_id: &str,
        approved: Option<&str>,
    ) {
        let outcome = verify_attempt_bound(
            &self.store,
            task_id,
            attempt_id,
            approved,
            &slot.cancel,
            Some((RUN_MARKER_ENV, slot.run_marker.as_str())),
        );
        drop(slot);
        let diag = &self.config.diagnostics;
        match outcome {
            Ok(Verified::Passed { run_id }) => diag.info(
                LOG,
                "verification_passed",
                &[
                    ("task_id", task_id),
                    ("attempt_id", attempt_id),
                    ("run_id", &run_id),
                ],
            ),
            Ok(Verified::NotRun { run_id }) => diag.info(
                LOG,
                "verification_not_run",
                &[
                    ("task_id", task_id),
                    ("attempt_id", attempt_id),
                    ("run_id", &run_id),
                ],
            ),
            Ok(Verified::Failed { run_id, reason }) => diag.info(
                LOG,
                "verification_failed",
                &[
                    ("task_id", task_id),
                    ("attempt_id", attempt_id),
                    ("run_id", &run_id),
                    ("reason", &reason),
                ],
            ),
            Ok(Verified::Superseded) => diag.info(
                LOG,
                "verification_superseded",
                &[("task_id", task_id), ("attempt_id", attempt_id)],
            ),
            Ok(Verified::Interrupted) => diag.info(
                LOG,
                "verification_interrupted",
                &[("task_id", task_id), ("attempt_id", attempt_id)],
            ),
            Err(error) => diag.error(
                LOG,
                "verification_error",
                &[
                    ("task_id", task_id),
                    ("attempt_id", attempt_id),
                    ("error", &error),
                    (
                        "recovery",
                        "task stays Verifying; the next daemon start resumes verification",
                    ),
                ],
            ),
        }
        self.request_pass();
    }

    /// Sets the cancel flag of every verification run in flight, then waits up
    /// to [`VERIFICATION_SHUTDOWN_WAIT`] for them to unregister.
    fn interrupt_verifications(&self) {
        // Copied out first: a run that ends during the sweep takes the lock to unregister.
        let runs: Vec<(Arc<AtomicBool>, RunMarker)> =
            lock(&self.verifying).values().cloned().collect();
        for (flag, run_marker) in &runs {
            flag.store(true, Ordering::SeqCst);
            // A command's descendant that keeps its output pipes open holds the run in
            // `run_command`, so its marked processes are ended here, not only at the slot's drop.
            kill_tree(Some(run_marker), None, VERIFICATION_SWEEP_GRACE);
        }
        let deadline = Instant::now() + VERIFICATION_SHUTDOWN_WAIT;
        while !lock(&self.verifying).is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Ends the process tree of every unfinished session of every running task. The
    /// sessions are stopped in parallel, so N tasks take about one kill pass, not N.
    fn stop_running_agents(&self) {
        let diag = &self.config.diagnostics;
        let tasks = match self.store.list_local_tasks() {
            Ok(tasks) => tasks,
            Err(error) => {
                diag.error(
                    LOG,
                    "shutdown_agents_unlisted",
                    &[
                        ("error", &error.to_string()),
                        (
                            "recovery",
                            "agent processes are not stopped by this shutdown; the next start stops the orphans it can prove",
                        ),
                    ],
                );
                return;
            }
        };
        let Some(foreign) = foreign_owned_tasks(&self.store) else {
            diag.error(
                LOG,
                "shutdown_owners_unreadable",
                &[(
                    "recovery",
                    "agent processes are not stopped by this shutdown; the next start stops the orphans it can prove",
                )],
            );
            return;
        };
        let sessions: Vec<(&str, &str)> = tasks
            .iter()
            // A finished task keeps its babysit session, which a shutdown stops too (DPES-1295).
            .filter(|task| {
                matches!(task.state, TaskState::Running | TaskState::Succeeded)
                    && !foreign.contains(&task.contract.id)
            })
            .flat_map(|task| {
                task.sessions
                    .iter()
                    .filter(|session| !session.state.is_terminal())
                    .map(move |session| (task.contract.id.as_str(), session.id.as_str()))
            })
            .collect();
        let store = self.store.as_ref();
        let reports: Vec<KillReport> = thread::scope(|scope| {
            let stops: Vec<_> = sessions
                .iter()
                .map(|&(task_id, session_id)| {
                    scope.spawn(move || stop_session_tree(store, task_id, session_id))
                })
                .collect();
            stops
                .into_iter()
                .filter_map(|stop| stop.join().ok().flatten())
                .map(|(_, report)| report)
                .collect()
        });
        let signalled: usize = reports.iter().map(|report| report.signalled).sum();
        let survivors: Vec<String> = reports
            .iter()
            .flat_map(|report| report.survivors.iter().map(u32::to_string))
            .collect();
        diag.info(
            LOG,
            "shutdown_stopped_agents",
            &[
                ("sessions", &sessions.len().to_string()),
                ("signalled", &signalled.to_string()),
                ("survivors", &survivors.join(",")),
            ],
        );
    }

    /// Waits up to [`SHUTDOWN_WORKER_WAIT`] for supervisor threads to finish after
    /// their processes were stopped, and reports any that are still running.
    fn wait_for_workers(&self) {
        let deadline = Instant::now() + SHUTDOWN_WORKER_WAIT;
        while self.workers.load(Ordering::Acquire) != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        let remaining = self.workers.load(Ordering::Acquire);
        if remaining != 0 {
            self.config.diagnostics.warn(
                LOG,
                "shutdown_workers_pending",
                &[("workers", &remaining.to_string())],
            );
        }
    }

    fn run(self: Arc<Self>) {
        let diag = &self.config.diagnostics;
        let mut gate_open = false;
        let mut last_started_project = None;
        let mut daemon_beat = HealthBeat::default();
        while !self.stop.load(Ordering::SeqCst) {
            *lock(&self.dirty) = false;
            // Held for the whole pass but not for the wait below.
            let pass_guard = serving(&self.stop_gate);
            if pass_guard.is_some() && !gate_open {
                terminate_orphaned_agents(&self.store, diag);
                let running_before = running_task_ids(&self.store, diag, "before_recovery_gate");
                match reconcile_before_scheduling_with(&self.store, diag) {
                    Ok(()) => {
                        gate_open = true;
                        *lock(&self.blocked) = None;
                        let running_after =
                            running_task_ids(&self.store, diag, "after_recovery_gate");
                        let interrupted = interrupted_between(
                            running_before.as_deref(),
                            running_after.as_deref(),
                        );
                        let interrupted_ids = join_or_unknown(interrupted.as_deref());
                        let still_running = join_or_unknown(running_after.as_deref());
                        let fields = [
                            ("interrupted_task_ids", interrupted_ids.as_str()),
                            ("still_running_task_ids", still_running.as_str()),
                        ];
                        if interrupted.is_some() && running_after.is_some() {
                            diag.info(LOG, "recovery_gate_open", &fields);
                        } else {
                            diag.warn(LOG, "recovery_gate_open", &fields);
                        }
                        self.resume_verifications();
                    }
                    Err(reason) => {
                        let mut blocked = lock(&self.blocked);
                        if blocked.as_deref() != Some(reason.as_str()) {
                            diag.error(LOG, "recovery_gate_blocked", &[("reason", &reason)]);
                        }
                        *blocked = Some(reason);
                    }
                }
            }
            if pass_guard.is_some() && gate_open {
                self.schedule_pass(&mut last_started_project);
                *lock(&self.cursor) = last_started_project.clone();
            }
            if pass_guard.is_some() {
                let recovery = if gate_open {
                    Some(orchestrator_store::DaemonHealth::Open)
                } else if lock(&self.blocked).is_some() {
                    Some(orchestrator_store::DaemonHealth::Blocked)
                } else {
                    None
                };
                if let Some(state) = recovery {
                    self.journal_daemon_health(&mut daemon_beat, state);
                }
            }
            let wait = if gate_open {
                self.config.poll
            } else {
                BLOCKED_RETRY
            };
            drop(pass_guard);
            let dirty = lock(&self.dirty);
            if !*dirty && !self.stop.load(Ordering::SeqCst) {
                drop(
                    self.wake
                        .wait_timeout(dirty, wait)
                        .unwrap_or_else(|error| error.into_inner()),
                );
            }
        }
    }

    /// Journals the recovery gate's state on change and once per heartbeat interval. A failed
    /// write is logged, and the run goes on.
    fn journal_daemon_health(
        &self,
        beat: &mut HealthBeat<orchestrator_store::DaemonHealth>,
        state: orchestrator_store::DaemonHealth,
    ) {
        let Some(cause) = beat.observe(state, unix_now_ms()) else {
            return;
        };
        if let Err(error) = self.store.record_daemon_health(state, cause) {
            self.config.diagnostics.warn(
                LOG,
                "cannot_record_daemon_health",
                &[("error", &error.to_string())],
            );
        }
    }

    /// Why new dispatch is held now, if it is: a manual pause, or the automatic low-battery pause. The settings are
    /// read under the work-pause gate, the lock every settings write takes, so a concurrent change is never judged
    /// with a stale threshold. A manual pause is reported ahead of a low battery.
    fn dispatch_hold_now(&self) -> Result<Option<DispatchHold>, StoreError> {
        let _gate = lock(&self.config.work_pause_gate);
        let settings = self.store.orchestrator_settings()?;
        Ok(self.dispatch_hold_for(&settings))
    }

    /// Why new dispatch is held, given settings already read. The battery is observed even under a manual pause,
    /// so its start and end are journaled as they happen.
    pub(crate) fn dispatch_hold_for(
        &self,
        settings: &orchestrator_store::OrchestratorSettings,
    ) -> Option<DispatchHold> {
        let low_battery = self
            .low_battery
            .observe(settings.low_battery_threshold, Instant::now());
        if settings.work_paused {
            Some(DispatchHold::Manual)
        } else {
            low_battery.then_some(DispatchHold::LowBattery)
        }
    }

    /// Why new dispatch is held, for reporting. Reads settings and the battery without the work-pause gate and without
    /// moving the automatic pause, so a report never waits behind a launch that is provisioning under the gate.
    fn reported_dispatch_hold(&self) -> Result<Option<DispatchHold>, StoreError> {
        let settings = self.store.orchestrator_settings()?;
        if settings.work_paused {
            return Ok(Some(DispatchHold::Manual));
        }
        let (_, low_battery) = self
            .low_battery
            .readout(settings.low_battery_threshold, Instant::now());
        Ok(low_battery.then_some(DispatchHold::LowBattery))
    }

    /// Whether the scheduler would start or resume queued work with the battery pause lifted: the same inputs and gates
    /// as a pass, with no launch, no hold change and no forced start taken, plus the queued cloud tasks that cloud
    /// dispatch would claim. A manual pause, a failed dependency or a suspended workstream holds back work that battery
    /// recovery cannot start, so it does not count.
    fn queued_work_would_start(&self) -> Result<bool, StoreError> {
        let tasks = local_scheduler_records(&self.store)?;
        let workspaces = self.store.list_workspaces()?;
        let projects = self.store.list_projects()?;
        let open_questions = self.store.tasks_with_open_questions()?;
        let resumable = continuable_tasks(&self.store)?;
        let mut babysitting = self.store.finished_tasks_with_live_session()?;
        // A babysit being prepared holds its slot before its session exists (DPES-1295).
        babysitting.extend(lock(&self.babysit_claims).iter().cloned());
        let suspended = self.store.tasks_in_suspended_workstreams()?;
        let registered: BTreeSet<&str> =
            projects.iter().map(|project| project.id.as_str()).collect();
        let snapshots: Vec<_> = tasks
            .iter()
            .map(|task| TaskSnapshot {
                contract: &task.contract,
                state: local_scheduler_state(task),
                workspace: workspaces
                    .iter()
                    .rev()
                    .find(|workspace| workspace.task_id == task.contract.id),
            })
            .collect();
        let local = match Scheduler::new(
            SchedulerSnapshot {
                tasks: &snapshots,
                last_started_project: None,
            },
            self.config.limits.get(),
        ) {
            Ok(scheduler) => {
                let authorization =
                    |project_id: &str, _task_id: &str| registered.contains(project_id);
                let no_forced: BTreeSet<String> = BTreeSet::new();
                let scheduler = scheduler
                    .with_start_gate(self.config.load.start_gate(Instant::now()))
                    .with_open_questions(&open_questions)
                    .with_suspended(&suspended)
                    .with_resumable(&resumable)
                    .with_babysitting(&babysitting)
                    .with_forced(&no_forced);
                !scheduler.schedule(Some(&authorization)).started.is_empty()
            }
            Err(_) => false,
        };
        Ok(local || self.cloud_work_startable())
    }

    /// The count a held pass's record is checked against: queued tasks plus tasks ready to resume.
    fn battery_pending(&self) -> Result<usize, StoreError> {
        Ok(self.store.count_tasks_in_states(&[TaskState::Queued])?
            + continuable_tasks(&self.store)?.len())
    }

    /// Records what a held pass would start, with the journal sequence and the pending count read before the plan, so a
    /// change during the plan leaves the record older than the state it describes. An empty queue records "not startable"
    /// without planning. An unreadable state records nothing, and the idle check then counts queued work as held.
    fn record_battery_work(&self, hold: DispatchHold) {
        let record = match hold {
            DispatchHold::Manual => None,
            DispatchHold::LowBattery => self.battery_record(),
        };
        *lock(&self.battery_work) = record;
    }

    /// One held pass's record: the journal sequence, the pending count, and whether that work would start.
    fn battery_record(&self) -> Option<(bool, usize, i64)> {
        let sequence = self.store.latest_event_sequence().ok()?;
        let pending = self.battery_pending().ok()?;
        if pending == 0 {
            return Some((false, 0, sequence));
        }
        let startable = self.queued_work_would_start().ok()?;
        Some((startable, pending, sequence))
    }

    /// Whether a battery pause holds work the scheduler would start, as the last held pass recorded it. The record holds
    /// only while the pending count and the journal sequence are unchanged, so an eligibility change (a workstream
    /// reactivated, a task unlinked) counts as held until the next held pass records it. A store that cannot be read
    /// counts as held too.
    pub(crate) fn battery_held_work_pending(&self) -> bool {
        let (Ok(pending), Ok(sequence)) =
            (self.battery_pending(), self.store.latest_event_sequence())
        else {
            return true;
        };
        match *lock(&self.battery_work) {
            Some((startable, recorded, recorded_sequence))
                if recorded == pending && recorded_sequence == sequence =>
            {
                startable
            }
            _ => pending > 0,
        }
    }

    fn schedule_pass(self: &Arc<Self>, last_started_project: &mut Option<String>) {
        let diag = &self.config.diagnostics;
        match self.dispatch_hold_now() {
            Ok(Some(hold)) => {
                // What a held pass would start is recorded here, on the pass thread, for the idle check to read.
                self.record_battery_work(hold);
                // Running tasks and cloud reconciliation continue; no new local or cloud tasks are assigned.
                self.reconcile_cloud_tasks();
                return;
            }
            Ok(None) => {
                *lock(&self.battery_work) = None;
            }
            Err(error) => {
                diag.error(
                    LOG,
                    "scheduler_state_unreadable",
                    &[("error", &error.to_string())],
                );
                return;
            }
        }
        let (tasks, workspaces, projects) = match (
            local_scheduler_records(&self.store),
            self.store.list_workspaces(),
            self.store.list_projects(),
        ) {
            (Ok(tasks), Ok(workspaces), Ok(projects)) => (tasks, workspaces, projects),
            (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
                diag.error(
                    LOG,
                    "scheduler_state_unreadable",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        // A task with a question open for the user does not start (DPES-1108 phase 3), a
        // waiting task resumes only with a reply to deliver (phase 4), and a task of a
        // suspended workstream neither starts nor resumes.
        let holds = match self.store.tasks_with_open_questions().and_then(|open| {
            Ok((
                open,
                continuable_tasks(&self.store)?,
                self.store.tasks_in_suspended_workstreams()?,
            ))
        }) {
            Ok(holds) => holds,
            Err(error) => {
                diag.error(
                    LOG,
                    "scheduler_state_unreadable",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        let babysitting = match self.store.finished_tasks_with_live_session() {
            Ok(mut ids) => {
                // A babysit being prepared holds its slot before its session exists (DPES-1295).
                ids.extend(lock(&self.babysit_claims).iter().cloned());
                ids
            }
            Err(error) => {
                diag.error(
                    LOG,
                    "scheduler_state_unreadable",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        let registered: BTreeSet<&str> =
            projects.iter().map(|project| project.id.as_str()).collect();
        let (open_questions, resumable, suspended) = holds;
        let forced = std::mem::take(&mut *lock(&self.forced));
        let cloud_first = self.place_cloud_first(&open_questions, &suspended, &forced);
        let snapshots: Vec<_> = tasks
            .iter()
            .map(|task| TaskSnapshot {
                contract: &task.contract,
                state: if cloud_first.contains(&task.contract.id) {
                    TaskState::Created
                } else {
                    local_scheduler_state(task)
                },
                // A retried task owns one workspace per attempt; the newest
                // is the one that can conflict with other running work.
                workspace: workspaces
                    .iter()
                    .rev()
                    .find(|workspace| workspace.task_id == task.contract.id),
            })
            .collect();
        let scheduler = match Scheduler::new(
            SchedulerSnapshot {
                tasks: &snapshots,
                last_started_project: last_started_project.as_deref(),
            },
            self.config.limits.get(),
        ) {
            Ok(scheduler) => scheduler,
            Err(error) => {
                lock(&self.forced).extend(forced);
                diag.error(
                    LOG,
                    "scheduler_snapshot_refused",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        let scheduler = scheduler.with_babysitting(&babysitting);
        // Authorization: the authenticated IPC session already authorized the
        // submission; a task may start only while its project is registered.
        let authorization = |project_id: &str, _task_id: &str| registered.contains(project_id);
        // A closed load gate leaves every task Queued; running tasks are not touched.
        let now = self.config.clock.now();
        let gate = self.config.load.start_gate(now);
        let scheduler = scheduler
            .with_start_gate(gate)
            .with_open_questions(&open_questions)
            .with_suspended(&suspended)
            .with_resumable(&resumable)
            .with_forced(&forced);
        let plan = scheduler.schedule(Some(&authorization));
        let mut running = snapshots
            .iter()
            .filter(|snapshot| snapshot.state == TaskState::Running)
            .count();
        let mut deferred = Vec::new();
        let mut admission_holds = Vec::new();
        let mut last_decision = None;
        let mut deferred_decision = None;
        let mut launched_project = None;
        let mut paused_mid_pass = false;
        for task_id in &plan.started {
            let Some(task) = tasks.iter().find(|task| &task.contract.id == task_id) else {
                continue;
            };
            let pause_guard = self
                .config
                .work_pause_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match self
                .store
                .orchestrator_settings()
                .map(|settings| self.dispatch_hold_for(&settings))
            {
                Ok(Some(_)) => {
                    paused_mid_pass = true;
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    diag.error(
                        LOG,
                        "scheduler_state_unreadable",
                        &[("error", &error.to_string())],
                    );
                    paused_mid_pass = true;
                    break;
                }
            }
            // The plan was read before earlier launches in this pass; a workstream suspended
            // since then holds its task back. Suspension writes take the same gate.
            match self.store.task_in_suspended_workstream(task_id) {
                Ok(false) => {}
                Ok(true) => continue,
                Err(error) => {
                    diag.error(
                        LOG,
                        "scheduler_state_unreadable",
                        &[("error", &error.to_string())],
                    );
                    paused_mid_pass = true;
                    break;
                }
            }
            if !forced.contains(task_id) {
                let decision = self.admission.check(running);
                if !decision.admitted {
                    if let Some(hold) = admission_hold(&decision) {
                        admission_holds.push((task_id.clone(), hold));
                    }
                    deferred.push(task_id.clone());
                    deferred_decision = Some(decision.clone());
                    last_decision = Some(decision);
                    continue;
                }
                last_decision = Some(decision);
                launched_project = Some(task.contract.project_id.clone());
            }
            running += 1;
            match task.state {
                TaskState::Waiting => self.resume(task),
                TaskState::Succeeded => self.babysit(task),
                _ => self.launch(task),
            }
            drop(pause_guard);
        }
        if !paused_mid_pass {
            self.overflow_pass(
                now,
                &tasks,
                &admission_holds,
                &plan.rejected,
                &forced,
                matches!(gate, orchestrator_core::scheduler::StartGate::Open),
                &|| self.github_source(),
            );
            self.dispatch_cloud_tasks();
        }
        self.reconcile_cloud_tasks();
        if deferred.is_empty() {
            *last_started_project = plan.last_started_project;
        } else if launched_project.is_some() {
            *last_started_project = launched_project;
        }
        let changed = self.admission.record(
            last_decision.as_ref(),
            deferred_decision.as_ref(),
            deferred.clone(),
        );
        if let (true, Some(decision)) = (changed, &last_decision) {
            if !decision.admitted {
                diag.warn(
                    LOG,
                    "start_deferred",
                    &[
                        ("reason_code", decision.reason_code.as_str()),
                        ("deferred_task_ids", &deferred.join(",")),
                    ],
                );
            }
        }
    }

    /// Records the attempt, worktree and session for a scheduler-approved task,
    /// then hands the agent to its own supervisor thread.
    fn launch(self: &Arc<Self>, task: &orchestrator_store::TaskRecord) {
        let task_id = task.contract.id.clone();
        let number = task.attempts.len() as u32 + 1;
        let (agent, model_selection) = self.launch_choice(task);
        let owns_pull_request =
            worker_environment::owns_pull_request_for(&self.store, &task.contract, &agent);
        let job = Job {
            images: Arc::from(Vec::new()),
            task_id: task_id.clone(),
            project_id: task.contract.project_id.clone(),
            attempt_id: format!("{task_id}-attempt-{number}"),
            session_id: format!("{task_id}-session-{number}"),
            agent,
            objective: task.contract.objective.clone(),
            model_selection,
            permission: task.contract.permission,
            worktree: PathBuf::new(),
            base_commit: String::new(),
            slot: None,
            in_place: false,
            owns_pull_request,
            babysit: None,
            continued: Continued::default(),
            status_dir: worker_status::status_dir(&self.config.data_dir, &task_id, number),
            session: JobSession::New(uuid::Uuid::new_v4().hyphenated().to_string()),
            diag: self.config.diagnostics.clone(),
            output: self.output.clone(),
        };
        if let Err(error) = self.prepare(task, number, job) {
            self.config.diagnostics.error(
                LOG,
                "launch_failed",
                &[("task_id", &task_id), ("error", &error)],
            );
        }
    }

    /// The agent and selection a fresh attempt launches with. A role's agent is replaced by the role's
    /// backup while its provider is out of usage, and only when the backup can run the task's permission
    /// level (DPES-1106). A named agent runs to the end. The admitted contract keeps its agent, so its
    /// recorded assignment stays pinned.
    fn launch_choice(
        &self,
        task: &orchestrator_store::TaskRecord,
    ) -> (String, Option<ModelSelection>) {
        let contract = &task.contract;
        let defaults = match self.store.orchestrator_settings() {
            Ok(settings) => settings.dispatch_defaults,
            Err(error) => {
                self.config.diagnostics.error(
                    LOG,
                    "provider_failover_unchecked",
                    &[("task_id", &contract.id), ("error", &error.to_string())],
                );
                return (contract.agent.clone(), contract.model_selection.clone());
            }
        };
        let backup = role_choices::launch_backup(
            &defaults,
            contract.kind,
            &contract.agent,
            agent_source(task),
            &self.config.provider_limits,
            Instant::now(),
        );
        match backup {
            Some(backup) if launches_at(&backup.agent, contract.permission) => {
                self.config.diagnostics.warn(
                    LOG,
                    "provider_failover",
                    &[
                        ("task_id", &contract.id),
                        ("role", role_choices::role_name(contract.kind)),
                        ("from_agent", &contract.agent),
                        ("to_agent", &backup.agent),
                        ("reason", "provider_limit"),
                    ],
                );
                (backup.agent.clone(), role_choices::selection_of(&backup))
            }
            Some(backup) => {
                self.config.diagnostics.warn(
                    LOG,
                    "provider_failover_skipped",
                    &[
                        ("task_id", &contract.id),
                        ("role", role_choices::role_name(contract.kind)),
                        ("from_agent", &contract.agent),
                        ("to_agent", &backup.agent),
                        ("reason", "permission_unsupported"),
                    ],
                );
                (contract.agent.clone(), contract.model_selection.clone())
            }
            None => (contract.agent.clone(), contract.model_selection.clone()),
        }
    }

    /// Provisions the worktree of `workspace_id` for `task`, branched from its pinned base, or from
    /// its project's base branch when unpinned (DPES-763). A local launch and a cloud candidate
    /// import share it.
    pub(crate) fn provision_checkout(
        &self,
        task: &orchestrator_store::TaskRecord,
        workspace_id: &str,
        pinned_base: &Option<Option<String>>,
    ) -> Result<Checkout, GitError> {
        let store = &*self.store;
        let task_id = task.contract.id.clone();
        Repository::new(Path::new(&task.contract.project_id)).and_then(|repository| {
            std::fs::create_dir_all(&self.config.worktrees_root).map_err(GitError::Io)?;
            let root = std::fs::canonicalize(&self.config.worktrees_root).map_err(GitError::Io)?;
            // A project's own base branch and prefix win over HEAD and the machine-wide
            // prefix (DPES-1105). A task already running keeps the worktree it has.
            let defaults = store
                .project_defaults(&task.contract.project_id)
                .map_err(|error| GitError::Io(std::io::Error::other(error.to_string())))?;
            let prefix = match defaults
                .as_ref()
                .and_then(|row| row.branch_prefix.as_deref())
            {
                Some(value) => BranchPrefix::parse_for_project(value)?,
                None => BranchPrefix::read(&self.config.data_dir)?,
            };
            // A pinned base is a full commit id checked at admission. Otherwise the project's
            // base branch is checked again here, since the stored value passed a looser check.
            let base_ref = match &pinned_base {
                Some(Some(commit)) => commit.clone(),
                _ => base_refspec(defaults.as_ref().and_then(|row| row.base_branch.as_deref()))?,
            };
            // The slot gate keeps a cleanup from removing the slot between lease and record.
            let _slot = lock(&self.slot_gate);
            let worktree = create_task_worktree(
                &repository,
                &task_id,
                &base_ref,
                &root,
                &prefix,
                &self.treehouse,
                workspace_id,
            )?;
            self.note_slot_use(worktree.path(), &task.contract.project_id);
            Ok(Checkout {
                path: worktree.path().to_path_buf(),
                branch: worktree.branch().to_string(),
                base_commit: worktree.base_sha().to_string(),
            })
        })
    }

    fn prepare(
        self: &Arc<Self>,
        task: &orchestrator_store::TaskRecord,
        number: u32,
        mut job: Job,
    ) -> Result<(), String> {
        let store = &*self.store;
        let task_id = job.task_id.clone();
        // The lease holder of this attempt's worktree, and the workspace record that names it.
        let workspace_id = format!("{task_id}-workspace-{number}");
        // DPES-763: the admitted decision pins where the task runs. Admitted in place, it pinned
        // no base and runs in its directory. Admitted on a base, it branches from the commit it
        // pinned, however the branch has moved since. A task admitted before decisions were
        // recorded pins nothing, so it follows the project as it always did.
        let pinned_base = task
            .assignment
            .as_ref()
            .map(|assignment| assignment.base_commit.clone());
        let mut in_place = match &pinned_base {
            Some(base) => base.is_none(),
            None => store
                .get_project(&task.contract.project_id)
                .is_ok_and(|project| project.is_in_place()),
        };
        // An in-place pin records no commit, so a home that has since become a repository
        // still gets its worktree here, as an unpinned task does (DPES-763).
        if in_place && Repository::new(Path::new(&task.contract.project_id)).is_ok() {
            store
                .clear_in_place(&task.contract.project_id)
                .map_err(|error| format!("cannot clear in-place flag: {error}"))?;
            in_place = false;
        }
        job.in_place = in_place;
        let checkout = if in_place {
            in_place_checkout(&task.contract.project_id)
        } else {
            self.provision_checkout(task, &workspace_id, &pinned_base)
        };
        store
            .add_attempt(
                &task_id,
                &Attempt {
                    id: job.attempt_id.clone(),
                    task_id: task_id.clone(),
                    attempt_number: number,
                    state: AttemptState::Pending,
                    failure_reason: None,
                    summary: None,
                    changed_files: None,
                },
            )
            .map_err(|error| format!("cannot record attempt: {error}"))?;
        // DPES-764: only the stored profile picks the worker's brief; the attempt records which.
        let template = orchestrator_core::brief::template_for(
            task.assignment
                .as_ref()
                .map(|assignment| assignment.profile()),
        );
        store
            .record_attempt_worker_template(&task_id, &job.attempt_id, template.id())
            .map_err(|error| format!("cannot record worker template: {error}"))?;
        // The status file is the worker's only channel back (DPES-1108 phase 4).
        let prepared = checkout
            .map_err(|error| {
                let reason = if in_place {
                    HOME_DIRECTORY_MISSING
                } else {
                    worktree_failure_reason(&error)
                };
                (reason, format!("cannot create worktree: {error}"))
            })
            .and_then(|checkout| {
                let file = worker_status::prepare(&job.status_dir).map_err(|error| {
                    (
                        STATUS_FILE_FAILED,
                        format!("cannot prepare the status file: {error}"),
                    )
                })?;
                let launch = worker_environment::prepare_launch(
                    &job,
                    &checkout,
                    task.contract.kind,
                    (self.config.locate_workflow_agent)(),
                    task.contract.work_item.as_ref(),
                )
                .map_err(|reason| (reason, format!("the launch was refused: {reason}")))?;
                // Captured with the other staged inputs, so one launch has one consistent view.
                let workstream = worker_environment::workstream_context(
                    store,
                    &task_id,
                    &task.contract.project_id,
                    &job.status_dir,
                    unix_now_ms(),
                )
                .map_err(|reason| (reason, format!("the launch was refused: {reason}")))?;
                Ok((checkout, file, launch, workstream))
            });
        let (checkout, status_file, launch, workstream) = match prepared {
            Ok(prepared) => prepared,
            Err((reason, detail)) => {
                // No process exists yet, so the attempt ends Failed and the task can be retried.
                fail_unstarted_attempt(store, &task_id, &job.attempt_id, reason)?;
                return Err(detail);
            }
        };
        job.worktree = checkout.path.clone();
        job.base_commit = checkout.base_commit.clone();
        job.slot = launch.slot;
        // Record the workspace as soon as the checkout is leased, so any later refusal still leaves
        // its ownership recorded for cleanup and never strands a worktree slot.
        let path = checkout.path.display().to_string();
        let workspace = if in_place {
            Workspace::in_place(workspace_id, task_id.clone(), path)
        } else {
            Workspace {
                id: workspace_id,
                task_id: task_id.clone(),
                path,
                branch: checkout.branch,
                base_commit: checkout.base_commit,
            }
        };
        store
            .add_workspace(&workspace)
            .map_err(|error| format!("cannot record worktree: {error}"))?;
        let plugin_dir = job.status_dir.join(worker_environment::PLUGIN_DIR);
        // What the user wrote before the task started goes with its first instructions.
        let early = store
            .pending_replies(&task_id)
            .map_err(|error| format!("cannot read the user's messages: {error}"))?;
        let early_ids: Vec<i64> = early.iter().map(|reply| reply.id).collect();
        // The pictures of those messages go with the launch's first prompt, so a launch that delivers a message
        // delivers its pictures too. A launch that cannot carry them fails here, before any message is marked delivered.
        let waiting = store
            .undelivered_message_images(&task_id)
            .map_err(|error| format!("cannot read the pictures: {error}"))?;
        let pictures = match pictures_for_delivery(&job.agent, &early_ids, waiting) {
            Ok(pictures) => pictures,
            Err(reason) => {
                fail_unstarted_attempt(store, &task_id, &job.attempt_id, reason)?;
                return Err(reason.to_owned());
            }
        };
        let pull_request_base = job
            .owns_pull_request
            .then(|| worker_environment::pull_request_base_for(store, &job.project_id))
            .flatten();
        // The agent launches with the brief, never the bare objective (DPES-1108).
        let render_brief = |workstream: Option<&orchestrator_core::brief::WorkstreamContext>| {
            orchestrator_core::brief::render(
                &task.contract,
                &orchestrator_core::brief::Environment {
                    level: job.permission,
                    shell: worker_environment::shell_access(&job.agent, job.permission),
                    worktree: (!in_place).then_some(checkout.path.as_path()),
                    plugin_dir: Some(&plugin_dir),
                    inputs: &launch.inputs,
                    owns_pull_request: job.owns_pull_request,
                    pull_request_base: pull_request_base.as_deref(),
                    workstream,
                },
                &status_file,
                template,
            )
        };
        let objective = render_brief(workstream.as_ref());
        // What the workstream adds to every first brief is a cost the user can see per attempt.
        let workstream_bytes = match &workstream {
            Some(_) => objective.len() - render_brief(None).len(),
            None => 0,
        };
        store
            .record_attempt_workstream_bytes(&task_id, &job.attempt_id, workstream_bytes as u64)
            .map_err(|error| format!("cannot record the workstream context size: {error}"))?;
        let mut early_replies = replies_for_worker(&early, &job.project_id, &job.status_dir);
        for (reply, note) in early_replies.iter_mut().zip(picture_notes(&early, &pictures)) {
            if let Some(note) = note {
                reply.text.push_str("\n\n");
                reply.text.push_str(&note);
            }
        }
        let Some(prompt) = orchestrator_core::brief::with_launch_replies(objective, &early_replies)
        else {
            let reason = "The decision replies are too long to send with the worker's brief.";
            fail_unstarted_attempt(store, &task_id, &job.attempt_id, reason)?;
            return Err(reason.to_owned());
        };
        job.objective = prompt;
        let images: Vec<orchestrator_agents::ImageInput> =
            pictures.into_iter().map(|(_, image)| image).collect();
        if !images.is_empty() && !prompt_fits_frame(&job.objective, &images) {
            fail_unstarted_attempt(store, &task_id, &job.attempt_id, PROMPT_TOO_LARGE)?;
            return Err(PROMPT_TOO_LARGE.to_owned());
        }
        job.images = Arc::from(images);
        let delivery_tokens: Vec<_> = early.iter().map(|reply| reply.delivery_token()).collect();
        let session = Session {
            id: job.session_id.clone(),
            attempt_id: job.attempt_id.clone(),
            adapter: job.agent.clone(),
            state: SessionState::Spawning,
        };
        if let Err(error) = store.begin_launch(&task_id, &session, &delivery_tokens) {
            if matches!(
                WaitError::of(&error),
                Some(WaitError::QuestionOpen | WaitError::ReplyChanged)
            ) {
                store
                    .update_attempt_state(&task_id, &job.attempt_id, AttemptState::Cancelled)
                    .map_err(|error| format!("cannot abandon the unstarted attempt: {error}"))?;
                self.release_workspaces(std::slice::from_ref(&workspace));
                self.request_pass();
                return Ok(());
            }
            return Err(format!("cannot start task: {error}"));
        }
        store
            .record_session_launch(
                &task_id,
                &job.session_id,
                &job.model_selection.clone().unwrap_or_default(),
            )
            .map_err(|error| format!("cannot record the session's selection: {error}"))?;
        self.start_supervisor(job)
    }

    /// Hands a recorded session to its own supervisor thread.
    fn start_supervisor(self: &Arc<Self>, job: Job) -> Result<(), String> {
        let slot = WorkerSlot::new(self);
        let supervisor_job = job.clone();
        let spawned = thread::Builder::new()
            .name(format!("agent-{}", job.task_id))
            .spawn(move || {
                supervise(&slot.0, supervisor_job);
                slot.0.request_pass();
            });
        if let Err(error) = spawned {
            fail_before_agent_exit(
                &self.store,
                &job,
                Some(
                    "The daemon could not start the agent supervisor. Check the daemon log for details.",
                ),
            );
            return Err(format!("cannot start supervisor thread: {error}"));
        }
        Ok(())
    }

    /// Resumes a waiting task the scheduler planned: the same agent session, in the same
    /// worktree, at the same permission level, with its replies as the next prompt
    /// (DPES-1108 phase 4). A task that cannot resume so fails with a reason the user reads.
    fn resume(self: &Arc<Self>, task: &TaskRecord) {
        let task_id = &task.contract.id;
        if let Err(error) = self.prepare_resume(task) {
            self.config.diagnostics.error(
                LOG,
                "resume_failed",
                &[("task_id", task_id), ("error", &error)],
            );
        }
    }

    /// Leases a new slot for a finished task that is continuing after its own went back to the
    /// pool, on the task's branch, and records it as the task's newest workspace.
    fn reopen_workspace(
        &self,
        previous: &Workspace,
        workspace_id: &str,
        contract: &orchestrator_core::contract::TaskContract,
    ) -> Result<Workspace, String> {
        let repository = Repository::new(Path::new(&contract.project_id))
            .map_err(|error| format!("its repository cannot be opened: {error}"))?;
        std::fs::create_dir_all(&self.config.worktrees_root)
            .map_err(|error| format!("the worktree folder cannot be made: {error}"))?;
        let root = std::fs::canonicalize(&self.config.worktrees_root)
            .map_err(|error| format!("the worktree folder cannot be read: {error}"))?;
        // The slot gate keeps a cleanup from removing the slot between lease and record.
        let _slot = lock(&self.slot_gate);
        let worktree = reopen_task_worktree(
            &repository,
            &previous.branch,
            &previous.base_commit,
            &root,
            &self.treehouse,
            workspace_id,
        )
        .map_err(|error| format!("a new worktree cannot be leased: {error}"))?;
        self.note_slot_use(worktree.path(), &contract.project_id);
        let workspace = Workspace {
            id: workspace_id.to_owned(),
            task_id: previous.task_id.clone(),
            path: worktree.path().display().to_string(),
            branch: worktree.branch().to_owned(),
            base_commit: worktree.base_sha().to_owned(),
        };
        self.store
            .add_workspace(&workspace)
            .map_err(|error| format!("the new worktree cannot be recorded: {error}"))?;
        Ok(workspace)
    }

    /// Records that a task leased the slot at `path` for `project_id`, so the store counts it in use.
    fn note_slot_use(&self, path: &Path, project_id: &str) {
        let recorded =
            self.store
                .record_worktree_use(&path.display().to_string(), project_id, unix_now_ms());
        if recorded.is_err() {
            self.config
                .diagnostics
                .warn(LOG, "slot_use_not_recorded", &[]);
        }
    }

    /// Records that the slot of `workspace` went back to the pool. Its last use is the return, not
    /// the lease: idle time counts from the last use, so a task that ran for days would otherwise
    /// leave its slot idle the moment it returned.
    fn note_slot_return(&self, workspace: &Workspace) {
        let now = unix_now_ms();
        let recorded = self.store.get(&workspace.task_id).and_then(|task| {
            self.store
                .record_worktree_use(&workspace.path, &task.contract.project_id, now)?;
            self.store.mark_worktree_released(&workspace.path, now)
        });
        if recorded.is_err() {
            self.config
                .diagnostics
                .warn(LOG, "slot_return_not_recorded", &[]);
        }
    }

    /// Returns the slots of `workspaces` to the pool, recording each one that went back. A slot that
    /// cannot be released is logged and kept.
    pub(crate) fn release_workspaces(&self, workspaces: &[Workspace]) {
        let diagnostics = &self.config.diagnostics;
        for workspace in workspaces
            .iter()
            .filter(|workspace| !workspace.is_in_place())
        {
            let (task_id, workspace_id) = (workspace.task_id.as_str(), workspace.id.as_str());
            let released = release_task_worktree(
                &self.treehouse,
                &self.config.worktrees_root,
                Path::new(&workspace.path),
                &workspace.id,
            );
            match released {
                Ok(Released::Returned) => self.note_slot_return(workspace),
                Ok(Released::Dirty) => diagnostics.warn(
                    LOG,
                    "worktree_kept_leased",
                    &[("task_id", task_id), ("workspace_id", workspace_id)],
                ),
                Err(error) => diagnostics.error(
                    LOG,
                    "worktree_release_failed",
                    &[
                        ("task_id", task_id),
                        ("workspace_id", workspace_id),
                        ("error", &error.to_string()),
                    ],
                ),
            }
        }
    }

    fn prepare_resume(self: &Arc<Self>, task: &TaskRecord) -> Result<(), String> {
        let store = &*self.store;
        let contract = &task.contract;
        let task_id = contract.id.clone();
        let fail = |why: &str| {
            let reason = format!(
                "MCAO could not resume the waiting agent: {why}. It did not resume it any other \
                 way. Retry the task; the answers stay in its decisions."
            );
            store
                .fail_waiting_task(&task_id, &reason)
                .map_err(|error| format!("cannot fail the waiting task: {error}"))
        };
        let target = store
            .resume_target(&task_id)
            .map_err(|error| format!("cannot read the waiting attempt: {error}"))?
            .ok_or("the task has no waiting attempt")?;
        // A session belongs to the agent it ran as: its role's backup after a provider failover.
        let (agent, model_selection) = match target.agent.clone() {
            Some(agent) if agent != contract.agent => {
                let defaults = store
                    .orchestrator_settings()
                    .map_err(|error| format!("cannot read the dispatch defaults: {error}"))?
                    .dispatch_defaults;
                let selection = role_choices::backup_selection(&defaults, contract.kind, &agent);
                (agent, selection)
            }
            _ => (contract.agent.clone(), contract.model_selection.clone()),
        };
        if let Some(refusal) = resume_refusal(&agent, contract.permission) {
            return fail(refusal);
        }
        let Some(agent_session_id) = target.agent_session_id else {
            return fail("its CLI session id is not known");
        };
        let mut replies = store
            .pending_replies(&task_id)
            .map_err(|error| format!("cannot read the replies: {error}"))?;
        // A stopped watch holds its pull request events. Delivering them would reactivate the work it stopped.
        let watch_active = store
            .pull_request_watch(&task_id)
            .map_err(|error| format!("cannot read the watch: {error}"))?
            .is_none_or(|watch| watch.watch_state == orchestrator_store::WatchState::Active);
        if !watch_active {
            replies.retain(|reply| reply.kind != orchestrator_store::ReplyKind::PullRequestEvents);
        }
        // A resume reports to the status folder its first launch made, so the copies go there.
        let status = worker_status::status_dir(
            &self.config.data_dir,
            &task_id,
            target.status_attempt_number,
        );
        let mut rendered = replies_for_worker(&replies, &contract.project_id, &status);
        let owns_pull_request = worker_environment::owns_pull_request_for(store, contract, &agent);
        let pull_request_base = owns_pull_request
            .then(|| worker_environment::pull_request_base_for(store, &contract.project_id))
            .flatten();
        let render = |replies: &[orchestrator_core::brief::Reply]| {
            if target.follow_up {
                orchestrator_core::brief::render_follow_up_batch(
                    replies,
                    owns_pull_request,
                    pull_request_base.as_deref(),
                )
            } else {
                orchestrator_core::brief::render_resume_batch(
                    replies,
                    owns_pull_request,
                    pull_request_base.as_deref(),
                )
            }
        };
        // The pictures of the messages this resume delivers go with its prompt. A refusal here fails the task before
        // any message is marked delivered.
        let delivered_ids: Vec<i64> = replies.iter().map(|reply| reply.id).collect();
        let waiting = store
            .undelivered_message_images(&task_id)
            .map_err(|error| format!("cannot read the pictures: {error}"))?;
        let pictures = match pictures_for_delivery(&agent, &delivered_ids, waiting) {
            Ok(pictures) => pictures,
            Err(reason) => return fail(reason),
        };
        for (reply, note) in rendered.iter_mut().zip(picture_notes(&replies, &pictures)) {
            if let Some(note) = note {
                reply.text.push_str("\n\n");
                reply.text.push_str(&note);
            }
        }
        let Some((prompt, delivered_count)) = render(rendered.as_slice()) else {
            return fail("the replies are too long to send in one turn");
        };
        if delivered_count != replies.len() {
            return fail("the replies are too long to send in one turn");
        }
        let pictures: Vec<orchestrator_agents::ImageInput> =
            pictures.into_iter().map(|(_, image)| image).collect();
        if !pictures.is_empty() && !prompt_fits_frame(&prompt, &pictures) {
            return fail(PROMPT_TOO_LARGE);
        }
        let number = target.attempt_number;
        // A missing worktree is permanent, so it fails the task instead of being planned again
        // on every pass. Only a store read that failed is retried.
        let Some(mut workspace) = store
            .list_workspaces()
            .map_err(|error| format!("cannot read the worktree: {error}"))?
            .into_iter()
            .rev()
            .find(|workspace| workspace.task_id == task_id)
        else {
            return fail("its worktree is no longer recorded");
        };
        // The task's slot went back to the pool, so this attempt continues in a new one. A
        // retried pass finds the workspace its first try recorded.
        let new_workspace = format!("{task_id}-workspace-{number}");
        if target.fresh_workspace && workspace.id != new_workspace && !workspace.is_in_place() {
            let previous = workspace;
            workspace = match self.reopen_workspace(&previous, &new_workspace, contract) {
                Ok(workspace) => workspace,
                Err(reason) => return fail(&reason),
            };
            if let Err(reason) = session_transcript::follow(
                &agent,
                Path::new(&previous.path),
                Path::new(&workspace.path),
                &agent_session_id,
            ) {
                return fail(reason);
            }
        }
        let mut job = Job {
            images: Arc::from(pictures),
            task_id: task_id.clone(),
            project_id: contract.project_id.clone(),
            attempt_id: target.attempt_id.clone(),
            session_id: format!("{task_id}-session-{number}-{}", target.sessions + 1),
            agent,
            objective: prompt,
            model_selection,
            permission: contract.permission,
            worktree: PathBuf::from(&workspace.path),
            base_commit: workspace.base_commit.clone(),
            slot: None,
            in_place: workspace.is_in_place(),
            owns_pull_request,
            babysit: None,
            continued: Continued::default(),
            // A follow-up reports to the status file it was first told about.
            status_dir: worker_status::status_dir(
                &self.config.data_dir,
                &task_id,
                target.status_attempt_number,
            ),
            session: JobSession::Resume(agent_session_id.clone()),
            diag: self.config.diagnostics.clone(),
            output: self.output.clone(),
        };
        // The same checks a first launch passed, against the status directory and slot it kept.
        match worker_environment::check_resume(
            &job,
            contract.kind,
            &workspace.branch,
            &contract.project_id,
        ) {
            Ok(slot) => job.slot = slot,
            Err(reason) => {
                return store
                    .fail_waiting_task(&task_id, reason)
                    .map_err(|error| format!("cannot fail the waiting task: {error}"));
            }
        }
        let delivery_tokens: Vec<_> = replies.iter().map(|reply| reply.delivery_token()).collect();
        if let Err(error) = store.begin_resume(
            &task_id,
            &Session {
                id: job.session_id.clone(),
                attempt_id: job.attempt_id.clone(),
                adapter: job.agent.clone(),
                state: SessionState::Spawning,
            },
            &agent_session_id,
            &delivery_tokens,
        ) {
            match WaitError::of(&error) {
                Some(WaitError::QuestionOpen) => return Ok(()),
                Some(WaitError::ReplyChanged) => {
                    self.request_pass();
                    return Ok(());
                }
                _ => return Err(format!("cannot start the resume: {error}")),
            }
        }
        job.diag.info(
            LOG,
            "worker_resumed",
            &job.event_fields(&[("replies", &delivery_tokens.len().to_string())]),
        );
        self.start_supervisor(job)
    }

    /// Starts a babysit session of a finished task whose pull request has events to act on (DPES-1295).
    /// Prepares a babysit on its own worker thread, so its fetch never holds the scheduling pass (DPES-1295). A babysit
    /// already being prepared is not prepared again. It runs in the task's worktree when the task still holds one, else
    /// in a slot leased for the session. The task keeps its state: nothing here verifies, publishes, or fails it.
    fn babysit(self: &Arc<Self>, task: &TaskRecord) {
        let task_id = task.contract.id.clone();
        if !lock(&self.babysit_claims).insert(task_id.clone()) {
            return;
        }
        let slot = WorkerSlot::new(self);
        let task = task.clone();
        let claimed = task_id.clone();
        let spawned = thread::Builder::new()
            .name(format!("babysit-{task_id}"))
            .spawn(move || {
                let prepared = {
                    let _claim = BabysitClaim {
                        inner: slot.0.clone(),
                        task_id: claimed.clone(),
                    };
                    match slot.0.prepare_babysit(&task) {
                        Ok(()) => true,
                        Err(error) => {
                            slot.0.config.diagnostics.error(
                                LOG,
                                "babysit_not_started",
                                &[("task_id", &claimed), ("error", &error)],
                            );
                            false
                        }
                    }
                };
                if prepared {
                    slot.0.request_pass();
                }
            });
        if let Err(error) = spawned {
            lock(&self.babysit_claims).remove(&task_id);
            self.config.diagnostics.error(
                LOG,
                "babysit_not_started",
                &[
                    ("task_id", &task_id),
                    (
                        "error",
                        &format!("cannot start the babysit thread: {error}"),
                    ),
                ],
            );
        }
    }

    /// Leases the worktree of a babysit and starts its agent. A lease that the babysit does not start with is
    /// returned, so a refused babysit holds no slot.
    fn prepare_babysit(self: &Arc<Self>, task: &TaskRecord) -> Result<(), String> {
        let store = &*self.store;
        let contract = &task.contract;
        let task_id = contract.id.clone();
        let Some(pull_request) = store
            .pull_request(&task_id)
            .map_err(|error| format!("cannot read the pull request: {error}"))?
            .filter(|row| row.state == orchestrator_core::landing::PrState::Open)
        else {
            // The pull request settled after the scheduler read it. Its watch ends that, so nothing is left to act on.
            return Ok(());
        };
        let replies: Vec<orchestrator_store::PendingReply> = store
            .pending_replies(&task_id)
            .map_err(|error| format!("cannot read the replies: {error}"))?
            .into_iter()
            .filter(|reply| reply.kind == orchestrator_store::ReplyKind::PullRequestEvents)
            .collect();
        if replies.is_empty() {
            return Ok(());
        }
        let endpoint =
            match worker_environment::babysit_endpoint(store, &task_id, &contract.project_id) {
                Ok(endpoint) => endpoint,
                Err(reason) => return self.refuse_babysit(&task_id, reason),
            };
        let Some(agent) = babysit_agent(contract, |agent| agent_installed(self, agent)) else {
            return self.refuse_babysit(
                &task_id,
                "no agent that enforces merge denials can run this task's permission level",
            );
        };
        let Some(previous) = store
            .list_workspaces()
            .map_err(|error| format!("cannot read the worktree: {error}"))?
            .into_iter()
            .rev()
            .find(|workspace| workspace.task_id == task_id)
        else {
            return self.refuse_babysit(&task_id, "its worktree is no longer recorded");
        };
        if previous.is_in_place() {
            return self.refuse_babysit(
                &task_id,
                "the task ran in its project directory, which has no branch to babysit",
            );
        }
        let lease = if self.slot_leased(&contract.project_id, &previous)?
            && self.slot_held_by(contract, &previous)?
        {
            None
        } else {
            let lease_id = format!("{task_id}-babysit-{}", uuid::Uuid::new_v4().hyphenated());
            Some(self.reopen_workspace(&previous, &lease_id, contract)?)
        };
        let workspace = lease.clone().unwrap_or(previous);
        if let Err(error) = sync_babysit_checkout(
            &workspace,
            &pull_request,
            &endpoint,
            &contract.project_id,
            self.config.fetch_pull_request_branch,
        ) {
            if let Some(leased) = &lease {
                self.release_workspaces(std::slice::from_ref(leased));
            }
            return match error {
                CheckoutError::Refused(reason) => self.refuse_babysit(&task_id, &reason),
                CheckoutError::Failed(error) => Err(error),
            };
        }
        if self.stop.load(Ordering::SeqCst) {
            if let Some(leased) = &lease {
                self.release_workspaces(std::slice::from_ref(leased));
            }
            return Err("the daemon is stopping before the babysit starts".to_owned());
        }
        if let Err(error) = self.start_babysit(
            task,
            &pull_request,
            &replies,
            &agent,
            &workspace,
            lease.clone(),
        ) {
            if let Some(leased) = &lease {
                self.release_workspaces(std::slice::from_ref(leased));
            }
            if error.starts_with(BABYSIT_LAUNCH_REFUSED) {
                return self.refuse_babysit(&task_id, &error);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Records and starts a babysit session in `workspace`, whose prompt is the pull request's events. `lease`
    /// is the workspace this session leased, which it returns when it ends.
    fn start_babysit(
        self: &Arc<Self>,
        task: &TaskRecord,
        pull_request: &orchestrator_store::PullRequestRow,
        replies: &[orchestrator_store::PendingReply],
        agent: &str,
        workspace: &Workspace,
        lease: Option<Workspace>,
    ) -> Result<(), String> {
        let store = &*self.store;
        let contract = &task.contract;
        let task_id = contract.id.clone();
        let attempt = task.attempts.last().ok_or("the task has no attempt")?;
        let status_dir =
            worker_status::status_dir(&self.config.data_dir, &task_id, attempt.attempt_number);
        worker_status::prepare(&status_dir)
            .map_err(|error| format!("cannot prepare the status file: {error}"))?;
        let rendered = replies_for_worker(replies, &contract.project_id, &status_dir);
        let Some((prompt, count)) = orchestrator_core::brief::render_babysit_batch(
            &rendered,
            pull_request.number,
            &pull_request.branch,
            &pull_request.base_branch,
        ) else {
            return Err("the pull request events are too long to send in one turn".into());
        };
        let delivered: Vec<i64> = replies.iter().take(count).map(|reply| reply.id).collect();
        let uuid = uuid::Uuid::new_v4().hyphenated().to_string();
        let session_id = format!("{task_id}-babysit-{uuid}");
        let mut job = Job {
            images: Arc::from(Vec::new()),
            task_id: task_id.clone(),
            project_id: contract.project_id.clone(),
            attempt_id: attempt.id.clone(),
            session_id: session_id.clone(),
            agent: agent.to_owned(),
            objective: prompt,
            model_selection: if agent == contract.agent {
                contract.model_selection.clone()
            } else {
                None
            },
            permission: contract.permission,
            worktree: PathBuf::from(&workspace.path),
            base_commit: workspace.base_commit.clone(),
            slot: None,
            in_place: false,
            // A babysit never pushes: the daemon publishes its commits (DPES-1295).
            owns_pull_request: false,
            status_dir: status_dir.clone(),
            session: JobSession::New(uuid),
            diag: self.config.diagnostics.clone(),
            output: self.output.clone(),
            babysit: Some(Babysit { leased: lease }),
            continued: Continued::default(),
        };
        let checkout = Checkout {
            path: PathBuf::from(&workspace.path),
            branch: workspace.branch.clone(),
            base_commit: workspace.base_commit.clone(),
        };
        let launch = worker_environment::prepare_launch(
            &job,
            &checkout,
            contract.kind,
            (self.config.locate_workflow_agent)(),
            contract.work_item.as_ref(),
        )
        .map_err(|reason| format!("{BABYSIT_LAUNCH_REFUSED}: {reason}"))?;
        job.slot = launch.slot;
        store
            .begin_babysit(
                &task_id,
                &Session {
                    id: session_id.clone(),
                    attempt_id: attempt.id.clone(),
                    adapter: agent.to_owned(),
                    state: SessionState::Spawning,
                },
                &delivered,
            )
            .map_err(|error| format!("cannot start the babysit: {error}"))?;
        job.diag.info(
            LOG,
            "babysit_started",
            &job.event_fields(&[
                ("pull_request", &pull_request.number.to_string()),
                ("replies", &delivered.len().to_string()),
            ]),
        );
        if let Err(error) = self.start_supervisor(job) {
            if let Err(settle) =
                store.update_session_state(&task_id, &session_id, SessionState::Aborted)
            {
                self.config.diagnostics.error(
                    LOG,
                    "babysit_session_not_settled",
                    &[("task_id", &task_id), ("error", &settle.to_string())],
                );
            }
            return Err(error);
        }
        Ok(())
    }

    /// Whether the slot of `workspace` is still leased to its task, not back in the pool.
    fn slot_leased(&self, project_id: &str, workspace: &Workspace) -> Result<bool, String> {
        let slots = self
            .store
            .worktree_slots(project_id)
            .map_err(|error| format!("cannot read the worktree slots: {error}"))?;
        Ok(slots
            .iter()
            .any(|slot| slot.slot_path == workspace.path && slot.released_at_ms.is_none()))
    }

    /// Whether treehouse still leases the slot of `workspace` to that workspace. The store alone cannot say so,
    /// since a slot returned to the pool can be leased again to another task.
    fn slot_held_by(
        &self,
        contract: &orchestrator_core::contract::TaskContract,
        workspace: &Workspace,
    ) -> Result<bool, String> {
        let repository = Repository::new(Path::new(&contract.project_id))
            .map_err(|error| format!("its repository cannot be opened: {error}"))?;
        let root = std::fs::canonicalize(&self.config.worktrees_root)
            .map_err(|error| format!("the worktree folder cannot be read: {error}"))?;
        let slots = self
            .treehouse
            .status(&root, repository.path())
            .map_err(|error| format!("the worktree slots cannot be read: {error}"))?;
        let workspace_path = std::fs::canonicalize(&workspace.path)
            .unwrap_or_else(|_| PathBuf::from(&workspace.path));
        Ok(slots.iter().any(|slot| {
            let slot_path =
                std::fs::canonicalize(&slot.path).unwrap_or_else(|_| slot.path.clone());
            slot_path == workspace_path
                && slot.lease_holder.as_deref() == Some(workspace.id.as_str())
        }))
    }

    /// Stops the watch of a finished task whose babysit cannot be prepared (DPES-1295). The scheduler plans no
    /// babysit for it until the watch is restarted, and the stop records why. The refusal is not an error to retry.
    fn refuse_babysit(&self, task_id: &str, detail: &str) -> Result<(), String> {
        let now = unix_now_ms() as i64;
        self.store
            .stop_pull_request_watch_on_failure(task_id, BABYSIT_PREPARATION_FAILED, now)
            .map_err(|error| format!("cannot stop the watch: {error}"))?;
        self.config.diagnostics.warn(
            LOG,
            "babysit_refused",
            &[("task_id", task_id), ("detail", detail)],
        );
        Ok(())
    }
}

/// The note each reply with pictures gets: the turn's picture numbers for it. The pictures follow the prompt in
/// the order of the replies, so the notes let the agent match each picture to its message.
fn picture_notes<T>(
    replies: &[orchestrator_store::PendingReply],
    pictures: &[(i64, T)],
) -> Vec<Option<String>> {
    let mut next = 1;
    replies
        .iter()
        .map(|reply| {
            let count = pictures
                .iter()
                .filter(|(message, _)| *message == reply.id)
                .count();
            if count == 0 {
                return None;
            }
            let first = next;
            next += count;
            let last = next - 1;
            Some(if first == last {
                format!("Attached to this message: picture {first} of this turn.")
            } else {
                format!("Attached to this message: pictures {first} to {last} of this turn.")
            })
        })
        .collect()
}

/// The length of `bytes` as standard base64 text, padding included.
fn base64_len(bytes: usize) -> usize {
    bytes.div_ceil(3) * 4
}

/// Takes an attempt that has no process yet through Running, so it ends Failed, and fails its task so it can be
/// retried. The messages it did not deliver stay waiting.
fn fail_unstarted_attempt(
    store: &SqliteStore,
    task_id: &str,
    attempt_id: &str,
    reason: &str,
) -> Result<(), String> {
    store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .map_err(|e| format!("cannot start task: {e}"))?;
    store
        .update_attempt_state(task_id, attempt_id, AttemptState::Running)
        .map_err(|e| format!("cannot start attempt: {e}"))?;
    store
        .record_attempt_failure(task_id, attempt_id, reason)
        .map_err(|e| format!("cannot fail attempt: {e}"))?;
    store
        .transition(task_id, TaskEvent::ExecutionFailed)
        .map_err(|e| format!("cannot fail task: {e}"))?;
    Ok(())
}

/// The waiting pictures a launch or a resume delivers with the messages it marks delivered, each tagged with its
/// message. Pictures go only to OMP, and their text must fit the budget the pictures share with the prompt.
fn pictures_for_delivery(
    agent: &str,
    delivered: &[i64],
    waiting: Vec<(i64, orchestrator_store::TaskMessageImage)>,
) -> Result<Vec<(i64, orchestrator_agents::ImageInput)>, &'static str> {
    let mine: Vec<_> = waiting
        .into_iter()
        .filter(|(message, _)| delivered.contains(message))
        .collect();
    if mine.is_empty() {
        return Ok(Vec::new());
    }
    if agent != OMP_AGENT {
        return Err(PICTURES_NEED_OMP);
    }
    let text: usize = mine
        .iter()
        .map(|(_, picture)| base64_len(picture.data.len()))
        .sum();
    if text > orchestrator_agents::omp::IMAGE_TEXT_BUDGET {
        return Err(PICTURES_TOO_LARGE);
    }
    Ok(mine
        .into_iter()
        .map(|(message, picture)| {
            (
                message,
                orchestrator_agents::ImageInput {
                    mime_type: picture.mime_type,
                    data: picture.data,
                },
            )
        })
        .collect())
}

/// Whether a prompt with its pictures fits one OMP frame. The frame is what OMP reads in one line.
fn prompt_fits_frame(prompt: &str, images: &[orchestrator_agents::ImageInput]) -> bool {
    orchestrator_agents::omp::prompt_command(prompt, images)
        .to_string()
        .len()
        .saturating_add(orchestrator_agents::omp::COMMAND_ID_OVERHEAD)
        <= orchestrator_agents::omp::FRAME_BYTES
}

/// The reason a refused launch shows when no message of it was delivered.
pub(crate) const PROMPT_REFUSED: &str =
    "The agent did not read the task's prompt. The daemon log has the reason. Retry the task.";
/// The reason a refused launch shows when it carried messages. They are marked delivered, so Retry does not send them
/// again; the user sends them in a new message.
pub(crate) const PROMPT_REFUSED_AFTER_MESSAGES: &str = "The agent did not read the prompt that carried the messages sent to this task. They are marked delivered, so Retry does not send them again. Send them again in a new message.";
/// The reason a failed launch shows when queued messages were already marked delivered to this session, or when that
/// delivery state could not be read.
pub(crate) const LAUNCH_FAILED_AFTER_MESSAGES: &str = "The daemon could not confirm that the agent read the messages sent to this task. They may already be marked delivered, so Retry will not resend them. Check whether the agent received them before sending them again in a new message; see the daemon log for details.";
const PICTURES_NEED_OMP: &str = "The pictures waiting for this task go only to OMP, and this attempt would run on another agent. Retry once OMP can run the task.";
const PICTURES_TOO_LARGE: &str = "The pictures waiting for this task are too large to send in one turn.";
const PROMPT_TOO_LARGE: &str = "The messages and their pictures are too large to send in one turn.";

/// The stored replies as the worker reads them. A user message that invokes a skill points the
/// worker at a copy staged in `status_dir`. Skill folders are read only when some user message
/// starts with `/`.
fn replies_for_worker(
    replies: &[orchestrator_store::PendingReply],
    project_id: &str,
    status_dir: &Path,
) -> Vec<orchestrator_core::brief::Reply> {
    use orchestrator_core::brief::{Reply, ReplyKind};
    let user = |reply: &orchestrator_store::PendingReply| {
        matches!(reply.kind, orchestrator_store::ReplyKind::UserMessage)
    };
    let skills = if replies.iter().any(|r| user(r) && r.text.starts_with('/')) {
        skill_roots(project_dir(project_id).as_deref())
    } else {
        Vec::new()
    };
    replies
        .iter()
        .map(|reply| Reply {
            kind: match reply.kind {
                orchestrator_store::ReplyKind::Answer => ReplyKind::Answer,
                orchestrator_store::ReplyKind::OrchestratorAnswer => ReplyKind::OrchestratorAnswer,
                orchestrator_store::ReplyKind::Reconcile => ReplyKind::Reconcile,
                orchestrator_store::ReplyKind::Message => ReplyKind::Message,
                orchestrator_store::ReplyKind::UserMessage => ReplyKind::UserMessage,
                orchestrator_store::ReplyKind::PullRequestEvents => ReplyKind::PullRequestEvents,
            },
            question: reply.question.clone(),
            text: if user(reply) {
                worker_message(&skills, &reply.text, &status_dir.join(STAGED_SKILLS_DIR))
            } else if reply.answer_changed && reply.kind == orchestrator_store::ReplyKind::Answer {
                format!(
                    "The person changed their answer. Use this answer instead:\n{}",
                    reply.text
                )
            } else {
                reply.text.clone()
            },
        })
        .collect()
}

/// Where a task runs: a fresh worktree, or (in place) the project directory itself.
pub(crate) struct Checkout {
    pub(crate) path: PathBuf,
    pub(crate) branch: String,
    pub(crate) base_commit: String,
}

/// The directory of an in-place project. No branch, no base commit, nothing created.
fn in_place_checkout(root: &str) -> Result<Checkout, GitError> {
    let path = PathBuf::from(root);
    if !path.is_dir() {
        return Err(GitError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the project directory does not exist",
        )));
    }
    Ok(Checkout {
        path,
        branch: String::new(),
        base_commit: String::new(),
    })
}

/// The agent CLI session a run starts or continues. A new id is the daemon's choice for Claude
/// and Copilot; Codex ignores it and reports its own.
#[derive(Clone)]
enum JobSession {
    New(String),
    Resume(String),
}

impl JobSession {
    fn as_task_session(&self) -> TaskSession<'_> {
        match self {
            Self::New(id) => TaskSession::New(id),
            Self::Resume(id) => TaskSession::Resume(id),
        }
    }
}

/// What a babysit session holds beyond its job: the workspace it leased for itself, which goes back to the
/// pool when the session ends. `None` when the session reused a slot its task still held.
#[derive(Clone)]
struct Babysit {
    leased: Option<Workspace>,
}

#[derive(Clone)]
struct Job {
    task_id: String,
    project_id: String,
    attempt_id: String,
    session_id: String,
    agent: String,
    objective: String,
    model_selection: Option<ModelSelection>,
    permission: PermissionLevel,
    worktree: PathBuf,
    /// The commit the worktree was created from. Empty for an in-place task.
    base_commit: String,
    /// The slot's Git directories, from launch. `None` for an in-place task.
    slot: Option<SlotDirs>,
    /// The task runs in its project's directory, not a worktree: nothing to commit.
    in_place: bool,
    /// The worker opens and owns its pull request, decided once per launch and resume (DPES-1108).
    owns_pull_request: bool,
    /// The attempt's status directory, the one path outside the worktree the agent may write.
    status_dir: PathBuf,
    session: JobSession,
    diag: Diagnostics,
    output: Arc<OutputStore>,
    /// The pictures the run's first prompt carries, in the order sent: those of the replies a resume delivers. A
    /// launch carries none.
    images: Arc<[orchestrator_agents::ImageInput]>,
    /// A babysit session of a finished task (DPES-1295). It changes no task state.
    babysit: Option<Babysit>,
    /// How this run was continued after its worker stopped with checklist items left.
    continued: Continued,
}

/// The checklist progress a continued session started from, and how many times its run was
/// continued so far. A launch or a resume starts from nothing.
#[derive(Clone, Copy, Debug, Default)]
struct Continued {
    from: Option<Progress>,
    times: u32,
}

impl Job {
    fn event_fields<'a>(&'a self, extra: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
        let mut fields = vec![
            ("task_id", self.task_id.as_str()),
            ("attempt_id", self.attempt_id.as_str()),
        ];
        fields.extend_from_slice(extra);
        fields
    }
}

/// Paths `git status` reports as changed or untracked in a worktree, or `None`
/// when it cannot be inspected. Used only to say how much work a failed or
/// interrupted run left behind; the worktree itself is never removed.
fn uncommitted_paths(job: &Job) -> Option<usize> {
    let worktree = job.worktree.as_path();
    if worktree.as_os_str().is_empty() {
        return None;
    }
    // A slot the agent re-attached is not inspected: a Git command there would run its filters.
    if let Some(slot) = &job.slot {
        if !slot_attached_to(worktree, &slot.common) {
            return None;
        }
    }
    git_checked(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .ok()
    .map(|output| String::from_utf8_lossy(&output.stdout).lines().count())
}

/// The preserved-work facts every failure event carries.
fn preserved_work(job: &Job) -> (String, String) {
    let worktree = job.worktree.display().to_string();
    let uncommitted =
        uncommitted_paths(job).map_or_else(|| "unknown".to_owned(), |count| count.to_string());
    (worktree, uncommitted)
}

/// Attempt failure reason when the directory of an in-place project is gone.
const HOME_DIRECTORY_MISSING: &str =
    "The project directory no longer exists. Check the home directory in Settings, then retry.";
/// Attempt failure reason when the attempt's status file cannot be made.
const STATUS_FILE_FAILED: &str =
    "The daemon could not prepare the task's status file. Check the daemon log for details, then retry.";
/// Attempt failure reason when the bundled treehouse cannot be run.
pub(crate) const WORKTREE_MANAGER_MISSING: &str =
    "The worktree manager is missing or could not be started. Reinstall the app, then retry.";
/// Attempt failure reason when the project's base branch no longer resolves.
pub(crate) const BASE_BRANCH_MISSING: &str = "The project's base branch no longer exists. Set a base branch that exists in the project defaults, or clear it, then retry.";

/// User-facing worktree failure reasons must never copy paths or raw Git
/// output from the daemon log into task records.
fn worktree_failure_reason(error: &GitError) -> &'static str {
    match error {
        GitError::InvalidBaseRef { refspec, .. } if refspec == "HEAD" => {
            "The repository has no commit at HEAD. Create an initial commit in the registered repository, then retry."
        }
        // Only a project's base branch reaches here: the reason never names it.
        GitError::InvalidBaseRef { .. } => BASE_BRANCH_MISSING,
        GitError::WorktreePoolFull => {
            "Every task worktree is in use. Archive finished tasks to free one, then retry."
        }
        GitError::TreehouseUnavailable { .. } => WORKTREE_MANAGER_MISSING,
        GitError::TreehouseTimeout { .. } => {
            "The worktree manager did not finish in time. Retry the task."
        }
        GitError::CreationFailed { source, .. } => worktree_failure_reason(source),
        _ => {
            "The daemon could not prepare a task worktree. Check the daemon log for details, then retry."
        }
    }
}

fn supervise(inner: &Inner, job: Job) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        supervise_inner(inner, &job)
    }));
    if outcome.is_err() {
        // The panic hook has already recorded the message and location.
        let (worktree, uncommitted) = preserved_work(&job);
        job.diag.error(
            LOG,
            "supervisor_panicked",
            &job.event_fields(&[
                ("task_state", "running"),
                ("worktree", &worktree),
                ("uncommitted_paths", &uncommitted),
                (
                    "recovery",
                    "task stays Running until the next daemon start reconciles it; worktree kept",
                ),
            ]),
        );
        // A panic may leave the agent running, so a babysit keeps its session and lease for reconciliation.
    }
}

fn supervise_inner(inner: &Inner, job: &Job) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            job.diag.error(
                LOG,
                "async_runtime_unavailable",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            fail_before_agent_exit(
                &inner.store,
                job,
                Some(
                    "The daemon could not start the agent runtime. Check the daemon log for details.",
                ),
            );
            return;
        }
    };
    let mut job = job.clone();
    // A worker that stopped with checklist items left runs again here, as a new session of the
    // same attempt, until the run settles.
    loop {
        match runtime.block_on(run_agent(inner, &job)) {
            Ok(Some(next)) => {
                job = next;
                continue;
            }
            // The cancellation owner is closed by now, so verification never races
            // the agent's own settlement.
            // A babysit never verifies a candidate: its task is finished, and the candidate path would publish again.
            Ok(None) if job.babysit.is_some() => {}
            Ok(None) => inner.verify_candidate(&job.task_id, &job.attempt_id),
            Err(error) => {
                let (worktree, uncommitted) = preserved_work(&job);
                job.diag.error(
                    LOG,
                    "supervision_error",
                    &job.event_fields(&[
                        ("error", &error),
                        ("worktree", &worktree),
                        ("uncommitted_paths", &uncommitted),
                    ]),
                );
                // The agent may still run, so a babysit keeps its session and lease for reconciliation.
            }
        }
        break;
    }
}

/// A new session id of the same length class, for the submit-time checks.
pub(crate) const SESSION_PLACEHOLDER: &str = "00000000-0000-4000-8000-000000000000";

/// The status directory the submit-time checks measure, of the same length class as a run's.
pub(crate) fn placeholder_status_dir(config: &ExecutorConfig) -> PathBuf {
    worker_status::status_dir(&config.data_dir, "task-0000000000000000", 1)
}

/// The channel the submit-time checks measure: a new session and the placeholder directory,
/// as far as the installed CLI offers them.
pub(crate) fn submit_channel(status_dir: &Path, support: ChannelSupport) -> RunChannel<'_> {
    RunChannel {
        status_dir: support.status_dir.then_some(status_dir),
        session: support
            .session
            .then_some(TaskSession::New(SESSION_PLACEHOLDER)),
        in_place: false,
        git_dirs: &[],
    }
}

/// Which status-channel flags the installed CLI offers (DPES-1108 phase 4). A CLI without
/// them still runs, as one without the workflow agent's flags does: without `--add-dir` its
/// worker cannot write the status file outside a full-access sandbox, and without the session
/// flags a wait fails closed instead of waiting. Codex names its own session, and `exec
/// resume` is a subcommand that `exec --help` cannot show, so Codex always counts as offering
/// it; a resume on a Codex without it fails to start and fails the task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChannelSupport {
    pub(crate) status_dir: bool,
    pub(crate) session: bool,
}

impl ChannelSupport {
    /// What the length checks measure: everything a run may add.
    pub(crate) const ALL: Self = Self {
        status_dir: true,
        session: true,
    };

    fn from_help(agent: &str, help: &CliHelp) -> Self {
        Self {
            status_dir: help.offers("--add-dir"),
            session: agent == CODEX_AGENT
                || (help.offers("--session-id") && help.offers("--resume")),
        }
    }
}

impl ExecutorConfig {
    /// The channel flags the CLI at `program` offers. Without help (the probe failed) every
    /// flag is kept, and the launch check refuses the CLI.
    pub(crate) async fn offered_channel(
        &self,
        agent: &str,
        program: &Path,
        executable: &Executable,
    ) -> ChannelSupport {
        match self.help_for(agent, program, executable).await {
            Some(help) => ChannelSupport::from_help(agent, &help),
            None => ChannelSupport::ALL,
        }
    }
}

/// What a task run passes beyond its prompt: its status directory and its session, when the
/// CLI offers them, and whether it runs in place (Codex then needs `--skip-git-repo-check`).
#[derive(Clone, Copy)]
pub(crate) struct RunChannel<'a> {
    pub(crate) status_dir: Option<&'a Path>,
    pub(crate) session: Option<TaskSession<'a>>,
    pub(crate) in_place: bool,
    /// The slot's git directories a commit writes: its gitdir, `objects`, and the branch refs.
    /// Never the common `config`, `hooks` or `info`.
    pub(crate) git_dirs: &'a [PathBuf],
}

impl RunChannel<'_> {
    /// Every directory beyond the worktree the run may write: the status directory, then the
    /// git directories.
    fn write_dirs(&self) -> Vec<&Path> {
        self.status_dir
            .into_iter()
            .chain(self.git_dirs.iter().map(PathBuf::as_path))
            .collect()
    }
}

pub(crate) fn cli_guard_for_launch(
    store: &SqliteStore,
    role: CliRole,
    permission: PermissionLevel,
    project_code: Option<&str>,
) -> CliGuardProjection {
    if permission == PermissionLevel::Full && !role.denies_all_guarded_clis() {
        return CliGuardProjection::default();
    }
    let effective_project = match role {
        CliRole::Global | CliRole::WorkstreamCoordinator | CliRole::Reviewer => None,
        CliRole::Worker => project_code,
    };
    let now = unix_now_ms();
    let grants = store
        .active_cli_grants_for(effective_project, now)
        .unwrap_or_default();
    CliGuardPolicy::default().project_for_role(role, &grants, effective_project, now)
}

const MCP_SERVERS_UNREADABLE: &str =
    "The MCP server settings could not be read, so the task did not start. Check the daemon log.";

/// The external MCP servers a task launch runs: every enabled one for its project at Auto and Full,
/// and none at Restricted or Extended, which run only the CLI's own servers.
pub(crate) fn external_mcp_for_task_launch(
    store: &SqliteStore,
    permission: PermissionLevel,
    project_id: &str,
) -> Result<Vec<McpServerRecord>, StoreError> {
    match permission {
        PermissionLevel::Auto | PermissionLevel::Full => {
            store.active_mcp_servers_for(Some(&crate::api::project_code(project_id)))
        }
        PermissionLevel::Restricted | PermissionLevel::Extended => Ok(Vec::new()),
    }
}

/// Task launches (both `Implement` and `Investigate`/scout) run as `CliRole::Worker` so explicit
/// user grants reach scouts; `CliRole::Reviewer` is reserved for independent verification reviews.
fn cli_guard_for_task_launch(store: &SqliteStore, job: &Job) -> CliGuardProjection {
    let guard = cli_guard_for_launch(
        store,
        CliRole::Worker,
        job.permission,
        Some(&crate::api::project_code(&job.project_id)),
    );
    if job.owns_pull_request || job.babysit.is_some() {
        allow_gh_to_owner(guard)
    } else {
        guard
    }
}

/// An owner or a babysit needs `gh` for its pull request, so `gh` is removed from `denied_clis`. We do not add
/// a blanket `gh` entry to `allowed_clis` (preserving any explicit user grant), so ungranted `gh`
/// subcommands remain subject to the level's approval checks (DPES-1108).
fn allow_gh_to_owner(mut guard: CliGuardProjection) -> CliGuardProjection {
    guard.denied_clis.retain(|cli| cli != "gh");
    guard
}

/// The program and argument vector the daemon launches for `agent`, or `None`
/// when the agent has no daemon launcher, or cannot resume `channel`'s session at
/// `permission`. Shared by the launch and by the submit-time command-line check so the two
/// cannot disagree; the selected model, effort, workflow agent, status directory and session
/// are part of the vector, so the check measures them too. The channel flags come after the
/// level's own, so a CLI that lacks a level flag is named for that flag first.
#[allow(clippy::too_many_arguments)]
pub(crate) fn agent_command(
    config: &ExecutorConfig,
    agent: &str,
    objective: &str,
    selection: Option<&ModelSelection>,
    permission: PermissionLevel,
    workflow_agent: Option<&WorkflowAgent>,
    channel: RunChannel<'_>,
    cli_guard: &CliGuardProjection,
    task: task_session::TaskFlags,
    external_mcp: &[McpServerRecord],
) -> Option<(PathBuf, Vec<String>)> {
    let model = selection.and_then(|s| s.model.as_deref());
    let effort = selection.and_then(|s| s.effort.as_deref());
    match agent {
        CODEX_AGENT => {
            let program = config
                .codex_program
                .clone()
                .unwrap_or_else(|| PathBuf::from("codex"));
            let write_dirs = channel.write_dirs();
            if let Some(TaskSession::Resume(id)) = channel.session {
                let args = CodexAdapter::args_for_resume(
                    permission,
                    id,
                    objective,
                    model,
                    effort,
                    workflow_agent,
                    &write_dirs,
                    channel.in_place,
                    external_mcp,
                )?;
                return Some((program, args));
            }
            let mut args = CodexAdapter::args_for_task(
                permission,
                objective,
                model,
                effort,
                workflow_agent,
                external_mcp,
            )?;
            if !write_dirs.is_empty() {
                let separator = args.iter().rposition(|arg| arg == "--")?;
                args.splice(
                    separator..separator,
                    task_session::add_dir_args(&write_dirs),
                );
            }
            // `codex exec` refuses a directory that is not a Git repository unless told otherwise.
            if channel.in_place {
                args.insert(1, "--skip-git-repo-check".to_owned());
            }
            Some((program, args))
        }
        CLAUDE_AGENT => {
            let mut args = ClaudeCodeAdapter::args_for_task(
                permission,
                objective,
                model,
                effort,
                workflow_agent,
                cli_guard,
                task,
                external_mcp,
            );
            args.extend(task_session::add_dir_args(&channel.write_dirs()));
            if let Some(session) = channel.session {
                args.extend(task_session::claude_session_args(session));
            }
            Some((
                config
                    .claude_program
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("claude")),
                args,
            ))
        }
        // Submit-time length check only. The launch builds the real vector in
        // `spawn_copilot`, where the run directory and worktree are known; these
        // placeholders are the same length class.
        COPILOT_AGENT => {
            let mut args = CopilotAdapter::task_args(
                objective,
                Path::new("<copilot-usage-file>"),
                Path::new("<task-worktree>"),
                permission,
                config.copilot_credit_cap,
                workflow_agent,
                cli_guard,
                task,
                external_mcp,
            );
            args.extend(CopilotAdapter::selection_args(model, effort));
            extend_copilot_channel(&mut args, permission, channel);
            Some((
                config
                    .copilot_program
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("copilot")),
                args,
            ))
        }
        _ => None,
    }
}

/// Copilot's status directory, write rule and session flag, in that order.
fn extend_copilot_channel(
    args: &mut Vec<String>,
    permission: PermissionLevel,
    channel: RunChannel<'_>,
) {
    args.extend(task_session::copilot_dir_args(
        &channel.write_dirs(),
        permission,
    ));
    if let Some(session) = channel.session {
        args.push(task_session::copilot_session_arg(session));
    }
}

impl Job {
    /// The Git guard the child runs under. A babysit gets the local guard at every level, so it has no push
    /// credential. An owner pushes through `gh`. A task below Full gets the local guard. Full is unrestricted by
    /// definition, and chat never comes through here.
    fn git_guard(&self) -> orchestrator_git::GitGuard {
        if self.babysit.is_some() {
            // A babysit gets no push credential at any level: the daemon publishes its commits (DPES-1295).
            orchestrator_git::GitGuard::Local
        } else if self.owns_pull_request {
            orchestrator_git::GitGuard::Push
        } else if self.permission != PermissionLevel::Full {
            orchestrator_git::GitGuard::Local
        } else {
            orchestrator_git::GitGuard::None
        }
    }

    /// What the run may do beyond its level's flags.
    fn task_flags(&self) -> task_session::TaskFlags {
        task_session::TaskFlags {
            owns_pull_request: self.owns_pull_request,
            babysit: self.babysit.is_some(),
        }
    }

    /// The run's channel, limited to what the CLI offers.
    fn channel(&self, support: ChannelSupport) -> RunChannel<'_> {
        RunChannel {
            status_dir: support.status_dir.then_some(self.status_dir.as_path()),
            session: support.session.then(|| self.session.as_task_session()),
            in_place: self.in_place,
            git_dirs: self
                .slot
                .as_ref()
                .map_or(&[], |slot| slot.grants.as_slice()),
        }
    }
}

/// Says the installed CLI lacks a channel flag, so the run launches without it. A resume
/// never launches without its session flag: the caller refuses it first.
fn warn_unsupported_channel(job: &Job, support: ChannelSupport) {
    let missing = match (support.status_dir, support.session) {
        (true, true) => return,
        (false, true) => "--add-dir",
        (true, false) => "--session-id or --resume",
        (false, false) => "--add-dir, --session-id or --resume",
    };
    let reason = format!(
        "installed CLI does not offer {missing}; the worker cannot report its status or wait"
    );
    job.diag.warn(
        LOG,
        "status_channel_unsupported",
        &job.event_fields(&[("reason", &reason)]),
    );
}

/// The channel one launch uses, and the refusal of a resume the CLI cannot run.
async fn launch_channel(
    config: &ExecutorConfig,
    job: &Job,
    program: &Path,
    executable: &Executable,
) -> Result<ChannelSupport, LaunchFailure> {
    let support = config
        .offered_channel(&job.agent, program, executable)
        .await;
    if matches!(job.session, JobSession::Resume(_)) && !support.session {
        return Err(CompatibilityError::MissingFlag("--resume".to_owned()).into());
    }
    warn_unsupported_channel(job, support);
    Ok(support)
}

/// Checks a launch's model selection against a fresh catalog read. The catalog may have changed
/// since submission (signed out, CLI replaced), so this runs before any CLI is started.
async fn check_launch_selection(config: &ExecutorConfig, job: &Job) -> Result<(), String> {
    let Some(selection) = job.model_selection.as_ref() else {
        return Ok(());
    };
    config
        .read_catalog(&job.agent, &job.worktree, LAUNCH_CATALOG_TIMEOUT)
        .await
        .validate(selection.model.as_deref(), selection.effort.as_deref())
        .map_err(|error| format!("model selection refused: {}", log_safe(&error.to_string())))
}

/// Launches a Copilot task. The run directory lives in the handle, so it is
/// removed when the run ends. A model or effort choice goes on the command line.
async fn spawn_copilot(
    config: &ExecutorConfig,
    job: &Job,
    workflow_agent: Option<WorkflowAgent>,
    cli_guard: &CliGuardProjection,
    external_mcp: &[McpServerRecord],
) -> Result<(Box<dyn AgentHandle>, ChannelSupport), LaunchFailure> {
    let mut adapter = CopilotAdapter::new();
    if let Some(program) = &config.copilot_program {
        adapter = adapter.with_program(program);
    }
    let program = adapter
        .locate()
        .ok_or("the copilot executable was not found")?;
    let executable = Executable::read(&program).map_err(|_| CompatibilityError::Unconfirmed)?;
    check_launch_selection(config, job).await?;
    let (workflow_agent, missing) = config
        .offered_workflow_agent(&job.agent, &program, &executable, workflow_agent)
        .await;
    if let Some(flag) = missing {
        warn_unsupported_workflow_agent(job, flag);
    }
    let support = launch_channel(config, job, &program, &executable).await?;
    let run = CopilotRun::create(&config.data_dir.join(COPILOT_RUNS_DIR))
        .map_err(|error| format!("cannot create the Copilot run directory: {error}"))?;
    let mut args = CopilotAdapter::task_args(
        &job.objective,
        &run.usage_file(),
        &job.worktree,
        job.permission,
        config.copilot_credit_cap,
        workflow_agent.as_ref(),
        cli_guard,
        job.task_flags(),
        external_mcp,
    );
    let selection = job.model_selection.as_ref();
    args.extend(CopilotAdapter::selection_args(
        selection.and_then(|s| s.model.as_deref()),
        selection.and_then(|s| s.effort.as_deref()),
    ));
    extend_copilot_channel(&mut args, job.permission, job.channel(support));
    config
        .check_launch(&job.agent, &program, &executable, &args)
        .await?;
    let request = AgentLaunchRequest {
        git_guard: job.git_guard(),
        program,
        args,
        working_dir: job.worktree.clone(),
    };
    adapter
        .spawn_run(request, Some(run))
        .await
        .map(|handle| (handle, support))
        .map_err(|error| error.to_string().into())
}

#[derive(Debug)]
enum LaunchFailure {
    Compatibility(CompatibilityError),
    Other(String),
    /// The launch's prompt was refused before the agent read it: the agent or its launcher rejected it, or it was
    /// too large for one frame. Run agent turns this into the reason the task shows.
    Prompt(String),
}

impl From<CompatibilityError> for LaunchFailure {
    fn from(error: CompatibilityError) -> Self {
        Self::Compatibility(error)
    }
}

impl From<String> for LaunchFailure {
    fn from(reason: String) -> Self {
        Self::Other(reason)
    }
}

impl From<&str> for LaunchFailure {
    fn from(reason: &str) -> Self {
        Self::Other(reason.to_owned())
    }
}

/// The workflow agent a run launches with: the copy the preflight staged in the status
/// directory, never the shared plugin cache.
fn launch_workflow_agent(job: &Job) -> Option<WorkflowAgent> {
    workflow_agent::plugin_at(&job.status_dir.join(worker_environment::PLUGIN_DIR))
}

/// Says the installed CLI cannot take the workflow agent, so the attempt launches plain.
fn warn_unsupported_workflow_agent(job: &Job, flag: &str) {
    let reason =
        format!("installed CLI does not offer {flag}; launching without the pstack workflow agent");
    job.diag.warn(
        LOG,
        "workflow_agent_unsupported",
        &job.event_fields(&[("reason", &reason)]),
    );
}

async fn spawn_agent(
    config: &ExecutorConfig,
    job: &Job,
    workflow_agent: Option<WorkflowAgent>,
    cli_guard: &CliGuardProjection,
    external_mcp: &[McpServerRecord],
) -> Result<(Box<dyn AgentHandle>, ChannelSupport), LaunchFailure> {
    if job.agent == COPILOT_AGENT {
        return spawn_copilot(config, job, workflow_agent, cli_guard, external_mcp).await;
    }
    if job.agent == orchestrator_agents::OMP_AGENT {
        return spawn_omp(config, job, workflow_agent).await;
    }
    let selection = job.model_selection.as_ref();
    let program = config
        .locate_agent(&job.agent)
        .ok_or("the agent executable was not found")?;
    let executable = Executable::read(&program).map_err(|_| CompatibilityError::Unconfirmed)?;
    let (workflow_agent, missing) = config
        .offered_workflow_agent(&job.agent, &program, &executable, workflow_agent)
        .await;
    if let Some(flag) = missing {
        warn_unsupported_workflow_agent(job, flag);
    }
    let support = launch_channel(config, job, &program, &executable).await?;
    let Some((_, args)) = agent_command(
        config,
        &job.agent,
        &job.objective,
        selection,
        job.permission,
        workflow_agent.as_ref(),
        job.channel(support),
        cli_guard,
        job.task_flags(),
        external_mcp,
    ) else {
        return Err(format!(
            "agent {:?} has no daemon launcher for this run at {} permission",
            job.agent,
            job.permission.as_str()
        )
        .into());
    };
    check_launch_selection(config, job).await?;
    let detect = match job.agent.as_str() {
        CODEX_AGENT => {
            let adapter = CodexAdapter::new().with_program(program.clone());
            let caps = adapter.detect().await.map_err(|error| error.to_string())?;
            if !(caps.streaming && caps.structured_output && caps.cancellation) {
                return Err("codex lacks streaming, structured output or cancellation".into());
            }
            AdapterChoice::Codex(adapter)
        }
        _ => {
            let adapter = ClaudeCodeAdapter::new().with_program(program.clone());
            adapter.detect().await.map_err(|error| error.to_string())?;
            AdapterChoice::Claude(adapter)
        }
    };
    config
        .check_launch(&job.agent, &program, &executable, &args)
        .await?;
    let request = AgentLaunchRequest {
        git_guard: job.git_guard(),
        program,
        args,
        working_dir: job.worktree.clone(),
    };
    let result = match detect {
        AdapterChoice::Codex(adapter) => adapter.spawn(request).await,
        AdapterChoice::Claude(adapter) => adapter.spawn(request).await,
        AdapterChoice::Omp(adapter) => adapter.spawn(request).await,
    };
    result
        .map(|handle| (handle, support))
        .map_err(|error| error.to_string().into())
}

/// Launches one harness check's task. It is a real launch: the same probes, argv, channel and
/// adapter as a task, in the scratch worktree, with no store, project or pool slot behind it.
pub(crate) async fn launch_harness_check(
    config: &ExecutorConfig,
    agent: &str,
    objective: &str,
    scratch: &Scratch,
    cli_guard: &CliGuardProjection,
) -> Result<Box<dyn AgentHandle>, String> {
    let session_id = uuid::Uuid::new_v4().hyphenated().to_string();
    let job = Job {
        images: Arc::from(Vec::new()),
        task_id: "harness-check".to_owned(),
        project_id: String::new(),
        attempt_id: session_id.clone(),
        session_id: session_id.clone(),
        agent: agent.to_owned(),
        objective: objective.to_owned(),
        model_selection: None,
        permission: TASK_DEFAULT_PERMISSION,
        worktree: scratch.worktree.clone(),
        base_commit: scratch.base_commit.clone(),
        slot: Some(scratch.slot.clone()),
        in_place: false,
        owns_pull_request: false,
        status_dir: scratch.status_dir.clone(),
        session: JobSession::New(session_id),
        babysit: None,
        continued: Continued::default(),
        diag: config.diagnostics.clone(),
        output: Arc::new(OutputStore::default()),
    };
    match spawn_agent(config, &job, None, cli_guard, &[]).await {
        Ok((handle, _support)) => Ok(handle),
        Err(LaunchFailure::Compatibility(error)) => Err(error.to_string()),
        Err(LaunchFailure::Other(detail)) => Err(detail),
        Err(LaunchFailure::Prompt(detail)) => Err(detail),
    }
}

enum AdapterChoice {
    Codex(CodexAdapter),
    Claude(ClaudeCodeAdapter),
    #[allow(dead_code)]
    Omp(orchestrator_agents::OmpAdapter),
}

/// Launch one task worker through the bundled OMP RPC adapter (`--mode rpc`).
async fn spawn_omp(
    config: &ExecutorConfig,
    job: &Job,
    workflow_agent: Option<WorkflowAgent>,
) -> Result<(Box<dyn AgentHandle>, ChannelSupport), LaunchFailure> {
    let resolved = if let Some(override_path) = &config.omp_program {
        orchestrator_agents::omp::ResolvedOmp {
            program: override_path.clone(),
            source: orchestrator_agents::OmpSource::Override,
        }
    } else {
        orchestrator_agents::omp::locate_omp().ok_or_else(|| {
            LaunchFailure::Other("the bundled omp executable was not found".into())
        })?
    };
    let resolved_mode = orchestrator_agents::modes::resolve(
        orchestrator_agents::OMP_AGENT,
        &orchestrator_agents::modes::ModeRequest::Legacy(job.permission),
    )
    .ok_or_else(|| {
        LaunchFailure::Other(format!(
            "omp has no permission mode mapping for {}",
            job.permission.as_str()
        ))
    })?;

    let auto_config_path = if job.permission == PermissionLevel::Auto {
        let omp_dir = config.data_dir.join("omp");
        let _ = std::fs::create_dir_all(&omp_dir);
        let cfg_path = omp_dir.join("auto-v1.yml");
        let _ = std::fs::write(&cfg_path, orchestrator_agents::omp::AUTO_V1_CONFIG_YAML);
        Some(cfg_path)
    } else {
        None
    };

    let session_dir = config
        .data_dir
        .join("omp-sessions")
        .join(job.task_id.to_string());
    let _ = std::fs::create_dir_all(&session_dir);
    let launch = orchestrator_agents::OmpLaunch {
        program: resolved.program.clone(),
        source: resolved.source,
        model: job.model_selection.as_ref().and_then(|s| s.model.clone()),
        thinking: job.model_selection.as_ref().and_then(|s| s.effort.clone()),
        mode: orchestrator_agents::OmpMode::Rpc,
        resolved_mode,
        session: Some(orchestrator_agents::OmpSession {
            session_dir,
            resume_session_id: match job.session.as_task_session() {
                TaskSession::Resume(id) => Some(id.to_owned()),
                TaskSession::New(_) => None,
            },
        }),
        auto_config_path,
        extra_config_paths: Vec::new(),
        only_mcp: None,
        append_system_prompt: workflow_agent.map(|w| w.agent_file()),
    };
    let args = orchestrator_agents::omp::build_argv(&launch);
    let adapter = orchestrator_agents::OmpAdapter::with_program(resolved.program.clone());
    let mut handle = adapter
        .spawn_omp(
            AgentLaunchRequest {
                git_guard: job.git_guard(),
                program: resolved.program,
                args,
                working_dir: job.worktree.clone(),
            },
            orchestrator_agents::OmpMode::Rpc,
        )
        .await
        .map_err(|e| LaunchFailure::Other(e.to_string()))?;
    handle
        .perform_handshake()
        .await
        .map_err(|e| LaunchFailure::Other(e.to_string()))?;
    let payload = orchestrator_agents::omp::prompt_command(&job.objective, &job.images);
    if payload
        .to_string()
        .len()
        .saturating_add(orchestrator_agents::omp::COMMAND_ID_OVERHEAD)
        > orchestrator_agents::omp::FRAME_BYTES
    {
        return Err(LaunchFailure::Prompt(format!(
            "the prompt and its pictures take more than OMP's {}-byte frame",
            orchestrator_agents::omp::FRAME_BYTES
        )));
    }
    let response = handle
        .send_command(payload)
        .await
        .map_err(|e| LaunchFailure::Other(e.to_string()))?;
    if !response.success {
        let reason = response
            .error
            .unwrap_or_else(|| "no reason given".to_owned());
        return Err(LaunchFailure::Prompt(format!("OMP rejected the prompt: {reason}")));
    }
    Ok((
        Box::new(handle),
        ChannelSupport {
            status_dir: false,
            session: true,
        },
    ))
}

/// Runs one session of `job` to its settlement. Returns the next session's job when the worker
/// stopped with checklist items left and the run continues.
async fn run_agent(inner: &Inner, job: &Job) -> Result<Option<Job>, String> {
    let store = &*inner.store;
    let Some(workflow) = launch_workflow_agent(job) else {
        fail_launch(inner, job, worker_environment::STAGED_PLUGIN_MISSING);
        return Ok(None);
    };
    let cli_guard = cli_guard_for_task_launch(store, job);
    let external_mcp = match external_mcp_for_task_launch(store, job.permission, &job.project_id) {
        Ok(servers) => servers,
        Err(error) => {
            job.diag.error(
                LOG,
                "mcp_servers_unreadable",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            fail_launch(inner, job, MCP_SERVERS_UNREADABLE);
            return Ok(None);
        }
    };
    let (mut handle, support) = match spawn_agent(
        &inner.config,
        job,
        Some(workflow),
        &cli_guard,
        &external_mcp,
    )
    .await
    {
        Ok(spawned) => spawned,
        Err(error) => {
            let (reason, detail) = match error {
                LaunchFailure::Compatibility(error) => {
                    let detail = error.to_string();
                    (format!("{} task at {} permission did not start. {detail}", job.agent, job.permission.as_str()), detail)
                }
                LaunchFailure::Other(detail) => {
                    let delivered = match store.messages_delivered_to_session(&job.session_id) {
                        Ok(delivered) => Some(delivered),
                        Err(error) => {
                            job.diag.error(
                                LOG,
                                "delivered_messages_unreadable",
                                &job.event_fields(&[("error", &error.to_string())]),
                            );
                            None
                        }
                    };
                    let reason = match delivered {
                        Some(false) => "The daemon could not start the selected agent. Check that its CLI is installed and signed in, then retry; see the daemon log for details.",
                        Some(true) | None => LAUNCH_FAILED_AFTER_MESSAGES,
                    };
                    (reason.to_owned(), detail)
                }
                LaunchFailure::Prompt(detail) => {
                    let delivered = match store.messages_delivered_to_session(&job.session_id) {
                        Ok(delivered) => Some(delivered),
                        Err(error) => {
                            job.diag.error(
                                LOG,
                                "delivered_messages_unreadable",
                                &job.event_fields(&[("error", &error.to_string())]),
                            );
                            None
                        }
                    };
                    let reason = match delivered {
                        Some(false) => PROMPT_REFUSED,
                        Some(true) => PROMPT_REFUSED_AFTER_MESSAGES,
                        None => LAUNCH_FAILED_AFTER_MESSAGES,
                    };
                    (reason.to_owned(), detail)
                }
            };
            fail_launch(inner, job, &reason);
            let (worktree, uncommitted) = preserved_work(job);
            job.diag.error(
                LOG,
                "agent_launch_failed",
                &job.event_fields(&[
                    ("agent", &job.agent),
                    ("error", &detail),
                    ("worktree", &worktree),
                    ("uncommitted_paths", &uncommitted),
                ]),
            );
            return Ok(None);
        }
    };
    // The level and the argument mapping the run launched with. Recorded here,
    // after the spawn, so a launch that never started records nothing.
    inner.output.begin(&job.session_id);
    let _output_ended = EndOnDrop {
        store: &inner.output,
        session_id: &job.session_id,
    };
    let profile =
        orchestrator_agents::permission::task_profile(&job.agent, job.permission).unwrap_or("none");
    job.diag.info(
        LOG,
        "agent_launched",
        &job.event_fields(&[
            ("agent", &job.agent),
            ("permission_level", job.permission.as_str()),
            ("permission_profile", profile),
        ]),
    );
    #[cfg(test)]
    if inner.config.wait_for_exit_before_identity {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !handle.try_exited().map_err(|error| error.to_string())? {
            if std::time::Instant::now() >= deadline {
                return Err("agent did not exit".into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
    let run_marker = handle.run_marker();
    let identity = match capture_process_identity(handle.pid()) {
        Ok(identity) => store
            .record_session_identity_with_marker(
                &job.task_id,
                &job.session_id,
                &identity,
                run_marker.as_ref().map(RunMarker::as_str),
            )
            .map_err(|error| format!("cannot persist process identity: {error}")),
        Err(error) => match handle.try_exited() {
            Ok(true) => {
                job.diag
                    .warn(LOG, "identity_skipped_agent_exited", &job.event_fields(&[]));
                Ok(())
            }
            _ => Err(format!("process identity unavailable: {error}")),
        },
    };
    if let Err(message) = identity {
        reap(&mut *handle, job).await;
        fail_launch(
            inner,
            job,
            "The daemon could not verify the agent process and stopped the run. Check the daemon log for details.",
        );
        return Err(message);
    }
    // Shutdown's sweep reads the records, so an agent launched after it took its snapshot
    // must stop itself here: its identity is recorded before this check.
    if inner.stop.load(Ordering::SeqCst) {
        reap(&mut *handle, job).await;
        return Err(
            "daemon stopped while the agent was starting; its process tree was stopped".into(),
        );
    }
    store
        .update_session_state(&job.task_id, &job.session_id, SessionState::Running)
        .map_err(|error| format!("cannot mark session running: {error}"))?;
    let owner = CancellationOwner::new(
        job.task_id.clone(),
        job.attempt_id.clone(),
        job.session_id.clone(),
        uuid::Uuid::new_v4().simple().to_string(),
    )
    .map_err(|error| format!("cannot create cancellation owner: {error}"))?;
    let owner = match capture_exact_process_identity(std::process::id()) {
        Ok(identity) => owner.with_exact_process_identity(identity),
        Err(error) => {
            job.diag.warn(
                LOG,
                "owner_identity_unavailable",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            owner
        }
    };
    if let Err(error) = store.register_cancellation_owner(&owner) {
        reap(&mut *handle, job).await;
        fail_after_agent_exit(
            store,
            job,
            &format!("Supervision error: cannot register cancellation owner: {error}"),
            None,
        );
        return Err(format!("cannot register cancellation owner: {error}"));
    }

    // A new session reads the attempt's status file after the lines earlier sessions left.
    let after = store
        .last_status_line(&job.task_id, &job.attempt_id)
        .unwrap_or(0);
    // Claude and Copilot took the id the daemon chose, when the CLI offers the flag; Codex
    // reports its own when it starts. A resume continues the id it named. A babysit records none: its
    // session is PR-only, so a user's follow-up must not continue it (DPES-1295).
    let known_session = match &job.session {
        JobSession::New(_)
            if job.babysit.is_some() || job.agent == CODEX_AGENT || !support.session =>
        {
            None
        }
        JobSession::New(id) => {
            match store.record_agent_session_id(&job.task_id, &job.session_id, id) {
                Ok(()) => Some(id.clone()),
                Err(error) => {
                    job.diag.error(
                        LOG,
                        "agent_session_id_not_recorded",
                        &job.event_fields(&[("error", &error.to_string())]),
                    );
                    None
                }
            }
        }
        JobSession::Resume(id) => Some(id.clone()),
    };
    let mut tail = StatusTail::new(
        job.status_dir
            .join(orchestrator_core::worker_status::STATUS_FILE_NAME),
        after,
        known_session,
    );
    let (cmd_tx, cmd_rx) = tokio::sync::mpsc::channel(4);
    let mut commands = WorkerTurnCommands {
        registry: &inner.turn_commands,
        sender: Some(cmd_tx),
        receiver: cmd_rx,
    };
    if tail.agent_session_id.is_some() || job.babysit.is_some() {
        commands.register(&job.task_id);
    }
    // Check after registering so a stop that already settled the watch cannot miss the channel.
    if job.babysit.is_some() && babysit_watch_settled(store, &job.task_id) {
        if let Some(sender) = lock(&inner.turn_commands).get(&job.task_id) {
            let _ = sender.try_send(TurnCommand::Interrupt);
        }
    }
    let board = Some(inner.board.as_ref());
    let steers = inner
        .config
        .steer
        .register(&job.session_id, &job.agent, handle.accepts_steer());
    let monitored = monitor_agent_with(
        handle,
        store,
        &owner,
        job,
        board,
        Some(&mut tail),
        Some(steers),
        Some(&mut commands),
    )
    .await;
    inner.config.steer.forget(&job.session_id);
    lock(&inner.turn_commands).remove(&job.task_id);
    inner.board.forget(&job.session_id);
    tail.drain(store, job);
    if let (COPILOT_AGENT, Ok(outcome)) = (job.agent.as_str(), &monitored) {
        inner.config.copilot_sign_in.record_run(&outcome.exit);
    }
    let current = store
        .get(&job.task_id)
        .map_err(|error| format!("cannot reload task after agent exit: {error}"))?;
    if current.state == TaskState::Cancelled {
        return Err("task was canceled before this owner confirmed it".into());
    }
    let monitored = monitored.map_err(|reason| {
        format!("supervision failed, task stays Running for restart reconciliation: {reason}")
    })?;
    // Shutdown stopped this agent, so its exit is not the agent's own outcome. The
    // open records wait for the reconcile gate, which records the interruption.
    if inner.stop.load(Ordering::SeqCst) {
        return Err(
            "daemon stopped while the agent ran; the next start reconciles its records".into(),
        );
    }
    finish(inner, store, job, &owner, monitored, &tail)
}

/// Cancels and reaps a handle that cannot be supervised further.
async fn reap(handle: &mut dyn AgentHandle, job: &Job) {
    if let Err(error) = handle.cancel().await {
        job.diag.error(
            LOG,
            "reap_cancel_failed",
            &job.event_fields(&[("error", &error.to_string())]),
        );
    }
    if let Err(error) = handle.wait().await {
        job.diag.error(
            LOG,
            "reap_wait_failed",
            &job.event_fields(&[("error", &error.to_string())]),
        );
    }
}

struct MonitorOutcome {
    exit: AgentExit,
    cancellation_requested: bool,
    cancellation_succeeded: bool,
    cancellation_error: Option<String>,
    supervision_error: Option<String>,
    user_interrupted: bool,
}

/// The model a Codex run was asked for. Codex's stream names no model, so this
/// is the only model a Codex receipt can carry; it is the requested model, not
/// one the provider reported, and is `None` when the run used Codex's default.
/// Claude is left out because its own result names the models that ran.
fn requested_codex_model(job: &Job) -> Option<String> {
    if job.agent != CODEX_AGENT {
        return None;
    }
    job.model_selection.as_ref()?.model.clone()
}

/// Persists usage the agent reported so far. A usage failure is logged and
/// never fails or delays the run; the receipt key makes a repeat harmless.
/// `requested_model` fills in a model the report does not name.
fn record_usage(
    handle: &mut dyn AgentHandle,
    store: &SqliteStore,
    owner: &CancellationOwner,
    started_ms: u64,
    requested_model: Option<&str>,
) {
    for report in handle.take_usage() {
        let now = unix_now_ms();
        let receipt = UsageReceipt {
            task_id: owner.task_id.clone(),
            session_id: owner.session_id.clone(),
            source: UsageSource::ProviderReported,
            receipt_key: report.receipt_key,
            window_start_ms: started_ms,
            window_end_ms: report
                .occurred_at_ms
                .unwrap_or(now)
                .clamp(started_ms, now.max(started_ms)),
            reported_at_ms: now,
            input_tokens: report.input_tokens,
            cache_read_tokens: report.cache_read_tokens,
            cache_write_tokens: report.cache_write_tokens,
            output_tokens: report.output_tokens,
            reasoning_tokens: report.reasoning_tokens,
            cost: report.cost.map(|cost| (cost.nanos, cost.currency)),
            model: report.model.or_else(|| requested_model.map(str::to_owned)),
            api_calls: report.api_calls,
            first_prompt_tokens: report.first_prompt_tokens,
            peak_prompt_tokens: report.peak_prompt_tokens,
        };
        if let Err(error) = store.record_usage_receipt(&receipt) {
            eprintln!(
                "orchestrator-daemon: cannot record usage for session {}: {error}",
                owner.session_id
            );
        }
    }
}

pub(crate) fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Drives the agent to exit. A cancellation request is consumed at most once,
/// and `cancellation_succeeded` is set only after the handle's cancel returned
/// Ok. Neither depends on any client connection.
#[cfg(test)]
async fn monitor_agent(
    handle: Box<dyn AgentHandle>,
    store: &SqliteStore,
    owner: &CancellationOwner,
    job: &Job,
) -> Result<MonitorOutcome, String> {
    monitor_agent_with(handle, store, owner, job, None, None, None, None).await
}

/// `board`, when given, is touched at the start and updated on every agent event. `tail`, when given,
/// reads the worker's status file about once a second and learns the agent's session id.
/// `steers`, when given, receives operator steers and answers each one.
async fn monitor_agent_with(
    mut handle: Box<dyn AgentHandle>,
    store: &SqliteStore,
    owner: &CancellationOwner,
    job: &Job,
    board: Option<&ActivityBoard>,
    mut tail: Option<&mut StatusTail>,
    steers: Option<Receiver<SteerRequest>>,
    mut commands: Option<&mut WorkerTurnCommands<'_>>,
) -> Result<MonitorOutcome, String> {
    let requested_model = requested_codex_model(job);
    let requested_model = requested_model.as_deref();
    let mut requested = false;
    let mut attempted = false;
    let mut succeeded = false;
    let mut cancel_error = None;
    let mut supervision_error = None;
    let mut request_unreadable_logged = false;
    let started_ms = unix_now_ms();
    if let Some(board) = board {
        board.begin(&job.session_id);
    }
    let mut thinking = Coalescer::default();
    let mut tool_audit = ToolAudit::default();

    loop {
        if !attempted {
            match store.cancellation_request(owner) {
                Ok(Some(CancellationStatus::Pending)) => {
                    requested = true;
                    attempted = true;
                    job.diag
                        .info(LOG, "cancellation_requested", &job.event_fields(&[]));
                    flush_thinking(store, job, &mut thinking);
                    match handle.cancel().await {
                        Ok(()) => {
                            let exit = handle.wait().await;
                            // Keep what the agent reported before it was stopped.
                            record_usage(&mut *handle, store, owner, started_ms, requested_model);
                            let exit = exit.map_err(|error| {
                                format!("canceled but termination was not confirmed: {error}")
                            })?;
                            return Ok(MonitorOutcome {
                                exit,
                                cancellation_requested: true,
                                cancellation_succeeded: true,
                                cancellation_error: None,
                                supervision_error: None,
                                user_interrupted: false,
                            });
                        }
                        Err(error) => {
                            job.diag.error(
                                LOG,
                                "cancellation_failed",
                                &job.event_fields(&[("error", &error.to_string())]),
                            );
                            cancel_error = Some(error.to_string());
                        }
                    }
                }
                Ok(Some(CancellationStatus::Confirmed)) => {
                    attempted = true;
                    requested = true;
                    cancel_error =
                        Some("request was confirmed before this owner could consume it".into());
                }
                Ok(Some(CancellationStatus::Rejected | CancellationStatus::Failed)) => {
                    attempted = true;
                }
                Ok(None) => {}
                Err(error) => {
                    if !request_unreadable_logged {
                        request_unreadable_logged = true;
                        job.diag.error(
                            LOG,
                            "cancellation_request_unreadable",
                            &job.event_fields(&[("error", &error.to_string())]),
                        );
                    }
                }
            }
        }
        // Operator steers are answered on the thread that owns the handle. Each waits at most
        // STEER_ANSWER_TIMEOUT; a silent agent is reported unconfirmed, and the loop keeps
        // running so that cancellation still gets through.
        let pending: Vec<SteerRequest> = steers
            .as_ref()
            .map(|inbox| inbox.try_iter().collect())
            .unwrap_or_default();
        for request in pending {
            let steer = handle.steer(&request.message);
            let answer = match tokio::time::timeout(STEER_ANSWER_TIMEOUT, steer).await {
                Ok(Ok(disposition)) => {
                    job.diag.info(
                        LOG,
                        "steer_delivered",
                        &job.event_fields(&[("disposition", &format!("{disposition:?}"))]),
                    );
                    SteerAnswer::Delivered(disposition)
                }
                Ok(Err(AgentError::SteerRefused(reason))) => {
                    let reason = bounded_reason(&reason);
                    job.diag.warn(
                        LOG,
                        "steer_refused",
                        &job.event_fields(&[("reason", &reason)]),
                    );
                    SteerAnswer::Refused(reason)
                }
                Ok(Err(AgentError::SteerUnsupported)) => {
                    job.diag.warn(
                        LOG,
                        "steer_refused",
                        &job.event_fields(&[("reason", "unsupported")]),
                    );
                    SteerAnswer::Refused("the agent does not accept steering".to_owned())
                }
                Ok(Err(error)) => {
                    let error = bounded_reason(&error.to_string());
                    job.diag.error(
                        LOG,
                        "steer_unconfirmed",
                        &job.event_fields(&[("error", &error)]),
                    );
                    SteerAnswer::Unconfirmed
                }
                Err(_elapsed) => {
                    job.diag
                        .error(LOG, "steer_unanswered", &job.event_fields(&[]));
                    SteerAnswer::Unconfirmed
                }
            };
            // The requester may have stopped waiting; then nobody reads this answer.
            let _ = request.reply.send(answer);
        }
        enum Step {
            Event(orchestrator_agents::Result<Option<AgentEvent>>),
            Command(TurnCommand),
            Tick,
        }
        let step = tokio::select! {
            result = handle.next_event() => Step::Event(result),
            cmd = async {
                match commands.as_deref_mut() {
                    Some(commands) => commands.receiver.recv().await,
                    None => std::future::pending().await,
                }
            } => match cmd {
                Some(command) => Step::Command(command),
                None => {
                    commands = None;
                    Step::Tick
                }
            },
            _ = tokio::time::sleep(Duration::from_millis(100)) => Step::Tick,
        };
        if let Step::Command(TurnCommand::Interrupt | TurnCommand::Steer) = step {
            // A steer still queued was never delivered: refuse it so its requester is not
            // left waiting on a reply that will never come.
            for request in steers.iter().flat_map(|inbox| inbox.try_iter()) {
                let _ = request.reply.send(SteerAnswer::Refused(
                    "the turn was interrupted before the steer was delivered".to_owned(),
                ));
            }
            flush_thinking(store, job, &mut thinking);
            let _ = handle.cancel().await;
            let exit = handle.wait().await;
            record_usage(&mut *handle, store, owner, started_ms, requested_model);
            let exit = exit.unwrap_or(AgentExit::Cancelled {
                code: None,
                last_message: None,
            });
            return Ok(MonitorOutcome {
                exit,
                cancellation_requested: false,
                cancellation_succeeded: false,
                cancellation_error: None,
                supervision_error: None,
                user_interrupted: true,
            });
        }
        let event = match step {
            Step::Event(result) => Some(result),
            Step::Tick | Step::Command(_) => None,
        };
        if let Some(tail) = tail.as_deref_mut() {
            if let Some(Ok(Some(AgentEvent::SessionStarted { session_id }))) = &event {
                note_agent_session(store, job, tail, &session_id.to_string());
                if let Some(commands) = commands
                    .as_deref_mut()
                    .filter(|_| tail.agent_session_id.is_some())
                {
                    commands.register(&job.task_id);
                }
            }
            tail.poll(store, job);
        }
        if thinking.due() {
            flush_thinking(store, job, &mut thinking);
        }
        if !matches!(
            event,
            None | Some(Ok(Some(AgentEvent::ThinkingDelta { .. })))
        ) {
            flush_thinking(store, job, &mut thinking);
        }
        match event {
            None => continue,
            Some(Ok(Some(AgentEvent::SessionExited { .. }))) => {
                record_usage(&mut *handle, store, owner, started_ms, requested_model);
                let exit = handle
                    .wait()
                    .await
                    .map_err(|error| format!("wait failed after exit event: {error}"))?;
                return Ok(MonitorOutcome {
                    exit,
                    cancellation_requested: requested,
                    cancellation_succeeded: succeeded,
                    cancellation_error: cancel_error,
                    supervision_error,
                    user_interrupted: false,
                });
            }
            Some(Ok(Some(event @ AgentEvent::StderrLine { .. }))) => {
                // Diagnostic output: only the output tail keeps it. Touching the
                // pulse or draining usage here would change stall and usage accounting.
                record_output(job, &event);
            }
            Some(Ok(Some(event))) => {
                record_output(job, &event);
                tool_audit.record(store, &job.task_id, &job.session_id, &event);
                record_activity(store, board, job, &event, &mut thinking);
                record_usage(&mut *handle, store, owner, started_ms, requested_model)
            }
            Some(Ok(None)) => {
                record_usage(&mut *handle, store, owner, started_ms, requested_model);
                supervision_error =
                    Some("agent event stream ended without a process exit event".to_string());
                break;
            }
            Some(Err(error)) => {
                record_usage(&mut *handle, store, owner, started_ms, requested_model);
                supervision_error = Some(format!("agent event stream failed: {error}"));
                break;
            }
        }
    }

    flush_thinking(store, job, &mut thinking);
    if !requested
        && matches!(
            store.cancellation_request(owner),
            Ok(Some(CancellationStatus::Pending))
        )
    {
        requested = true;
    }
    match handle.cancel().await {
        Ok(()) => succeeded = true,
        Err(error) if cancel_error.is_none() => cancel_error = Some(error.to_string()),
        Err(_) => {}
    }
    let exit = handle.wait().await;
    record_usage(&mut *handle, store, owner, started_ms, requested_model);
    let exit = exit.map_err(|error| {
        format!(
            "{}; termination was not confirmed: {error}",
            supervision_error
                .as_deref()
                .unwrap_or("agent stream failed")
        )
    })?;
    Ok(MonitorOutcome {
        exit,
        cancellation_requested: requested,
        cancellation_succeeded: succeeded,
        cancellation_error: cancel_error,
        supervision_error,
        user_interrupted: false,
    })
}

/// Writes the buffered thinking as one row. Best effort: lost thinking never fails the run.
fn flush_thinking(store: &SqliteStore, job: &Job, thinking: &mut Coalescer) {
    if let Some(text) = thinking.take() {
        if let Err(error) = store.append_session_thinking(&job.session_id, &text) {
            eprintln!(
                "orchestrator-daemon: cannot record thinking for session {}: {error}",
                job.session_id
            );
        }
    }
}

/// Updates the board for one agent event and stores what it adds to the session's activity:
/// tool rows at once, thinking through `thinking`. Everything is best effort.
fn record_activity(
    store: &SqliteStore,
    board: Option<&ActivityBoard>,
    job: &Job,
    event: &AgentEvent,
    thinking: &mut Coalescer,
) {
    let session = job.session_id.as_str();
    let on_board = |update: &dyn Fn(&ActivityBoard)| {
        if let Some(board) = board {
            update(board);
        }
    };
    match event {
        AgentEvent::ThinkingDelta { text } => {
            on_board(&|board| board.set_phase(session, Phase::Thinking));
            if let Some(joined) = thinking.push(text) {
                if let Err(error) = store.append_session_thinking(session, &joined) {
                    eprintln!(
                        "orchestrator-daemon: cannot record thinking for session {session}: {error}"
                    );
                }
            }
        }
        AgentEvent::MessageDelta { .. } => {
            on_board(&|board| board.set_phase(session, Phase::Replying))
        }
        AgentEvent::ToolStarted {
            tool_id,
            name,
            summary,
        } => match ToolStart::bounded(tool_id, name, summary) {
            Some(tool) => {
                if let Err(error) =
                    store.append_session_tool_started(session, &tool.id, &tool.name, &tool.summary)
                {
                    eprintln!(
                        "orchestrator-daemon: cannot record tool for session {session}: {error}"
                    );
                }
                on_board(&|board| board.tool_started(session, tool.clone()));
            }
            None => on_board(&|board| board.touch(session)),
        },
        AgentEvent::ToolFinished {
            tool_id,
            success,
            summary,
        } => match ToolEnd::bounded(tool_id, *success, summary) {
            Some(end) => {
                if let Err(error) =
                    store.append_session_tool_finished(session, &end.id, end.ok, &end.summary)
                {
                    eprintln!(
                        "orchestrator-daemon: cannot record tool result for session {session}: {error}"
                    );
                }
                on_board(&|board| board.tool_finished(session, &end.id));
            }
            None => on_board(&|board| board.touch(session)),
        },
        _ => on_board(&|board| board.touch(session)),
    }
}

/// Records the session id the agent reported. Codex names its own session this way. Claude was
/// given its id, so a different one is logged and the given id kept.
fn note_agent_session(store: &SqliteStore, job: &Job, tail: &mut StatusTail, reported: &str) {
    match &tail.agent_session_id {
        Some(known) if known == reported => {}
        Some(_) => job
            .diag
            .warn(LOG, "agent_session_id_mismatch", &job.event_fields(&[])),
        None => {
            if store
                .record_agent_session_id(&job.task_id, &job.session_id, reported)
                .is_ok()
            {
                tail.agent_session_id = Some(reported.to_owned());
            } else {
                job.diag
                    .error(LOG, "agent_session_id_not_recorded", &job.event_fields(&[]));
            }
        }
    }
}

/// Copies the text of an event the executor already read into the session's
/// bounded ring. Infallible and non-blocking for the run: it neither reads the
/// agent's pipes nor changes the event.
fn record_output(job: &Job, event: &AgentEvent) {
    match event {
        AgentEvent::MessageDelta { text } => job.output.push(&job.session_id, Stream::Stdout, text),
        AgentEvent::ProtocolError { message } => record_stderr_line(job, message),
        AgentEvent::StderrLine { text } => record_stderr_line(job, &text.0),
        _ => {}
    }
}

fn record_stderr_line(job: &Job, line: &str) {
    job.output.push(&job.session_id, Stream::Stderr, line);
    job.output.push(&job.session_id, Stream::Stderr, "\n");
}

fn describe_exit(exit: &AgentExit) -> (&'static str, String, String) {
    let show = |code: &Option<i32>| code.map_or_else(|| "none".to_owned(), |c| c.to_string());
    match exit {
        AgentExit::Completed { code, .. } => ("completed", show(code), String::new()),
        AgentExit::Failed { code, reason } => {
            ("failed", show(code), reason.clone().unwrap_or_default())
        }
        AgentExit::Cancelled { code, .. } => ("cancelled", show(code), String::new()),
    }
}

/// Maps a reaped agent to exactly one record set. A completed turn with exit
/// code zero leaves a candidate for verification; every other outcome fails the
/// attempt.
fn finish(
    inner: &Inner,
    store: &SqliteStore,
    job: &Job,
    owner: &CancellationOwner,
    monitored: MonitorOutcome,
    tail: &StatusTail,
) -> Result<Option<Job>, String> {
    let (outcome, code, reason) = describe_exit(&monitored.exit);
    let final_message = last_message_of(&monitored.exit);
    job.diag.info(
        LOG,
        "agent_exited",
        &job.event_fields(&[
            ("outcome", outcome),
            ("exit_code", &code),
            ("reason", &reason),
            (
                "supervision_error",
                monitored.supervision_error.as_deref().unwrap_or(""),
            ),
            (
                "cancellation_error",
                monitored.cancellation_error.as_deref().unwrap_or(""),
            ),
        ]),
    );
    let resolution = if monitored.cancellation_error.is_some() {
        CancellationStatus::Failed
    } else {
        CancellationStatus::Rejected
    };
    let close = |status: CancellationStatus| {
        store
            .finish_cancellation_owner(owner, status)
            .map_err(|error| format!("cannot close cancellation owner: {error}"))
    };
    if job.babysit.is_some() {
        settle_babysit(inner, store, job, &monitored);
        return close(resolution).map(|()| None);
    }
    if let AgentExit::Completed { code: Some(0), .. } = monitored.exit {
        if !monitored.cancellation_requested {
            if let Some(next) = continue_unfinished(store, job, owner, tail) {
                return Ok(Some(next));
            }
        }
    }
    if monitored.user_interrupted {
        let awaits_pull_request = store
            .pull_request_babysit_ended(&job.task_id, &job.session_id)
            .unwrap_or(false);
        // A settled pull request's babysit parks as awaiting it, so its wait ends.
        let reason = if awaits_pull_request {
            WaitReason::PullRequest
        } else {
            WaitReason::Blocker
        };
        store
            .interrupt_running_to_waiting(&job.task_id, &job.attempt_id, &job.session_id, reason)
            .map_err(|error| format!("cannot park interrupted task: {error}"))?;
        if store
            .has_undelivered_task_messages(&job.task_id)
            .unwrap_or(false)
        {
            inner.request_pass();
        }
        return close(resolution).map(|()| None);
    }
    if let AgentExit::Cancelled { .. } = monitored.exit {
        if monitored.cancellation_requested && monitored.cancellation_succeeded {
            let confirmed = store
                .confirm_cancellation(owner)
                .map_err(|error| format!("cannot confirm cancellation: {error}"));
            if confirmed.is_ok() {
                let (worktree, uncommitted) = preserved_work(job);
                job.diag.info(
                    LOG,
                    "cancellation_confirmed",
                    &job.event_fields(&[
                        ("worktree", &worktree),
                        ("uncommitted_paths", &uncommitted),
                    ]),
                );
            }
            return confirmed.map(|()| None);
        }
        fail_after_agent_exit(
            store,
            job,
            &exit_reason(outcome, &code, &reason),
            final_message,
        );
        return close(if monitored.cancellation_requested {
            CancellationStatus::Failed
        } else {
            CancellationStatus::Rejected
        })
        .map(|()| None);
    }
    if let Some(supervision) = &monitored.supervision_error {
        fail_after_agent_exit(
            store,
            job,
            &format!("Supervision error: {supervision}"),
            final_message,
        );
        return close(resolution).map(|()| None);
    }
    match monitored.exit {
        // A clean exit is settled by what the worker reported first: a wait parks the run and
        // a `failed` line fails it. A pending cancel wins over both. A `done` line is only a
        // claim, so the candidate path below decides as before (DPES-1108 phase 4).
        AgentExit::Completed { code: Some(0), .. }
            if !monitored.cancellation_requested
                && settled_by_report(store, job, tail, final_message) =>
        {
            close(resolution).map(|()| None)
        }
        AgentExit::Completed {
            code: Some(0),
            ref last_message,
        } => {
            if !monitored.cancellation_requested
                && store
                    .has_undelivered_task_messages(&job.task_id)
                    .unwrap_or(false)
            {
                store
                    .interrupt_running_to_waiting(
                        &job.task_id,
                        &job.attempt_id,
                        &job.session_id,
                        WaitReason::Blocker,
                    )
                    .map_err(|error| format!("cannot park task for queued messages: {error}"))?;
                inner.request_pass();
                return close(resolution).map(|()| None);
            }
            // An attempt that reported its pull request waits for that pull request, however its
            // last session ends. It never becomes a candidate: MCAO would verify and publish a
            // second one.
            match store.attempt_reported_pull_request(&job.attempt_id) {
                Ok(false) => {}
                Ok(true) => {
                    park(
                        store,
                        job,
                        tail,
                        WaitReason::PullRequest,
                        last_message.as_deref(),
                    );
                    return close(resolution).map(|()| None);
                }
                Err(error) => {
                    fail_after_agent_exit(
                        store,
                        job,
                        &format!(
                            "MCAO could not read the pull request this attempt reported: {error}."
                        ),
                        last_message.as_deref(),
                    );
                    return close(resolution).map(|()| None);
                }
            }
            store
                .update_session_state(&job.task_id, &job.session_id, SessionState::Exited)
                .map_err(|error| format!("cannot mark session exited: {error}"))?;
            // An in-place task changed its project directory itself: nothing to commit.
            let committed = if job.in_place {
                Ok(None)
            } else {
                match &job.slot {
                    Some(slot) => commit_candidate(
                        store,
                        &job.worktree,
                        &job.base_commit,
                        &slot.common,
                        &job.task_id,
                        || candidate_stamp(inner, store, job),
                    ),
                    None => Err(CandidateFailure::from(
                        "the worktree's Git directories were never read".to_owned(),
                    )),
                }
            };
            let changed = match committed {
                Ok(changed) => changed,
                Err(failure) => {
                    record_summary(store, job, final_message, None);
                    store
                        .record_attempt_failure(&job.task_id, &job.attempt_id, failure.reason)
                        .map_err(|error| format!("cannot fail attempt: {error}"))?;
                    store
                        .transition(&job.task_id, TaskEvent::ExecutionFailed)
                        .map_err(|error| format!("cannot fail task: {error}"))?;
                    let (worktree, uncommitted) = preserved_work(job);
                    job.diag.error(
                        LOG,
                        "candidate_commit_failed",
                        &job.event_fields(&[
                            ("error", &failure.detail),
                            ("worktree", &worktree),
                            ("uncommitted_paths", &uncommitted),
                            (
                                "recovery",
                                "worktree kept with the agent's changes; retry the task",
                            ),
                        ]),
                    );
                    close(resolution)?;
                    return Err(format!(
                        "cannot record candidate commit: {}",
                        failure.detail
                    ));
                }
            };
            // Only an investigation may end with nothing changed: its finding is the product. An
            // in-place task has no commit to check, so it is exempt too.
            let investigates = store
                .get(&job.task_id)
                .is_ok_and(|task| task.contract.kind == TaskKind::Investigate);
            if changed.is_none() && !job.in_place && !investigates {
                record_summary(store, job, final_message, Some(0));
                let reason = no_change_reason(final_message);
                fail_records(store, job, SessionState::Exited, Some(reason.as_str()));
                return close(resolution).map(|()| None);
            }
            let changed_files = changed.map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX));
            record_summary(store, job, final_message, Some(changed_files));
            store
                .update_attempt_state(&job.task_id, &job.attempt_id, AttemptState::CandidateReady)
                .map_err(|error| format!("cannot mark attempt candidate-ready: {error}"))?;
            store
                .transition(&job.task_id, TaskEvent::CandidateReady)
                .map_err(|error| format!("cannot record candidate: {error}"))?;
            job.diag
                .info(LOG, "candidate_ready", &job.event_fields(&[]));
            capture_report(store, job, last_message.as_deref());
            close(resolution).map(|()| None)
        }
        _ => {
            fail_after_agent_exit(
                store,
                job,
                &exit_reason(outcome, &code, &reason),
                final_message,
            );
            close(resolution)?;
            if outcome == "failed" && provider_limit(&reason) {
                hand_over_provider_limit(inner, store, job);
            }
            Ok(None)
        }
    }
}

/// The constants of a babysit session (DPES-1295): the agents it may run on, and the question it raises when
/// none can.
const BABYSIT_AGENTS: [&str; 2] = ["claude-code", COPILOT_AGENT];
/// The stop reason a finished task's watch records when its babysit cannot be prepared (DPES-1295).
const BABYSIT_PREPARATION_FAILED: &str = "preparation_failed";
/// The start of the error for a babysit launch the agent refused. A refused launch is permanent, so the watch stops.
const BABYSIT_LAUNCH_REFUSED: &str = "the babysit launch was refused";

/// The agent that babysits a finished task's pull request (DPES-1295): the task's own agent when it can, else
/// the first of Claude Code and GitHub Copilot that can. A babysit never runs on an agent without
/// pre-execution merge denials, nor above the task's permission level, nor on an agent whose CLI is not installed.
fn babysit_agent(
    contract: &orchestrator_core::contract::TaskContract,
    installed: impl Fn(&str) -> bool,
) -> Option<String> {
    std::iter::once(contract.agent.as_str())
        .chain(BABYSIT_AGENTS)
        .find(|agent| installed(agent) && can_babysit(agent, contract.kind, contract.permission))
        .map(str::to_owned)
}

/// Whether the CLI that `agent` launches is installed, so a babysit does not consume events for a launch that
/// cannot start (DPES-1295). Only installation is checked: no sign-in signal exists for Claude Code, so none is used.
fn agent_installed(inner: &Inner, agent: &str) -> bool {
    let (configured, default) = match agent {
        CLAUDE_AGENT => (&inner.config.claude_program, "claude"),
        COPILOT_AGENT => (&inner.config.copilot_program, "copilot"),
        _ => return false,
    };
    let program = configured.clone().unwrap_or_else(|| PathBuf::from(default));
    program_on_path(&program)
}

/// Whether `program` names an existing file: a path as given, or a bare name found on `PATH`.
fn program_on_path(program: &Path) -> bool {
    if program.components().count() > 1 {
        return program.is_file();
    }
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Whether `agent` can babysit a task of `kind` at `level`: it enforces merge denials, it launches at that
/// level, and the launch shell rule allows the task's work.
fn can_babysit(agent: &str, kind: TaskKind, level: PermissionLevel) -> bool {
    worker_environment::agent_enforces_merge_denial(agent)
        && launches_at(agent, level)
        && worker_environment::shell_refusal(kind, agent, level).is_none()
}

/// Ends a babysit session (DPES-1295). It never verifies a candidate, publishes a pull request, or fails its
/// task: the task keeps `Succeeded`, and the session records how it ended. The slots it returns are those of
/// [`babysit_slots_to_return`].
fn settle_babysit(inner: &Inner, store: &SqliteStore, job: &Job, monitored: &MonitorOutcome) {
    let (outcome, code, reason) = describe_exit(&monitored.exit);
    let ended_alone = matches!(
        monitored.exit,
        AgentExit::Completed { .. } | AgentExit::Failed { .. }
    ) && !monitored.user_interrupted
        && monitored.supervision_error.is_none();
    // Commits that do not publish leave the session aborted, so it never counts as a clean exit (DPES-1295).
    let published = if ended_alone && matches!(monitored.exit, AgentExit::Completed { .. }) {
        publish_babysit(store, job)
    } else {
        Ok(())
    };
    if let Err(error) = &published {
        job.diag.error(
            LOG,
            "babysit_publish_failed",
            &job.event_fields(&[("error", error.as_str())]),
        );
    }
    let state = if ended_alone && published.is_ok() {
        SessionState::Exited
    } else {
        SessionState::Aborted
    };
    job.diag.info(
        LOG,
        "babysit_ended",
        &job.event_fields(&[
            ("outcome", outcome),
            ("exit_code", &code),
            ("reason", &reason),
        ]),
    );
    if let Err(error) = store.update_session_state(&job.task_id, &job.session_id, state) {
        job.diag.error(
            LOG,
            "babysit_session_not_settled",
            &job.event_fields(&[("error", &error.to_string())]),
        );
    }
    inner.release_workspaces(&babysit_slots_to_return(inner, store, job));
    reopen_after_babysit(inner, store, job);
}

/// The slots a babysit ending returns: the lease it made, and, once its pull request merged, every slot the
/// task still holds, since no other run reads them. A closed pull request keeps the task's slot, so its work
/// stays available for a retry.
fn babysit_slots_to_return(inner: &Inner, store: &SqliteStore, job: &Job) -> Vec<Workspace> {
    let merged = store
        .pull_request_watch(&job.task_id)
        .ok()
        .flatten()
        .is_some_and(|watch| watch.stopped_reason.as_deref() == Some("merged"));
    if !merged {
        return job
            .babysit
            .as_ref()
            .and_then(|babysit| babysit.leased.clone())
            .into_iter()
            .collect();
    }
    match store.workspaces_for_task(&job.task_id) {
        Ok(workspaces) => workspaces
            .into_iter()
            .filter(|workspace| {
                inner
                    .slot_leased(&job.project_id, workspace)
                    .unwrap_or(false)
            })
            .collect(),
        Err(error) => {
            job.diag.warn(
                LOG,
                "babysit_slots_not_read",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            Vec::new()
        }
    }
}

/// Publishes the commits a babysit made to its pull request's branch (DPES-1295). The endpoint and the branch come
/// from the stored pull request, never from the agent, and only a fast-forward of that one branch is pushed. A pull
/// request that settled meanwhile has nothing to publish.
fn publish_babysit(store: &SqliteStore, job: &Job) -> Result<(), String> {
    let Some(pull_request) = store
        .pull_request(&job.task_id)
        .map_err(|error| format!("cannot read the pull request: {error}"))?
        .filter(|row| row.state == orchestrator_core::landing::PrState::Open)
    else {
        return Ok(());
    };
    let endpoint = worker_environment::babysit_endpoint(store, &job.task_id, &job.project_id)
        .map_err(str::to_owned)?;
    let repository = Repository::new(Path::new(&job.project_id))
        .map_err(|error| format!("its repository cannot be opened: {error}"))?;
    match orchestrator_git::branch_push::publish_branch(
        &repository,
        &job.worktree,
        &endpoint,
        &pull_request.branch,
    ) {
        Ok(orchestrator_git::branch_push::Publication::Published) => {
            job.diag.info(
                LOG,
                "babysit_published",
                &job.event_fields(&[("pull_request", &pull_request.number.to_string())]),
            );
            Ok(())
        }
        Ok(orchestrator_git::branch_push::Publication::Unchanged) => Ok(()),
        Err(error) => Err(format!("cannot publish the fixes: {error}")),
    }
}

/// Reopens a finished task whose user messages queued behind this babysit (DPES-1295). It runs once the session has
/// settled and its slot is back, so the resumed run never shares a worktree with the babysit.
fn reopen_after_babysit(inner: &Inner, store: &SqliteStore, job: &Job) {
    let merged = store
        .latest_pull_request_merge(&job.task_id)
        .ok()
        .flatten()
        .is_some_and(|merge| merge.state == orchestrator_store::MergeState::Merged);
    let archived = store.task_archived(&job.task_id).unwrap_or(false);
    match store.reopen_for_queued_messages(&job.task_id, merged || archived) {
        Ok(true) => inner.request_pass(),
        Ok(false) => {}
        Err(error) => job.diag.error(
            LOG,
            "queued_messages_not_resumed",
            &job.event_fields(&[("error", &error.to_string())]),
        ),
    }
}

/// Holds a babysit's claim until its preparation ends, including by panic (DPES-1295).
struct BabysitClaim {
    inner: Arc<Inner>,
    task_id: String,
}

impl Drop for BabysitClaim {
    fn drop(&mut self) {
        lock(&self.inner.babysit_claims).remove(&self.task_id);
    }
}

/// Why a babysit's worktree cannot be brought to its pull request head.
enum CheckoutError {
    /// Permanent: the worktree holds work the babysit must not overwrite, its branch cannot fast-forward to the
    /// head, or the pull request branch was renamed.
    Refused(String),
    /// Possibly transient: the remote could not be read.
    Failed(String),
}

/// Brings the babysit's worktree to the remote head of its pull request branch (DPES-1295). The head is fetched by
/// id, so no shared ref moves. A clean worktree on that branch moves forward by fast-forward only, so no local commit
/// or uncommitted change is lost. The branch must also be the pull request's own head, `refs/pull/N/head`, so a
/// fork's branch or a renamed one is refused.
fn sync_babysit_checkout(
    workspace: &Workspace,
    pull_request: &orchestrator_store::PullRequestRow,
    endpoint: &str,
    project_id: &str,
    fetch: fn(&Repository, &str, &str) -> Result<String, orchestrator_git::Error>,
) -> Result<(), CheckoutError> {
    if workspace.branch != pull_request.branch {
        return Err(CheckoutError::Refused(format!(
            "the pull request branch is {} but the worktree is on {}; a babysit does not change branches",
            pull_request.branch, workspace.branch
        )));
    }
    let unreadable = |error: &dyn std::fmt::Display| {
        CheckoutError::Failed(format!("the pull request branch cannot be read: {error}"))
    };
    let repository = Repository::new(Path::new(project_id)).map_err(|error| unreadable(&error))?;
    let fetched = fetch(&repository, endpoint, &pull_request.branch);
    let head = fetched.map_err(|error| match error {
        orchestrator_git::Error::RemoteBranchMissing { branch } => CheckoutError::Refused(format!(
            "the repository has no branch {branch}, so the pull request's head is not in it"
        )),
        other => unreadable(&other),
    })?;
    if !std::ptr::fn_addr_eq(
        fetch,
        orchestrator_git::branch_push::fetch_branch
            as fn(&Repository, &str, &str) -> Result<String, orchestrator_git::Error>,
    ) {
        // Test seam: local fixture fetches without a remote host, so `refs/pull/N/head` is not queried.
    } else {
        let pull_request_head = orchestrator_git::branch_push::remote_ref(
            &repository,
            endpoint,
            &format!("refs/pull/{}/head", pull_request.number),
        )
        .map_err(|error| unreadable(&error))?;
        check_pull_request_head(
            pull_request.number,
            &pull_request.branch,
            &head,
            pull_request_head.as_deref(),
        )?;
    }
    let worktree = Path::new(&workspace.path);
    let clean = orchestrator_git::branch_push::worktree_is_clean(worktree)
        .map_err(|error| unreadable(&error))?;
    if !clean {
        return Err(CheckoutError::Refused(
            "the worktree has uncommitted changes, which the babysit does not overwrite".to_owned(),
        ));
    }
    orchestrator_git::branch_push::fast_forward_worktree(worktree, &head).map_err(|error| {
        CheckoutError::Refused(format!(
            "the worktree cannot move to the pull request head: {error}"
        ))
    })
}

/// Refuses a babysit whose branch is not the head of its pull request in this repository (DPES-1295). The branch must
/// hold the commit `refs/pull/N/head` names, so a fork's head, a renamed branch, or a branch that another pull request
/// holds is refused before the worktree moves.
fn check_pull_request_head(
    number: u64,
    branch: &str,
    branch_tip: &str,
    pull_request_head: Option<&str>,
) -> Result<(), CheckoutError> {
    if pull_request_head == Some(branch_tip) {
        return Ok(());
    }
    Err(CheckoutError::Refused(format!(
        "{branch} is not the head of pull request #{number} in this repository: it comes from a fork, or its branch was renamed"
    )))
}

/// Settles a babysit session that never reached its finish, so it stops counting as running (DPES-1295). Its
/// lease goes back only once the session is settled, so a lease is never returned twice.
fn abandon_babysit(inner: &Inner, job: &Job) {
    let Some(Babysit { leased }) = &job.babysit else {
        return;
    };
    match inner
        .store
        .update_session_state(&job.task_id, &job.session_id, SessionState::Aborted)
    {
        Ok(()) => {
            if let Some(workspace) = leased {
                inner.release_workspaces(std::slice::from_ref(workspace));
            }
        }
        Err(error) => job.diag.warn(
            LOG,
            "babysit_session_not_settled",
            &job.event_fields(&[("error", &error.to_string())]),
        ),
    }
}

/// The session's status lines that count for its settlement: a `pr-opened` line only for a task
/// that delivers by its worker's pull request.
fn reported_lines(store: &SqliteStore, job: &Job, tail: &StatusTail) -> Vec<StatusLine> {
    let reports = reports_pull_requests(store, &job.task_id);
    tail.lines
        .iter()
        .map(|(_, line)| line.clone())
        .filter(|line| reports || line.verb != StatusVerb::PullRequestOpened)
        .collect()
}

/// The next session of a run whose worker ended its turn cleanly with checklist items left, as
/// [`status_rules::continuation`] decides. `None` settles the run as the worker reported: a
/// babysit, a run with messages waiting to be delivered, a run that cannot be resumed and a run
/// whose next session cannot be recorded, as when a cancellation is requested, are never
/// continued. The recording closes `owner`, the ended session's cancellation owner.
fn continue_unfinished(
    store: &SqliteStore,
    job: &Job,
    owner: &CancellationOwner,
    tail: &StatusTail,
) -> Option<Job> {
    if job.babysit.is_some()
        || store
            .has_undelivered_task_messages(&job.task_id)
            .unwrap_or(true)
        || resume_refusal(&job.agent, job.permission).is_some()
    {
        return None;
    }
    let agent_session_id = tail.agent_session_id.clone()?;
    let lines = reported_lines(store, job, tail);
    let progress = status_rules::continuation(&lines, job.continued.from, job.continued.times)?;
    let session_id = match store.continue_running_session(owner, &job.agent, &agent_session_id) {
        Ok(session_id) => session_id,
        Err(error) => {
            job.diag.error(
                LOG,
                "continuation_not_recorded",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            return None;
        }
    };
    let continued = Continued {
        from: Some(progress),
        times: job.continued.times + 1,
    };
    job.diag.info(
        LOG,
        "worker_continued",
        &job.event_fields(&[
            ("checked", &progress.checked.to_string()),
            ("total", &progress.total.to_string()),
            ("times", &continued.times.to_string()),
        ]),
    );
    Some(Job {
        session_id,
        objective: orchestrator_core::brief::render_continuation(progress),
        images: Arc::from(Vec::new()),
        session: JobSession::Resume(agent_session_id),
        continued,
        ..job.clone()
    })
}

/// Settles a clean exit from the worker's status lines when they decide it, and says whether
/// they did. A wait parks the run (or fails it when it could not resume at the same level); a
/// `failed` line fails it. Anything else is left to the candidate path.
fn settled_by_report(
    store: &SqliteStore,
    job: &Job,
    tail: &StatusTail,
    final_message: Option<&str>,
) -> bool {
    let lines = reported_lines(store, job, tail);
    match status_rules::settle(&lines) {
        Settlement::Ordinary => false,
        Settlement::ReportedFailure(note) => {
            let reason = match note.map(|note| one_line(&bounded_text(&note, EXCERPT_BYTES))) {
                Some(note) if !note.is_empty() => {
                    format!(
                        "The agent reported that it failed: {}.",
                        note.trim_end_matches('.')
                    )
                }
                _ => "The agent reported that it failed.".to_owned(),
            };
            fail_after_agent_exit(store, job, &reason, final_message);
            true
        }
        Settlement::Wait(reason) => {
            park(store, job, tail, reason, final_message);
            true
        }
    }
}

/// Parks a run whose worker reported a wait: the session ends, the attempt and the task wait,
/// and up to [`MAX_QUESTIONS_PER_WAIT`] of its questions are raised for the user, all in one
/// store transaction. The worktree stays leased. A run that could not be resumed at the same
/// permission level, or whose session id is unknown, fails instead: it is never left waiting
/// for a resume that cannot happen.
fn park(
    store: &SqliteStore,
    job: &Job,
    tail: &StatusTail,
    reason: WaitReason,
    final_message: Option<&str>,
) {
    let waits_for = match reason {
        WaitReason::Decision => "a decision",
        WaitReason::Blocker => "help",
        WaitReason::PullRequest => "its pull request",
    };
    let refusal = resume_refusal(&job.agent, job.permission).or_else(|| {
        tail.agent_session_id
            .is_none()
            .then_some("its CLI session id is not known")
    });
    if let Some(why) = refusal {
        let reason = format!(
            "The agent stopped to wait for {waits_for}, but MCAO cannot resume it: {why}. It \
             was not resumed any other way. Retry the task with the missing answer added."
        );
        fail_after_agent_exit(store, job, &reason, final_message);
        return;
    }
    if let Err(error) = record_pull_request_claims(store, job, tail) {
        job.diag.error(
            LOG,
            "pull_request_claim_not_recorded",
            &job.event_fields(&[("error", &error)]),
        );
        fail_after_agent_exit(
            store,
            job,
            "The agent reported its pull request, but the daemon could not record it. Check the daemon log for details, then retry.",
            final_message,
        );
        return;
    }
    record_summary(store, job, final_message, None);
    let questions: Vec<WorkerQuestion> = tail
        .lines
        .iter()
        .filter(|(_, line)| line.verb == StatusVerb::NeedsDecision)
        .filter_map(|(number, line)| {
            Some(WorkerQuestion {
                id: status_rules::question_id(&job.attempt_id, *number),
                question: line.note.clone()?,
                key: line.key.clone(),
            })
        })
        .take(MAX_QUESTIONS_PER_WAIT)
        .collect();
    match store.enter_waiting(
        &job.task_id,
        &job.attempt_id,
        &job.session_id,
        reason,
        &questions,
    ) {
        Ok(()) => job.diag.info(
            LOG,
            "worker_waiting",
            &job.event_fields(&[
                ("waits_for", waits_for),
                ("questions", &questions.len().to_string()),
            ]),
        ),
        Err(error) => {
            job.diag.error(
                LOG,
                "wait_not_recorded",
                &job.event_fields(&[("error", &error.to_string())]),
            );
            fail_after_agent_exit(
                store,
                job,
                "The agent stopped to wait, but the daemon could not record the wait. Check the daemon log for details, then retry.",
                final_message,
            );
        }
    }
}

/// Whether a task's worker may report the pull request it opened: an Implement task that delivers
/// by pull request. Any other task's `pr-opened` line is ignored.
fn reports_pull_requests(store: &SqliteStore, task_id: &str) -> bool {
    store.get(task_id).is_ok_and(|task| {
        task.contract.kind == TaskKind::Implement
            && task.contract.delivery == DeliveryPolicy::PullRequest
    })
}

/// Records the pull requests a run reported as claims of its attempt, for MCAO to check and adopt.
/// The error text is the store's and never a worker's words.
fn record_pull_request_claims(
    store: &SqliteStore,
    job: &Job,
    tail: &StatusTail,
) -> Result<(), String> {
    if !reports_pull_requests(store, &job.task_id) {
        return Ok(());
    }
    let reports: Vec<PullRequestReport> = tail
        .lines
        .iter()
        .filter_map(|(_, line)| pull_request_report(line))
        .collect();
    if reports.is_empty() {
        return Ok(());
    }
    let now_ms = i64::try_from(unix_now_ms()).unwrap_or(i64::MAX);
    store
        .record_pull_request_claims(&job.task_id, &job.attempt_id, &reports, now_ms)
        .map_err(|error| error.to_string())
}

/// Keeps a finished scout's last message as its report (DPES-1105 phase 4a). Only an
/// `Investigate` task, or a task that ran in place (nothing to review, so its last message is
/// the record of what it did), leaves one, and only when the agent wrote a message. The text is
/// untrusted agent output: it is redacted and capped before it is stored, and nothing here
/// puts it in a log line. A failure to store it is logged without the text and never
/// changes no outcome: verification alone decides whether the task succeeds.
fn capture_report(store: &SqliteStore, job: &Job, last_message: Option<&str>) {
    record_report(
        store,
        &job.diag,
        &job.task_id,
        &job.attempt_id,
        last_message,
    );
}

/// The body of [`capture_report`], without the job, so a test can run it.
pub(crate) fn record_report(
    store: &SqliteStore,
    diag: &Diagnostics,
    task_id: &str,
    attempt_id: &str,
    last_message: Option<&str>,
) {
    let Some(text) = last_message.map(str::trim).filter(|text| !text.is_empty()) else {
        return;
    };
    let leaves_report = store.get(task_id).is_ok_and(|task| {
        task.contract.kind == TaskKind::Investigate
            || store
                .get_project(&task.contract.project_id)
                .is_ok_and(|project| project.is_in_place())
    });
    if !leaves_report {
        return;
    }
    let (body, truncated) = crate::api::report::report_body(text);
    if body.trim().is_empty() {
        return;
    }
    let captured_at = crate::api::report::utc_text(unix_now_ms());
    if store
        .capture_task_report(task_id, attempt_id, &body, truncated, &captured_at)
        .is_err()
    {
        diag.error(
            LOG,
            "report_record_failed",
            &[("task_id", task_id), ("attempt_id", attempt_id)],
        );
    }
}

fn fail_before_agent_exit(store: &SqliteStore, job: &Job, failure_reason: Option<&str>) {
    fail_records(store, job, SessionState::Aborted, failure_reason);
}

/// Whether the watch of a babysit's task ended or was stopped, so its session must stop (DPES-1295).
fn babysit_watch_settled(store: &SqliteStore, task_id: &str) -> bool {
    store
        .pull_request_watch(task_id)
        .ok()
        .flatten()
        .is_some_and(|watch| {
            matches!(
                watch.watch_state,
                orchestrator_store::WatchState::Ended | orchestrator_store::WatchState::Stopped
            )
        })
}

/// Records that a run never started. A babysit settles only its own session and lease, because its task is
/// finished and keeps its state. Any other run fails its attempt.
fn fail_launch(inner: &Inner, job: &Job, reason: &str) {
    if job.babysit.is_some() {
        job.diag.warn(
            LOG,
            "babysit_launch_refused",
            &job.event_fields(&[("reason", reason)]),
        );
        abandon_babysit(inner, job);
    } else {
        fail_before_agent_exit(&inner.store, job, Some(reason));
    }
}

/// Records a run that ended without a candidate: why its attempt failed, and the agent's last
/// message as the attempt's summary when it wrote one.
fn fail_after_agent_exit(store: &SqliteStore, job: &Job, reason: &str, last_message: Option<&str>) {
    record_summary(store, job, last_message, None);
    let reason = one_line(&bounded_text(reason, FAILURE_REASON_BYTES));
    fail_records(store, job, SessionState::Exited, Some(reason.as_str()));
}

/// Where the agent a task was admitted with came from. An assignment written before provenance was
/// recorded reads as named, so it never fails over.
fn agent_source(task: &orchestrator_store::TaskRecord) -> AgentSource {
    task.assignment
        .as_ref()
        .map_or(AgentSource::Named, |assignment| assignment.agent_source)
}

/// Whether `agent` can run a new task at `level`. Codex maps no Extended task level, so a Codex
/// backup is never launched for an Extended task.
fn launches_at(agent: &str, level: PermissionLevel) -> bool {
    agent != CODEX_AGENT || CodexAdapter::args_for_task(level, "", None, None, None, &[]).is_some()
}

/// Records that the attempt's agent reported a provider limit. When the attempt ran its role's
/// primary and the task has retries left, the task is queued again, and its next launch takes the
/// role's backup (DPES-1106). The admitted contract keeps its agent, so its assignment stays pinned.
/// The caller has closed the attempt's cancellation owner, so the retry never races that owner.
fn hand_over_provider_limit(inner: &Inner, store: &SqliteStore, job: &Job) {
    let now = Instant::now();
    inner.config.provider_limits.report(&job.agent, now);
    let Ok(task) = store.get(&job.task_id) else {
        return;
    };
    if task.contract.execution_target != Some(ExecutionTarget::Local)
        || store
            .project_is_archived(&task.contract.project_id)
            .unwrap_or(true)
    {
        return;
    }
    let Ok(settings) = store.orchestrator_settings() else {
        return;
    };
    let Some(backup) = role_choices::launch_backup(
        &settings.dispatch_defaults,
        task.contract.kind,
        &job.agent,
        agent_source(&task),
        &inner.config.provider_limits,
        now,
    ) else {
        return;
    };
    let role = role_choices::role_name(task.contract.kind);
    if !launches_at(&backup.agent, task.contract.permission) {
        job.diag.warn(
            LOG,
            "provider_failover_skipped",
            &job.event_fields(&[
                ("role", role),
                ("from_agent", &job.agent),
                ("to_agent", &backup.agent),
                ("reason", "permission_unsupported"),
            ]),
        );
        return;
    }
    let Ok(attempts) = store.retry_budget_attempts(&job.task_id) else {
        return;
    };
    if attempts > task.contract.max_retries {
        return;
    }
    if store
        .transition(&job.task_id, TaskEvent::RetryRequested)
        .is_err()
    {
        return;
    }
    job.diag.warn(
        LOG,
        "provider_failover_queued",
        &job.event_fields(&[
            ("role", role),
            ("from_agent", &job.agent),
            ("to_agent", &backup.agent),
            ("reason", "provider_limit"),
        ]),
    );
    inner.request_pass();
}

/// Why a run that produced no candidate ended, in words a person can read. Built from the exit
/// facts; the agent's own text reaches it only through the reason of a protocol failure.
fn exit_reason(outcome: &str, code: &str, reason: &str) -> String {
    match outcome {
        "cancelled" => "The agent was cancelled.".to_owned(),
        // The protocol's reason may already end with a full stop; one is enough.
        "failed" if !reason.is_empty() => {
            format!("The agent failed: {}.", reason.trim_end_matches('.'))
        }
        _ if code == "none" => "The agent exited without an exit code.".to_owned(),
        _ => format!("The agent exited with code {code}."),
    }
}

/// The final message of a run that ended with one. A run that failed has none.
fn last_message_of(exit: &AgentExit) -> Option<&str> {
    match exit {
        AgentExit::Completed { last_message, .. } | AgentExit::Cancelled { last_message, .. } => {
            last_message.as_deref()
        }
        AgentExit::Failed { .. } => None,
    }
}

/// The reason an implement task that changed no files fails with. The agent's last message, when
/// it wrote one, says what it concluded in place of a change.
fn no_change_reason(last_message: Option<&str>) -> String {
    const HEAD: &str = "The agent exited without changing any files.";
    let excerpt = last_message.map(|text| one_line(&bounded_text(text, EXCERPT_BYTES)));
    match excerpt.filter(|excerpt| !excerpt.is_empty()) {
        Some(excerpt) => format!("{HEAD} Last message: {excerpt}"),
        None => HEAD.to_owned(),
    }
}

/// Most bytes of an agent's last message kept as its attempt's summary.
const SUMMARY_BYTES: usize = 4 * 1024;
/// Most bytes of a stored failure reason.
const FAILURE_REASON_BYTES: usize = 512;
/// Most bytes of a last message quoted inside a failure reason.
const EXCERPT_BYTES: usize = 200;

/// Stores the agent's last message as the attempt's summary, with the changed-file count when it
/// is known. It is written before the attempt changes state, so the wake that reports the outcome
/// can read it. A failure to store is logged without the text and never changes the outcome.
fn record_summary(
    store: &SqliteStore,
    job: &Job,
    last_message: Option<&str>,
    changed_files: Option<u32>,
) {
    let summary = last_message
        .map(|text| bounded_text(text, SUMMARY_BYTES))
        .filter(|summary| !summary.trim().is_empty());
    if store
        .record_attempt_summary(
            &job.task_id,
            &job.attempt_id,
            summary.as_deref(),
            changed_files,
        )
        .is_err()
    {
        job.diag
            .error(LOG, "attempt_summary_not_recorded", &job.event_fields(&[]));
    }
}

/// `text` redacted the way wake text is, then cut to `max_bytes` on a character boundary. The
/// cut comes last: redaction can lengthen the text, and a cut first could leave half of a
/// credential unmasked.
fn bounded_text(text: &str, max_bytes: usize) -> String {
    let (body, _) = crate::api::report::report_body(text);
    let mut redacted = crate::api::wake_events::redact(&body);
    let mut end = max_bytes.min(redacted.len());
    while !redacted.is_char_boundary(end) {
        end -= 1;
    }
    redacted.truncate(end);
    redacted
}

/// `text` on one line, for a reason shown in a notice.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ends the session, attempt and task of a launch that produced no candidate.
/// Each write is attempted independently so one refusal cannot hide the rest.
/// The worktree is left in place and named in the event, so nothing the agent
/// wrote is discarded.
fn fail_records(
    store: &SqliteStore,
    job: &Job,
    session: SessionState,
    failure_reason: Option<&str>,
) {
    let failed_attempt = match failure_reason {
        Some(reason) => store.record_attempt_failure(&job.task_id, &job.attempt_id, reason),
        None => store.update_attempt_state(&job.task_id, &job.attempt_id, AttemptState::Failed),
    };
    let results = [
        store
            .update_session_state(&job.task_id, &job.session_id, session)
            .map_err(|error| format!("session: {error}")),
        failed_attempt.map_err(|error| format!("attempt: {error}")),
        store
            .transition(&job.task_id, TaskEvent::ExecutionFailed)
            .map(|_| ())
            .map_err(|error| format!("task: {error}")),
    ];
    let mut write_failed = false;
    for error in results.into_iter().filter_map(Result::err) {
        write_failed = true;
        job.diag.error(
            LOG,
            "failure_record_not_written",
            &job.event_fields(&[("error", &error)]),
        );
    }
    let (worktree, uncommitted) = preserved_work(job);
    job.diag.error(
        LOG,
        "task_attempt_failed",
        &job.event_fields(&[
            (
                "records_complete",
                if write_failed { "false" } else { "true" },
            ),
            ("worktree", &worktree),
            ("uncommitted_paths", &uncommitted),
            (
                "recovery",
                "worktree kept; retry the task or inspect the worktree",
            ),
        ]),
    );
}

/// Runs Git in an agent's slot with the slot guard, so no hook or fsmonitor the agent wrote runs.
fn git(cwd: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    orchestrator_git::slot_git_command(cwd)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run git {}: {error}", args.join(" ")))
}

fn git_checked(cwd: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let output = git(cwd, args)?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// What the candidate's commits are stamped with (DPES-741): the requester, the attempt's audit id, and the task's
/// branch, which is the only branch a stamp may move.
struct CandidateStamp {
    requester: String,
    correlation_id: String,
    branch: String,
}

/// The requester, the audit correlation id and the branch the candidate's commits are stamped with. The requester is the
/// home's own account, as the pull request body names it. The correlation id is the attempt's: minted the first time it
/// is asked for, and read back unchanged after that. The branch is the task's newest workspace's.
fn candidate_stamp(
    inner: &Inner,
    store: &SqliteStore,
    job: &Job,
) -> Result<CandidateStamp, String> {
    let requester = orchestrator_store::audit_identity::home_requester(
        &inner.config.data_dir,
        inner.config.export_user_id.as_deref(),
    )
    .map_err(|error| format!("cannot name the requester of the candidate: {error}"))?;
    let correlation_id = store
        .ensure_attempt_correlation_id(&job.task_id, &job.attempt_id)
        .map_err(|error| format!("cannot read the attempt's correlation id: {error}"))?;
    let branch = store
        .latest_workspace_for_task(&job.task_id)
        .map_err(|error| format!("cannot read the task's workspace: {error}"))?
        .ok_or("the task has no workspace to stamp")?
        .branch;
    Ok(CandidateStamp {
        requester,
        correlation_id,
        branch,
    })
}

/// Why a candidate's commits could not be made or stamped. `reason` is what the attempt records for the desktop: an
/// explanation with its recovery, and no commit content or trailer value. `detail` goes to diagnostics only.
#[derive(Debug)]
pub(crate) struct CandidateFailure {
    reason: &'static str,
    detail: String,
}

const CANDIDATE_REASON: &str = "MCAO could not commit or stamp the candidate on the task's branch. The worktree is kept with the agent's changes; retry the task.";
const BRANCH_REASON: &str = "The worktree's HEAD is not on the task's branch, so MCAO did not commit or stamp the candidate. Check out the task's branch in the worktree, then retry the task.";
const FOREIGN_TRAILERS_REASON: &str = "A commit on the task's branch names trailers MCAO did not write, so MCAO refused to stamp the candidate. Remove those trailers from that commit, then retry the task.";
const TRAILER_VALUE_REASON: &str = "MCAO refused the requester or audit id it would write into the candidate's commits. Check the home account's export identity, then retry the task.";
const TRAILER_CONFIG_REASON: &str = "This repository's Git configuration does not read the trailers MCAO writes, so MCAO refused to stamp the candidate. Check the trailer.separators setting, then retry the task.";
const TRUNCATED_HISTORY_REASON: &str = "This repository's history is shallow or grafted, so MCAO cannot see every commit the candidate adds, and refused it. For a shallow clone, run `git fetch --unshallow`. For grafts, remove their entries from `.git/info/grafts`. Then retry the task.";
const OVERSIZED_REASON: &str = "A commit on the task's branch is larger than MCAO reads, so MCAO refused the candidate. Shorten that commit's message, then retry the task.";
const CONCURRENT_REF_REASON: &str = "A ref outside this task was created or moved while MCAO stamped the candidate, so MCAO refused the stamp and left the task's branch as it was. Run the task again.";
const BRANCH_MOVED_REASON: &str = "The task's branch moved while MCAO stamped the candidate, so MCAO refused the stamp and left the branch as it was. Run the task again.";
const MERGE_TAG_REASON: &str = "A merge on the task's branch embeds a signed tag over a commit MCAO would rewrite, so MCAO refused the candidate. Keep a ref on the tagged commit, or rebuild the merge without the tag, then retry the task.";
const TOO_MANY_COMMITS_REASON: &str = "The candidate adds more commits than MCAO stamps in one pass, so MCAO refused it. Split the work into smaller tasks, then retry the task.";
const SIGNED_COMMIT_REASON: &str = "A commit on the task's branch is signed, and MCAO would drop its signature when it stamps the commit, so MCAO refused the candidate. Commit the candidate unsigned, then retry the task.";

impl From<String> for CandidateFailure {
    fn from(detail: String) -> Self {
        Self {
            reason: CANDIDATE_REASON,
            detail,
        }
    }
}

/// The failure for a refusal from the commit trailers. Its reason names the recovery for that kind of refusal.
fn refused(error: &TrailerError, detail: String) -> CandidateFailure {
    let reason = match error {
        TrailerError::WrongBranch => BRANCH_REASON,
        TrailerError::ForeignTrailers | TrailerError::MismatchedTrailers => FOREIGN_TRAILERS_REASON,
        TrailerError::InvalidValue { .. } => TRAILER_VALUE_REASON,
        TrailerError::Unreadable => TRAILER_CONFIG_REASON,
        TrailerError::TruncatedHistory => TRUNCATED_HISTORY_REASON,
        TrailerError::Oversized => OVERSIZED_REASON,
        TrailerError::ConcurrentRef => CONCURRENT_REF_REASON,
        TrailerError::BranchMoved => BRANCH_MOVED_REASON,
        TrailerError::MergeTagNamesRewrite => MERGE_TAG_REASON,
        TrailerError::TooManyCommits { .. } => TOO_MANY_COMMITS_REASON,
        TrailerError::SignedCommit => SIGNED_COMMIT_REASON,
        TrailerError::Git { .. } | TrailerError::MalformedCommit => CANDIDATE_REASON,
    };
    CandidateFailure { reason, detail }
}

/// Makes the candidate a stable commit on the task's branch, never touching the primary checkout. The agent may have
/// committed on the branch already: those commits are the candidate, and any files it left uncommitted are committed on
/// top. A clean worktree at its base has no candidate, so it returns before the stamping input is read: the requester,
/// the audit id and the branch are read only for a candidate that has commits to stamp. Branch validation runs before any
/// write, so a worktree on another branch keeps its files where the agent left them. Returns how many files the candidate
/// changes from `base`, or `None` when it changes none. Every commit it leaves on the branch is stamped with the
/// candidate's trailers first (DPES-741).
fn commit_candidate(
    store: &SqliteStore,
    worktree: &Path,
    base: &str,
    common: &Path,
    task_id: &str,
    stamp: impl FnOnce() -> Result<CandidateStamp, String>,
) -> Result<Option<usize>, CandidateFailure> {
    if !slot_attached_to(worktree, common) {
        return Err("worktree is attached to a different Git repository"
            .to_owned()
            .into());
    }
    let status = git_checked(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )?;
    let head = git_checked(worktree, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    // A clean worktree at its base has no candidate: nothing to commit or stamp, so nothing about the stamp is read.
    if status.stdout.is_empty() && String::from_utf8_lossy(&head.stdout).trim() == base {
        return Ok(None);
    }
    let stamp = stamp().map_err(CandidateFailure::from)?;
    require_branch(worktree, &stamp.branch).map_err(|error| {
        refused(
            &error,
            format!("cannot commit on the task's branch: {error}"),
        )
    })?;
    if !status.stdout.is_empty() {
        git_checked(worktree, &["add", "--all", "--"])?;
        if !git(worktree, &["diff", "--cached", "--quiet"])?
            .status
            .success()
        {
            let message = format!("agent-orch candidate {task_id}");
            let name = format!("user.name={}", orchestrator_git::AGENT_NAME);
            let email = format!("user.email={}", orchestrator_git::AGENT_EMAIL);
            git_checked(
                worktree,
                &[
                    "-c",
                    &name,
                    "-c",
                    &email,
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-m",
                    &message,
                ],
            )?;
        }
    }
    let trailers = CandidateTrailers {
        task_id,
        requester: &stamp.requester,
        correlation_id: &stamp.correlation_id,
    };
    stamp_candidate(store, worktree, base, &stamp.branch, &trailers)?;
    // NUL-terminated names, so a file name that contains a newline still counts as one file.
    let changed = git_checked(
        worktree,
        &[
            "diff",
            "--no-renames",
            "--name-only",
            "-z",
            base,
            "HEAD",
            "--",
        ],
    )?;
    let files = changed
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .count();
    Ok((files > 0).then_some(files))
}

/// Stamps the candidate's commits with the task's trailers and records each commit MCAO writes in the store before the
/// branch moves to it (DPES-741). The CLI stamps through the same function. Returns the branch's new tip.
pub(crate) fn stamp_candidate(
    store: &SqliteStore,
    worktree: &Path,
    base: &str,
    branch: &str,
    trailers: &CandidateTrailers<'_>,
) -> Result<String, CandidateFailure> {
    stamp_worktree_candidate(store, worktree, base, branch, trailers).map_err(|error| {
        let detail = format!("cannot stamp the candidate's commits: {error}");
        match &error {
            StampError::Trailer(trailer) => refused(trailer, detail),
            StampError::HeldElsewhere | StampError::Store { .. } => CandidateFailure::from(detail),
        }
    })
}

/// Terminates the process trees of agents whose owner daemon is gone, then lets
/// the reconcile gate record the interruption. A session's marked processes die
/// even when its leader has exited. Unix only: on Windows the supervising Job
/// Object has already killed the tree.
#[cfg(unix)]
fn terminate_orphaned_agents(store: &SqliteStore, diag: &Diagnostics) {
    use orchestrator_core::identity::ProcessClassification;
    use orchestrator_runtime::reconcile::observe_owner_process;

    let (Ok(tasks), Ok(owners)) = (store.list_local_tasks(), store.open_cancellation_owners())
    else {
        return;
    };
    let owned: BTreeSet<String> = owners
        .into_iter()
        .filter(|owner| {
            owner.exact_process_identity().map(observe_owner_process)
                == Some(ProcessClassification::Alive)
        })
        .map(|owner| owner.task_id)
        .collect();
    for task in tasks.iter().filter(|task| {
        matches!(task.state, TaskState::Running | TaskState::Succeeded)
            && !owned.contains(&task.contract.id)
    }) {
        for session in task
            .sessions
            .iter()
            .filter(|session| !session.state.is_terminal())
        {
            let Some((identity, report)) = stop_session_tree(store, &task.contract.id, &session.id)
            else {
                continue;
            };
            if report.signalled == 0 {
                continue;
            }
            diag.warn(
                LOG,
                "orphan_terminated",
                &[
                    ("task_id", &task.contract.id),
                    ("session_id", &session.id),
                    ("pid", &identity.pid.to_string()),
                    ("signalled", &report.signalled.to_string()),
                    ("survivors", &report.survivors.len().to_string()),
                    (
                        "recovery",
                        "agent of a gone daemon stopped; reconcile records the interruption and keeps the worktree",
                    ),
                ],
            );
        }
    }
}

#[cfg(not(unix))]
fn terminate_orphaned_agents(_store: &SqliteStore, _diag: &Diagnostics) {}

/// Portable (also built on Windows) tests for the running-task listing.
#[cfg(test)]
mod running_listing_tests {
    use super::*;

    #[test]
    fn a_failed_listing_is_logged_and_never_reads_as_nothing_running() {
        let diag = Diagnostics::memory();
        let result = running_ids_from(Err(StoreError::WorkerStopped), &diag, "shutdown");
        assert_eq!(result, None);
        let lines = diag.lines().join("\n");
        assert!(lines.contains("\"level\":\"error\""), "{lines}");
        assert!(
            lines.contains("\"event\":\"running_tasks_unreadable\""),
            "{lines}"
        );
        assert!(lines.contains("\"context\":\"shutdown\""), "{lines}");
    }

    #[test]
    fn a_readable_empty_listing_is_quiet_and_empty() {
        let diag = Diagnostics::memory();
        assert_eq!(
            running_ids_from(Ok(Vec::new()), &diag, "x"),
            Some(Vec::new())
        );
        assert!(diag.lines().is_empty());
    }

    #[test]
    fn interrupted_tasks_are_unknown_when_either_listing_failed() {
        let one = vec!["a".to_owned(), "b".to_owned()];
        let two = vec!["b".to_owned()];
        assert_eq!(
            interrupted_between(Some(&one), Some(&two)),
            Some(vec!["a".to_owned()])
        );
        assert_eq!(interrupted_between(None, Some(&two)), None);
        assert_eq!(interrupted_between(Some(&one), None), None);
        assert_eq!(join_or_unknown(None), "unknown");
        assert_eq!(join_or_unknown(Some(&one)), "a,b");
        assert_eq!(join_or_unknown(Some(&[])), "");
    }

    /// The pre-gate passes list local records only: a cloud record they cannot decode neither
    /// blocks the gate nor fails the running listing (DPES-882).
    #[test]
    fn pre_gate_reads_skip_a_cloud_record_they_cannot_decode() {
        use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
        use orchestrator_core::contract::{
            AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind,
            VerificationPolicy,
        };
        use orchestrator_core::records::Project;
        use sqlx::Connection;

        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("store.sqlite");
        let store = SqliteStore::new(&path).unwrap();
        store
            .register_project(&Project {
                id: "project-1".into(),
                root_path: "/repo".into(),
                settings: serde_json::json!({}),
            })
            .unwrap();
        let contract = TaskContract {
            cloud_overflow: None,
            id: "task-cloud".into(),
            project_id: "project-1".into(),
            parent_id: None,
            objective: "verify candidate".into(),
            kind: TaskKind::Implement,
            agent: "pi".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::ReportOnly,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(ExecutionTarget::Cloud),
            title: None,
        };
        let assignment = TaskAssignment::provisional(
            AssignmentProfile::Standard,
            &contract,
            "1111111111111111111111111111111111111111",
        )
        .unwrap();
        store.create(&contract, &assignment).unwrap();
        // Corrupt the cloud record: the full listing now fails on it.
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let url = format!("sqlite://{}", path.display());
                let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
                sqlx::query("UPDATE tasks SET state = '\"NotAState\"' WHERE id = 'task-cloud'")
                    .execute(&mut connection)
                    .await
                    .unwrap();
            });
        assert!(store.list().is_err());

        let diagnostics = Diagnostics::memory();
        assert_eq!(
            running_task_ids(&store, &diagnostics, "before_recovery_gate"),
            Some(Vec::new())
        );
        assert_eq!(
            reconcile_before_scheduling_with(&store, &diagnostics),
            Ok(())
        );
        assert!(diagnostics.lines().is_empty());
    }
}

#[path = "output_redact.rs"]
pub(crate) mod output_redact;
#[path = "output_ring.rs"]
pub(crate) mod output_ring;

#[path = "worker_status.rs"]
pub(crate) mod worker_status;

#[path = "worker_environment.rs"]
pub(crate) mod worker_environment;

#[path = "session_transcript.rs"]
pub(crate) mod session_transcript;

#[cfg(all(test, unix))]
#[path = "executor_tests.rs"]
pub(crate) mod tests;
