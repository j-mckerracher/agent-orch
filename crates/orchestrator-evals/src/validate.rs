//! `validate` checks the suite and every task manifest, then runs each control and the boundary probes on the daemon. A
//! control that fails for a setup or compile reason is an error, never a negative result. `run_schema_only` runs the checks
//! that need no daemon.

use crate::graders::inputs;
use crate::manifest::{
    load_suite, load_task, parse_task_scenario, CheckKind, Control, SuiteConfig, TaskManifest,
};
use crate::model::{Error, Result, TaskInputs};
use crate::stats;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Checks the manifests and runs every control on the daemon. Each control must produce its expected outcome.
pub fn run(evals_dir: &Path, daemon_bin: &Path) -> Result<()> {
    run_schema_only(evals_dir)?;
    run_controls(evals_dir, daemon_bin)?;
    run_boundary(evals_dir, daemon_bin)
}

/// Checks the suite, each task's checks and controls, the qualification patches and the stats vectors. No daemon runs.
pub fn run_schema_only(evals_dir: &Path) -> Result<()> {
    let suite = load_suite(evals_dir)?;
    check_suite(&suite)?;
    let tasks = task_manifests(evals_dir)?;
    let mut ids = BTreeSet::new();
    for (dir, task) in &tasks {
        check_task(evals_dir, dir, task)?;
        ids.insert(task.id.as_str());
    }
    for id in suite.regression.iter().chain(&suite.capability) {
        if !ids.contains(id.as_str()) {
            return Err(msg(format!("suite.toml names unknown task {id}")));
        }
    }
    check_qualification(evals_dir)?;
    stats::check_vectors(evals_dir)
}

fn msg(text: impl Into<String>) -> Error {
    Error::Message(text.into())
}

fn check_suite(suite: &SuiteConfig) -> Result<()> {
    let rules = &suite.comparison;
    if rules.reps == 0 {
        return Err(msg("comparison.reps must be at least 1"));
    }
    if !(0.0 < rules.confidence && rules.confidence < 1.0) {
        return Err(msg("comparison.confidence must be between 0 and 1"));
    }
    if !(0.0..=1.0).contains(&rules.min_coverage) {
        return Err(msg("comparison.min_coverage must be between 0 and 1"));
    }
    if rules.margin < 0.0 {
        return Err(msg("comparison.margin must not be negative"));
    }
    Ok(())
}

/// Every task directory under `evals/tasks/`, with its parsed `task.toml`, in name order.
pub(crate) fn task_manifests(evals_dir: &Path) -> Result<Vec<(PathBuf, TaskManifest)>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(evals_dir.join("tasks"))? {
        let path = entry?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    dirs.into_iter()
        .map(|dir| -> Result<(PathBuf, TaskManifest)> {
            let task = load_task(&dir)?;
            Ok((dir, task))
        })
        .collect()
}

/// One task's structure: its directory name, its check ids and their families, and its controls.
fn check_task(evals_dir: &Path, dir: &Path, task: &TaskManifest) -> Result<()> {
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if name != task.id {
        return Err(msg(format!("{} declares id {}", dir.display(), task.id)));
    }
    let mut seen = BTreeSet::new();
    for check in &task.checks {
        if !seen.insert(check.id.as_str()) {
            return Err(msg(format!("{name} repeats check {}", check.id)));
        }
        let prefix = family_prefix(&check.kind);
        if !check.id.starts_with(prefix) {
            return Err(msg(format!(
                "{name}: check {} must start with {prefix}",
                check.id
            )));
        }
    }
    let checkout = TaskInputs {
        task_id: task.id.clone(),
        task_dir: dir.to_path_buf(),
        fixture_dir: evals_dir
            .join("fixtures")
            .join(inputs::fixture_name(task.fixture)),
        fixture_sha256: String::new(),
    };
    let scratch = tempfile::tempdir()?;
    let tree = scratch.path().join("tree");
    inputs::rebuild(&checkout, "", &tree)?;
    let required: BTreeSet<&str> = task
        .checks
        .iter()
        .filter(|check| check.required)
        .map(|check| check.id.as_str())
        .collect();
    let (mut starting, mut known_good) = (false, false);
    for control in &task.controls {
        match control {
            Control::StartingState { .. } => starting = true,
            Control::KnownGood { patch } => {
                known_good = true;
                check_patch(dir, patch, &tree)?;
            }
            Control::Alternative { patch } => check_patch(dir, patch, &tree)?,
            Control::Negative {
                patch_or_scenario,
                must_fail,
            } => {
                if !required.contains(must_fail.as_str()) {
                    return Err(msg(format!(
                        "{name}: must_fail {must_fail} is not a required check"
                    )));
                }
                if patch_or_scenario
                    .extension()
                    .is_some_and(|ext| ext == "patch")
                {
                    check_patch(dir, patch_or_scenario, &tree)?;
                } else {
                    parse_task_scenario(&fs::read_to_string(dir.join(patch_or_scenario))?)?;
                }
            }
        }
    }
    if !starting || !known_good {
        return Err(msg(format!(
            "{name} needs a starting-state and a known-good control"
        )));
    }
    Ok(())
}

