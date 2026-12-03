//! Bootstrap intervals. A task's pass probability is Beta(passes + 1/2, fails + 1/2). A resample draws tasks with
//! replacement, draws each task's probability from its Beta, and takes the macro mean. A paired resample reuses one set
//! of task indices for both arms.

use crate::compare;
use crate::manifest::ComparisonRules;
use crate::model::{Decision, Error, Interval, Result, TaskCounts};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The prior count that each outcome gets, so a task with no failures keeps a bounded interval.
const PRIOR: f64 = 0.5;

/// SplitMix64. A run records its seed, so the same inputs give the same interval.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A uniform value in [0, 1).
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    fn index(&mut self, len: usize) -> usize {
        (self.next_u64() % len as u64) as usize
    }

    fn normal(&mut self) -> f64 {
        let u1 = self.unit().max(f64::MIN_POSITIVE);
        let u2 = self.unit();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Marsaglia and Tsang's method. A shape below one uses the boost identity.
    fn gamma(&mut self, shape: f64) -> f64 {
        if shape < 1.0 {
            let boost = self.unit().max(f64::MIN_POSITIVE).powf(1.0 / shape);
            return self.gamma(shape + 1.0) * boost;
        }
        let d = shape - 1.0 / 3.0;
        let c = 1.0 / (9.0 * d).sqrt();
        loop {
            let x = self.normal();
            let v = (1.0 + c * x).powi(3);
            if v <= 0.0 {
                continue;
            }
            let u = self.unit();
            if u < 1.0 - 0.0331 * x.powi(4) || u.ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
                return d * v;
            }
        }
    }

    fn beta(&mut self, a: f64, b: f64) -> f64 {
        let x = self.gamma(a);
        let y = self.gamma(b);
        x / (x + y)
    }
}

/// One task's posterior mean pass probability.
fn posterior_mean(task: &TaskCounts) -> f64 {
    (f64::from(task.passes) + PRIOR)
        / (f64::from(task.passes) + f64::from(task.fails) + 2.0 * PRIOR)
}

/// The macro pass rate over tasks, with its percentile interval from hierarchical resampling. `None` when there are no tasks,
/// because a mean over nothing has no value.
pub fn macro_interval(tasks: &[TaskCounts], rules: &ComparisonRules) -> Option<Interval> {
    if tasks.is_empty() {
        return None;
    }
    let point = mean(tasks.iter().map(posterior_mean));
    let mut rng = Rng::new(rules.seed);
    let mut draws = Vec::with_capacity(rules.reps as usize);
    for _ in 0..rules.reps {
        let mut total = 0.0;
        for _ in 0..tasks.len() {
            let task = &tasks[rng.index(tasks.len())];
            total += rng.beta(
                f64::from(task.passes) + PRIOR,
                f64::from(task.fails) + PRIOR,
            );
        }
        draws.push(total / tasks.len() as f64);
    }
    Some(interval(point, draws, rules.confidence))
}

/// A single unit's pass probability as the posterior mean of Beta(passes + 1/2, fails + 1/2), with its percentile
/// interval. The `rules.reps` draws use `rules.seed`, so the same counts give the same interval.
pub fn beta_interval(passes: u32, fails: u32, rules: &ComparisonRules) -> Interval {
    let (alpha, beta) = (f64::from(passes) + PRIOR, f64::from(fails) + PRIOR);
    let point = alpha / (alpha + beta);
    let mut rng = Rng::new(rules.seed);
    let mut draws = Vec::with_capacity(rules.reps as usize);
    for _ in 0..rules.reps {
        draws.push(rng.beta(alpha, beta));
    }
    interval(point, draws, rules.confidence)
}

/// The median and 90th percentile of a sample, with its size. `spread` computes them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Spread {
    /// The number of values in the sample.
    pub n: usize,
    /// The median.
    pub median: f64,
    /// The 90th percentile.
    pub p90: f64,
}

/// The median and 90th percentile of `values`, or `None` when it is empty. The median is the middle value, or the mean
/// of the two middle values when the count is even. The 90th percentile interpolates linearly at rank `0.9 * (n - 1)` of
/// the sorted values.
pub fn spread(values: &[f64]) -> Option<Spread> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    Some(Spread {
        n: sorted.len(),
        median: quantile(&sorted, 0.5),
        p90: quantile(&sorted, 0.9),
    })
}

