//! `delivery.*` and `structure.*` checks. They read the delivered patch, the git and gh call logs, and the changed paths.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: delivery")
}
