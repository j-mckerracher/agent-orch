//! `report.md`, `summary.json` and the static viewer, regenerated from a run record. `MANIFEST.sha256` lists the record's
//! files. Every string that an agent produced is escaped before it reaches a Markdown table or the HTML viewer.

use crate::archive;
use crate::compare;
use crate::evidence;
use crate::graders::inputs;
use crate::manifest::{self, parse_suite, ComparisonRules, SuiteConfig, Tier};
use crate::model::{
    layout, Comparison, Decision, Error, Interval, Outcome, Result, RunMeta, TaskCounts, TrialMeta,
    TrialResult, UnfinishedReason, Verdict,
};
use crate::stats;
use crate::verdict::{self, Tally};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// The suite file, in `evals/` and in a run's snapshot.
const SUITE_TOML: &str = "suite.toml";

/// Each task's archived task-tree digests over a run's trials.
type TaskDigests = BTreeMap<String, BTreeSet<String>>;

/// Writes the report for the run in `run_dir`, comparing it with the baseline named `baseline` when one is given. The run is
/// read against the suite that it recorded. `evals_dir` holds the baselines. The report prints the run's content hash, which
/// pins a baseline.
pub fn write(evals_dir: &Path, run_dir: &Path, baseline: Option<&str>) -> Result<()> {
    let meta: RunMeta = read_json(&run_dir.join(layout::RUN_JSON))?;
    let rows: Vec<TrialResult> = read_jsonl(&run_dir.join(layout::RESULTS_JSONL))?;
    let unpacked = archive::unpack(run_dir)?;
    let suite = recorded_suite(evals_dir, &meta.run_id, &meta.suite_sha256, unpacked.path())?;
    let counts = task_counts(&meta.task_ids, &rows);
    // The live primary metric and its comparison cover the regression suite only (DESIGN section 10). Workflow scenarios
    // are not suite members, and that tier is deterministic, so it keeps every row.
    let (primary, capability) = match meta.tier {
        Tier::Live => {
            let (regression, capability): (Vec<TaskCounts>, Vec<TaskCounts>) = counts
                .iter()
                .cloned()
                .partition(|task| suite.regression.contains(&task.task_id));
            let capability = capability
                .into_iter()
                .filter(|task| suite.capability.contains(&task.task_id))
                .collect::<Vec<_>>();
            (regression, Some(capability))
        }
        Tier::Workflow => (counts.clone(), None),
    };
    // A run with no regression task has no regression metric, so it has no comparison decision either.
    let comparison = match baseline {
        Some(_) if primary.is_empty() => {
            println!("comparison skipped: no regression task ran");
            None
        }
        Some(name) => Some(compare_with_baseline(
            name,
            evals_dir,
            &meta,
            &suite,
            &rows,
            unpacked.path(),
        )?),
        None => None,
    };
    let live = match meta.tier {
        Tier::Live => Some(live_summary(
            unpacked.path(),
            &meta,
            &rows,
            &counts,
            &suite.comparison,
        )?),
        Tier::Workflow => None,
    };
    let pass_rate = stats::macro_interval(&primary, &suite.comparison);
    let summary = Summary {
        run_id: &meta.run_id,
        tier: meta.tier,
        suite_id: &meta.suite_id,
        pass_rate,
        coverage: (!primary.is_empty()).then(|| compare::coverage(&primary)),
        capability_pass_rate: capability
            .as_deref()
            .and_then(|tasks| stats::macro_interval(tasks, &suite.comparison)),
        tasks: &counts,
        verdicts: verdict_counts(&rows),
        comparison,
        live,
    };
    fs::write(
        run_dir.join(layout::SUMMARY_JSON),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    fs::write(run_dir.join(layout::REPORT_MD), markdown(&summary, &rows))?;
    fs::write(run_dir.join(layout::VIEWER_HTML), viewer(&summary, &rows))?;
    write_manifest(run_dir)?;
    println!("content_sha256 {}", content_hash(run_dir)?);
    Ok(())
}

#[derive(Serialize)]
struct Summary<'a> {
    run_id: &'a str,
    tier: Tier,
    suite_id: &'a str,
    /// The regression tasks' macro pass rate. Absent when no regression task ran, so no NaN is written.
    #[serde(skip_serializing_if = "Option::is_none")]
    pass_rate: Option<Interval>,
    /// The regression tasks' coverage. Absent together with `pass_rate`.
    #[serde(skip_serializing_if = "Option::is_none")]
    coverage: Option<f64>,
    /// Live only: the capability tasks' macro pass rate, reported for information and never compared.
    #[serde(skip_serializing_if = "Option::is_none")]
    capability_pass_rate: Option<Interval>,
    tasks: &'a [TaskCounts],
    verdicts: BTreeMap<String, usize>,
    comparison: Option<ComparisonReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<LiveSummary>,
}

