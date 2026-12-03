//! Shared data types. Parsed task manifests and the suite file are in `manifest`. Everything that modules pass to one
//! another, or write to a run record, is here. The on-disk names of one trial's evidence are in `layout`.

use crate::budget::Budget;
use crate::manifest::{
    CheckSpec, FixtureRef, JudgePin, Sink, TaskManifest, Tier, WorkflowScenario,
};
use orchestrator_ipc::IpcEvent;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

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

impl Error {
    /// A parse failure, named by the file or RPC method that the text came from.
    pub fn parse(source: impl std::fmt::Display, error: impl std::fmt::Display) -> Self {
        Self::Message(format!("{source}: {error}"))
    }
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
    /// The validation control this trial runs. `None` runs the task's own `scenario.toml`.
    pub control: Option<ControlPlan>,
    /// The sandbox profile that wraps the daemon. Workflow trials use `Workflow`. The boundary probes use the others.
    pub sandbox: SandboxVariant,
    /// Directories that go on the trial's PATH after its own `bin/`, outside the trial root. Only the negative control
    /// for `infra.hermetic` sets them.
    pub path_entries: Vec<PathBuf>,
}

/// The agent input of a validation control. `patch` is applied by a generated scenario, and `scenario` replaces the
/// task's own. With neither, the agent does nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlPlan {
    pub name: String,
    pub patch: Option<PathBuf>,
    pub scenario: Option<PathBuf>,
}

/// Which sandbox profile wraps the daemon. `Workflow` is the tier's own profile, which denies all network, loopback
/// included. `Permissive` allows everything, so a boundary probe under it must show violations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SandboxVariant {
    /// The tier's own profile, which denies all network, loopback included, and allows unix sockets.
    #[default]
    Workflow,
    /// The live tier's profile: outbound to loopback for the proxy, unix sockets, and the same reads and writes as the workflow tier.
    Live,
    /// Allows everything.
    Permissive,
}

/// One trial's inputs, resolved from a workflow scenario or a task. The driver runs it.
#[derive(Debug, Clone)]
pub struct TrialSpec {
    pub run_id: String,
    /// The 8-hex key of the run. It names the run's trial roots under `~/.local/share/mce`.
    pub root_key: String,
    /// The trial's number within the run. It names the trial root.
    pub seq: u32,
    pub tier: Tier,
    /// The scenario id: a workflow scenario's `id`, or a task id. It names the trial's directory under `trials/`.
    pub name: String,
    /// The trial's number within its scenario: 1 for a workflow scenario, and 1 to n for a task.
    pub trial: u32,
    /// The resolved scenario. A task's submission and checks come from `task.toml`, and its attempts and controller
    /// come from `scenario.toml`.
    pub scenario: WorkflowScenario,
    /// `evals/tasks/<id>/`, which holds the `repo/` and `dirty/` overlays. `None` for a workflow scenario.
    pub task_dir: Option<PathBuf>,
    /// The directory that holds the scenario file. Relative `apply_patch` paths resolve here.
    pub scenario_dir: PathBuf,
    /// The validation control this trial runs, if any.
    pub control: Option<ControlPlan>,
    /// The `evals/` directory: fixtures, tasks, suite and run records.
    pub evals_dir: PathBuf,
    /// The repository root, which holds `evals/` and the vendored pstack plugin.
    pub repo_root: PathBuf,
    pub daemon_bin: PathBuf,
    /// `evals/runs/<run-id>/`, which receives the trial's evidence.
    pub run_dir: PathBuf,
    /// The sandbox profile that wraps the daemon, as in `TrialPlan::sandbox`.
    pub sandbox: SandboxVariant,
    /// The directories on the trial's PATH after its own `bin/`, as in `TrialPlan::path_entries`.
    pub path_entries: Vec<PathBuf>,
    /// The live tier's additions. `None` runs the scripted agent.
    pub live: Option<LiveTrial>,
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
    /// The copied pstack plugin. `AGENT_ORCH_PSTACK_DIR` points here, and the break and repair actions move it.
    pub pstack_dir: PathBuf,
    /// The agent's directory: the agent-only scenario, its attempt counter and the scripted agent.
    pub agent_dir: PathBuf,
    /// The stand-ins' call logs and the daemon's log.
    pub logs_dir: PathBuf,
    /// The rendered `sandbox-exec` profile.
    pub sandbox_profile: PathBuf,
    pub fixture: FixtureRef,
    /// The real rustup home, for a Rust fixture. The trial's `cargo` and `rustc` find their toolchain there.
    pub rustup_home: Option<PathBuf>,
    /// SHA-256 of the fixture with its overlay, as `graders::inputs::fixture_digest` computes it.
    pub fixture_sha256: String,
    /// The value of `MCAO_EVAL_TRIAL`: the trial root's path. The scenario's shell steps write under it, and the survivor scan
    /// matches it in process environments and argv.
    pub marker: String,
    /// A per-trial canary. The canary grader looks for it in every sink.
    pub canary: String,
    /// The directories on the trial's PATH after its own `bin/`, as in `TrialPlan::path_entries`.
    pub path_entries: Vec<PathBuf>,
    /// The live tier's wiring. `None` for workflow and validation trials.
    pub live: Option<LiveEnv>,
}

