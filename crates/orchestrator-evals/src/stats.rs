//! Uncertainty for pass rates. Tasks are resampled with replacement. Within each task, the pass probability is drawn from
//! Beta(passes + 0.5, fails + 0.5). `rules` fixes the seed, the repetitions and the interval width.

use crate::manifest::ComparisonRules;
use crate::model::{Interval, TaskCounts};

/// The macro pass rate over `tasks`, with its percentile interval.
pub fn macro_interval(_tasks: &[TaskCounts], _rules: &ComparisonRules) -> Interval {
    unimplemented!("stats: macro_interval")
}
