//! Task manifests (`evals/tasks/<id>/task.toml`) and the suite file (`evals/suite.toml`). Parsing is plain serde over
//! TOML. The graders and the driver read these typed values, never the raw text.

use crate::model::{CheckId, Result, Verdict};
use orchestrator_core::assignment_profile::AssignmentProfile;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, ModelSelection, TaskKind,
};
use orchestrator_core::permission::PermissionLevel;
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
    /// The agent backend, such as `claude-code` or `omp`.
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
    /// Runs `argv` on the delivered tree. `overlay_hidden` copies the hidden tests in first.
    Command {
        argv: Vec<String>,
        #[serde(default)]
        overlay_hidden: bool,
        #[serde(default = "one")]
        repeat: u32,
        timeout_s: u32,
    },
    /// Every changed path must match one of these globs.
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
    /// The Claude Code version the suite was declared against.
    pub agent_cli_version: Option<String>,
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

/// Reads `task.toml` from a task directory.
pub fn load_task(task_dir: &Path) -> Result<TaskManifest> {
    let text = std::fs::read_to_string(task_dir.join("task.toml"))?;
    Ok(toml::from_str(&text)?)
}

/// Reads `suite.toml` from the `evals/` directory.
pub fn load_suite(evals_dir: &Path) -> Result<SuiteConfig> {
    let text = std::fs::read_to_string(evals_dir.join("suite.toml"))?;
    Ok(toml::from_str(&text)?)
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