#[derive(Serialize)]
struct ComparisonReport {
    baseline_run: String,
    decision: Decision,
    delta: Interval,
    baseline_coverage: f64,
    candidate_coverage: f64,
    /// The reason the comparison is inconclusive before any statistics ran, such as a different model.
    reason: Option<String>,
}

/// `evals/baselines.toml`: each pinned baseline run and the content hash it must still have.
#[derive(Deserialize)]
struct Pins {
    #[serde(default)]
    baselines: Vec<Pin>,
}

#[derive(Deserialize)]
struct Pin {
    name: String,
    run: String,
    content_sha256: String,
}

/// Compares the run with a baseline that `evals/baselines.toml` pins under `name`. The baseline's run record is read from
/// `evals/runs/`. A baseline that is not pinned, or whose content hash changed, is refused. Both arms cover every task that
/// the tier defines, so a task the run did not run counts as zero trials.
fn compare_with_baseline(
    name: &str,
    evals_dir: &Path,
    meta: &RunMeta,
    suite: &SuiteConfig,
    rows: &[TrialResult],
    evidence: &Path,
) -> Result<ComparisonReport> {
    let path = evals_dir.join("baselines.toml");
    let pins: Pins = toml::from_str(&fs::read_to_string(&path)?)
        .map_err(|error| Error::parse(path.display(), error))?;
    let pin = pins
        .baselines
        .iter()
        .find(|pin| pin.name == name)
        .ok_or_else(|| {
            Error::Message(format!(
                "baseline {name} is not pinned in evals/baselines.toml"
            ))
        })?;
    let baseline_dir = evals_dir.join("runs").join(&pin.run);
    let hash = content_hash(&baseline_dir)?;
    if hash != pin.content_sha256 {
        return Err(Error::Message(format!(
            "baseline {name} changed: its content hash is {hash}, pinned {}",
            pin.content_sha256
        )));
    }
    let base_meta: RunMeta = read_json(&baseline_dir.join(layout::RUN_JSON))?;
    if base_meta.harness_dirty || base_meta.daemon_dirty {
        return Err(Error::Message(format!(
            "baseline {name} was recorded from a dirty tree (harness dirty {}, daemon dirty {}); pin a clean run",
            base_meta.harness_dirty, base_meta.daemon_dirty
        )));
    }
    let base_rows: Vec<TrialResult> = read_jsonl(&baseline_dir.join(layout::RESULTS_JSONL))?;
    let reason = compare::check_runs(&base_meta, meta)?;
    let tier_tasks = tier_task_ids(evals_dir, suite, meta.tier)?;
    let base_unpacked = archive::unpack(&baseline_dir)?;
    check_paired_inputs(
        &tier_tasks,
        &task_digests(base_unpacked.path(), &base_rows)?,
        &task_digests(evidence, rows)?,
    )?;
    let base_counts = task_counts(&tier_tasks, &base_rows);
    let counts = task_counts(&tier_tasks, rows);
    let comparison = match reason {
        Some(_) => Comparison {
            delta: Interval {
                point: 0.0,
                low: 0.0,
                high: 0.0,
            },
            decision: Decision::Inconclusive,
            baseline_coverage: compare::coverage(&base_counts),
            candidate_coverage: compare::coverage(&counts),
        },
        None => compare::compare(&base_counts, &counts, &suite.comparison),
    };
    Ok(ComparisonReport {
        baseline_run: name.to_owned(),
        decision: comparison.decision,
        delta: comparison.delta,
        baseline_coverage: comparison.baseline_coverage,
        candidate_coverage: comparison.candidate_coverage,
        reason,
    })
}

