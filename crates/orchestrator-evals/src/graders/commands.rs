//! `hidden.*` checks. Each runs a command on the delivered tree, with the hidden tests overlaid when the spec asks.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: commands")
}
