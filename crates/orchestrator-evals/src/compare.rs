//! Paired comparison of a candidate arm with a baseline arm. The delta interval resamples the same task indices in both
//! arms. DESIGN.md section 10 defines the decision rule.

use crate::manifest::ComparisonRules;
use crate::model::{Comparison, TaskCounts};

pub fn compare(
    _baseline: &[TaskCounts],
    _candidate: &[TaskCounts],
    _rules: &ComparisonRules,
) -> Comparison {
    unimplemented!("compare: compare")
}
