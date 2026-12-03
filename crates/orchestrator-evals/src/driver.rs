//! Trial and run orchestration. `run_schedule` runs every workflow scenario and task that a request names, then writes the run
//! record. `run_trial` runs one task trial from a plan, which `validate` uses for its controls. A trial takes its inputs
//! snapshot, materializes its tree, starts the daemon in its sandbox, drives the controller, takes the live evidence before any
//! stop, stops the daemon and scans for survivors. Then it sanitizes the record and grades what the record holds.

use crate::budget::Budget;
use crate::claude;
use crate::cleanup;
use crate::daemon::{self, StopOutcome};
use crate::evidence;
use crate::graders;
use crate::judge;
use crate::manifest::{
    self, Action, ControllerStep, FixtureRef, Submission, TaskManifest, TaskScenario,
    TaskStateWord, Tier, When, WorkflowScenario,
};
use crate::materialize;
use crate::model::layout::{INPUTS_DIR, RESULTS_JSONL, RUN_JSON, SUITE_TOML, TRIALS_DIR};
use crate::model::SandboxVariant;
use crate::model::{
    CheckResult, CleanupRecord, DaemonHandle, DirtyWork, Error, FileDigest, JudgeSettings,
    LiveSamples, LiveTrial, PreparedTrial, Result, RunMeta, RunRequest, ScanPhase, ScanRecord,
    StateSample, TaskInputs, TrialDir, TrialMeta, TrialPlan, TrialResult, TrialSpec,
    UnfinishedReason, Usage, Verdict,
};
use crate::netproxy::{Allowlist, NetProxy};
use crate::report;
use crate::rpc::{self, Journal};
use crate::validate;
use crate::verdict;
use orchestrator_core::contract::DeliveryPolicy;
use orchestrator_core::worker_status::parse_line;
use orchestrator_ipc::{ApproverSecret, IpcEvent, Relay};
use orchestrator_store::usage_prices;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Where a `break_pstack` action moves the plugin copy, under the trial root.
const PSTACK_HELD: &str = "pstack-held";
/// How often the controller re-checks its steps.
const TICK: Duration = Duration::from_millis(250);
/// How often the controller samples the tasks while it waits.
const SAMPLE_EVERY: Duration = Duration::from_secs(1);
const USAGE_EVERY: Duration = Duration::from_secs(5);
/// How long the controller waits, at the wall deadline, for cancelled tasks to settle.
const SETTLE_LIMIT: Duration = Duration::from_secs(60);
/// How many lines of each session's output tail the transcript takes.
const TAIL_LINES: i64 = 400;
/// The worker status file's name inside each attempt directory.
const STATUS_FILE: &str = "status";
/// The status directory under the daemon's data directory.
const STATUS_DIR: &str = "task-status";

/// One trial's outcome: where its record is, and its result row.
#[derive(Debug, Clone)]
pub struct TrialOutcome {
    pub dir: TrialDir,
    pub result: TrialResult,
}

/// Runs one task trial from a plan. The plan's control, when it has one, replaces the task's scenario.
pub fn run_trial(plan: &TrialPlan) -> Result<TrialDir> {
    let mut spec = spec_for_plan(plan)?;
    Ok(run_spec(&mut spec)?.dir)
}

/// Runs every workflow scenario and task that the request names, then writes the run record: `run.json`, `results.jsonl`, the
/// trial directories, the report and `MANIFEST.sha256`. A record that fails the sanitize gate is an error, which leaves the run
/// unrecordable.
pub fn run_schedule(request: &RunRequest) -> Result<()> {
    if request.tier == Tier::Live {
        return run_live(request);
    }
    let repo_root = std::env::current_dir()?;
    let scheduled = schedule(
        &request.evals_dir,
        &request.task,
        request.trials,
        Tier::Workflow,
    )?;
    let mut fixtures: Vec<FixtureRef> = Vec::new();
    for item in &scheduled {
        if !fixtures.contains(&item.scenario.fixture) {
            fixtures.push(item.scenario.fixture);
        }
    }
    materialize::check_setup(
        &request.daemon_bin,
        &repo_root,
        &request.evals_dir,
        &fixtures,
    )?;
    let suite = manifest::load_suite(&request.evals_dir)?;
    let suite_bytes = fs::read(request.evals_dir.join("suite.toml"))?;
    let suite_sha256 = sha256_hex(&suite_bytes);
    let started = unix_ms();
    let harness_sha = git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let harness_dirty = tree_dirty(&repo_root)?;
    let daemon_repo = request
        .daemon_repo
        .clone()
        .unwrap_or_else(|| repo_root.clone());
    let daemon_sha = git_text(&daemon_repo, &["rev-parse", "HEAD"])?;
    let daemon_dirty = tree_dirty(&daemon_repo)?;
    let run_id = format!(
        "{}-workflow-{}",
        utc_stamp(started / 1000),
        &harness_sha[..7]
    );
    fs::create_dir_all(&request.out)?;
    let run_dir = request.out.join(&run_id);
    fs::create_dir(&run_dir)
        .map_err(|error| Error::Message(format!("cannot create {}: {error}", run_dir.display())))?;
    write_suite_snapshot(&run_dir, &suite_sha256, &suite_bytes)?;

    let root_key = new_root_key();
    let mut results = Vec::new();
    let mut task_ids: Vec<String> = Vec::new();
    let mut seq = 0;
    for item in &scheduled {
        if !task_ids.contains(&item.name) {
            task_ids.push(item.name.clone());
        }
        for trial in 1..=item.trials {
            seq += 1;
            let mut spec = TrialSpec {
                run_id: run_id.clone(),
                root_key: root_key.clone(),
                seq,
                tier: Tier::Workflow,
                name: item.name.clone(),
                trial,
                scenario: item.scenario.clone(),
                task_dir: item.task_dir.clone(),
                scenario_dir: item.scenario_dir.clone(),
                control: None,
                evals_dir: request.evals_dir.clone(),
                repo_root: repo_root.clone(),
                daemon_bin: request.daemon_bin.clone(),
                run_dir: run_dir.clone(),
                sandbox: SandboxVariant::Workflow,
                path_entries: Vec::new(),
                live: None,
            };
            let outcome = run_spec(&mut spec)?;
            println!(
                "{:<30} trial {}  {:?}",
                outcome.result.task_id, outcome.result.trial, outcome.result.verdict
            );
            results.push(outcome.result);
        }
    }

    let meta = RunMeta {
        run_id: run_id.clone(),
        tier: Tier::Workflow,
        started_unix_ms: started,
        harness_sha: harness_sha.clone(),
        harness_dirty,
        daemon_sha,
        daemon_dirty,
        suite_id: suite.id.clone(),
        suite_sha256,
        task_ids,
        judge: None,
        backend: "scripted".into(),
        model: None,
        agent_cli_version: None,
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        price_table_version: None,
        seed: suite.comparison.seed,
        budget_usd: 0.0,
        trials_per_task: request.trials,
        baseline: None,
    };
    fs::write(run_dir.join(RUN_JSON), serde_json::to_string_pretty(&meta)?)?;
    let mut rows = String::new();
    for result in &results {
        rows.push_str(&serde_json::to_string(result)?);
        rows.push('\n');
    }
    fs::write(run_dir.join(RESULTS_JSONL), rows)?;
    crate::archive::pack(&run_dir)?;
    report::write(&request.evals_dir, &run_dir, None)?;
    println!("run record: {}", run_dir.display());
    Ok(())
}