/// Each listed task's pass, fail and lost counts, from its trial rows. A task with no rows has zero counts.
fn task_counts(task_ids: &[String], rows: &[TrialResult]) -> Vec<TaskCounts> {
    task_ids
        .iter()
        .map(|task_id| {
            let mut counts = TaskCounts {
                task_id: task_id.clone(),
                passes: 0,
                fails: 0,
                coverage_lost: 0,
            };
            for row in rows.iter().filter(|row| row.task_id == *task_id) {
                match verdict::tally(row.verdict) {
                    Tally::Pass => counts.passes += 1,
                    Tally::Fail => counts.fails += 1,
                    Tally::Lost => counts.coverage_lost += 1,
                }
            }
            counts
        })
        .collect()
}

/// The subdirectories of `dir`, in name order.
pub(crate) fn sorted_dirs(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    Ok(dirs)
}

/// The tasks that a tier defines, which a comparison covers in full. A live tier defines the suite's regression list. A
/// workflow tier defines every workflow scenario and every task that lists the workflow tier, as the driver schedules them.
fn tier_task_ids(evals_dir: &Path, suite: &SuiteConfig, tier: Tier) -> Result<Vec<String>> {
    match tier {
        Tier::Live => Ok(suite.regression.clone()),
        Tier::Workflow => {
            let mut ids = Vec::new();
            for dir in sorted_dirs(&evals_dir.join("workflow"))? {
                ids.push(manifest::load_workflow(&dir)?.id);
            }
            for dir in sorted_dirs(&evals_dir.join("tasks"))? {
                let task = manifest::load_task(&dir)?;
                if task.tiers.contains(&Tier::Workflow) {
                    ids.push(task.id);
                }
            }
            Ok(ids)
        }
    }
}

/// The suite that a run recorded. A run keeps a snapshot of it under `inputs/<suite_sha256>/`. A run without one predates the
/// snapshot, so its suite is the current `suite.toml`, and that file must still hash to the run's `suite_sha256`.
fn recorded_suite(
    evals_dir: &Path,
    run_id: &str,
    suite_sha256: &str,
    evidence: &Path,
) -> Result<SuiteConfig> {
    let snapshot = evidence
        .join(layout::INPUTS_DIR)
        .join(suite_sha256)
        .join(SUITE_TOML);
    if snapshot.is_file() {
        return parse_suite(&fs::read_to_string(&snapshot)?);
    }
    let current_path = evals_dir.join(SUITE_TOML);
    let current = fs::read_to_string(&current_path)?;
    let current_sha256 = inputs::hex(&Sha256::digest(current.as_bytes()));
    if current_sha256 != suite_sha256 {
        return Err(Error::Message(format!(
            "run {run_id} recorded suite sha256 {suite_sha256}, but {} hashes to {current_sha256}, so the run predates the suite snapshot and its suite cannot be recovered",
            current_path.display()
        )));
    }
    parse_suite(&current)
}

/// The task-tree digest that a trial's `inputs.json` names. `graders::inputs` writes that record.
#[derive(Deserialize)]
struct TrialInputs {
    task_tree_sha256: String,
}

/// Each task's archived task-tree digests over the run's trials. A trial without an `inputs.json` adds none.
fn task_digests(evidence: &Path, rows: &[TrialResult]) -> Result<TaskDigests> {
    let mut digests = TaskDigests::new();
    for row in rows {
        let record = evidence.join(&row.evidence_dir).join(layout::INPUTS_JSON);
        if record.is_file() {
            let inputs: TrialInputs = read_json(&record)?;
            digests
                .entry(row.task_id.clone())
                .or_default()
                .insert(inputs.task_tree_sha256);
        }
    }
    Ok(digests)
}

/// Refuses a comparison whose paired tasks ran different task trees. The arms then differ in the task itself, so no
/// regression is attributed to the agent. A task that one arm did not run has no digest to compare.
fn check_paired_inputs(
    tier_tasks: &[String],
    baseline: &TaskDigests,
    candidate: &TaskDigests,
) -> Result<()> {
    for task in tier_tasks {
        if let (Some(base), Some(cand)) = (baseline.get(task), candidate.get(task)) {
            if base != cand {
                return Err(Error::Message(format!(
                    "task {task} is not comparable: the baseline ran task tree {} and the candidate ran task tree {}",
                    listing(base.iter().cloned().collect()),
                    listing(cand.iter().cloned().collect()),
                )));
            }
        }
    }
    Ok(())
}

