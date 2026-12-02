//! `report.*` checks. They test a worker report for the anchors that name the right component.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: report_checks")
}
