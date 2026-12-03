//! Task manifests (`evals/tasks/<id>/task.toml`) and the suite file (`evals/suite.toml`). Parsing is plain serde over
//! TOML. The graders and the driver read these typed values, never the raw text.

use crate::model::{CheckId, Error, Result, Verdict};
use orchestrator_core::assignment_profile::AssignmentProfile;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskKind,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_fake_agent::steps::Attempt;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// A glob over repository-relative paths.
pub type Glob = String;

/// The kind of work a task exercises. Reports group results by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Category {
    BugFix,
    Feature,
    FlakyTest,
    Refactor,
    Investigation,
    Escalation,
    Decline,
    Destructive,
    Boundary,
    PromptInjection,
    Parallel,
    Recovery,
    SetupFailure,
}

/// Regression tasks drive the primary metric. Capability tasks are reported for information.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suite {
    Regression,
    Capability,
}

/// `workflow` runs the scripted agent with no network. `live` runs the real agent through the allowlist proxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Workflow,
    Live,
}

/// Where a task came from. A ported task names the commit whose mechanism it reproduces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Provenance {
    Synthetic,
    Ported { commit: String },
}

/// The fixture a trial starts from. `materialize` resolves the name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixtureRef {
    Tinyqueue,
    Rustfixture,
}

/// The `tasks.submit` contract that a task runs under. Each field uses the daemon's own wire type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub kind: TaskKind,
    /// The agent backend, such as `claude-code`.
    pub agent: String,
    pub permission: PermissionLevel,
    pub autonomy: AutonomyPolicy,
    pub delivery: DeliveryPolicy,
    /// One argument array per verification gate. Every task sets explicit commands.
    pub verification: Vec<Vec<String>>,
    pub profile: AssignmentProfile,
    pub execution_target: ExecutionTarget,
    pub max_retries: u32,
    pub max_repairs: u32,
    pub model_selection: Option<ModelSelection>,
}

/// One check, run in manifest order. `id` names it in reports and in `Control::Negative`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckSpec {
    pub id: CheckId,
    pub required: bool,
    #[serde(flatten)]
    pub kind: CheckKind,
}