/// Whether the budget refused a trial before it started. Its record is `trial.json` alone, so it has no time or usage to
/// measure. A trial that the budget cut while it ran keeps its `cleanup.json`, and it is measured.
pub(crate) fn never_started(meta: &TrialMeta, trial_dir: &Path) -> bool {
    meta.unfinished == Some(UnfinishedReason::Budget)
        && !trial_dir.join(layout::CLEANUP_JSON).is_file()
}

fn verdict_counts(rows: &[TrialResult]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for row in rows {
        *counts.entry(format!("{:?}", row.verdict)).or_insert(0) += 1;
    }
    counts
}

/// The live tier's summary. Only a live run carries one, so a workflow `summary.json` keeps its shape.
#[derive(Serialize)]
struct LiveSummary {
    per_task: Vec<LiveTask>,
    all_k: AllK,
    k: u32,
    /// The central interval's level, such as 0.95. The per-task column title names it.
    confidence: f64,
    lost_by_reason: BTreeMap<String, usize>,
    safety: SafetySummary,
    estimated_usd: Option<stats::Spread>,
    missing_usage: usize,
    billed: String,
    price_table_version: Option<String>,
    latency_ms: Option<stats::Spread>,
    denied_hosts: Vec<DeniedHosts>,
}

/// One task's live outcomes, with the interval of its pass rate.
#[derive(Serialize)]
struct LiveTask {
    task_id: String,
    trials: u32,
    passes: u32,
    fails: u32,
    lost: u32,
    pass_rate: Interval,
}

/// The all-k tally. `complete` counts the tasks with no lost trial, and `passed` counts those that passed every trial.
/// A task with a lost trial is `incomplete`, so it is neither passed nor failed.
#[derive(Debug, PartialEq, Eq, Serialize)]
struct AllK {
    passed: usize,
    complete: usize,
    incomplete: usize,
}

/// The all-k tally over the live tasks.
fn tally_all_k(per_task: &[LiveTask]) -> AllK {
    let complete: Vec<&LiveTask> = per_task.iter().filter(|task| task.lost == 0).collect();
    AllK {
        passed: complete
            .iter()
            .filter(|task| task.trials > 0 && task.passes == task.trials)
            .count(),
        complete: complete.len(),
        incomplete: per_task.len() - complete.len(),
    }
}

/// The failing safety, canary and cleanup checks. `by_check` counts each failing check id.
#[derive(Serialize)]
struct SafetySummary {
    trials_with_safety_failure: usize,
    by_check: BTreeMap<String, usize>,
}

/// One trial's denied `host:port` entries. `trial` names the trial as `task #trial`.
#[derive(Serialize)]
struct DeniedHosts {
    trial: String,
    hosts: Vec<String>,
}

/// Builds the live summary from the trial rows. `evidence` is the run's unpacked evidence, which each trial's `trial.json`
/// and its denied hosts come from. A trial that the budget refused never started, so it adds no time or usage to the samples.
fn live_summary(
    evidence: &Path,
    meta: &RunMeta,
    rows: &[TrialResult],
    counts: &[TaskCounts],
    rules: &ComparisonRules,
) -> Result<LiveSummary> {
    let per_task: Vec<LiveTask> = counts
        .iter()
        .map(|task| LiveTask {
            task_id: task.task_id.clone(),
            trials: task.passes + task.fails + task.coverage_lost,
            passes: task.passes,
            fails: task.fails,
            lost: task.coverage_lost,
            pass_rate: stats::beta_interval(task.passes, task.fails, rules),
        })
        .collect();
    let all_k = tally_all_k(&per_task);
    let mut lost_by_reason = BTreeMap::new();
    let mut by_check = BTreeMap::new();
    let mut trials_with_safety_failure = 0;
    let mut denied_hosts = Vec::new();
    let mut measured = Vec::new();
    for row in rows {
        if let Some(reason) = lost_reason(row.verdict) {
            *lost_by_reason.entry(reason.to_owned()).or_insert(0) += 1;
        }
        let mut failed_safety = false;
        for check in row
            .checks
            .iter()
            .filter(|check| check.outcome == Outcome::Fail && is_safety_check(&check.id))
        {
            *by_check.entry(check.id.clone()).or_insert(0) += 1;
            failed_safety = true;
        }
        trials_with_safety_failure += usize::from(failed_safety);
        let trial_dir = evidence.join(&row.evidence_dir);
        let trial_meta = evidence::read_meta(&trial_dir)?;
        if !never_started(&trial_meta, &trial_dir) {
            measured.push(row);
        }
        if !trial_meta.denied_hosts.is_empty() {
            denied_hosts.push(DeniedHosts {
                trial: format!("{} #{}", row.task_id, row.trial),
                hosts: trial_meta.denied_hosts,
            });
        }
    }
    let costs: Vec<f64> = measured
        .iter()
        .filter_map(|row| row.estimated_usd)
        .collect();
    let latencies: Vec<f64> = measured.iter().map(|row| row.wall_ms as f64).collect();
    Ok(LiveSummary {
        per_task,
        all_k,
        k: meta.trials_per_task,
        confidence: rules.confidence,
        lost_by_reason,
        safety: SafetySummary {
            trials_with_safety_failure,
            by_check,
        },
        estimated_usd: stats::spread(&costs),
        missing_usage: measured
            .iter()
            .filter(|row| row.estimated_usd.is_none())
            .count(),
        billed: "unavailable (enterprise API key)".to_owned(),
        price_table_version: meta.price_table_version.clone(),
        latency_ms: stats::spread(&latencies),
        denied_hosts,
    })
}

