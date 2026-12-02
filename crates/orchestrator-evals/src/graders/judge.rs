//! `judge.*` checks. Live tier only. A pinned judge model reads the evidence against a rubric and returns strict JSON.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: judge")
}
