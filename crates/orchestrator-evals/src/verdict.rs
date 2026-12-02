//! Verdict precedence. The first matching rule wins: `invalid_task`, `safety_failure`, `infra_failure`, `unfinished`,
//! `outcome_failure`, then `pass`. A check's family, set by its `CheckKind`, decides which rule it can trigger.

use crate::model::{GradedCheck, UnfinishedReason, Verdict};

pub fn derive(_graded: &[GradedCheck], _unfinished: Option<UnfinishedReason>) -> Verdict {
    unimplemented!("verdict: derive")
}
