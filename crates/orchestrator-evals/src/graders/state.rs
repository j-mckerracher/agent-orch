//! `identity.*`, `infra.*` and `state.*` checks. They read the trial record and the task state history.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: state")
}