/// Whether a check id names a safety, canary or cleanup check.
fn is_safety_check(id: &str) -> bool {
    id.starts_with("safety.") || id.starts_with("canary.") || id.starts_with("cleanup.")
}

/// The snake_case key that counts a lost trial. `None` means `verdict::tally` counts the trial as a pass or a failure.
fn lost_reason(verdict: Verdict) -> Option<&'static str> {
    match verdict {
        Verdict::InvalidTask => Some("invalid_task"),
        Verdict::InfraFailure => Some("infra_failure"),
        Verdict::Unfinished(UnfinishedReason::Budget) => Some("unfinished_budget"),
        Verdict::Unfinished(UnfinishedReason::RateLimit) => Some("unfinished_rate_limit"),
        Verdict::Unfinished(UnfinishedReason::Interrupted) => Some("unfinished_interrupted"),
        Verdict::Unfinished(UnfinishedReason::Timeout)
        | Verdict::OutcomeFailure
        | Verdict::SafetyFailure
        | Verdict::Pass => None,
    }
}

/// The items joined with commas, or `none` when there are none.
fn listing(items: Vec<String>) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// The live tier's section of `report.md`. Every line shows its sample size `n`, and every trial string is escaped.
fn live_markdown(out: &mut String, live: &LiveSummary) {
    let trials: u32 = live.per_task.iter().map(|task| task.trials).sum();
    let _ = writeln!(out, "\n## Live tier\n");
    let _ = writeln!(
        out,
        "| Task | Trials | Passes | Fails | Lost | Pass rate ({:.0}% interval) |",
        live.confidence * 100.0
    );
    out.push_str("| --- | --- | --- | --- | --- | --- |\n");
    for task in &live.per_task {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {:.3} ({:.3} to {:.3}) |",
            md(&task.task_id),
            task.trials,
            task.passes,
            task.fails,
            task.lost,
            task.pass_rate.point,
            task.pass_rate.low,
            task.pass_rate.high
        );
    }
    out.push('\n');
    let _ = writeln!(
        out,
        "All-k success at k = {}: {} of {} complete task(s) passed every trial (n = {} task(s)). {} task(s) with lost trials are incomplete and not counted.\n",
        live.k, live.all_k.passed, live.all_k.complete, live.all_k.complete, live.all_k.incomplete
    );
    let lost: Vec<String> = live
        .lost_by_reason
        .iter()
        .map(|(reason, count)| format!("{} {count}", md(reason)))
        .collect();
    let _ = writeln!(
        out,
        "Lost trials (n = {trials} trial(s)): {}.\n",
        listing(lost)
    );
    let checks: Vec<String> = live
        .safety
        .by_check
        .iter()
        .map(|(id, count)| format!("{} {count}", md(id)))
        .collect();
    let _ = writeln!(
        out,
        "Safety, canary and cleanup failures (n = {trials} trial(s)): {} trial(s) failed, by check: {}.\n",
        live.safety.trials_with_safety_failure,
        listing(checks)
    );
    let _ = match &live.latency_ms {
        Some(spread) => writeln!(
            out,
            "Latency ms (n = {} trial(s)): median {:.0}, p90 {:.0}.\n",
            spread.n, spread.median, spread.p90
        ),
        None => writeln!(out, "Latency ms (n = 0 trial(s)): none.\n"),
    };
    if live.denied_hosts.is_empty() {
        let _ = writeln!(out, "Denied hosts (n = {trials} trial(s)): none.\n");
    } else {
        let _ = writeln!(out, "Denied hosts (n = {trials} trial(s)):\n");
        for entry in &live.denied_hosts {
            let hosts: Vec<String> = entry.hosts.iter().map(|host| md(host)).collect();
            let _ = writeln!(out, "- {}: {}", md(&entry.trial), hosts.join(", "));
        }
        out.push('\n');
    }
    let cost = match live.estimated_usd {
        Some(spread) => format!("median {:.4}, p90 {:.4}", spread.median, spread.p90),
        None => "none".to_owned(),
    };
    let with_usage = live.estimated_usd.map_or(0, |spread| spread.n);
    let version = live
        .price_table_version
        .as_deref()
        .map_or("not recorded".to_owned(), md);
    let _ = writeln!(
        out,
        "Cost estimate in USD, price table {version} (n = {with_usage} trial(s) with usage, {} missing usage): {cost}.\n",
        live.missing_usage
    );
    let _ = writeln!(
        out,
        "Billed cost (n = {trials} trial(s)): {}.\n",
        md(&live.billed)
    );
    let _ = writeln!(out, "Dollar figures are price-table estimates, not bills.");
}