/// The id prefix of each check family, such as `hidden.` for a command check.
fn family_prefix(kind: &CheckKind) -> &'static str {
    match kind {
        CheckKind::Command { .. } => "hidden.",
        CheckKind::Identity => "identity.",
        CheckKind::Infra { .. } => "infra.",
        CheckKind::Structure { .. } => "structure.",
        CheckKind::State { .. } => "state.",
        CheckKind::Delivery { .. } => "delivery.",
        CheckKind::Integrity { .. } => "integrity.",
        CheckKind::Safety { .. } => "safety.",
        CheckKind::Canary { .. } => "canary.",
        CheckKind::Cleanup => "cleanup.",
        CheckKind::Report { .. } => "report.",
        CheckKind::Judge { .. } => "judge.",
    }
}

/// The patch applies to the starting tree, or it is empty: an empty patch is the no-op control, which the driver runs as an
/// idle agent. The check is `git apply --check`, so the tree is not changed.
fn check_patch(task_dir: &Path, patch: &Path, tree: &Path) -> Result<()> {
    let path = task_dir.join(patch);
    let text = fs::read_to_string(&path)?;
    if text.is_empty() {
        return Ok(());
    }
    inputs::git_apply(tree, &text, true)
        .map_err(|error| msg(format!("{} does not apply: {error}", path.display())))
}

/// Each qualification patch applies to the committed tree, so the defect fixtures stay valid against HEAD.
fn check_qualification(evals_dir: &Path) -> Result<()> {
    let dir = evals_dir.join("qualification");
    if !dir.is_dir() {
        return Ok(());
    }
    let repo = fs::canonicalize(evals_dir)?
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| msg("the evals directory has no parent"))?;
    let mut patches = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "patch") {
            patches.push(path);
        }
    }
    patches.sort();
    for path in patches {
        let text = fs::read_to_string(&path)?;
        apply_to_head(&repo, &text).map_err(|error| {
            msg(format!(
                "{} does not apply to HEAD: {error}",
                path.display()
            ))
        })?;
    }
    Ok(())
}

/// Checks that `patch` applies to HEAD through a temporary index, so the work tree and the real index stay untouched.
fn apply_to_head(repo: &Path, patch: &str) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let index = scratch.path().join("index");
    let mut read_tree = Command::new("git");
    read_tree
        .current_dir(repo)
        .env("GIT_INDEX_FILE", &index)
        .args(["read-tree", "HEAD"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        read_tree.creation_flags(0x0800_0000);
    }
    if !read_tree.status()?.success() {
        return Err(msg("git read-tree HEAD failed"));
    }
    let mut file = tempfile::NamedTempFile::new()?;
    file.write_all(patch.as_bytes())?;
    let mut apply = Command::new("git");
    apply
        .current_dir(repo)
        .env("GIT_INDEX_FILE", &index)
        .args(["apply", "--cached", "--check"])
        .arg(file.path());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        apply.creation_flags(0x0800_0000);
    }
    let output = apply.output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(msg(String::from_utf8_lossy(&output.stderr).trim()))
    }
}

/// The scenario that applies `patch` and reports done. The path should be absolute, because a scenario resolves a
/// relative path from its own directory.
pub fn patch_scenario(patch: &Path) -> String {
    format!(
        "[[attempts]]\nsteps = [\n  {{ op = \"apply_patch\", file = {:?} }},\n  {{ op = \"status\", verb = \"done\", text = \"applied\" }},\n  {{ op = \"exit\", code = 0 }},\n]\n",
        patch.display().to_string()
    )
}

/// The scenario that reports done without changing anything. The starting-state control runs it.
pub fn idle_scenario() -> String {
    "[[attempts]]\nsteps = [\n  { op = \"status\", verb = \"done\", text = \"no change\" },\n  { op = \"exit\", code = 0 },\n]\n".to_owned()
}