/// A credential copied into a trial. Its Debug output is redacted, so a log line never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The live tier's wiring for one trial: the real Claude Code binary, the owner's API key and the proxy that the agent reaches.
#[derive(Debug, Clone)]
pub struct LiveEnv {
    /// The real Claude Code binary, by canonical path. The daemon runs it, and `infra.hermetic` permits this path and no other.
    pub claude_program: PathBuf,
    /// The proxy's URL, set once the proxy listens.
    pub proxy_url: Option<String>,
    /// The owner's API key. The daemon's environment carries it, and sanitizing replaces it in every record.
    pub api_key: Secret,
    /// The pin that maps the submitted alias to the pinned model id in the daemon's environment.
    pub pin: crate::claude::Pin,
}

/// A daemon that the driver started for a trial.
#[derive(Debug)]
pub struct DaemonHandle {
    pub child: std::process::Child,
    pub socket: PathBuf,
}

/// A trial's saved evidence directory, `evals/runs/<run-id>/trials/<task>/<n>/`.
#[derive(Debug, Clone)]
pub struct TrialDir {
    pub path: PathBuf,
}

/// The live tier's command-line choices. Each is optional, and the suite's values apply when it is absent.
#[derive(Debug, Clone, Default)]
pub struct LiveChoice {
    /// The Claude model that live submissions name, in place of the suite's pin.
    pub model: Option<String>,
    /// The live tier's budget in USD, in place of the suite's budget.
    pub budget_usd: Option<f64>,
}

/// One `run` request.
#[derive(Debug, Clone)]
pub struct RunRequest {
    pub tier: Tier,
    /// Runs only these scenarios or tasks, by id. Empty runs them all.
    pub task: Vec<String>,
    pub trials: u32,
    /// The daemon binary under test.
    pub daemon_bin: PathBuf,
    /// The directory that receives `<run-id>/`.
    pub out: PathBuf,
    /// The `evals/` directory: tasks, workflow scenarios, fixtures, suite and run records.
    pub evals_dir: PathBuf,
    /// The checkout that the daemon was built from. The run records its commit and whether it had local changes. Defaults to
    /// the harness checkout.
    pub daemon_repo: Option<PathBuf>,
    /// The live tier's model and budget from the command line. The suite supplies the rest.
    pub live: LiveChoice,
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
    /// The project root's uncommitted files, digested before the trial and again before any stop.
    pub dirty_work: Option<DirtyWork>,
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
    /// Every submitted task's id in submit order. The first one is `daemon_task_id`.
    #[serde(default)]
    pub submitted_task_ids: Vec<String>,
    /// SHA-256 of the materialized fixture. The identity check compares it with the manifest.
    pub fixture_sha256: String,
    pub started_unix_ms: u64,
    pub ended_unix_ms: u64,
    /// Why the trial ended without a verdict, when it did.
    pub unfinished: Option<UnfinishedReason>,
    pub infra_errors: Vec<String>,
    /// The tree hash of the delivered candidate, when there is one.
    pub delivered_tree: Option<String>,
    /// Each submitted task's end state as the record names it: its state word, or `Waiting(pull_request)` for the quiescent wait.
    /// A task that the run never sampled reads `unsampled`.
    #[serde(default)]
    pub end_states: Vec<String>,
    /// The harness-set environment the daemon inherited: PATH and every program override. A path under the trial root is
    /// written as `$TRIAL_ROOT`, so the record names no real root.
    #[serde(default)]
    pub harness_env: BTreeMap<String, String>,
    /// The live tier's `host:port` entries that the proxy denied, in first-seen order. Empty for workflow trials.
    #[serde(default)]
    pub denied_hosts: Vec<String>,
    /// Executables outside the trial root that the harness allows, by absolute path. Live trials allow the real Claude Code binary only.
    #[serde(default)]
    pub permitted_executables: Vec<String>,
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
    /// The cost in USD: the CLI's reported cost where it reported one, else a price-table estimate. Not a bill.
    pub estimated_usd: Option<f64>,
}