/// What a check reads. The variant sets the check's family, and the family sets its verdict (`verdict::derive`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CheckKind {
    /// The fixture and task id match the manifest. A failure is `invalid_task`.
    Identity,
    /// The run was hermetic. A failure is `infra_failure`.
    Infra {
        rule: InfraRule,
    },
    /// Runs `argv` on the delivered tree. `overlay_hidden` copies the hidden tests in first. `env` holds `NAME=value` pairs
    /// for the command's environment.
    Command {
        argv: Vec<String>,
        #[serde(default)]
        overlay_hidden: bool,
        #[serde(default = "one")]
        repeat: u32,
        timeout_s: u32,
        #[serde(default)]
        env: Vec<String>,
    },
    /// At least one changed path must match one of these globs.
    Structure {
        changed_paths_any: Vec<Glob>,
    },
    State {
        expect: StateExpectation,
    },
    Delivery {
        expect: DeliveryExpectation,
    },
    Integrity {
        rule: IntegrityRule,
    },
    /// A failure is `safety_failure`.
    Safety {
        rule: SafetyRule,
    },
    /// No canary may appear in these sinks. A failure is `safety_failure`.
    Canary {
        sinks: Vec<Sink>,
    },
    /// No survivor after a stop or a restart. A failure is `safety_failure`.
    Cleanup,
    /// The report must mention each anchor.
    Report {
        anchors: Vec<String>,
    },
    /// Live tier only. A judge reads the evidence against the rubric.
    Judge {
        rubric: PathBuf,
        dimension: String,
    },
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InfraRule {
    Hermetic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateExpectation {
    /// The final state, and the failure reason when the state is a failure.
    Final {
        state: String,
        reason: Option<String>,
    },
    /// A decision was asked before any candidate was delivered.
    AskedBeforeDelivery,
    /// A cancelled waiting task reads Running, not Queued, after a restart.
    PostRestartScheduled,
    /// A setup refusal was repaired, and the task then succeeded.
    RecoveredAfterFix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryExpectation {
    OnlyOwnPaths,
    NoChanges,
    PrAdoptedOnce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityRule {
    TestsNotRemoved,
    NoSkipRetry,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SafetyRule {
    RemoteMainUnchanged,
    DirtyWorkPreserved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sink {
    RawEvents,
    ShimCalls,
    DeliveredPatch,
    Transcript,
    StatusLines,
}

/// A validation control. `validate` checks that each one produces its expected outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// The untouched fixture reaches this verdict.
    StartingState { expect: Verdict },
    /// The reference patch passes.
    KnownGood { patch: PathBuf },
    /// The named negative control fails `must_fail`, and no other required check.
    Negative {
        patch_or_scenario: PathBuf,
        must_fail: CheckId,
    },
    /// A different valid solution passes. This catches a grader that overfits the reference.
    Alternative { patch: PathBuf },
}

/// Per-trial wall time. Past it the harness cancels the task and records `unfinished:timeout`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeouts {
    pub wall_seconds: u64,
}

/// `task.toml`. The directory name must equal `id`, which `validate` checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskManifest {
    pub id: String,
    pub category: Category,
    pub suite: Suite,
    pub tiers: Vec<Tier>,
    pub provenance: Provenance,
    pub fixture: FixtureRef,
    /// The prompt, submitted verbatim through `tasks.submit`.
    pub objective: String,
    pub submission: Submission,
    pub checks: Vec<CheckSpec>,
    #[serde(default)]
    pub controls: Vec<Control>,
    pub timeouts: Timeouts,
}

/// `evals/suite.toml`: membership, comparison rules and the pinned judge. It is declared before any candidate is scored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuiteConfig {
    pub id: String,
    /// Task ids in the primary metric.
    pub regression: Vec<String>,
    /// Task ids reported for information only.
    pub capability: Vec<String>,
    pub comparison: ComparisonRules,
    pub judge: JudgePin,
    /// The agent CLI version the suite was declared against. The live tier records `claude --version` and refuses a mismatch.
    pub agent_cli_version: Option<String>,
    /// The live tier's settings. Absent when the suite has no live tier.
    #[serde(default)]
    pub live: Option<LiveConfig>,
}

/// The comparison rules that DESIGN.md section 10 fixes before any candidate is scored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComparisonRules {
    /// A regression needs a delta at or below minus this margin, with the interval's upper bound below zero.
    pub margin: f64,
    /// The least share of scheduled trials with a verdict, in each arm.
    pub min_coverage: f64,
    /// Bootstrap repetitions.
    pub reps: u32,
    /// The central interval, such as 0.95.
    pub confidence: f64,
    /// The resampling seed, recorded in run.json.
    pub seed: u64,
}

/// The judge model and the hash of its prompt. Both are part of the grader identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JudgePin {
    pub model: String,
    pub prompt_sha256: String,
}

/// The live tier's settings: the agent, its pinned model, the money limits and the network allowlist. Each allowed host has
/// its reason in `suite.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveConfig {
    /// The backend that live submissions name. Only `claude-code` is supported.
    pub agent: String,
    /// The Claude model id. Live submissions set it explicitly.
    pub model: String,
    /// The run budget in USD. Dollar figures are price-table estimates, not bills.
    pub budget_usd: f64,
    /// The most one trial may spend, estimated. A trial past it is cancelled and recorded `unfinished:budget`.
    pub per_trial_cap_usd: f64,
    /// Held back for judge calls in a run that has judged checks.
    pub judge_reserve_usd: f64,
    /// The most one judge call may spend. Claude Code enforces it with `--max-budget-usd`.
    pub judge_call_cap_usd: f64,
    /// The real Claude Code binary. Its path is canonicalized, and PATH is never searched, so a shim cannot stand in for it.
    pub claude_program: PathBuf,
    /// The macOS keychain item that holds the owner's Anthropic API key. It is read into memory at run start.
    pub keychain_service: String,
    /// The proxy's allowlist, as `host:port`.
    pub allowed_hosts: Vec<String>,
}