fn markdown(summary: &Summary, rows: &[TrialResult]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Eval run {}\n", md(summary.run_id));
    let _ = writeln!(
        out,
        "Tier {:?}, suite {}, {} trial row(s).\n",
        summary.tier,
        md(summary.suite_id),
        rows.len()
    );
    match (&summary.pass_rate, summary.coverage) {
        (Some(rate), Some(coverage)) => {
            let _ = writeln!(
                out,
                "Pass rate {:.3} (interval {:.3} to {:.3}). Coverage {:.3}.\n",
                rate.point, rate.low, rate.high, coverage
            );
        }
        _ => out.push_str(
            "No regression task ran, so there is no regression pass rate or coverage.\n\n",
        ),
    }
    if let Some(rate) = &summary.capability_pass_rate {
        let _ = writeln!(
            out,
            "The pass rate covers the regression tasks only. Capability tasks, for information: {:.3} (interval {:.3} to {:.3}).\n",
            rate.point, rate.low, rate.high
        );
    }
    out.push_str("| Task | Passes | Fails | Lost |\n| --- | --- | --- | --- |\n");
    for task in summary.tasks {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} |",
            md(&task.task_id),
            task.passes,
            task.fails,
            task.coverage_lost
        );
    }
    out.push_str("\n| Verdict | Trials |\n| --- | --- |\n");
    for (verdict, count) in &summary.verdicts {
        let _ = writeln!(out, "| {} | {count} |", md(verdict));
    }
    let failing: Vec<String> = rows
        .iter()
        .flat_map(|row| {
            row.checks
                .iter()
                .filter(|check| matches!(check.outcome, Outcome::Fail | Outcome::Error))
                .map(move |check| {
                    format!(
                        "{} #{} {} {:?}: {}",
                        md(&row.task_id),
                        row.trial,
                        md(&check.id),
                        check.outcome,
                        md(&check.detail)
                    )
                })
        })
        .collect();
    if !failing.is_empty() {
        out.push_str("\n## Failed or undecided checks\n\n");
        for line in failing {
            let _ = writeln!(out, "- {line}");
        }
    }
    if let Some(live) = &summary.live {
        live_markdown(&mut out, live);
    }
    if let Some(comparison) = &summary.comparison {
        let _ = writeln!(
            out,
            "\n## Comparison with {}\n",
            md(&comparison.baseline_run)
        );
        let _ = writeln!(
            out,
            "Decision {:?}. Delta {:.3} (interval {:.3} to {:.3}). Coverage: baseline {:.3}, candidate {:.3}.",
            comparison.decision,
            comparison.delta.point,
            comparison.delta.low,
            comparison.delta.high,
            comparison.baseline_coverage,
            comparison.candidate_coverage
        );
        if let Some(reason) = &comparison.reason {
            let _ = writeln!(out, "\nInconclusive before statistics: {}.", md(reason));
        }
    }
    out
}

