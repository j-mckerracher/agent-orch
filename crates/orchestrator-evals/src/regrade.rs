//! Grades a saved run again from its evidence, into `regrades/<timestamp>/`. The originals are never rewritten. A regrade
//! reads each trial's own copy of the task inputs and the checks saved beside its evidence, so it needs no checkout and
//! no daemon.

use crate::evidence;
use crate::graders;
use crate::manifest::{CheckKind, CheckSpec};
use crate::model::{layout, Result, TrialResult, UnfinishedReason, Verdict};
use crate::report::{never_started, run_stamp, sorted_dirs};
use crate::verdict;
use std::fs;
use std::path::{Path, PathBuf};

/// The label that a regraded canary check carries. Its raw scan was taken at run time, so a regrade cannot rescan.
const CANARY_LABEL: &str = "raw scan carried from the original run";

/// Regrades every trial of the run in `run_dir` into a new `regrades/<timestamp>/` directory. The trials come from the run's
/// evidence archive, which is unpacked to a temporary directory. Each trial grades with the checks that its record saved.
pub fn run(run_dir: &Path) -> Result<()> {
    let unpacked = crate::archive::unpack(run_dir)?;
    let root = unpacked.path();
    let out_dir = run_dir.join(layout::REGRADES_DIR).join(run_stamp());
    fs::create_dir_all(&out_dir)?;
    let mut rows = Vec::new();
    for trial_dir in trial_dirs(root)? {
        let meta = evidence::read_meta(&trial_dir)?;
        let evidence_dir = relative_dir(root, &trial_dir);
        // A trial the budget refused never started, so it has no evidence to grade. Its verdict stands, with no checks.
        if never_started(&meta, &trial_dir) {
            rows.push(TrialResult {
                task_id: meta.task_id.clone(),
                trial: meta.trial,
                tier: meta.tier,
                verdict: Verdict::Unfinished(UnfinishedReason::Budget),
                checks: Vec::new(),
                wall_ms: meta.ended_unix_ms.saturating_sub(meta.started_unix_ms),
                estimated_usd: None,
                evidence_dir,
            });
            continue;
        }
        // A trial with an infra fault was never graded. Its verdict is the fault, with no checks, as the original run recorded.
        if !meta.infra_errors.is_empty() {
            rows.push(TrialResult {
                task_id: meta.task_id.clone(),
                trial: meta.trial,
                tier: meta.tier,
                verdict: Verdict::InfraFailure,
                checks: Vec::new(),
                wall_ms: meta.ended_unix_ms.saturating_sub(meta.started_unix_ms),
                estimated_usd: evidence::read_usage(&trial_dir)?
                    .and_then(|usage| usage.estimated_usd),
                evidence_dir,
            });
            continue;
        }
        let evidence = evidence::load(&trial_dir)?;
        let specs: Vec<CheckSpec> = graders::read_grading(&trial_dir)?
            .into_iter()
            .map(|graded| graded.spec)
            .collect();
        let mut graded = graders::grade_all(&evidence, &specs);
        for check in &mut graded {
            if matches!(check.spec.kind, CheckKind::Canary { .. }) {
                check.result.detail = format!("{} ({CANARY_LABEL})", check.result.detail);
            }
        }
        let verdict = verdict::derive(&graded, evidence.trial.unfinished);
        rows.push(TrialResult {
            task_id: evidence.trial.task_id.clone(),
            trial: evidence.trial.trial,
            tier: evidence.trial.tier,
            verdict,
            checks: graded.into_iter().map(|check| check.result).collect(),
            wall_ms: evidence
                .trial
                .ended_unix_ms
                .saturating_sub(evidence.trial.started_unix_ms),
            estimated_usd: evidence.usage.and_then(|usage| usage.estimated_usd),
            evidence_dir,
        });
    }
    let mut text = String::new();
    for row in &rows {
        text.push_str(&serde_json::to_string(row)?);
        text.push('\n');
    }
    fs::write(out_dir.join(layout::RESULTS_JSONL), text)?;
    Ok(())
}

/// Every `trials/<task>/<n>` directory of the run, in name order.
fn trial_dirs(run_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for task in sorted_dirs(&run_dir.join(layout::TRIALS_DIR))? {
        dirs.extend(sorted_dirs(&task)?);
    }
    Ok(dirs)
}

/// The trial directory relative to the run, with `/` separators, as `results.jsonl` names it.
fn relative_dir(run_dir: &Path, trial_dir: &Path) -> String {
    trial_dir
        .strip_prefix(run_dir)
        .unwrap_or(trial_dir)
        .display()
        .to_string()
        .replace('\\', "/")
}
