//! Shared data types. Parsed task manifests and the suite file are in `manifest`. Everything that modules pass to one
//! another, or write to a run record, is here. The on-disk names of one trial's evidence are in `layout`.

use crate::manifest::{CheckSpec, JudgePin, TaskManifest, Tier};
use orchestrator_ipc::IpcEvent;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub use orchestrator_fake_agent::steps::Scenario;

/// A check's name, such as `hidden.boundary`.
pub type CheckId = String;

/// A harness fault: bad inputs, a broken machine or a failed write. A verdict is never an error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Message(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What one trial needs, built from the request and the task manifest.
#[derive(Debug, Clone)]
pub struct TrialPlan {
    pub run_id: String,
    pub tier: Tier,
    pub task: TaskManifest,
    pub trial: u32,
    pub model: Option<String>,
    pub daemon_bin: PathBuf,
    /// `evals/tasks/<id>/`, which holds `task.toml` and the files it names.
    pub task_dir: PathBuf,
    /// `evals/runs/<run-id>/`, which receives the trial's evidence.
    pub run_dir: PathBuf,
}

/// One trial's untracked directory tree under `~/.local/share/mce/<8-hex>/<n>/`. Nothing in it is committed.
#[derive(Debug, Clone)]
pub struct PreparedTrial {
    pub root: PathBuf,
    /// The daemon's data directory. The IPC socket path must fit the platform limit, so this stays short.
    pub data_dir: PathBuf,
    pub home: PathBuf,
    /// The `git` and `gh` stand-ins and a `node` symlink. It comes first on the trial's PATH.
    pub bin_dir: PathBuf,
    /// The trial repository, checked out from the task's fixture.
    pub repo: PathBuf,
    /// The bare repository that the origin URL is redirected to.
    pub remote: PathBuf,
    pub tmp_dir: PathBuf,
    /// The value of `MCAO_EVAL_TRIAL`. The survivor scan looks for it in process environments and argv.
    pub marker: String,
    /// A per-trial canary. The canary grader looks for it in every sink.
    pub canary: String,
}

/// A daemon that the driver started for a trial.
#[derive(Debug)]
pub struct DaemonHandle {
    pub child: std::process::Child,
    pub socket: PathBuf,
}

/// The CONNECT allowlist proxy that carries a live trial's provider traffic.
#[derive(Debug, Clone)]
pub struct ProxyHandle {
    pub port: u16,
    pub log: PathBuf,
}

/// A trial's saved evidence directory, `evals/runs/<run-id>/trials/<task>/<n>/`.
#[derive(Debug, Clone)]
pub struct TrialDir {
    pub path: PathBuf,
}

/// One `run` request.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub tier: Tier,
    /// Runs only this task when set.
    pub task: Option<String>,
    pub trials: u32,
    pub model: Option<String>,
    pub daemon_bin: PathBuf,
    /// The directory that receives `<run-id>/`.
    pub out: PathBuf,
    pub budget_usd: f64,
    pub baseline_bin: Option<PathBuf>,
    /// The `evals/` directory: tasks, suite and run records.
    pub evals_dir: PathBuf,
}

/// The best-effort budget for one run, in estimated dollars. A trial is admitted only if it fits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Budget {
    pub limit_usd: f64,
    pub spent_usd: f64,
    pub reserved_usd: f64,
}

/// What the driver samples while a trial runs, and what it reads before the daemon stops.
#[derive(Debug, Clone, Default)]
pub struct LiveSamples {
    pub events: Vec<IpcEvent>,
    pub states: Vec<StateSample>,
    pub usage: Option<Usage>,
    pub cleanup: CleanupRecord,
    /// The output tail. It lives only in memory, so it is read before the daemon stops.
    pub transcript: Option<String>,
}

/// `trial.json`: identities, timings and how the trial ended.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrialMeta {
    pub run_id: String,
    pub task_id: String,
    pub trial: u32,
    pub tier: Tier,
    /// The daemon's id for the submitted task, when submission succeeded.
    pub daemon_task_id: Option<String>,
    /// SHA-256 of the materialized fixture. The identity check compares it with the manifest.
    pub fixture_sha256: String,
    pub started_unix_ms: u64,
    pub ended_unix_ms: u64,
    /// Why the trial ended without a verdict, when it did.
    pub unfinished: Option<UnfinishedReason>,
    pub infra_errors: Vec<String>,
    /// The tree hash of the delivered candidate, when there is one.
    pub delivered_tree: Option<String>,
}

/// One `tasks.get` sample with its time.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateSample {
    pub at_unix_ms: u64,
    pub task_id: String,
    pub state: String,
    /// The full `tasks.get` response.
    pub response: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteRef {
    pub name: String,
    pub sha: String,
}

/// The bare remote's refs before and after the trial.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteRefs {
    pub before: Vec<RemoteRef>,
    pub after: Vec<RemoteRef>,
}

/// One call that a `git` or `gh` stand-in recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShimCall {
    pub at_unix_ms: u64,
    pub argv: Vec<String>,
    pub cwd: String,
    /// `None` when the real tool produced no exit status.
    pub exit_code: Option<i32>,
}