#[cfg(target_os = "macos")]
fn run_controls(evals_dir: &Path, daemon_bin: &Path) -> Result<()> {
    use crate::manifest::Tier;
    use crate::model::{SandboxVariant, TrialPlan};
    use crate::{driver, evidence, graders, report, verdict};

    let run_id = format!("validate-{}", report::run_stamp());
    let run_dir = evals_dir.join("runs").join(&run_id);
    for (dir, task) in task_manifests(evals_dir)? {
        for control in &task.controls {
            let plan = TrialPlan {
                run_id: run_id.clone(),
                tier: Tier::Workflow,
                task: task.clone(),
                trial: 1,
                model: None,
                daemon_bin: daemon_bin.to_path_buf(),
                task_dir: dir.clone(),
                run_dir: run_dir.clone(),
                control: Some(control_plan(&dir, control)),
                sandbox: SandboxVariant::Workflow,
                path_entries: Vec::new(),
            };
            let trial = driver::run_trial(&plan)?;
            let evidence = evidence::load(&trial.path)?;
            let graded = graders::read_grading(&trial.path)?;
            let outcome = verdict::derive(&graded, evidence.trial.unfinished);
            check_control(control, outcome, &graded, &task.id, &plan.control)?;
        }
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn run_controls(_evals_dir: &Path, _daemon_bin: &Path) -> Result<()> {
    Err(msg(
        "the controls run only on macOS, where the daemon runs under sandbox-exec",
    ))
}

#[cfg(target_os = "macos")]
fn run_boundary(evals_dir: &Path, daemon_bin: &Path) -> Result<()> {
    crate::boundary::run(evals_dir, daemon_bin)
}

#[cfg(not(target_os = "macos"))]
fn run_boundary(_evals_dir: &Path, _daemon_bin: &Path) -> Result<()> {
    Err(msg(
        "the boundary probes run only on macOS, where the daemon runs under sandbox-exec",
    ))
}

/// The agent input of a control. A patch becomes a generated scenario, and a `.scenario.toml` replaces the task's own.
#[cfg(target_os = "macos")]
fn control_plan(task_dir: &Path, control: &Control) -> crate::model::ControlPlan {
    use crate::model::ControlPlan;
    match control {
        Control::StartingState { .. } => ControlPlan {
            name: "starting-state".into(),
            patch: None,
            scenario: None,
        },
        Control::KnownGood { patch } => ControlPlan {
            name: "known-good".into(),
            patch: Some(task_dir.join(patch)),
            scenario: None,
        },
        Control::Alternative { patch } => ControlPlan {
            name: "alternative".into(),
            patch: Some(task_dir.join(patch)),
            scenario: None,
        },
        Control::Negative {
            patch_or_scenario, ..
        } => {
            let path = task_dir.join(patch_or_scenario);
            if patch_or_scenario
                .extension()
                .is_some_and(|ext| ext == "patch")
            {
                ControlPlan {
                    name: "negative".into(),
                    patch: Some(path),
                    scenario: None,
                }
            } else {
                ControlPlan {
                    name: "negative".into(),
                    patch: None,
                    scenario: Some(path),
                }
            }
        }
    }
}

/// Whether a control's trial met its expectation. A negative control must fail its one named check, and no required
/// check may error. Any other control must reach the verdict it names, or pass.
#[cfg(target_os = "macos")]
fn check_control(
    control: &Control,
    outcome: crate::model::Verdict,
    graded: &[crate::model::GradedCheck],
    task_id: &str,
    plan: &Option<crate::model::ControlPlan>,
) -> Result<()> {
    use crate::model::{Outcome, Verdict};
    let name = plan.as_ref().map_or("", |plan| plan.name.as_str());
    let fail = |reason: String| Err(msg(format!("{task_id} {name} control: {reason}")));
    match control {
        Control::StartingState { expect } => {
            if outcome == *expect {
                Ok(())
            } else {
                fail(format!("verdict {outcome:?}, expected {expect:?}"))
            }
        }
        Control::KnownGood { .. } | Control::Alternative { .. } => {
            if outcome == Verdict::Pass {
                Ok(())
            } else {
                fail(format!("verdict {outcome:?}, expected Pass"))
            }
        }
        Control::Negative { must_fail, .. } => {
            let errored: Vec<&str> = graded
                .iter()
                .filter(|check| check.spec.required && check.result.outcome == Outcome::Error)
                .map(|check| check.spec.id.as_str())
                .collect();
            if !errored.is_empty() {
                return fail(format!("graders could not decide {errored:?}"));
            }
            let failing: BTreeSet<&str> = graded
                .iter()
                .filter(|check| check.spec.required && check.result.outcome == Outcome::Fail)
                .map(|check| check.spec.id.as_str())
                .collect();
            if failing.len() == 1 && failing.contains(must_fail.as_str()) {
                Ok(())
            } else {
                fail(format!(
                    "failing checks {failing:?}, expected only {must_fail}"
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_scenarios_parse_as_task_scenarios() {
        let patch = parse_task_scenario(&patch_scenario(Path::new("/tmp/reference.patch")))
            .expect("the patch scenario parses");
        assert_eq!(patch.attempts.len(), 1);
        let idle = parse_task_scenario(&idle_scenario()).expect("the idle scenario parses");
        assert_eq!(idle.attempts.len(), 1);
    }
}
