//! Which of a task's verification commands run, given the task's stored assignment profile.
//!
//! The selection is a pure function of the profile, the contract's checks and the project's
//! focus marks, so one table covers every profile state. The engine verifier records the result
//! on each run.

use crate::assignment_profile::AssignmentProfile;

/// The commands one verification run executes, and why that set is what the profile requires.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerificationSelection {
    pub commands: Vec<Vec<String>>,
    pub reason: &'static str,
}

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
            reason: "tests not required",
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

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| (*part).to_owned()).collect()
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