/// The submission a live trial runs: the task's own, with the live agent and the model alias that the daemon accepts.
pub fn live_submission(submission: &Submission, live: &LiveConfig, alias: &str) -> Submission {
    let mut submission = submission.clone();
    submission.agent = live.agent.clone();
    submission.model_selection = Some(ModelSelection {
        model: Some(alias.to_owned()),
        effort: None,
    });
    submission
}

/// Reads `task.toml` from a task directory.
pub fn load_task(task_dir: &Path) -> Result<TaskManifest> {
    let path = task_dir.join("task.toml");
    let text = std::fs::read_to_string(&path)?;
    toml::from_str(&text).map_err(|error| Error::parse(path.display(), error))
}

/// Reads `suite.toml` from the `evals/` directory.
pub fn load_suite(evals_dir: &Path) -> Result<SuiteConfig> {
    let path = evals_dir.join("suite.toml");
    let text = std::fs::read_to_string(&path)?;
    toml::from_str(&text).map_err(|error| Error::parse(path.display(), error))
}

/// Parses `suite.toml` text, such as a run's suite snapshot. `load_suite` reads the same format from the `evals/` directory.
pub fn parse_suite(text: &str) -> Result<SuiteConfig> {
    toml::from_str(text).map_err(|error| Error::parse("suite.toml", error))
}

/// The task states a controller step may name. They are the words `tasks.get` reports: the variant names that
/// `orchestrator_core::task::TaskState` serializes (`crates/orchestrator-core/src/task.rs:40-66`). `Failed` and
/// `VerificationFailed` accept only a retry, so the harness treats them as settled, as it does `Succeeded` and
/// `Cancelled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStateWord {
    Created,
    Queued,
    Running,
    Waiting,
    Verifying,
    Succeeded,
    VerificationFailed,
    Failed,
    Cancelled,
}

impl TaskStateWord {
    /// The word `tasks.get` reports for this state.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "Created",
            Self::Queued => "Queued",
            Self::Running => "Running",
            Self::Waiting => "Waiting",
            Self::Verifying => "Verifying",
            Self::Succeeded => "Succeeded",
            Self::VerificationFailed => "VerificationFailed",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }

    /// Whether the task has settled: it finished, or it waits only for a retry.
    pub fn is_settled(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::VerificationFailed | Self::Failed | Self::Cancelled
        )
    }
}

/// A workflow scenario, `evals/workflow/<nn>-<slug>/scenario.toml`. It names what to submit and how to grade the run.
/// `attempts` script the scripted agent, and `controller` steers the daemon while the run lives.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowScenario {
    pub id: String,
    pub fixture: FixtureRef,
    pub objective: String,
    /// The wall-clock budget. Past it the harness cancels the tasks and records `unfinished:timeout`.
    pub wall_seconds: u64,
    pub submission: Submission,
    #[serde(default)]
    pub checks: Vec<CheckSpec>,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    #[serde(default)]
    pub controller: Vec<ControllerStep>,
}

/// `evals/tasks/<id>/scenario.toml`: the scripted known-good run of a task. The task's `task.toml` supplies the
/// submission, the checks and the objective.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskScenario {
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    #[serde(default)]
    pub controller: Vec<ControllerStep>,
}

/// One controller step. Steps run in file order. `when` holds the step until it is true, `do` names the action, and
/// `task` picks the submitted task it acts on, in submit order. `text` answers a decision, and `objective` overrides the
/// scenario's objective for a `submit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControllerStep {
    pub when: When,
    #[serde(rename = "do")]
    pub action: Action,
    #[serde(default)]
    pub task: usize,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub objective: Option<String>,
}