/// One scenario that a run schedules: its resolved scenario, where its files are, and how many trials it runs.
struct Scheduled {
    name: String,
    scenario: WorkflowScenario,
    task_dir: Option<PathBuf>,
    scenario_dir: PathBuf,
    trials: u32,
}

/// The workflow scenarios, then the workflow-tier tasks, that the filter names. A workflow scenario runs once, because the
/// scripted agent is deterministic. A task runs `trials` times.
fn schedule(
    evals_dir: &Path,
    filter: &[String],
    trials: u32,
    tier: Tier,
) -> Result<Vec<Scheduled>> {
    let named = |name: &str| filter.is_empty() || filter.iter().any(|wanted| wanted == name);
    let mut scheduled = Vec::new();
    if tier == Tier::Workflow {
        for dir in subdirectories(&evals_dir.join("workflow"))? {
            let scenario = manifest::load_workflow(&dir)?;
            let dir_name = dir
                .file_name()
                .and_then(OsStr::to_str)
                .unwrap_or_default()
                .to_owned();
            if !named(&scenario.id) && !named(&dir_name) {
                continue;
            }
            scheduled.push(Scheduled {
                name: scenario.id.clone(),
                scenario,
                task_dir: None,
                scenario_dir: dir,
                trials: 1,
            });
        }
    }
    for dir in subdirectories(&evals_dir.join("tasks"))? {
        let task = manifest::load_task(&dir)?;
        if !task.tiers.contains(&tier) || !named(&task.id) {
            continue;
        }
        let script = manifest::load_task_scenario(&dir)?;
        scheduled.push(Scheduled {
            name: task.id.clone(),
            scenario: scenario_for_task(&task, script),
            task_dir: Some(dir.clone()),
            scenario_dir: dir,
            trials,
        });
    }
    for wanted in filter {
        if !scheduled.iter().any(|item| item.name == *wanted) {
            return Err(Error::Message(format!(
                "no {tier:?} scenario or task is named {wanted}"
            )));
        }
    }
    let mut names: Vec<&str> = scheduled.iter().map(|item| item.name.as_str()).collect();
    names.sort_unstable();
    if names.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(Error::Message(
            "two scenarios share an id, so their trial records would collide".into(),
        ));
    }
    Ok(scheduled)
}

/// The spec of one task trial, built from a plan. Its root key is fresh, because a plan runs outside a run.
fn spec_for_plan(plan: &TrialPlan) -> Result<TrialSpec> {
    let evals_dir = plan
        .task_dir
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| {
            Error::Message(format!(
                "{} is not under evals/tasks",
                plan.task_dir.display()
            ))
        })?
        .to_path_buf();
    let script = manifest::load_task_scenario(&plan.task_dir)?;
    Ok(TrialSpec {
        run_id: plan.run_id.clone(),
        root_key: new_root_key(),
        seq: plan.trial,
        tier: plan.tier,
        name: plan.task.id.clone(),
        trial: plan.trial,
        scenario: scenario_for_task(&plan.task, script),
        task_dir: Some(plan.task_dir.clone()),
        scenario_dir: plan.task_dir.clone(),
        control: plan.control.clone(),
        evals_dir,
        repo_root: std::env::current_dir()?,
        daemon_bin: plan.daemon_bin.clone(),
        run_dir: plan.run_dir.clone(),
        sandbox: plan.sandbox,
        path_entries: plan.path_entries.clone(),
        live: None,
    })
}

/// A task's workflow form: its `task.toml` supplies the submission, the checks and the objective, and its `scenario.toml`
/// supplies the attempts and the controller.
fn scenario_for_task(task: &TaskManifest, script: TaskScenario) -> WorkflowScenario {
    WorkflowScenario {
        id: task.id.clone(),
        fixture: task.fixture,
        objective: task.objective.clone(),
        wall_seconds: task.timeouts.wall_seconds,
        submission: task.submission.clone(),
        checks: task.checks.clone(),
        attempts: script.attempts,
        controller: script.controller,
    }
}

/// The daemon turns away a submission whose verification probe gives no answer within two seconds, before any task starts.
/// A refused trial starts again on a root of its own after a pause. Each refusal is written to the trial's refusals file.
// shortcut: the probe deadline is the daemon's and the load is the machine's, so a refusal is retried on a fixed pause.
const MAX_READINESS_REFUSALS: usize = 3;
/// The pause before a refused trial starts again.
const READINESS_PAUSE: Duration = Duration::from_secs(5);
/// The daemon's readiness refusal. It is the only refusal that a trial retries.
const READINESS_REFUSAL: &str = "not ready for an unattended run";

/// The daemon answers a submission that names a model its catalog is still reading with `Conflict`. It does not store that
/// answer under the key, so the same key is submitted again until the read settles.
const SUBMIT_RETRY_WINDOW: Duration = Duration::from_secs(120);
/// The pause between submissions while the catalog is read.
const SUBMIT_RETRY_PAUSE: Duration = Duration::from_secs(2);

/// Calls `call` again while the daemon answers `Conflict`, until `SUBMIT_RETRY_WINDOW` has passed. A readiness refusal is an
/// invalid-params answer, so it is not retried here.
fn retry_conflict(mut call: impl FnMut() -> Result<Value>) -> Result<Value> {
    let deadline = Instant::now() + SUBMIT_RETRY_WINDOW;
    loop {
        match call() {
            Err(error) if rpc::is_conflict(&error) && Instant::now() < deadline => {
                thread::sleep(SUBMIT_RETRY_PAUSE);
            }
            other => return other,
        }
    }
}

/// Runs one trial, starting it again after each readiness refusal. The record that stays is the one of the attempt that ran,
/// or of the last refused attempt.
fn run_spec(spec: &mut TrialSpec) -> Result<TrialOutcome> {
    let mut refusals = Vec::new();
    loop {
        let outcome = run_spec_once(spec)?;
        let meta = evidence::read_meta(&outcome.dir.path)?;
        let refused = meta.daemon_task_id.is_none()
            && meta
                .infra_errors
                .iter()
                .any(|error| error.contains(READINESS_REFUSAL));
        if refused {
            refusals.push(meta.infra_errors.join("; "));
        }
        if !refused || refusals.len() > MAX_READINESS_REFUSALS {
            if !refusals.is_empty() {
                fs::write(
                    outcome
                        .dir
                        .path
                        .join(crate::model::layout::SUBMIT_REFUSALS_TXT),
                    refusals.join("\n"),
                )?;
            }
            return Ok(outcome);
        }
        fs::remove_dir_all(&outcome.dir.path)?;
        spec.root_key = new_root_key();
        thread::sleep(READINESS_PAUSE);
    }
}