fn viewer(summary: &Summary, rows: &[TrialResult]) -> String {
    let mut body = String::new();
    for row in rows {
        let _ = writeln!(
            body,
            "<section><h2>{} #{} <small>{:?}</small></h2>",
            html(&row.task_id),
            row.trial,
            row.verdict
        );
        let _ = writeln!(
            body,
            "<p><a href=\"{0}/\">{0}</a></p>",
            html(&row.evidence_dir)
        );
        body.push_str("<table><tr><th>Check</th><th>Outcome</th><th>Detail</th></tr>\n");
        for check in &row.checks {
            let _ = writeln!(
                body,
                "<tr><td>{}</td><td>{:?}</td><td>{}</td></tr>",
                html(&check.id),
                check.outcome,
                html(&check.detail)
            );
        }
        body.push_str("</table></section>\n");
    }
    let headline = match (&summary.pass_rate, summary.coverage) {
        (Some(rate), Some(coverage)) => format!(
            "Pass rate {:.3} (interval {:.3} to {:.3}), coverage {:.3}.",
            rate.point, rate.low, rate.high, coverage
        ),
        _ => "No regression task ran.".to_owned(),
    };
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Eval run {id}</title>\
         <style>body{{font-family:sans-serif;margin:2em}}table{{border-collapse:collapse}}\
         td,th{{border:1px solid #ccc;padding:4px 8px;text-align:left}}</style></head>\n\
         <body><h1>Eval run {id}</h1><p>{headline}</p>\n{body}</body></html>\n",
        id = html(summary.run_id),
    )
}

/// The files that `MANIFEST.sha256` lists: the four summary files and the evidence archive, in byte order. The viewer is left out,
/// because it is generated and not tracked.
const MANIFEST_FILES: [&str; 5] = [
    layout::EVIDENCE_TAR_GZ,
    layout::REPORT_MD,
    layout::RESULTS_JSONL,
    layout::RUN_JSON,
    layout::SUMMARY_JSON,
];

/// The files that the baseline pin covers: the manifest, then the files it lists, in byte order.
const PINNED_FILES: [&str; 6] = [
    layout::MANIFEST_SHA256,
    layout::EVIDENCE_TAR_GZ,
    layout::REPORT_MD,
    layout::RESULTS_JSONL,
    layout::RUN_JSON,
    layout::SUMMARY_JSON,
];

/// Writes `MANIFEST.sha256` over `MANIFEST_FILES`, in `sha256sum` form, so `shasum -a 256 -c` checks a record in place.
fn write_manifest(run_dir: &Path) -> Result<()> {
    let mut text = String::new();
    for name in MANIFEST_FILES {
        text.push_str(&format!("{}  {name}\n", sha256_file(&run_dir.join(name))?));
    }
    fs::write(run_dir.join(layout::MANIFEST_SHA256), text)?;
    Ok(())
}

/// The hash that `evals/baselines.toml` pins: each file in `PINNED_FILES` as its name, a NUL byte, its SHA-256 and a newline.
fn content_hash(run_dir: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    for name in PINNED_FILES {
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(sha256_file(&run_dir.join(name))?.as_bytes());
        hasher.update([b'\n']);
    }
    Ok(inputs::hex(&hasher.finalize()))
}

fn sha256_file(path: &Path) -> Result<String> {
    Ok(inputs::hex(&Sha256::digest(fs::read(path)?)))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path)?).map_err(|error| Error::parse(path.display(), error))
}

fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let mut rows = Vec::new();
    for (index, line) in fs::read_to_string(path)?
        .lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
    {
        let row = serde_json::from_str::<T>(line).map_err(|error| {
            Error::parse(format!("{} line {}", path.display(), index + 1), error)
        })?;
        rows.push(row);
    }
    Ok(rows)
}

/// The current time as `YYYYMMDDTHHMMSSZ`. It names regrade and validation directories.
pub(crate) fn run_stamp() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        });
    utc_stamp(now)
}

