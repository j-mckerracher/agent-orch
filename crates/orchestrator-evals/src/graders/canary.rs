//! `canary.*` checks. They search the raw sinks for the trial's canary, including encoded forms.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: canary")
}