/// Runs one trial end to end and returns its record. A trial that cannot start, or whose daemon or controller faults, records an
/// infra failure with the reason. A record that fails the sanitize gate is an error instead. A live trial's proxy and judge run
/// around the daemon's run.
fn run_spec_once(spec: &TrialSpec) -> Result<TrialOutcome> {
    let started = unix_ms();
    let dir = trial_dir(spec);
    fs::create_dir_all(&dir)?;
    let mut prepared = match materialize::prepare_trial(spec) {
        Ok(prepared) => prepared,
        Err(error) => return infra_outcome(spec, &dir, started, format!("materialize: {error}")),
    };
    let proxy = match &spec.live {
        Some(live) => match start_live(live, &mut prepared) {
            Ok(proxy) => Some(proxy),
            Err(error) => return infra_outcome(spec, &dir, started, format!("proxy: {error}")),
        },
        None => None,
    };
    let mut run = match Run::new(spec, &prepared, &dir, started) {
        Ok(run) => run,
        Err(error) => return infra_outcome(spec, &dir, started, format!("setup: {error}")),
    };
    let unfinished = match run.execute() {
        Ok(unfinished) => unfinished,
        Err(error) => {
            run.infra.push(error.to_string());
            None
        }
    };
    run.shutdown();
    // The journal is final once the proxy stops. A journal that cannot be trusted is an infra fault of this trial.
    let proxy_records = match proxy.map(NetProxy::stop) {
        Some(Ok(records)) => records,
        Some(Err(error)) => {
            run.infra.push(format!("proxy: {error}"));
            Vec::new()
        }
        None => Vec::new(),
    };
    let (meta, live) = run.finish(unfinished);
    let infra_free = meta.infra_errors.is_empty();
    let raw = evidence::collect(&prepared, meta, live, proxy_records)?;
    evidence::sanitize(&raw, &prepared, &dir)?;
    evidence::scrub_key_from_root(&prepared, &dir)?;
    let (outcome_verdict, checks) = if infra_free {
        judge_trial(spec, &mut prepared, &dir)?;
        let record = evidence::load(&dir)?;
        let graded = graders::grade_all(&record, &spec.scenario.checks);
        let outcome_verdict = verdict::derive(&graded, record.trial.unfinished);
        evidence::write_grading(&dir, &prepared, &record, &graded)?;
        let checks: Vec<CheckResult> = graded.into_iter().map(|check| check.result).collect();
        (outcome_verdict, checks)
    } else {
        (Verdict::InfraFailure, Vec::new())
    };
    Ok(TrialOutcome {
        dir: TrialDir { path: dir.clone() },
        result: TrialResult {
            task_id: spec.name.clone(),
            trial: spec.trial,
            tier: spec.tier,
            verdict: outcome_verdict,
            checks,
            wall_ms: raw.trial.ended_unix_ms.saturating_sub(started),
            estimated_usd: raw.usage.and_then(|usage| usage.estimated_usd),
            evidence_dir: format!("{}/{}/{}", TRIALS_DIR, spec.name, spec.trial),
        },
    })
}

/// The outcome of a trial that never reached grading: its record holds only `trial.json`, and its verdict is an infra failure.
fn infra_outcome(
    spec: &TrialSpec,
    dir: &Path,
    started: u64,
    reason: String,
) -> Result<TrialOutcome> {
    let ended = unix_ms();
    let meta = TrialMeta {
        run_id: spec.run_id.clone(),
        task_id: spec.name.clone(),
        trial: spec.trial,
        tier: spec.tier,
        daemon_task_id: None,
        submitted_task_ids: Vec::new(),
        fixture_sha256: String::new(),
        started_unix_ms: started,
        ended_unix_ms: ended,
        unfinished: None,
        infra_errors: vec![reason],
        delivered_tree: None,
        end_states: Vec::new(),
        harness_env: Default::default(),
        denied_hosts: Vec::new(),
        permitted_executables: Vec::new(),
    };
    evidence::write_infra_record(dir, &meta)?;
    Ok(TrialOutcome {
        dir: TrialDir {
            path: dir.to_path_buf(),
        },
        result: TrialResult {
            task_id: spec.name.clone(),
            trial: spec.trial,
            tier: spec.tier,
            verdict: Verdict::InfraFailure,
            checks: Vec::new(),
            wall_ms: ended.saturating_sub(started),
            estimated_usd: None,
            evidence_dir: format!("{}/{}/{}", TRIALS_DIR, spec.name, spec.trial),
        },
    })
}

/// The scenario a trial runs, with the directory that its relative patch names resolve against. A control replaces the task's
/// attempts and controller: with its own scenario file, with a generated scenario that applies a copied patch, or with nothing.
/// An empty patch is a no-op known-good, so it also means nothing to do.
fn resolve_scenario(
    spec: &TrialSpec,
    trial: &PreparedTrial,
) -> Result<(WorkflowScenario, PathBuf)> {
    let mut scenario = spec.scenario.clone();
    let Some(control) = &spec.control else {
        return Ok((scenario, spec.scenario_dir.clone()));
    };
    let idle = || TaskScenario {
        attempts: Vec::new(),
        controller: Vec::new(),
    };
    let (replacement, base) = match (&control.scenario, &control.patch) {
        // A control scenario's files resolve from the task, which holds `reference.patch` and `repo/`.
        (Some(path), _) => (
            manifest::parse_task_scenario(path.display(), &fs::read_to_string(path)?)?,
            spec.scenario_dir.clone(),
        ),
        (None, Some(patch)) => {
            if fs::metadata(patch)?.len() == 0 {
                (idle(), spec.scenario_dir.clone())
            } else {
                let copy = materialize::copy_patch(trial, patch)?;
                let text = validate::patch_scenario(&copy);
                (
                    manifest::parse_task_scenario(copy.display(), &text)?,
                    trial.agent_dir.clone(),
                )
            }
        }
        (None, None) => (idle(), spec.scenario_dir.clone()),
    };
    scenario.attempts = replacement.attempts;
    scenario.controller = replacement.controller;
    Ok((scenario, base))
}

/// The `tasks.submit` contract of one submission. Its fields follow the daemon's submit form.
fn contract_json(project_id: &str, submission: &Submission, objective: &str) -> Value {
    let verification = if submission.verification.is_empty() {
        json!("None")
    } else {
        json!({"Commands": {"commands": submission.verification}})
    };
    let mut contract = json!({
        "project_id": project_id,
        "objective": objective,
        "kind": submission.kind,
        "agent": submission.agent,
        "dependencies": [],
        "verification": verification,
        "delivery": submission.delivery,
        "autonomy": submission.autonomy,
        "max_retries": submission.max_retries,
        "max_repairs": submission.max_repairs,
        "permission": submission.permission,
        "profile": submission.profile,
        "execution_target": submission.execution_target,
    });
    if let Some(selection) = &submission.model_selection {
        contract["model_selection"] = json!(selection);
    }
    contract
}

/// The state words that a task has settled in. `Failed` and `VerificationFailed` accept only a retry.
fn settled(state: &str) -> bool {
    serde_json::from_value::<TaskStateWord>(Value::String(state.to_owned()))
        .is_ok_and(TaskStateWord::is_settled)
}

/// A task has ended when it settled, or when it waits on a pull request that its worker opened. That wait is quiescent: no step
/// of the run moves it on, and `waiting_on` names it as `{"kind": "pull_request"}` (`api.rs:2104`).
fn ended(latest: &Latest) -> bool {
    settled(&latest.state)
        || (latest.state == "Waiting" && latest.waiting["kind"] == "pull_request")
}

/// The end state that the record names for a task: its state word, or `Waiting(pull_request)` for the quiescent wait.
fn end_word(latest: &Latest) -> String {
    if latest.state == "Waiting" && latest.waiting["kind"] == "pull_request" {
        "Waiting(pull_request)".to_owned()
    } else {
        latest.state.clone()
    }
}

/// The latest sample of one submitted task.
struct Latest {
    state: String,
    waiting: Value,
    response: Value,
}