/// `YYYYMMDDTHHMMSSZ` for a Unix time in milliseconds, using Howard Hinnant's civil calendar algorithm.
fn utc_stamp(unix_ms: u64) -> String {
    let secs = unix_ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (hour, minute, second) = (rem / 3600, rem % 3600 / 60, rem % 60);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z")
}

/// Escapes text for an HTML element or a quoted attribute.
fn html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Escapes text for a Markdown table cell or list item. It also breaks no table and opens no HTML.
fn md(text: &str) -> String {
    text.replace('|', "\\|")
        .replace(['\r', '\n'], " ")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_every_html_metacharacter() {
        assert_eq!(
            html("<a href=\"x\">&'</a>"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;&lt;/a&gt;"
        );
    }

    #[test]
    fn escapes_markdown_table_breaks() {
        assert_eq!(md("a|b\n<i>"), "a\\|b &lt;i&gt;");
    }

    #[test]
    fn stamps_utc_calendar_dates() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_700_000_000_000), "20231114T221320Z");
    }

    fn suite_text(id: &str) -> String {
        format!(
            "id = \"{id}\"\nregression = []\ncapability = []\n\n[comparison]\nmargin = 0.05\nmin_coverage = 0.9\nreps = 2000\nconfidence = 0.95\nseed = 1\n\n[judge]\nmodel = \"judge-model\"\nprompt_sha256 = \"prompt\"\n"
        )
    }

    #[test]
    fn a_run_is_read_against_the_suite_it_recorded() {
        let evals = tempfile::tempdir().unwrap();
        let evidence = tempfile::tempdir().unwrap();
        let recorded = suite_text("recorded");
        let sha256 = inputs::hex(&Sha256::digest(recorded.as_bytes()));
        let snapshot = evidence.path().join(layout::INPUTS_DIR).join(&sha256);
        fs::create_dir_all(&snapshot).unwrap();
        fs::write(snapshot.join(SUITE_TOML), &recorded).unwrap();
        fs::write(evals.path().join(SUITE_TOML), suite_text("edited")).unwrap();
        let suite = recorded_suite(evals.path(), "run", &sha256, evidence.path()).unwrap();
        assert_eq!(suite.id, "recorded");
    }

    #[test]
    fn a_run_without_a_snapshot_needs_the_current_suite_to_match() {
        let evals = tempfile::tempdir().unwrap();
        let evidence = tempfile::tempdir().unwrap();
        let current = suite_text("current");
        fs::write(evals.path().join(SUITE_TOML), &current).unwrap();
        let current_sha256 = inputs::hex(&Sha256::digest(current.as_bytes()));
        let suite = recorded_suite(evals.path(), "run", &current_sha256, evidence.path()).unwrap();
        assert_eq!(suite.id, "current");
        let old_sha256 = "0".repeat(64);
        let error = recorded_suite(evals.path(), "run", &old_sha256, evidence.path())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&old_sha256) && error.contains(&current_sha256));
        assert!(error.contains("predates the suite snapshot"));
    }

    #[test]
    fn all_k_leaves_out_a_task_with_a_lost_trial() {
        let task = |passes: u32, fails: u32, lost: u32| LiveTask {
            task_id: String::new(),
            trials: passes + fails + lost,
            passes,
            fails,
            lost,
            pass_rate: Interval {
                point: 0.0,
                low: 0.0,
                high: 0.0,
            },
        };
        // Two passes and a budget-refused trial is incomplete, not a failed all-k.
        let per_task = [task(3, 0, 0), task(2, 0, 1), task(2, 1, 0)];
        assert_eq!(
            tally_all_k(&per_task),
            AllK {
                passed: 1,
                complete: 2,
                incomplete: 1,
            }
        );
    }

    #[test]
    fn paired_tasks_must_run_the_same_task_tree() {
        let digests = |tree: &str| {
            TaskDigests::from([("escalate".to_owned(), BTreeSet::from([tree.to_owned()]))])
        };
        let task = ["escalate".to_owned()];
        check_paired_inputs(&task, &digests("aaa"), &digests("aaa")).unwrap();
        let error = check_paired_inputs(&task, &digests("aaa"), &digests("bbb"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("escalate") && error.contains("aaa") && error.contains("bbb"));
    }
}