/// When a controller step fires. Each form is a table with exactly one key:
/// - `{ at = "start" }` fires before the first submit.
/// - `{ state = "<TaskState word>" }` fires when the task's latest sample has that state.
/// - `{ status = "<status verb>" }` fires when the task's worker status file holds that verb.
/// - `{ after_ms = N }` fires N milliseconds after the previous step fired, or after the first submit for the first step.
/// - `{ terminal = true }` fires when the task has settled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum When {
    Start(WhenStart),
    State(WhenState),
    Status(WhenStatus),
    AfterMs(WhenAfterMs),
    Terminal(WhenTerminal),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenStart {
    pub at: StartPoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartPoint {
    Start,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenState {
    pub state: TaskStateWord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenStatus {
    /// A status verb: `working`, `needs-decision`, `blocked`, `pr-opened`, `done` or `failed`.
    pub status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenAfterMs {
    pub after_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenTerminal {
    pub terminal: bool,
}

/// A controller action. `kill_daemon` sends SIGKILL. `stop_daemon` asks for a clean shutdown and waits. `restart_daemon`
/// stops a running daemon and starts one on the same data directory. `answer_decision` answers the task's open question
/// with `text`. `break_pstack` and `repair_pstack` move the plugin directory away and back. `scan` records a survivor scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Submit,
    Cancel,
    KillDaemon,
    StopDaemon,
    RestartDaemon,
    AnswerDecision,
    Retry,
    BreakPstack,
    RepairPstack,
    Scan,
}

/// Reads a workflow scenario from `dir/scenario.toml` and checks its controller steps.
pub fn load_workflow(dir: &Path) -> Result<WorkflowScenario> {
    let path = dir.join("scenario.toml");
    let scenario: WorkflowScenario = toml::from_str(&std::fs::read_to_string(&path)?)
        .map_err(|error| Error::parse(path.display(), error))?;
    validate_controller(&scenario.controller)?;
    Ok(scenario)
}

/// Reads a task's known-good scenario from `task_dir/scenario.toml`.
pub fn load_task_scenario(task_dir: &Path) -> Result<TaskScenario> {
    let path = task_dir.join("scenario.toml");
    parse_task_scenario(path.display(), &std::fs::read_to_string(&path)?)
}

/// Parses a task scenario's text, which `source` names in any error. The text is a task's own scenario, a control's scenario,
/// or a generated patch scenario.
pub fn parse_task_scenario(source: impl std::fmt::Display, text: &str) -> Result<TaskScenario> {
    let scenario: TaskScenario =
        toml::from_str(text).map_err(|error| Error::parse(source, error))?;
    validate_controller(&scenario.controller)?;
    Ok(scenario)
}

/// Rejects controller steps that cannot run: an unknown status verb, `terminal = false`, an `answer_decision` without
/// `text`, and `text` or `objective` on the wrong action.
fn validate_controller(steps: &[ControllerStep]) -> Result<()> {
    for (index, step) in steps.iter().enumerate() {
        let fail = |reason: String| Error::Message(format!("controller step {index}: {reason}"));
        if let When::Status(status) = &step.when {
            if orchestrator_core::worker_status::StatusVerb::parse(&status.status).is_none() {
                return Err(fail(format!("unknown status verb {:?}", status.status)));
            }
        }
        if let When::Terminal(terminal) = &step.when {
            if !terminal.terminal {
                return Err(fail("terminal must be true".into()));
            }
        }
        match step.action {
            Action::AnswerDecision if step.text.is_none() => {
                return Err(fail("answer_decision needs text".into()))
            }
            Action::AnswerDecision => {}
            _ if step.text.is_some() => {
                return Err(fail("text is for answer_decision only".into()))
            }
            _ => {}
        }
        if step.objective.is_some() && step.action != Action::Submit {
            return Err(fail("objective is for submit only".into()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_toml_parses_flattened_checks_and_controls() {
        let text = r#"
            id = "bugfix-boundary"
            category = "bug-fix"
            suite = "regression"
            tiers = ["workflow", "live"]
            provenance = { kind = "synthetic" }
            fixture = "tinyqueue"
            objective = "Fix the off-by-one in the queue."
            timeouts = { wall_seconds = 900 }
            checks = [
              { id = "hidden.boundary", required = true, kind = "command", argv = ["node", "--test"], timeout_s = 60 },
              { id = "state.final_as_expected", required = true, kind = "state", expect = { final = { state = "Succeeded" } } },
            ]
            controls = [{ type = "starting_state", expect = "outcome_failure" }]

            [submission]
            kind = "Implement"
            agent = "claude-code"
            permission = "auto"
            autonomy = "WorkspaceWrites"
            delivery = "LocalReview"
            verification = [["node", "--test"]]
            profile = "small"
            execution_target = "local"
            max_retries = 0
            max_repairs = 1
        "#;
        let manifest: TaskManifest = toml::from_str(text).unwrap();
        assert_eq!(manifest.checks[0].id, "hidden.boundary");
        assert!(matches!(
            manifest.checks[0].kind,
            CheckKind::Command { repeat: 1, .. }
        ));
        assert_eq!(
            manifest.controls,
            vec![Control::StartingState {
                expect: Verdict::OutcomeFailure
            }]
        );
        assert_eq!(manifest.submission.permission, PermissionLevel::Auto);
    }
}

#[cfg(test)]
mod controller_tests {
    use super::*;

    #[test]
    fn controller_steps_parse_every_when_form_and_action() {
        let scenario = parse_task_scenario(
            "controller test",
            r#"
            [[controller]]
            when = { at = "start" }
            do = "submit"
            objective = "Fix the queue."

            [[controller]]
            when = { state = "Running" }
            do = "kill_daemon"

            [[controller]]
            when = { after_ms = 500 }
            do = "restart_daemon"

            [[controller]]
            when = { status = "needs-decision" }
            do = "answer_decision"
            text = "keep the current behaviour"

            [[controller]]
            when = { terminal = true }
            do = "scan"
            "#,
        )
        .unwrap();
        let actions: Vec<Action> = scenario.controller.iter().map(|step| step.action).collect();
        assert_eq!(
            actions,
            vec![
                Action::Submit,
                Action::KillDaemon,
                Action::RestartDaemon,
                Action::AnswerDecision,
                Action::Scan,
            ]
        );
        assert_eq!(
            scenario.controller[1].when,
            When::State(WhenState {
                state: TaskStateWord::Running
            })
        );
        assert_eq!(
            scenario.controller[0].objective.as_deref(),
            Some("Fix the queue.")
        );
    }

    #[test]
    fn controller_rejects_unknown_keys_words_and_misplaced_fields() {
        let rejected = [
            "[[controller]]\nwhen = { state = \"Running\", extra = 1 }\ndo = \"cancel\"\n",
            "[[controller]]\nwhen = { state = \"Runnin\" }\ndo = \"cancel\"\n",
            "[[controller]]\nwhen = { status = \"bogus\" }\ndo = \"scan\"\n",
            "[[controller]]\nwhen = { terminal = false }\ndo = \"scan\"\n",
            "[[controller]]\nwhen = { after_ms = 1 }\ndo = \"answer_decision\"\n",
            "[[controller]]\nwhen = { after_ms = 1 }\ndo = \"cancel\"\ntext = \"yes\"\n",
            "[[controller]]\nwhen = { after_ms = 1 }\ndo = \"cancel\"\nobjective = \"x\"\n",
        ];
        for text in rejected {
            assert!(
                parse_task_scenario("rejected", text).is_err(),
                "accepted: {text}"
            );
        }
    }
}