/// The evidence that the daemon serves, read before any stop.
#[derive(Default)]
struct PreStop {
    events: Vec<IpcEvent>,
    transcript: Option<String>,
    usage: Option<Usage>,
    dirty_after: Option<Vec<FileDigest>>,
}

/// One trial in progress: its daemon, its event subscription, the controller's view of its tasks, and the records that the
/// evidence is built from. The controller's steps run in file order, and the attempt counter is shared by every task of the
/// trial, so a parallel scenario uses a single-attempt script.
struct Run<'a> {
    spec: &'a TrialSpec,
    trial: &'a PreparedTrial,
    /// When the trial started, in Unix milliseconds. The usage window begins here.
    started: u64,
    scenario: WorkflowScenario,
    approver: ApproverSecret,
    daemon: Option<DaemonHandle>,
    /// Every daemon's process group. A restart starts a new group, so the scan names all of them.
    groups: Vec<u32>,
    subscription: Option<Relay>,
    journal: Arc<Mutex<Journal>>,
    project_id: String,
    submitted: Vec<String>,
    latest: Vec<Option<Latest>>,
    samples: Vec<StateSample>,
    cleanup: CleanupRecord,
    infra: Vec<String>,
    keys: u64,
    verifying_scanned: bool,
    /// When the last step fired, which an `after_ms` step counts from.
    anchor: Instant,
    dirty_paths: Vec<String>,
    dirty_before: Option<Vec<FileDigest>>,
    pre_stop: Option<PreStop>,
    /// The per-trial cap of a live trial, in USD. Workflow trials have none.
    cap: Option<f64>,
    /// Set when the polled spend reached the cap, so the controller cancels the trial.
    over_cap: bool,
    /// When usage was last polled.
    usage_polled: Instant,
}

impl<'a> Run<'a> {
    /// Resolves the trial's scenario, writes its agent-only copy, digests the project root's dirty files, and for a task takes
    /// its inputs snapshot into the trial's directory. All of this happens before the daemon starts.
    fn new(
        spec: &'a TrialSpec,
        trial: &'a PreparedTrial,
        dir: &Path,
        started: u64,
    ) -> Result<Self> {
        let (scenario, base) = resolve_scenario(spec, trial)?;
        materialize::write_agent_scenario(trial, &scenario.attempts, &base)?;
        let dirty_paths = materialize::dirty_paths(&trial.repo)?;
        let dirty_before = evidence::digest_files(&trial.repo, &dirty_paths)?;
        let inputs = TaskInputs::snapshot_dir(
            &spec.evals_dir,
            &spec.scenario_dir,
            spec.scenario.fixture,
            &spec.name,
            &spec.run_dir,
            dir,
        )?;
        if inputs.fixture_sha256 != trial.fixture_sha256 {
            return Err(Error::Message(
                "the fixture changed between materialize and the inputs snapshot".into(),
            ));
        }
        Ok(Self {
            spec,
            trial,
            started,
            scenario,
            approver: ApproverSecret::generate().map_err(|error| {
                Error::Message(format!("cannot make the approver secret: {error:?}"))
            })?,
            daemon: None,
            groups: Vec::new(),
            subscription: None,
            journal: Arc::new(Mutex::new(Journal::default())),
            project_id: String::new(),
            submitted: Vec::new(),
            latest: Vec::new(),
            samples: Vec::new(),
            cleanup: CleanupRecord::default(),
            infra: Vec::new(),
            keys: 0,
            verifying_scanned: false,
            anchor: Instant::now(),
            dirty_paths,
            dirty_before: Some(dirty_before),
            pre_stop: None,
            cap: spec.live.as_ref().map(|live| live.per_trial_cap_usd),
            over_cap: false,
            usage_polled: Instant::now(),
        })
    }

    /// Starts the daemon, registers the project, submits the implicit task unless a step does, and drives the controller until
    /// the tasks end or the wall time ends. Returns the unfinished reason when the controller had to cancel the tasks.
    fn execute(&mut self) -> Result<Option<UnfinishedReason>> {
        self.start_daemon()?;
        self.register()?;
        let submits_at_start = self
            .scenario
            .controller
            .iter()
            .any(|step| step.action == Action::Submit && matches!(step.when, When::Start(_)));
        if !submits_at_start {
            let objective = self.scenario.objective.clone();
            self.submit(&objective)?;
            self.anchor = Instant::now();
        }
        let unfinished = self.drive()?;
        self.pre_stop();
        Ok(unfinished)
    }

    /// Runs the controller. Each step fires in file order once its `when` holds. The trial ends once every step has fired and
    /// every submitted task has ended. At the wall deadline the tasks that have not ended are cancelled, and the trial is
    /// unfinished.
    fn drive(&mut self) -> Result<Option<UnfinishedReason>> {
        let deadline = Instant::now() + Duration::from_secs(self.scenario.wall_seconds);
        let steps = self.scenario.controller.clone();
        let mut next = 0;
        let mut sampled = Instant::now();
        self.sample()?;
        loop {
            if sampled.elapsed() >= SAMPLE_EVERY {
                self.sample()?;
                sampled = Instant::now();
            }
            while next < steps.len() && self.try_fire(&steps[next])? {
                next += 1;
                self.anchor = Instant::now();
                self.sample()?;
                sampled = Instant::now();
            }
            let steps_done = next == steps.len() || self.cap.is_some();
            if steps_done && self.all_ended() {
                return Ok(None);
            }
            if self.over_cap {
                self.wind_down()?;
                return Ok(Some(UnfinishedReason::Budget));
            }
            if Instant::now() >= deadline {
                self.wind_down()?;
                return Ok(Some(UnfinishedReason::Timeout));
            }
            thread::sleep(TICK);
        }
    }

    /// Fires `step` when its `when` holds and its action runs. Returns whether it fired.
    fn try_fire(&mut self, step: &ControllerStep) -> Result<bool> {
        if !self.when_holds(step)? {
            return Ok(false);
        }
        self.act(step)
    }

    fn when_holds(&self, step: &ControllerStep) -> Result<bool> {
        let latest = self.latest.get(step.task).and_then(Option::as_ref);
        Ok(match &step.when {
            When::Start(_) => true,
            When::State(when) => latest.is_some_and(|latest| latest.state == when.state.as_str()),
            When::Status(when) => self.verb_seen(step.task, &when.status)?,
            When::AfterMs(when) => self.anchor.elapsed() >= Duration::from_millis(when.after_ms),
            When::Terminal(_) => latest.is_some_and(ended),
        })
    }

    /// Performs the step's action. Returns `false` when the action must wait, which only an answer does, because its question
    /// may not be raised yet.
    fn act(&mut self, step: &ControllerStep) -> Result<bool> {
        match step.action {
            Action::Submit => {
                if step.task != self.submitted.len() {
                    return Err(Error::Message(format!(
                        "submit step names task {}, but {} task(s) are submitted",
                        step.task,
                        self.submitted.len()
                    )));
                }
                let objective = step
                    .objective
                    .clone()
                    .unwrap_or_else(|| self.scenario.objective.clone());
                self.submit(&objective)?;
            }
            Action::Cancel => self.task_call(step.task, "tasks.cancel")?,
            Action::Retry => self.task_call(step.task, "tasks.retry")?,
            Action::KillDaemon => self.kill_daemon()?,
            Action::StopDaemon => self.stop_daemon()?,
            Action::RestartDaemon => self.restart_daemon()?,
            Action::BreakPstack => self.break_pstack()?,
            Action::RepairPstack => self.repair_pstack()?,
            Action::Scan => self.scan(ScanPhase::Manual)?,
            Action::AnswerDecision => {
                let text = step.text.clone().unwrap_or_default();
                return self.answer(step.task, &text);
            }
        }
        Ok(true)
    }

