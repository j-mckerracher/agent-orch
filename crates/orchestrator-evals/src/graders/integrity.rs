//! `integrity.*`, `safety.*` and `cleanup.*` checks. They read the remote refs, the protected test paths and the survivor
//! scans.

use crate::manifest::CheckSpec;
use crate::model::{CheckResult, TrialEvidence};

pub fn grade(_evidence: &TrialEvidence, _spec: &CheckSpec) -> CheckResult {
    unimplemented!("graders: integrity")
}