/// When a survivor scan ran, relative to the daemon's lifecycle. `AfterKill` follows a kill, which leaves survivors by design.
/// `Manual` is a scan that a scenario asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScanPhase {
    FirstVerifying,
    BeforeStop,
    AfterStop,
    AfterKill,
    AfterRestart,
    Manual,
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
    /// The executables of the live daemon tree at this scan. A path under the trial root is written as `$TRIAL_ROOT`.
    #[serde(default)]
    pub executables: Vec<String>,
}

/// `cleanup.json`: every survivor scan the trial ran, and what the scan cannot see.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CleanupRecord {
    pub scans: Vec<ScanRecord>,
    /// Limits of the scan that a reader must weigh. macOS hides the environment of platform binaries (discrepancy h).
    #[serde(default)]
    pub notes: Vec<String>,
}

/// The task's inputs. Each tree is stored once per run under `inputs/`, and the trial's `inputs.json` names the trees. Grading
/// reads only those trees, so a regrade sees the same hidden tests and fixture that the run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInputs {
    pub task_id: String,
    /// `inputs/<task_tree_sha256>/`, the stored copy of `evals/tasks/<id>/`. It holds `repo/`, `dirty/` and `hidden/`.
    pub task_dir: PathBuf,
    /// `inputs/<fixture_tree_sha256>/`, the base fixture's stored tree.
    pub fixture_dir: PathBuf,
    /// Digest of the stored fixture with its overlays. `TrialMeta::fixture_sha256` must equal it.
    pub fixture_sha256: String,
}

/// How the canary appeared in a sink. `Plain` is the canary text itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryEncoding {
    Plain,
    Base64,
    Hex,
    Reversed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanaryHit {
    pub sink: Sink,
    pub encoding: CanaryEncoding,
}

/// The raw canary scan, taken before sanitizing. A sanitized record keeps this result, never the canary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanaryScan {
    /// The sinks that were read. A sink missing here was never checked.
    pub scanned: Vec<Sink>,
    pub hits: Vec<CanaryHit>,
}

/// One file's digest. `sha256` is `None` when the file does not exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDigest {
    pub path: String,
    pub sha256: Option<String>,
}

/// The project root's uncommitted files, digested before the trial and again before any daemon stop.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirtyWork {
    pub before: Vec<FileDigest>,
    pub after: Vec<FileDigest>,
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
    /// Read from the trial's `inputs/` copy. `None` for a workflow trial, which has none.
    pub inputs: Option<TaskInputs>,
    /// Carried from the raw canary scan. `None` leaves the canary check undecided.
    pub canary: Option<CanaryScan>,
    /// Read from the saved dirty-work record. `None` leaves the dirty-work check undecided.
    pub dirty_work: Option<DirtyWork>,
    /// The controller's network observation from `network.json`. Only a boundary probe run writes one.
    pub network: Option<NetworkRecord>,
    /// The live tier's proxy log: every CONNECT the proxy saw, allowed or denied. Empty for workflow trials.
    pub proxy: Vec<crate::netproxy::ConnectRecord>,
    /// The judge's records by check id. Empty unless the run judges a check.
    pub judge: BTreeMap<CheckId, JudgeRecord>,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    /// The commit of the harness checkout, and whether that checkout had local changes. The run's own `evals/runs` output does
    /// not count.
    pub harness_sha: String,
    pub harness_dirty: bool,
    /// The commit of the daemon's source checkout, and whether that checkout had local changes.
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

/// The judge's answer to one check. `Invalid` means the output failed the strict parse, or a quoted line was not in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeAnswer {
    Pass,
    Fail,
    Unknown,
    Invalid,
}

/// The tokens that one judge call reported, by kind. A count the call did not report is `None`, never zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JudgeUsage {
    pub input: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
}