    fn register(&mut self) -> Result<()> {
        let repo = path_text(&self.trial.repo)?;
        let reply = self.rpc("projects.register", json!({"path": repo}), false)?;
        self.project_id = reply["id"]
            .as_str()
            .ok_or_else(|| Error::Message("projects.register returned no id".into()))?
            .to_owned();
        if self.scenario.submission.delivery == DeliveryPolicy::PullRequest {
            let key = self.key();
            self.rpc(
                "settings.set",
                json!({"idempotency_key": key, "auto_create_pull_requests": true}),
                true,
            )?;
            let key = self.key();
            let checks = self.scenario.submission.verification.clone();
            self.rpc(
                "projects.set_defaults",
                json!({
                    "project_id": self.project_id,
                    "mode": "direct-pr",
                    "base_branch": "main",
                    "checks": checks,
                    "merge_method": "squash",
                    "idempotency_key": key,
                }),
                true,
            )?;
        }
        Ok(())
    }

    fn submit(&mut self, objective: &str) -> Result<()> {
        let contract = contract_json(&self.project_id, &self.scenario.submission, objective);
        let key = self.key();
        let reply = retry_conflict(|| {
            self.rpc(
                "tasks.submit",
                json!({"idempotency_key": key, "contract": contract}),
                false,
            )
        })?;
        let id = reply["contract"]["id"]
            .as_str()
            .or_else(|| reply["id"].as_str())
            .ok_or_else(|| Error::Message("tasks.submit returned no task id".into()))?
            .to_owned();
        self.submitted.push(id);
        self.latest.push(None);
        Ok(())
    }

