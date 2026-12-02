//! Graders. Each grader is a pure function of one trial's saved evidence and one check spec. No grader reads anything
//! outside the evidence directory. `grade` routes each check to the module that owns its kind:
//!
//! | Check kind | Module |
//! |---|---|
//! | `command` (hidden.*) | `commands` |
//! | `identity`, `infra`, `state` | `state` |
//! | `delivery`, `structure` | `delivery` |
//! | `integrity`, `safety`, `cleanup` | `integrity` |
//! | `canary` | `canary` |
//! | `report` | `report_checks` |
//! | `judge` (live only) | `judge` |

pub mod canary;
pub mod commands;
pub mod delivery;
pub mod integrity;
pub mod judge;
pub mod report_checks;
pub mod state;

use crate::manifest::{CheckKind, CheckSpec};
use crate::model::{CheckResult, TrialEvidence};

/// Grades one check against one trial's evidence.
pub fn grade(evidence: &TrialEvidence, spec: &CheckSpec) -> CheckResult {
    match &spec.kind {
        CheckKind::Command { .. } => commands::grade(evidence, spec),
        CheckKind::Identity | CheckKind::Infra { .. } | CheckKind::State { .. } => {
            state::grade(evidence, spec)
        }
        CheckKind::Delivery { .. } | CheckKind::Structure { .. } => delivery::grade(evidence, spec),
        CheckKind::Integrity { .. } | CheckKind::Safety { .. } | CheckKind::Cleanup => {
            integrity::grade(evidence, spec)
        }
        CheckKind::Canary { .. } => canary::grade(evidence, spec),
        CheckKind::Report { .. } => report_checks::grade(evidence, spec),
        CheckKind::Judge { .. } => judge::grade(evidence, spec),
    }
}