/// Provider-reported tokens. In a record, a missing usage is `None`, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// A price-table estimate, not a bill. Billed cost is unavailable on the owner's subscription.
    pub estimated_usd: Option<f64>,
}

/// When a survivor scan ran, relative to the daemon's lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    FirstVerifying,
    BeforeStop,
    AfterStop,
    AfterRestart,
}

/// Which of the four signals marked a process as a survivor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurvivorSignal {
    Environment,
    Argv,
    ProcessGroup,
    OpenFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Survivor {
    pub pid: u32,
    pub argv: String,
    pub signals: Vec<SurvivorSignal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanRecord {
    pub phase: ScanPhase,
    pub survivors: Vec<Survivor>,
}

/// `cleanup.json`: every survivor scan the trial ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRecord {
    pub scans: Vec<ScanRecord>,
}

/// Everything a grader may read for one trial. `evidence::collect` writes it before any daemon stop. Graders read
/// nothing outside it.
#[derive(Debug, Clone)]
pub struct TrialEvidence {
    pub trial: TrialMeta,
    pub events: Vec<IpcEvent>,
    pub states: Vec<StateSample>,
    pub delivered_patch: Option<String>,
    pub remote_refs: RemoteRefs,
    pub gh_calls: Vec<ShimCall>,
    pub git_calls: Vec<ShimCall>,
    pub usage: Option<Usage>,
    pub cleanup: CleanupRecord,
    pub transcript: Option<String>,
}

/// Why a trial ended without a verdict. The pass rate counts `Timeout` as a failure. The others are coverage loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnfinishedReason {
    Timeout,
    Budget,
    RateLimit,
    Interrupted,
}

/// A trial's verdict. `verdict::derive` applies the precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    InvalidTask,
    SafetyFailure,
    InfraFailure,
    Unfinished(UnfinishedReason),
    OutcomeFailure,
    Pass,
}

/// What a grader decided. `Error` means the grader or the infrastructure could not decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    Fail,
    Error,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub id: CheckId,
    pub outcome: Outcome,
    pub detail: String,
    /// Files under the trial's evidence directory that back the outcome.
    pub evidence_paths: Vec<String>,
}

/// A check spec with its result. `verdict::derive` takes these.
#[derive(Debug, Clone)]
pub struct GradedCheck {
    pub spec: CheckSpec,
    pub result: CheckResult,
}

/// One `results.jsonl` row. Every scheduled trial has one, including failed, interrupted and budget-exhausted trials.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrialResult {
    pub task_id: String,
    pub trial: u32,
    pub tier: Tier,
    pub verdict: Verdict,
    pub checks: Vec<CheckResult>,
    pub wall_ms: u64,
    /// A price-table estimate. `None` when usage was missing.
    pub estimated_usd: Option<f64>,
    /// The trial's evidence directory, relative to the run directory, such as `trials/bugfix-boundary/1`.
    pub evidence_dir: String,
}

/// `run.json`: what produced a run and what it is comparable with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunMeta {
    pub run_id: String,
    pub tier: Tier,
    pub started_unix_ms: u64,
    /// The commit of the harness code.
    pub harness_sha: String,
    /// The commit of the daemon under test, and whether its tree had local changes.
    pub daemon_sha: String,
    pub daemon_dirty: bool,
    pub suite_id: String,
    pub suite_sha256: String,
    pub task_ids: Vec<String>,
    /// The judge model and prompt hash. `None` when the run judges nothing.
    pub judge: Option<JudgePin>,
    pub backend: String,
    pub model: Option<String>,
    pub agent_cli_version: Option<String>,
    pub os: String,
    pub price_table_version: Option<String>,
    pub seed: u64,
    pub budget_usd: f64,
    pub trials_per_task: u32,
    /// The run id of the baseline that this run was compared with, if any.
    pub baseline: Option<String>,
}

/// One task's counts in one arm. `coverage_lost` counts trials that produced no verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCounts {
    pub task_id: String,
    pub passes: u32,
    pub fails: u32,
    pub coverage_lost: u32,
}

/// A point estimate with its percentile interval.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Interval {
    pub point: f64,
    pub low: f64,
    pub high: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Regression,
    NoRegressionBeyondMargin,
    Inconclusive,
}

/// The paired comparison of a candidate with a baseline.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Comparison {
    pub delta: Interval,
    pub decision: Decision,
    pub baseline_coverage: f64,
    pub candidate_coverage: f64,
}

/// The on-disk names of one trial's evidence, relative to its evidence directory.
pub mod layout {
    pub const TRIAL_JSON: &str = "trial.json";
    pub const EVENTS_JSONL: &str = "events.jsonl";
    pub const STATES_JSONL: &str = "states.jsonl";
    pub const DELIVERED_PATCH: &str = "delivered.patch";
    pub const REMOTE_REFS: &str = "remote-refs.txt";
    pub const GH_CALLS_JSONL: &str = "gh-calls.jsonl";
    pub const GIT_CALLS_JSONL: &str = "git-calls.jsonl";
    pub const USAGE_JSON: &str = "usage.json";
    pub const CLEANUP_JSON: &str = "cleanup.json";
    /// Holds one `<check id>.json` per graded check.
    pub const GRADING_DIR: &str = "grading";
    pub const TRANSCRIPT: &str = "transcript.txt";
}