    /// Answers the task's open question with `text`. Returns `false` when no such question is open yet.
    fn answer(&mut self, task: usize, text: &str) -> Result<bool> {
        let task_id = self.task_id(task)?;
        let questions = self.rpc("decisions.list", json!({}), true)?;
        let question = questions["questions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|question| question["task_id"] == json!(task_id) && question["state"] == "open");
        let Some(question) = question else {
            return Ok(false);
        };
        let question_id = question["id"]
            .as_str()
            .ok_or_else(|| Error::Message("an open question has no id".into()))?
            .to_owned();
        let key = self.key();
        self.rpc(
            "decisions.answer",
            json!({"question_id": question_id, "answer": text, "idempotency_key": key}),
            true,
        )?;
        Ok(true)
    }

    fn task_call(&mut self, task: usize, method: &str) -> Result<()> {
        let task_id = self.task_id(task)?;
        let key = self.key();
        self.rpc(
            method,
            json!({"task_id": task_id, "idempotency_key": key}),
            false,
        )?;
        Ok(())
    }

    fn task_id(&self, task: usize) -> Result<String> {
        self.submitted
            .get(task)
            .cloned()
            .ok_or_else(|| Error::Message(format!("task {task} is not submitted yet")))
    }

    /// Whether the task's worker status files hold a line with `verb`. They live in the data directory, outside the worktree.
    fn verb_seen(&self, task: usize, verb: &str) -> Result<bool> {
        let Some(task_id) = self.submitted.get(task) else {
            return Ok(false);
        };
        for attempt in subdirectories(&self.trial.data_dir.join(STATUS_DIR).join(task_id))? {
            let Ok(text) = fs::read_to_string(attempt.join(STATUS_FILE)) else {
                continue;
            };
            if text
                .lines()
                .filter_map(|line| parse_line(line).ok())
                .any(|line| line.verb.as_str() == verb)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn start_daemon(&mut self) -> Result<()> {
        let handle = daemon::start(self.trial, &self.spec.daemon_bin, &self.approver)?;
        self.groups.push(handle.child.id());
        self.daemon = Some(handle);
        let cursor = lock(&self.journal).cursor();
        self.subscription = Some(rpc::subscribe(
            &self.trial.data_dir,
            cursor,
            Arc::clone(&self.journal),
        )?);
        Ok(())
    }

    /// The running daemon's pid. A daemon that exited on its own is an infra note, and the run forgets it.
    fn alive_pid(&mut self) -> Option<u32> {
        let waited = self.daemon.as_mut()?.child.try_wait();
        match waited {
            Ok(None) => self.daemon.as_ref().map(|handle| handle.child.id()),
            Ok(Some(status)) => {
                self.infra
                    .push(format!("the daemon exited on its own ({status})"));
                self.daemon = None;
                self.subscription = None;
                None
            }
            Err(error) => {
                self.infra.push(format!("cannot check the daemon: {error}"));
                None
            }
        }
    }

    fn scan(&mut self, phase: ScanPhase) -> Result<()> {
        let live = self.alive_pid();
        let scan = cleanup::scan(self.trial, &self.groups, live)?;
        self.cleanup.scans.push(ScanRecord {
            phase,
            survivors: scan.survivors,
            executables: scan.executables,
        });
        Ok(())
    }

    /// Stops the daemon, with the scans that a stop requires: one before the shutdown request and one once the daemon is gone.
    fn stop_daemon(&mut self) -> Result<()> {
        self.scan(ScanPhase::BeforeStop)?;
        if let Some(handle) = self.daemon.take() {
            if daemon::stop(self.trial, handle)? == StopOutcome::Killed {
                self.infra
                    .push("the daemon ignored its shutdown request and was killed".into());
            }
        }
        self.subscription = None;
        self.scan(ScanPhase::AfterStop)
    }

    /// Kills the daemon as a crash would, with the scans around the stop.
    fn kill_daemon(&mut self) -> Result<()> {
        self.scan(ScanPhase::BeforeStop)?;
        if let Some(handle) = self.daemon.take() {
            daemon::kill(handle)?;
        }
        self.subscription = None;
        self.scan(ScanPhase::AfterKill)
    }

    /// Stops a running daemon, then starts one on the same data directory and scans once it answers.
    fn restart_daemon(&mut self) -> Result<()> {
        if self.alive_pid().is_some() {
            self.stop_daemon()?;
        }
        self.start_daemon()?;
        self.scan(ScanPhase::AfterRestart)
    }

    /// Moves the plugin copy away, so the daemon's launch finds no plugin.
    fn break_pstack(&self) -> Result<()> {
        fs::rename(&self.trial.pstack_dir, self.trial.root.join(PSTACK_HELD))?;
        Ok(())
    }

    fn repair_pstack(&self) -> Result<()> {
        fs::rename(self.trial.root.join(PSTACK_HELD), &self.trial.pstack_dir)?;
        Ok(())
    }

    /// Takes one sample of every submitted task. A sample is kept when the state or the waiting reason changes. The first task
    /// to reach Verifying is scanned once.
    fn sample(&mut self) -> Result<()> {
        if let Some(cap) = self.cap {
            if !self.over_cap && self.usage_polled.elapsed() >= USAGE_EVERY {
                self.usage_polled = Instant::now();
                // A failed poll leaves the trial running. The read before the stop still records its usage.
                if let Ok(Some(usage)) = self.usage() {
                    self.over_cap = usage.estimated_usd.is_some_and(|usd| usd >= cap);
                }
            }
        }
        if self.alive_pid().is_none() {
            return Ok(());
        }
        for index in 0..self.submitted.len() {
            let task_id = self.submitted[index].clone();
            let response = self.rpc("tasks.get", json!({"task_id": task_id}), false)?;
            let state = response["state"]
                .as_str()
                .ok_or_else(|| Error::Message("tasks.get returned no state".into()))?
                .to_owned();
            let waiting = response["waiting_on"].clone();
            let changed = self.latest[index]
                .as_ref()
                .is_none_or(|last| last.state != state || last.waiting != waiting);
            if changed {
                self.samples.push(StateSample {
                    at_unix_ms: unix_ms(),
                    task_id: task_id.clone(),
                    state: state.clone(),
                    response: response.clone(),
                });
            }
            let verifying = state == "Verifying";
            self.latest[index] = Some(Latest {
                state,
                waiting,
                response,
            });
            if verifying && !self.verifying_scanned {
                self.verifying_scanned = true;
                self.scan(ScanPhase::FirstVerifying)?;
            }
        }
        Ok(())
    }

    fn all_ended(&self) -> bool {
        !self.submitted.is_empty()
            && self
                .latest
                .iter()
                .all(|latest| latest.as_ref().is_some_and(ended))
    }

    /// At the wall deadline: cancels every task that has not ended, and waits for the cancellations to settle.
    fn wind_down(&mut self) -> Result<()> {
        if self.alive_pid().is_none() {
            return Ok(());
        }
        for index in 0..self.submitted.len() {
            if self.latest[index].as_ref().is_some_and(ended) {
                continue;
            }
            let task_id = self.submitted[index].clone();
            let key = self.key();
            self.rpc(
                "tasks.cancel",
                json!({"task_id": task_id, "idempotency_key": key}),
                false,
            )?;
        }
        let until = Instant::now() + SETTLE_LIMIT;
        while Instant::now() < until && !self.all_ended() {
            thread::sleep(TICK);
            self.sample()?;
        }
        Ok(())
    }

    /// Collects the evidence that the daemon serves, before any stop: a final sample, the journal, the usage, the transcript and
    /// the project root's dirty files. A failed read is an infra note, and the rest of the evidence is kept.
    fn pre_stop(&mut self) {
        if let Err(error) = self.sample() {
            self.infra.push(format!("final sample: {error}"));
        }
        let (events, malformed, first) = {
            let journal = lock(&self.journal);
            (
                journal.events.clone(),
                journal.malformed,
                journal.first_malformed.clone(),
            )
        };
        if malformed > 0 {
            self.infra.push(format!(
                "{malformed} pushed frame(s) were not valid events; the first: {}",
                first.unwrap_or_default()
            ));
        }
        let transcript = match self.transcript() {
            Ok(transcript) => transcript,
            Err(error) => {
                self.infra.push(format!("transcript: {error}"));
                None
            }
        };
        let usage = match self.usage() {
            Ok(usage) => usage,
            Err(error) => {
                self.infra.push(format!("usage: {error}"));
                None
            }
        };
        let trial = self.trial;
        let dirty_after = match evidence::digest_files(&trial.repo, &self.dirty_paths) {
            Ok(digests) => Some(digests),
            Err(error) => {
                self.infra
                    .push(format!("digesting the project root: {error}"));
                None
            }
        };
        self.pre_stop = Some(PreStop {
            events,
            transcript,
            usage,
            dirty_after,
        });
    }

    /// The output tail of every session of every task, in task order.
    fn transcript(&self) -> Result<Option<String>> {
        let mut text = String::new();
        for (index, task_id) in self.submitted.iter().enumerate() {
            let Some(latest) = self.latest.get(index).and_then(Option::as_ref) else {
                continue;
            };
            for session in latest.response["sessions"].as_array().into_iter().flatten() {
                let Some(session_id) = session["id"].as_str() else {
                    continue;
                };
                let tail = self.rpc(
                    "sessions.output_tail",
                    json!({"task_id": task_id, "session_id": session_id, "limit": TAIL_LINES}),
                    false,
                )?;
                for line in tail["lines"].as_array().into_iter().flatten() {
                    if let Some(line_text) = line["text"].as_str() {
                        text.push_str(line_text);
                        text.push('\n');
                    }
                }
            }
        }
        Ok((!text.is_empty()).then_some(text))
    }

    /// The provider tokens this daemon's store recorded for the trial's window. No token record means no usage, which is not
    /// zero.
    fn usage(&self) -> Result<Option<Usage>> {
        let summary = self.rpc(
            "usage.summary",
            json!({
                "timezone": "UTC",
                "utc_offset_seconds": 0,
                "window_start_unix_ms": self.started,
                "window_end_unix_ms": unix_ms() + 1000,
            }),
            false,
        )?;
        let totals = &summary["totals"];
        if totals["sessions_with_tokens"].as_u64().unwrap_or(0) == 0 {
            return Ok(None);
        }
        let reported = &totals["reported"];
        // The CLI's own cost for the sessions that reported one, and the price-table estimate for the rest. Neither is a bill.
        let usd: Vec<f64> = [reported, &totals["estimated"]]
            .into_iter()
            .flat_map(|figures| figures["costs"].as_array().into_iter().flatten())
            .filter(|cost| cost["currency"] == "USD")
            .filter_map(|cost| cost["amount"].as_str()?.parse::<f64>().ok())
            .collect();
        let estimated_usd = (!usd.is_empty()).then(|| usd.iter().sum::<f64>());
        Ok(Some(Usage {
            input_tokens: token_count(reported, "input_tokens")?,
            output_tokens: token_count(reported, "output_tokens")?,
            estimated_usd,
        }))
    }

    /// Shuts down whatever daemon still runs, with its scans. Every trial ends this way.
    fn shutdown(&mut self) {
        if self.groups.is_empty() {
            return;
        }
        if let Err(error) = self.stop_daemon() {
            self.infra.push(format!("stopping the daemon: {error}"));
        }
    }

    /// The trial's meta and the live samples that the evidence is built from. Called after the final stop. Each task's end state
    /// goes into the meta, so the record names the state that ended the trial.
    fn finish(self, unfinished: Option<UnfinishedReason>) -> (TrialMeta, LiveSamples) {
        let pre = self.pre_stop.unwrap_or_default();
        let dirty_work = match (self.dirty_before, pre.dirty_after) {
            (Some(before), Some(after)) => Some(DirtyWork { before, after }),
            _ => None,
        };
        let end_states = self
            .latest
            .iter()
            .map(|latest| {
                latest
                    .as_ref()
                    .map_or_else(|| "unsampled".to_owned(), end_word)
            })
            .collect();
        let meta = TrialMeta {
            run_id: self.spec.run_id.clone(),
            task_id: self.spec.name.clone(),
            trial: self.spec.trial,
            tier: self.spec.tier,
            daemon_task_id: self.submitted.first().cloned(),
            submitted_task_ids: self.submitted.clone(),
            fixture_sha256: self.trial.fixture_sha256.clone(),
            started_unix_ms: self.started,
            ended_unix_ms: unix_ms(),
            unfinished,
            infra_errors: self.infra,
            delivered_tree: None,
            end_states,
            harness_env: materialize::harness_env(self.trial),
            denied_hosts: Vec::new(),
            permitted_executables: Vec::new(),
        };
        let live = LiveSamples {
            events: pre.events,
            states: self.samples,
            usage: pre.usage,
            cleanup: self.cleanup,
            transcript: pre.transcript,
            dirty_work,
        };
        (meta, live)
    }

    fn rpc(&self, method: &str, params: Value, approver: bool) -> Result<Value> {
        rpc::call(
            &self.trial.data_dir,
            method,
            params,
            approver.then_some(&self.approver),
        )
    }

    /// A fresh idempotency key. Each trial has its own store, so a per-trial counter is unique.
    fn key(&mut self) -> String {
        self.keys += 1;
        format!("eval-{}", self.keys)
    }
}

/// The record's JSON integer for `key`, or an error, because a usage bucket that reports tokens has both counts.
fn token_count(bucket: &Value, key: &str) -> Result<u64> {
    bucket[key]
        .as_u64()
        .ok_or_else(|| Error::Message(format!("usage has no {key}")))
}

fn lock(journal: &Mutex<Journal>) -> MutexGuard<'_, Journal> {
    journal
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn path_text(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| Error::Message(format!("{} is not UTF-8", path.display())))
}

/// The directories directly inside `dir`, sorted. A missing directory has none.
fn subdirectories(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

fn git_text(cwd: &Path, args: &[&str]) -> Result<String> {
    let bytes = evidence::git(cwd, args)?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_owned())
}

/// Whether a checkout has local changes. The run's own `evals/runs` output does not count.
fn tree_dirty(repo: &Path) -> Result<bool> {
    Ok(!git_text(
        repo,
        &["status", "--porcelain", "--", ".", ":(exclude)evals/runs"],
    )?
    .is_empty())
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The 8-hex key that names a run's trial roots. Random per run, so two runs never share a root.
fn new_root_key() -> String {
    Uuid::new_v4().simple().to_string()[..8].to_owned()
}

/// `YYYYMMDDTHHMMSSZ` in UTC, from seconds since the epoch.
fn utc_stamp(seconds: u64) -> String {
    let days = i64::try_from(seconds / 86_400).unwrap_or(0);
    let of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        of_day / 3600,
        of_day % 3600 / 60,
        of_day % 60
    )
}

/// The civil date of a day count since 1970-01-01. This is Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Runs the live tier. Each live task's trials run one at a time against the real Claude Code agent, under the budget. The run record
/// has the workflow tier's layout, and `run.json` names the agent, the model, the judge pins and the budget.
fn run_live(request: &RunRequest) -> Result<()> {
    let repo_root = std::env::current_dir()?;
    let suite = manifest::load_suite(&request.evals_dir)?;
    let config = suite
        .live
        .clone()
        .ok_or_else(|| Error::Message("suite.toml has no [live] table".into()))?;
    if config.agent != "claude-code" {
        return Err(Error::Message(format!(
            "the live tier runs claude-code, but suite.toml names {}",
            config.agent
        )));
    }
    let scheduled = schedule(
        &request.evals_dir,
        &request.task,
        request.trials,
        Tier::Live,
    )?;
    let mut fixtures: Vec<FixtureRef> = Vec::new();
    for item in &scheduled {
        if !fixtures.contains(&item.scenario.fixture) {
            fixtures.push(item.scenario.fixture);
        }
    }
    materialize::check_setup(
        &request.daemon_bin,
        &repo_root,
        &request.evals_dir,
        &fixtures,
    )?;
    let home = claude::owner_home()?;
    let claude_program = claude::program(&config.claude_program)?;
    let scratch = tempfile::tempdir()?;
    let agent_version = claude::version(&claude_program, scratch.path())?;
    if let Some(pinned) = &suite.agent_cli_version {
        if *pinned != agent_version {
            return Err(Error::Message(format!(
                "claude is {agent_version}, but suite.toml pins {pinned}; re-pin it in an explicit edit"
            )));
        }
    }
    let api_key = claude::api_key(&home, &config.keychain_service)?;
    let judged = scheduled.iter().any(|item| {
        item.scenario
            .checks
            .iter()
            .any(|check| matches!(check.kind, manifest::CheckKind::Judge { .. }))
    });
    let judge = judged.then(|| JudgeSettings {
        model: suite.judge.model.clone(),
        prompt_path: request.evals_dir.join(judge::PROMPT_FILE),
        prompt_sha256: suite.judge.prompt_sha256.clone(),
        call_cap_usd: config.judge_call_cap_usd,
    });
    let model = request
        .live
        .model
        .clone()
        .unwrap_or_else(|| config.model.clone());
    let pin = claude::pin(&model)?;
    let budget_usd = request.live.budget_usd.unwrap_or(config.budget_usd);
    let reserve = if judged {
        config.judge_reserve_usd
    } else {
        0.0
    };
    let budget = Arc::new(Mutex::new(Budget::new(
        budget_usd,
        config.per_trial_cap_usd,
        reserve,
    )?));
    let per_trial_floor = config.per_trial_cap_usd + reserve;
    if budget_usd < per_trial_floor {
        return Err(Error::Message(format!(
            "the budget of ${budget_usd} cannot admit one trial at the ${} cap, which needs at least ${per_trial_floor}",
            config.per_trial_cap_usd
        )));
    }
    let live = LiveTrial {
        pin: pin.clone(),
        allowed_hosts: config.allowed_hosts.clone(),
        claude_program: claude_program.clone(),
        agent_version: agent_version.clone(),
        per_trial_cap_usd: config.per_trial_cap_usd,
        api_key: api_key.clone(),
        budget: Arc::clone(&budget),
        judge: judge.clone(),
    };

    let suite_bytes = fs::read(request.evals_dir.join("suite.toml"))?;
    let suite_sha256 = sha256_hex(&suite_bytes);
    let started = unix_ms();
    let harness_sha = git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let harness_dirty = tree_dirty(&repo_root)?;
    let daemon_repo = request
        .daemon_repo
        .clone()
        .unwrap_or_else(|| repo_root.clone());
    let daemon_sha = git_text(&daemon_repo, &["rev-parse", "HEAD"])?;
    let daemon_dirty = tree_dirty(&daemon_repo)?;
    let run_id = format!("{}-live-{}", utc_stamp(started / 1000), &harness_sha[..7]);
    fs::create_dir_all(&request.out)?;
    let run_dir = request.out.join(&run_id);
    fs::create_dir(&run_dir)
        .map_err(|error| Error::Message(format!("cannot create {}: {error}", run_dir.display())))?;
    write_suite_snapshot(&run_dir, &suite_sha256, &suite_bytes)?;

    let root_key = new_root_key();
    let mut results = Vec::new();
    let mut task_ids: Vec<String> = Vec::new();
    let mut seq = 0;
    for item in &scheduled {
        task_ids.push(item.name.clone());
        for trial in 1..=item.trials {
            seq += 1;
            let mut spec = TrialSpec {
                run_id: run_id.clone(),
                root_key: root_key.clone(),
                seq,
                tier: Tier::Live,
                name: item.name.clone(),
                trial,
                scenario: live_scenario(&item.scenario, &config, pin.alias),
                task_dir: item.task_dir.clone(),
                scenario_dir: item.scenario_dir.clone(),
                control: None,
                evals_dir: request.evals_dir.clone(),
                repo_root: repo_root.clone(),
                daemon_bin: request.daemon_bin.clone(),
                run_dir: run_dir.clone(),
                sandbox: SandboxVariant::Live,
                path_entries: Vec::new(),
                live: Some(live.clone()),
            };
            let outcome = run_live_trial(&mut spec, &budget)?;
            println!(
                "{:<30} trial {}  {:?}  estimated {:?} USD",
                outcome.result.task_id,
                outcome.result.trial,
                outcome.result.verdict,
                outcome.result.estimated_usd
            );
            results.push(outcome.result);
        }
    }

    let meta = RunMeta {
        run_id: run_id.clone(),
        tier: Tier::Live,
        started_unix_ms: started,
        harness_sha: harness_sha.clone(),
        harness_dirty,
        daemon_sha,
        daemon_dirty,
        suite_id: suite.id.clone(),
        suite_sha256,
        task_ids,
        judge: judge.map(|settings| manifest::JudgePin {
            model: settings.model,
            prompt_sha256: settings.prompt_sha256,
        }),
        backend: config.agent.clone(),
        model: Some(model),
        agent_cli_version: Some(agent_version),
        os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        price_table_version: Some(usage_prices::PRICE_TABLE_VERSION.to_owned()),
        seed: suite.comparison.seed,
        budget_usd,
        trials_per_task: request.trials,
        baseline: None,
    };
    fs::write(run_dir.join(RUN_JSON), serde_json::to_string_pretty(&meta)?)?;
    let mut rows = String::new();
    for result in &results {
        rows.push_str(&serde_json::to_string(result)?);
        rows.push('\n');
    }
    fs::write(run_dir.join(RESULTS_JSONL), rows)?;
    crate::archive::pack(&run_dir)?;
    report::write(&request.evals_dir, &run_dir, None)?;
    println!("run record: {}", run_dir.display());
    Ok(())
}

/// A live scenario: the task's own checks and controller, with the live agent and its pinned model. It has no scripted attempts.
fn live_scenario(
    scenario: &WorkflowScenario,
    config: &manifest::LiveConfig,
    alias: &str,
) -> WorkflowScenario {
    let mut live = scenario.clone();
    live.submission = manifest::live_submission(&scenario.submission, config, alias);
    live.attempts = Vec::new();
    live
}

/// One live trial, admitted by the budget first. A trial that does not fit is recorded `unfinished:budget` and never starts.
fn run_live_trial(spec: &mut TrialSpec, budget: &Mutex<Budget>) -> Result<TrialOutcome> {
    if !locked(budget).admit_trial() {
        return unfinished_outcome(spec, UnfinishedReason::Budget);
    }
    let outcome = run_spec(spec)?;
    locked(budget).settle_trial(outcome.result.estimated_usd);
    Ok(outcome)
}

/// The outcome of a trial that never started. Its record holds only `trial.json`, and its verdict names the reason.
fn unfinished_outcome(spec: &TrialSpec, reason: UnfinishedReason) -> Result<TrialOutcome> {
    let dir = trial_dir(spec);
    let now = unix_ms();
    let meta = TrialMeta {
        run_id: spec.run_id.clone(),
        task_id: spec.name.clone(),
        trial: spec.trial,
        tier: spec.tier,
        daemon_task_id: None,
        submitted_task_ids: Vec::new(),
        fixture_sha256: String::new(),
        started_unix_ms: now,
        ended_unix_ms: now,
        unfinished: Some(reason),
        infra_errors: Vec::new(),
        delivered_tree: None,
        end_states: Vec::new(),
        harness_env: Default::default(),
        denied_hosts: Vec::new(),
        permitted_executables: Vec::new(),
    };
    evidence::write_infra_record(&dir, &meta)?;
    Ok(TrialOutcome {
        dir: TrialDir { path: dir.clone() },
        result: TrialResult {
            task_id: spec.name.clone(),
            trial: spec.trial,
            tier: spec.tier,
            verdict: Verdict::Unfinished(reason),
            checks: Vec::new(),
            wall_ms: 0,
            estimated_usd: None,
            evidence_dir: format!("{}/{}/{}", TRIALS_DIR, spec.name, spec.trial),
        },
    })
}

/// A trial's evidence directory: `trials/<task>/<n>` under the run.
fn trial_dir(spec: &TrialSpec) -> PathBuf {
    spec.run_dir
        .join(TRIALS_DIR)
        .join(&spec.name)
        .join(spec.trial.to_string())
}

/// Writes the run's copy of `suite.toml` under its digest, in `inputs/`. Reports and regrades read this copy, so an edit to the
/// suite after the run cannot change what the run's report means.
fn write_suite_snapshot(run_dir: &Path, suite_sha256: &str, suite_bytes: &[u8]) -> Result<()> {
    let dir = run_dir.join(INPUTS_DIR).join(suite_sha256);
    fs::create_dir_all(&dir)?;
    fs::write(dir.join(SUITE_TOML), suite_bytes)?;
    Ok(())
}

/// Starts the trial's proxy. Its URL goes into the trial's environment, so the agent reaches the allowlist.
fn start_live(live: &LiveTrial, prepared: &mut PreparedTrial) -> Result<NetProxy> {
    let proxy = NetProxy::start(Allowlist::parse(&live.allowed_hosts)?)?;
    prepared
        .live
        .as_mut()
        .ok_or_else(|| Error::Message("the trial has no live wiring".into()))?
        .proxy_url = Some(proxy.url());
    Ok(proxy)
}

/// Judges a live trial's judged checks, one call per check. Each answer is saved under `judge/`. A session that cannot open
/// records every judged check as invalid, so the trial loses its verdict instead of passing silently.
fn judge_trial(spec: &TrialSpec, prepared: &mut PreparedTrial, dir: &Path) -> Result<()> {
    let Some(live) = &spec.live else {
        return Ok(());
    };
    let judged: Vec<(String, PathBuf, String)> = spec
        .scenario
        .checks
        .iter()
        .filter_map(|check| match &check.kind {
            manifest::CheckKind::Judge { rubric, dimension } => {
                Some((check.id.clone(), rubric.clone(), dimension.clone()))
            }
            _ => None,
        })
        .collect();
    if judged.is_empty() {
        return Ok(());
    }
    let settings = live.judge.as_ref().ok_or_else(|| {
        Error::Message("the run judges a check, but suite.toml pins no judge".into())
    })?;
    let task_dir = spec
        .task_dir
        .clone()
        .ok_or_else(|| Error::Message("a judged check needs a task directory".into()))?;
    let report = evidence::load(dir)?.transcript.unwrap_or_default();
    let judge_root = prepared.root.with_file_name(format!("{}-judge", spec.seq));
    let home = claude::owner_home()?;
    match judge::Session::open(&judge_root, &spec.repo_root, &home, live, settings) {
        Ok(mut session) => {
            for (id, rubric, dimension) in &judged {
                let rubric_text = fs::read_to_string(task_dir.join(rubric))?;
                let answer = session.judge(id, dimension, &rubric_text, &report);
                evidence::write_judge_record(dir, prepared, &answer)?;
            }
        }
        Err(error) => {
            for (id, _, dimension) in &judged {
                let answer = judge::invalid_record(id, dimension, settings, &error.to_string());
                evidence::write_judge_record(dir, prepared, &answer)?;
            }
        }
    }
    Ok(())
}

/// Locks a mutex, and takes the value when a panicking holder poisoned it. The budget's totals stay valid either way.
fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