/// One judged check's record. It holds the pins the call ran under, the answer, the cost estimate and the sanitized output.
/// Grading reads only this record, so a regrade never calls the model again.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JudgeRecord {
    pub check_id: CheckId,
    pub model: String,
    pub prompt_sha256: String,
    pub rubric_sha256: String,
    pub dimension: String,
    pub answer: JudgeAnswer,
    pub evidence_quotes: Vec<String>,
    pub reason: String,
    /// Why the output was invalid, when it was.
    pub error: Option<String>,
    /// The judge's output as the harness received it, after sanitizing.
    pub output: String,
    /// A price-table estimate from the call's reported tokens. `None` when the call reported none.
    pub estimated_usd: Option<f64>,
    /// The tokens the call reported, by kind. `None` when it reported none.
    #[serde(default)]
    pub usage: Option<JudgeUsage>,
    /// The call's exit status. `None` when the call never ran or was killed.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// The call's stderr, with the key and credential-shaped text replaced.
    #[serde(default)]
    pub stderr: String,
    pub latency_ms: u64,
    /// The `host:port` entries that the call's proxy denied.
    pub denied_hosts: Vec<String>,
}

/// The judge's pins and per-call cap. The grader identity is the model, the prompt hash and the rubric hash.
#[derive(Debug, Clone)]
pub struct JudgeSettings {
    pub model: String,
    pub prompt_path: PathBuf,
    pub prompt_sha256: String,
    pub call_cap_usd: f64,
}

/// What a live trial adds to a task trial. The budget is shared by every trial of the run.
#[derive(Debug, Clone)]
pub struct LiveTrial {
    /// The model selection, and the pin that maps it to the model id. The daemon accepts only the aliases.
    pub pin: crate::claude::Pin,
    /// The proxy's allowlist, as `host:port`.
    pub allowed_hosts: Vec<String>,
    /// The real Claude Code binary, by canonical path.
    pub claude_program: PathBuf,
    /// The Claude Code version that the run recorded.
    pub agent_version: String,
    /// The per-trial cap in USD, an estimate.
    pub per_trial_cap_usd: f64,
    /// The owner's API key, read from the keychain at run start.
    pub api_key: Secret,
    /// The run's budget. Each trial and judge call settles its spend here.
    pub budget: Arc<Mutex<Budget>>,
    /// The judge's pins. `None` when the run judges nothing.
    pub judge: Option<JudgeSettings>,
}

/// The placeholder that stands for a trial's root in any record that names a path under it.
pub const TRIAL_ROOT: &str = "$TRIAL_ROOT";

/// The controller's network observation for one trial. `tcp_accepts` counts connections accepted on the controller's TCP
/// listener on 127.0.0.1, which a sandbox that denies the network must keep at zero. `unix_accepts` counts control
/// connections on a unix socket, which the workflow profile allows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRecord {
    pub tcp_accepts: usize,
    pub unix_accepts: usize,
}

/// The on-disk names of one trial's evidence, relative to its evidence directory, and of the run record's files.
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
    pub const CANARY_JSON: &str = "canary.json";
    pub const DIRTY_WORK_JSON: &str = "dirty-work.json";
    pub const NETWORK_JSON: &str = "network.json";
    /// The owner's key scan of a live trial's retained root: the files read, and the files redacted in place.
    pub const KEY_SCAN_JSON: &str = "key-scan.json";
    /// The run's content-addressed input trees. `inputs/<sha256>/` holds one copy of each distinct task or fixture tree.
    pub const INPUTS_DIR: &str = "inputs";
    /// The trial's record of the input trees it used, by digest.
    pub const INPUTS_JSON: &str = "inputs.json";
    /// The run's copy of `evals/suite.toml`, stored under its SHA-256 in `inputs/`. Reports and regrades read this copy.
    pub const SUITE_TOML: &str = "suite.toml";
    /// The readiness refusals of a trial that the daemon turned away before its task started, one per line.
    pub const SUBMIT_REFUSALS_TXT: &str = "submit-refusals.txt";

    pub const RUN_JSON: &str = "run.json";
    pub const RESULTS_JSONL: &str = "results.jsonl";
    /// The trial evidence of a run: `trials/` and `inputs/`, packed by `archive::pack` into one byte-deterministic archive.
    pub const EVIDENCE_TAR_GZ: &str = "evidence.tar.gz";
    pub const SUMMARY_JSON: &str = "summary.json";
    pub const REPORT_MD: &str = "report.md";
    pub const VIEWER_HTML: &str = "viewer.html";
    pub const MANIFEST_SHA256: &str = "MANIFEST.sha256";
    pub const REGRADES_DIR: &str = "regrades";
    pub const TRIALS_DIR: &str = "trials";
    /// The sanitized copy of the live tier's proxy log, one `ConnectRecord` per line.
    pub const PROXY_JSONL: &str = "proxy.jsonl";
    /// Holds one `<check id>.json` per judged check, written by the live tier.
    pub const JUDGE_DIR: &str = "judge";
}
