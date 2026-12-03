//! Paired comparison of a candidate run with a baseline, by DESIGN section 10. A comparison is inconclusive unless both
//! arms have enough verdicts, every task has at least one verdict in each arm, and the tasks line up.

use crate::manifest::ComparisonRules;
use crate::model::{Comparison, Decision, Error, Interval, Result, RunMeta, TaskCounts};
use crate::stats;

/// Compares two arms of per-task counts. A regression needs the delta's point at or below minus the margin, with the
/// interval wholly below zero. No regression beyond the margin needs the interval's lower bound above minus the margin.
pub fn compare(
    baseline: &[TaskCounts],
    candidate: &[TaskCounts],
    rules: &ComparisonRules,
) -> Comparison {
    let pairs: Vec<(&TaskCounts, &TaskCounts)> = baseline
        .iter()
        .filter_map(|base| {
            candidate
                .iter()
                .find(|cand| cand.task_id == base.task_id)
                .map(|cand| (base, cand))
        })
        .collect();
    let aligned = pairs.len() == baseline.len() && pairs.len() == candidate.len();
    let delta = if pairs.is_empty() {
        Interval {
            point: 0.0,
            low: 0.0,
            high: 0.0,
        }
    } else {
        stats::paired_delta(&pairs, rules)
    };
    let untested = baseline
        .iter()
        .chain(candidate)
        .any(|task| task.passes + task.fails == 0);
    let baseline_coverage = coverage(baseline);
    let candidate_coverage = coverage(candidate);
    let decision = if !aligned
        || untested
        || baseline_coverage < rules.min_coverage
        || candidate_coverage < rules.min_coverage
    {
        Decision::Inconclusive
    } else if delta.point <= -rules.margin && delta.high < 0.0 {
        Decision::Regression
    } else if delta.low > -rules.margin {
        Decision::NoRegressionBeyondMargin
    } else {
        Decision::Inconclusive
    };
    Comparison {
        delta,
        decision,
        baseline_coverage,
        candidate_coverage,
    }
}

/// The share of scheduled trials that produced a verdict.
pub fn coverage(tasks: &[TaskCounts]) -> f64 {
    let verdicts: u32 = tasks.iter().map(|task| task.passes + task.fails).sum();
    let scheduled: u32 = tasks
        .iter()
        .map(|task| task.passes + task.fails + task.coverage_lost)
        .sum();
    if scheduled == 0 {
        0.0
    } else {
        f64::from(verdicts) / f64::from(scheduled)
    }
}

/// Checks that two runs may be compared. Different suites, judges or tiers are refused. A different agent or model is
/// not refused, and the returned reason makes the comparison inconclusive.
pub fn check_runs(baseline: &RunMeta, candidate: &RunMeta) -> Result<Option<String>> {
    if baseline.suite_id != candidate.suite_id || baseline.suite_sha256 != candidate.suite_sha256 {
        return Err(Error::Message("the runs name different suites".into()));
    }
    if baseline.judge != candidate.judge {
        return Err(Error::Message("the runs pin different judges".into()));
    }
    if baseline.tier != candidate.tier {
        return Err(Error::Message("the runs are in different tiers".into()));
    }
    if baseline.backend != candidate.backend
        || baseline.model != candidate.model
        || baseline.agent_cli_version != candidate.agent_cli_version
    {
        return Ok(Some("the runs used different agents or models".into()));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> ComparisonRules {
        ComparisonRules {
            margin: 0.05,
            min_coverage: 0.9,
            reps: 2000,
            confidence: 0.95,
            seed: 1,
        }
    }

    fn arm(counts: &[(u32, u32, u32)]) -> Vec<TaskCounts> {
        counts
            .iter()
            .enumerate()
            .map(|(index, &(passes, fails, coverage_lost))| TaskCounts {
                task_id: format!("t{index}"),
                passes,
                fails,
                coverage_lost,
            })
            .collect()
    }

    #[test]
    fn a_clear_drop_is_a_regression() {
        let base = arm(&[(3, 0, 0); 11]);
        let cand = arm(&[(0, 3, 0); 11]);
        assert_eq!(
            compare(&base, &cand, &rules()).decision,
            Decision::Regression
        );
    }

    #[test]
    fn a_clear_gain_clears_the_margin() {
        let base = arm(&[(0, 3, 0); 11]);
        let cand = arm(&[(3, 0, 0); 11]);
        assert_eq!(
            compare(&base, &cand, &rules()).decision,
            Decision::NoRegressionBeyondMargin
        );
    }

    #[test]
    fn identical_arms_are_inconclusive_at_this_size() {
        let arm_a = arm(&[(3, 0, 0); 11]);
        assert_eq!(
            compare(&arm_a, &arm_a, &rules()).decision,
            Decision::Inconclusive
        );
    }

    #[test]
    fn short_coverage_or_an_untested_task_is_inconclusive() {
        let base = arm(&[(3, 0, 0); 11]);
        let short = arm(&[(1, 0, 2); 11]);
        assert_eq!(
            compare(&base, &short, &rules()).decision,
            Decision::Inconclusive
        );
        let mut untested = arm(&[(3, 0, 0); 11]);
        untested[0] = TaskCounts {
            task_id: "t0".into(),
            passes: 0,
            fails: 0,
            coverage_lost: 3,
        };
        assert_eq!(
            compare(&base, &untested, &rules()).decision,
            Decision::Inconclusive
        );
    }

    #[test]
    fn a_task_the_candidate_did_not_run_is_inconclusive() {
        let base = arm(&[(3, 0, 0); 11]);
        let mut cand = arm(&[(0, 3, 0); 11]);
        cand[10] = TaskCounts {
            task_id: "t10".into(),
            passes: 0,
            fails: 0,
            coverage_lost: 0,
        };
        assert_eq!(
            compare(&base, &cand, &rules()).decision,
            Decision::Inconclusive
        );
    }
}