/// The macro difference, candidate minus baseline, over paired tasks. Both arms resample the same task indices.
pub fn paired_delta(pairs: &[(&TaskCounts, &TaskCounts)], rules: &ComparisonRules) -> Interval {
    let point = mean(
        pairs
            .iter()
            .map(|(base, cand)| posterior_mean(cand) - posterior_mean(base)),
    );
    let mut rng = Rng::new(rules.seed);
    let mut draws = Vec::with_capacity(rules.reps as usize);
    for _ in 0..rules.reps {
        let mut total = 0.0;
        for _ in 0..pairs.len() {
            let (base, cand) = pairs[rng.index(pairs.len())];
            let candidate = rng.beta(
                f64::from(cand.passes) + PRIOR,
                f64::from(cand.fails) + PRIOR,
            );
            let baseline = rng.beta(
                f64::from(base.passes) + PRIOR,
                f64::from(base.fails) + PRIOR,
            );
            total += candidate - baseline;
        }
        draws.push(total / pairs.len() as f64);
    }
    interval(point, draws, rules.confidence)
}

/// The smallest uniform drop in every task's pass probability that the comparison detects as a regression with at least
/// 80% power, for `tasks` tasks of `trials` trials each. Each base rate in {0.5, 0.7, 0.9} is tried, and the largest
/// limit is returned.
// shortcut: 200 simulated comparisons with 1000 resamples each, so the limit is only good to about 0.01.
pub fn detection_limit(tasks: usize, trials: u32, rules: &ComparisonRules) -> f64 {
    const BASE_RATES: [f64; 3] = [0.5, 0.7, 0.9];
    const POWER: f64 = 0.8;
    const SIMULATIONS: u32 = 200;
    const BISECTIONS: u32 = 14;
    let simulated = ComparisonRules {
        reps: 1000,
        ..rules.clone()
    };
    BASE_RATES
        .iter()
        .map(|&base| {
            let (mut low, mut high) = (0.0, 1.0);
            for _ in 0..BISECTIONS {
                let middle = (low + high) / 2.0;
                if detection_power(tasks, trials, base, middle, SIMULATIONS, &simulated) >= POWER {
                    high = middle;
                } else {
                    low = middle;
                }
            }
            high
        })
        .fold(0.0, f64::max)
}

/// The share of simulated comparisons that report a regression when every task's pass probability drops by `drop`.
fn detection_power(
    tasks: usize,
    trials: u32,
    base: f64,
    drop: f64,
    simulations: u32,
    rules: &ComparisonRules,
) -> f64 {
    let mut rng = Rng::new(rules.seed);
    let mut detected = 0u32;
    for _ in 0..simulations {
        let baseline = simulated_counts(tasks, trials, base, &mut rng);
        let candidate = simulated_counts(tasks, trials, (base - drop).max(0.0), &mut rng);
        if compare::compare(&baseline, &candidate, rules).decision == Decision::Regression {
            detected += 1;
        }
    }
    f64::from(detected) / f64::from(simulations)
}

/// Binomial counts for `tasks` tasks of `trials` trials each, at pass probability `p`.
fn simulated_counts(tasks: usize, trials: u32, p: f64, rng: &mut Rng) -> Vec<TaskCounts> {
    let mut counts = Vec::with_capacity(tasks);
    for index in 0..tasks {
        let mut passes = 0;
        for _ in 0..trials {
            if rng.unit() < p {
                passes += 1;
            }
        }
        counts.push(TaskCounts {
            task_id: format!("t{index}"),
            passes,
            fails: trials - passes,
            coverage_lost: 0,
        });
    }
    counts
}

fn interval(point: f64, mut draws: Vec<f64>, confidence: f64) -> Interval {
    draws.sort_by(f64::total_cmp);
    let tail = (1.0 - confidence) / 2.0;
    Interval {
        point,
        low: quantile(&draws, tail),
        high: quantile(&draws, 1.0 - tail),
    }
}

/// The linearly interpolated `q` quantile of sorted values. `sorted` must not be empty.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    let position = q * (sorted.len() - 1) as f64;
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    sorted[lower] + (sorted[upper] - sorted[lower]) * (position - lower as f64)
}

