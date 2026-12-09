//! Which of a task's verification commands run, given the task's stored assignment profile.
//!
//! The selection is a pure function of the profile, the contract's checks and the project's
//! focus marks, so one table covers every profile state. The engine verifier records the result
//! on each run.

use serde_json::Value;

use crate::assignment_profile::{AssignmentProfile, DecisionReference, TaskAssignment};

/// The commands one verification run executes, and why that set is what the profile requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationSelection {
    pub commands: Vec<Vec<String>>,
    pub reason: &'static str,
}

/// Why a run executes no check when its profile requires none.
pub const TESTS_NOT_REQUIRED: &str = "tests not required";

const FULL_SET: &str = "full command set";
const SMALL_WITHOUT_FOCUS: &str = "small task with no focused check: full command set";
const UNRECORDED_PROFILE: &str = "no profile recorded: provisional standard, full command set";

/// Chooses the contract's `checks` that `profile` requires.
///
/// `docs-only` runs none. `small` runs the `focused` checks, or every check when no mark matches
/// one. `standard` and `high-risk` run every check. A task with no recorded profile is
/// provisional `standard`, so it runs every check too and is never weaker than that.
pub fn select_verification_commands(
    profile: Option<AssignmentProfile>,
    checks: &[Vec<String>],
    focused: &[Vec<String>],
) -> VerificationSelection {
    match profile {
        Some(AssignmentProfile::DocsOnly) => VerificationSelection {
            commands: Vec::new(),
            reason: TESTS_NOT_REQUIRED,
        },
        Some(AssignmentProfile::Small) => {
            let commands: Vec<Vec<String>> = checks
                .iter()
                .filter(|check| focused.contains(check))
                .cloned()
                .collect();
            if commands.is_empty() {
                every_check(checks, SMALL_WITHOUT_FOCUS)
            } else {
                VerificationSelection {
                    commands,
                    reason: "small task: focused checks",
                }
            }
        }
        Some(AssignmentProfile::Standard | AssignmentProfile::HighRisk) => {
            every_check(checks, FULL_SET)
        }
        None => every_check(checks, UNRECORDED_PROFILE),
    }
}

fn every_check(checks: &[Vec<String>], reason: &'static str) -> VerificationSelection {
    VerificationSelection {
        commands: checks.to_vec(),
        reason,
    }
}

/// Whether a passed run may stand as delivery evidence for `task_id`.
///
/// A run that executed a command proves its result. A run that executed none proves no test
/// result, so it stands only when the task's admitted decision is `docs-only`, the run was judged
/// `docs-only` (an escalated run, or one whose change set could not be read, records a higher
/// profile), and the run cites exactly that decision. Fails closed: a missing decision, another
/// profile, or a missing or stale citation all refuse.
pub fn run_admits_delivery(
    task_id: &str,
    assignment: Option<&TaskAssignment>,
    details: &Value,
) -> bool {
    let Some(commands) = details["commands"].as_array() else {
        return false;
    };
    if !commands.is_empty() {
        return true;
    }
    let Some(assignment) = assignment else {
        return false;
    };
    let judged = serde_json::from_value::<Option<AssignmentProfile>>(
        details["selection"]["profile"].clone(),
    );
    assignment.profile() == AssignmentProfile::DocsOnly
        && judged.is_ok_and(|profile| profile == Some(AssignmentProfile::DocsOnly))
        && serde_json::from_value::<DecisionReference>(details["selection"]["decision"].clone())
            .is_ok_and(|cited| cited == assignment.reference(task_id))
}

/// Whether the recorded status and evidence together admit delivery.
pub fn status_admits_delivery(
    status: &str,
    task_id: &str,
    assignment: Option<&TaskAssignment>,
    details: &Value,
) -> bool {
    let commands = details["commands"].as_array();
    match status {
        "passed" => run_admits_delivery(task_id, assignment, details),
        "not_run" if commands.is_some_and(Vec::is_empty) => {
            run_admits_delivery(task_id, assignment, details)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
    }

    #[test]
    fn not_run_is_fail_closed_without_an_admitted_docs_decision() {
        let empty = serde_json::json!({"commands": [], "selection": {"reason": "no verification gate configured"}});
        assert!(!run_admits_delivery("task", None, &empty));
        assert!(!status_admits_delivery("not_run", "task", None, &empty));
        assert!(!status_admits_delivery("passed", "task", None, &empty));
        assert!(!run_admits_delivery("task", None, &serde_json::json!({})));
        let commands = serde_json::json!({"commands": [{"status": "Passed"}]});
        assert!(!status_admits_delivery("not_run", "task", None, &commands));
        assert!(status_admits_delivery("passed", "task", None, &commands));
    }

    #[test]
    fn each_profile_state_selects_the_checks_its_obligation_requires() {
        let cargo = argv(&["cargo", "test"]);
        let npm = argv(&["npm", "test"]);
        let checks = vec![cargo, npm.clone()];
        let stale = vec![argv(&["make", "lint"])];
        let cases: [(
            Option<AssignmentProfile>,
            Vec<Vec<String>>,
            Vec<Vec<String>>,
            &str,
        ); 12] = [
            (None, vec![], checks.clone(), UNRECORDED_PROFILE),
            (None, vec![npm.clone()], checks.clone(), UNRECORDED_PROFILE),
            (
                Some(AssignmentProfile::DocsOnly),
                vec![],
                vec![],
                "tests not required",
            ),
            (
                Some(AssignmentProfile::DocsOnly),
                vec![npm.clone()],
                vec![],
                "tests not required",
            ),
            (
                Some(AssignmentProfile::Small),
                vec![npm.clone()],
                vec![npm.clone()],
                "small task: focused checks",
            ),
            (
                Some(AssignmentProfile::Small),
                checks.clone(),
                checks.clone(),
                "small task: focused checks",
            ),
            (
                Some(AssignmentProfile::Small),
                vec![],
                checks.clone(),
                SMALL_WITHOUT_FOCUS,
            ),
            (
                Some(AssignmentProfile::Small),
                stale,
                checks.clone(),
                SMALL_WITHOUT_FOCUS,
            ),
            (
                Some(AssignmentProfile::Standard),
                vec![],
                checks.clone(),
                FULL_SET,
            ),
            (
                Some(AssignmentProfile::Standard),
                vec![npm.clone()],
                checks.clone(),
                FULL_SET,
            ),
            (
                Some(AssignmentProfile::HighRisk),
                vec![],
                checks.clone(),
                FULL_SET,
            ),
            (
                Some(AssignmentProfile::HighRisk),
                vec![npm],
                checks.clone(),
                FULL_SET,
            ),
        ];
        for (profile, focused, commands, reason) in cases {
            assert_eq!(
                select_verification_commands(profile, &checks, &focused),
                VerificationSelection { commands, reason },
                "profile {profile:?} with focus {focused:?}"
            );
        }
    }
}
