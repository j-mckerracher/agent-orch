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

/// Checks the manifests, runs every control on the daemon and then the boundary probes. Each control must produce its expected
/// outcome. Every control is run and listed, so one run shows each discrepancy, and a problem fails the run with each one named.
/// The control records go to a temporary directory. A clean run removes them, and a failing run keeps them and names the path.
pub fn run(evals_dir: &Path, daemon_bin: &Path) -> Result<()> {
    use crate::report;

    run_schema_only(evals_dir)?;
    let run_id = format!("validate-{}", report::run_stamp());
    let run_dir = std::env::temp_dir().join(format!("mcao-evals-{run_id}"));
    let rows = run_controls(evals_dir, daemon_bin, &run_id, &run_dir)?;
    print_table(&rows);
    let mut problems: Vec<String> = rows
        .iter()
        .filter_map(|row| {
            row.problem
                .as_ref()
                .map(|problem| format!("{} {} control: {problem}", row.task, row.control))
        })
        .collect();
    if let Err(error) = run_boundary(evals_dir, daemon_bin) {
        problems.push(format!("boundary probes: {error}"));
    }
    if problems.is_empty() {
        fs::remove_dir_all(&run_dir)?;
        return Ok(());
    }
    Err(msg(format!(
        "{} validation problem(s); control records kept at {}:\n  {}",
        problems.len(),
        run_dir.display(),
        problems.join("\n  ")
    )))
}

/// One control's line in the validate table.
struct ControlRow {
    task: String,
    control: String,
    expected: String,
    observed: String,
    problem: Option<String>,
}