fn mean(values: impl Iterator<Item = f64>) -> f64 {
    let (sum, count) = values.fold((0.0, 0usize), |(sum, count), value| {
        (sum + value, count + 1)
    });
    if count == 0 {
        0.0
    } else {
        sum / count as f64
    }
}

#[derive(Deserialize)]
struct VectorFile {
    cases: Vec<Case>,
}

/// One known-answer case. Each arm is a list of `[passes, fails, coverage_lost]` per task.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Case {
    Macro {
        name: String,
        tasks: Vec<[u32; 3]>,
        rules: ComparisonRules,
        point: f64,
        low: f64,
        high: f64,
        tolerance: f64,
    },
    Compare {
        name: String,
        baseline: Vec<[u32; 3]>,
        candidate: Vec<[u32; 3]>,
        rules: ComparisonRules,
        decision: Decision,
    },
}

/// Checks the known-answer vectors in `evals/stats-vectors.json` against this code.
pub fn check_vectors(evals_dir: &Path) -> Result<()> {
    let path = evals_dir.join("stats-vectors.json");
    let text = std::fs::read_to_string(&path)?;
    let file: VectorFile =
        serde_json::from_str(&text).map_err(|error| Error::parse(path.display(), error))?;
    for case in file.cases {
        match case {
            Case::Macro {
                name,
                tasks,
                rules,
                point,
                low,
                high,
                tolerance,
            } => {
                let got = macro_interval(&counts(&tasks), &rules)
                    .ok_or_else(|| Error::Message(format!("stats vector {name}: no tasks")))?;
                let close = |actual: f64, expected: f64| (actual - expected).abs() <= tolerance;
                if !(close(got.point, point) && close(got.low, low) && close(got.high, high)) {
                    return Err(Error::Message(format!(
                        "stats vector {name}: got {got:?}, expected point {point}, low {low}, high {high}"
                    )));
                }
            }
            Case::Compare {
                name,
                baseline,
                candidate,
                rules,
                decision,
            } => {
                let got =
                    compare::compare(&counts(&baseline), &counts(&candidate), &rules).decision;
                if got != decision {
                    return Err(Error::Message(format!(
                        "stats vector {name}: got {got:?}, expected {decision:?}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn counts(arms: &[[u32; 3]]) -> Vec<TaskCounts> {
    arms.iter()
        .enumerate()
        .map(|(index, [passes, fails, lost])| TaskCounts {
            task_id: format!("t{index}"),
            passes: *passes,
            fails: *fails,
            coverage_lost: *lost,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posterior_mean_is_the_beta_mean() {
        let task = TaskCounts {
            task_id: "a".into(),
            passes: 3,
            fails: 0,
            coverage_lost: 0,
        };
        assert!((posterior_mean(&task) - 0.875).abs() < 1e-12);
    }

    #[test]
    fn quantile_interpolates_between_order_statistics() {
        assert_eq!(quantile(&[0.0, 1.0], 0.25), 0.25);
    }

    #[test]
    fn beta_draws_have_the_beta_mean() {
        let mut rng = Rng::new(7);
        let draws = 20_000;
        let mean = (0..draws).map(|_| rng.beta(3.5, 0.5)).sum::<f64>() / f64::from(draws);
        assert!((mean - 0.875).abs() < 0.01);
    }

    #[test]
    fn spread_takes_the_middle_value_and_the_interpolated_90th_percentile() {
        let odd = spread(&[5.0, 1.0, 3.0]);
        assert!(odd.is_some_and(|s| s.n == 3 && s.median == 3.0 && (s.p90 - 4.6).abs() < 1e-9));
        let even = spread(&[4.0, 1.0, 3.0, 2.0]);
        assert!(even.is_some_and(|s| s.n == 4 && s.median == 2.5 && (s.p90 - 3.7).abs() < 1e-9));
        assert!(spread(&[]).is_none());
    }

    #[test]
    fn beta_interval_has_width_and_a_point_below_one_after_three_passes() {
        let rules = ComparisonRules {
            margin: 0.05,
            min_coverage: 0.8,
            reps: 2_000,
            confidence: 0.95,
            seed: 7,
        };
        let ci = beta_interval(3, 0, &rules);
        assert!(ci.high - ci.low > 0.0);
        assert!(ci.point < 1.0);
    }
}
