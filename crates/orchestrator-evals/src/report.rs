//! `report.md`, `summary.json` and the static viewer, regenerated from a run record. `MANIFEST.sha256` lists the record's
//! files. Every string that an agent produced is escaped before it reaches a Markdown table or the HTML viewer.

use crate::compare;
use crate::graders::inputs;
use crate::manifest::{load_suite, ComparisonRules, Tier};
use crate::model::{
    layout, Comparison, Decision, Error, Interval, Outcome, Result, RunMeta, TaskCounts,
    TrialResult,
};
use crate::stats;
use crate::verdict::{self, Tally};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Writes the report for the run in `run_dir`, comparing it with the baseline named `baseline` when one is given. `evals_dir`
/// holds the suite's comparison rules and the baselines. The report prints the run's content hash, which pins a baseline.
pub fn write(evals_dir: &Path, run_dir: &Path, baseline: Option<&str>) -> Result<()> {
    let meta: RunMeta = read_json(&run_dir.join(layout::RUN_JSON))?;
    let rows: Vec<TrialResult> = read_jsonl(&run_dir.join(layout::RESULTS_JSONL))?;
    let rules = load_suite(evals_dir)?.comparison;
    let counts = task_counts(&meta.task_ids, &rows);
    println!("content_sha256 {}", content_hash(run_dir)?);
    let comparison = match baseline {
        Some(name) => Some(compare_with_baseline(
            name, evals_dir, &meta, &counts, &rules,
        )?),
        None => None,
    };
    let summary = Summary {
        run_id: &meta.run_id,
        tier: meta.tier,
        suite_id: &meta.suite_id,
        pass_rate: stats::macro_interval(&counts, &rules),
        coverage: compare::coverage(&counts),
        tasks: &counts,
        verdicts: verdict_counts(&rows),
        comparison,
    };
    fs::write(
        run_dir.join(layout::SUMMARY_JSON),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    fs::write(run_dir.join(layout::REPORT_MD), markdown(&summary, &rows))?;
    fs::write(run_dir.join(layout::VIEWER_HTML), viewer(&summary, &rows))?;
    write_manifest(run_dir)
}

#[derive(Serialize)]
struct Summary<'a> {
    run_id: &'a str,
    tier: Tier,
    suite_id: &'a str,
    pass_rate: Interval,
    coverage: f64,
    tasks: &'a [TaskCounts],
    verdicts: BTreeMap<String, usize>,
    comparison: Option<ComparisonReport>,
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
/// `evals/runs/`. A baseline that is not pinned, or whose content hash changed, is refused.
fn compare_with_baseline(
    name: &str,
    evals_dir: &Path,
    meta: &RunMeta,
    counts: &[TaskCounts],
    rules: &ComparisonRules,
) -> Result<ComparisonReport> {
    let pins: Pins = toml::from_str(&fs::read_to_string(evals_dir.join("baselines.toml"))?)?;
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
    let base_counts = task_counts(&base_meta.task_ids, &base_rows);
    let reason = compare::check_runs(&base_meta, meta)?;
    let comparison = match reason {
        Some(_) => Comparison {
            delta: Interval {
                point: 0.0,
                low: 0.0,
                high: 0.0,
            },
            decision: Decision::Inconclusive,
            baseline_coverage: compare::coverage(&base_counts),
            candidate_coverage: compare::coverage(counts),
        },
        None => compare::compare(&base_counts, counts, rules),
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

fn verdict_counts(rows: &[TrialResult]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for row in rows {
        *counts.entry(format!("{:?}", row.verdict)).or_insert(0) += 1;
    }
    counts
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
    let _ = writeln!(
        out,
        "Pass rate {:.3} (interval {:.3} to {:.3}). Coverage {:.3}.\n",
        summary.pass_rate.point, summary.pass_rate.low, summary.pass_rate.high, summary.coverage
    );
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
    format!(
        "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Eval run {id}</title>\
         <style>body{{font-family:sans-serif;margin:2em}}table{{border-collapse:collapse}}\
         td,th{{border:1px solid #ccc;padding:4px 8px;text-align:left}}</style></head>\n\
         <body><h1>Eval run {id}</h1><p>Pass rate {point:.3} (interval {low:.3} to {high:.3}), coverage {coverage:.3}.</p>\n{body}</body></html>\n",
        id = html(summary.run_id),
        point = summary.pass_rate.point,
        low = summary.pass_rate.low,
        high = summary.pass_rate.high,
        coverage = summary.coverage,
    )
}

/// Lists the SHA-256 of every file in the run record, except the manifest, the viewer and the regrades.
fn write_manifest(run_dir: &Path) -> Result<()> {
    let mut files = BTreeMap::new();
    inputs::walk_files(run_dir, &mut |relative: &str, path: &Path| {
        let regrade = relative.starts_with(&format!("{}/", layout::REGRADES_DIR));
        if relative != layout::MANIFEST_SHA256 && relative != layout::VIEWER_HTML && !regrade {
            files.insert(relative.to_owned(), sha256_file(path)?);
        }
        Ok(())
    })?;
    let text: String = files
        .iter()
        .map(|(path, digest)| format!("{digest}  {path}\n"))
        .collect();
    fs::write(run_dir.join(layout::MANIFEST_SHA256), text)?;
    Ok(())
}

/// The hash that `evals/baselines.toml` pins. It covers the run and result records, the input trees and the trial evidence.
/// It leaves out the report files, which a re-render rewrites.
fn content_hash(run_dir: &Path) -> Result<String> {
    let trials = format!("{}/", layout::TRIALS_DIR);
    let store = format!("{}/", layout::INPUTS_DIR);
    let mut files = BTreeMap::new();
    inputs::walk_files(run_dir, &mut |relative: &str, path: &Path| {
        if relative == layout::RUN_JSON
            || relative == layout::RESULTS_JSONL
            || relative.starts_with(&trials)
            || relative.starts_with(&store)
        {
            files.insert(relative.to_owned(), sha256_file(path)?);
        }
        Ok(())
    })?;
    let mut hasher = Sha256::new();
    for (relative, digest) in &files {
        hasher.update(relative.as_bytes());
        hasher.update([0]);
        hasher.update(digest.as_bytes());
        hasher.update([b'\n']);
    }
    Ok(inputs::hex(&hasher.finalize()))
}

fn sha256_file(path: &Path) -> Result<String> {
    Ok(inputs::hex(&Sha256::digest(fs::read(path)?)))
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let mut rows = Vec::new();
    for line in fs::read_to_string(path)?
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        rows.push(serde_json::from_str(line)?);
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
}