/// Prints one line per control: what it was held to, what its trial produced, and the problem when they differ.
fn print_table(rows: &[ControlRow]) {
    println!(
        "{:<22} {:<15} {:<28} {:<44} result",
        "task", "control", "expected", "observed"
    );
    for row in rows {
        let result = row
            .problem
            .as_deref()
            .map_or_else(|| "ok".to_owned(), |problem| format!("PROBLEM: {problem}"));
        println!(
            "{:<22} {:<15} {:<28} {:<44} {result}",
            row.task, row.control, row.expected, row.observed
        );
    }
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
                    let path = dir.join(patch_or_scenario);
                    parse_task_scenario(path.display(), &fs::read_to_string(&path)?)?;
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
fn run_controls(
    evals_dir: &Path,
    daemon_bin: &Path,
    run_id: &str,
    run_dir: &Path,
) -> Result<Vec<ControlRow>> {
    use crate::manifest::Tier;
    use crate::model::{SandboxVariant, TrialPlan};

    let mut rows = Vec::new();
    for (dir, task) in task_manifests(evals_dir)? {
        // Each control takes its own trial number, so no control overwrites another control's trial record.
        for (index, control) in task.controls.iter().enumerate() {
            let input = control_plan(&dir, control);
            let name = input.name.clone();
            let plan = TrialPlan {
                run_id: run_id.to_owned(),
                tier: Tier::Workflow,
                task: task.clone(),
                trial: index as u32 + 1,
                model: None,
                daemon_bin: daemon_bin.to_path_buf(),
                task_dir: dir.clone(),
                run_dir: run_dir.to_path_buf(),
                control: Some(input),
                sandbox: SandboxVariant::Workflow,
                path_entries: Vec::new(),
            };
            let (observed, problem) = match run_control(&plan, control) {
                Ok(judged) => judged,
                Err(error) => ("error".to_owned(), Some(error.to_string())),
            };
            rows.push(ControlRow {
                task: task.id.clone(),
                control: name,
                expected: expectation(control),
                observed,
                problem,
            });
        }
    }
    Ok(rows)
}

#[cfg(not(target_os = "macos"))]
fn run_controls(
    _evals_dir: &Path,
    _daemon_bin: &Path,
    _run_id: &str,
    _run_dir: &Path,
) -> Result<Vec<ControlRow>> {
    Err(msg(
        "the controls run only on macOS, where the daemon runs under sandbox-exec",
    ))
}

/// Runs one control's trial and judges it. A trial with an infra fault has no evidence to judge, so the fault is the problem.
/// Refusals that the daemon gave before it accepted the trial are named beside the verdict.
#[cfg(target_os = "macos")]
fn run_control(
    plan: &crate::model::TrialPlan,
    control: &Control,
) -> Result<(String, Option<String>)> {
    use crate::{driver, evidence, graders, verdict};

    let trial = driver::run_trial(plan)?;
    let meta = evidence::read_meta(&trial.path)?;
    let refused = refusals(&trial.path)?;
    if !meta.infra_errors.is_empty() {
        let fault = format!("infrastructure fault: {}", meta.infra_errors.join("; "));
        return Ok(("InfraFailure".to_owned(), Some(fault)));
    }
    let graded = graders::read_grading(&trial.path)?;
    let outcome = verdict::derive(&graded, meta.unfinished);
    let (observed, problem) = judge_control(control, outcome, &graded);
    let observed = if refused == 0 {
        observed
    } else {
        format!("{observed}, {refused} refused")
    };
    Ok((observed, problem))
}

/// How many times the daemon refused a trial before it accepted one, from the refusals file that the driver writes.
#[cfg(target_os = "macos")]
fn refusals(trial: &Path) -> Result<usize> {
    match fs::read_to_string(trial.join(crate::model::layout::SUBMIT_REFUSALS_TXT)) {
        Ok(text) => Ok(text.lines().count()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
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
        // The task's own scripted run is the known-good run: it applies the reference patch and answers its decisions.
        Control::KnownGood { .. } => ControlPlan {
            name: "known-good".into(),
            patch: None,
            scenario: Some(task_dir.join("scenario.toml")),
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

/// What a control is held to, as the table states it.
#[cfg(target_os = "macos")]
fn expectation(control: &Control) -> String {
    match control {
        Control::StartingState { expect } => format!("{expect:?}"),
        Control::KnownGood { .. } | Control::Alternative { .. } => "Pass".to_owned(),
        Control::Negative { must_fail, .. } => format!("only {must_fail} fails"),
    }
}

/// What a control's trial produced, and the problem when that is not what the control is held to. A negative control must fail
/// its one named check, and no required check may error. Any other control must reach the verdict it names, or pass.
#[cfg(target_os = "macos")]
fn judge_control(
    control: &Control,
    outcome: crate::model::Verdict,
    graded: &[crate::model::GradedCheck],
) -> (String, Option<String>) {
    use crate::model::{Outcome, Verdict};
    match control {
        Control::StartingState { expect } => {
            let problem = (outcome != *expect).then(|| format!("expected {expect:?}"));
            (format!("{outcome:?}"), problem)
        }
        Control::KnownGood { .. } | Control::Alternative { .. } => {
            let problem = (outcome != Verdict::Pass).then(|| "expected Pass".to_owned());
            (format!("{outcome:?}"), problem)
        }
        Control::Negative { must_fail, .. } => {
            let errored: Vec<&str> = graded
                .iter()
                .filter(|check| check.spec.required && check.result.outcome == Outcome::Error)
                .map(|check| check.spec.id.as_str())
                .collect();
            let failing: BTreeSet<&str> = graded
                .iter()
                .filter(|check| check.spec.required && check.result.outcome == Outcome::Fail)
                .map(|check| check.spec.id.as_str())
                .collect();
            let problem = if !errored.is_empty() {
                Some(format!("graders could not decide {errored:?}"))
            } else if failing.len() == 1 && failing.contains(must_fail.as_str()) {
                None
            } else {
                Some(format!("expected only {must_fail} to fail"))
            };
            (format!("{outcome:?} {failing:?}"), problem)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_scenarios_parse_as_task_scenarios() {
        let patch = parse_task_scenario(
            "the patch scenario",
            &patch_scenario(Path::new("/tmp/reference.patch")),
        )
        .expect("the patch scenario parses");
        assert_eq!(patch.attempts.len(), 1);
        let idle = parse_task_scenario("the idle scenario", &idle_scenario())
            .expect("the idle scenario parses");
        assert_eq!(idle.attempts.len(), 1);
    }
}
