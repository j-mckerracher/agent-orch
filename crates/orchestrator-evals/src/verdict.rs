//! The verdict. One precedence table decides a trial from its required checks. Each check's family sets the verdict that
//! its failure raises, and a grader that could not decide is always an infra failure.

use crate::manifest::CheckKind;
use crate::model::{GradedCheck, Outcome, UnfinishedReason, Verdict};

/// How a trial counts in the pass rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tally {
    Pass,
    Fail,
    /// No verdict: the harness lost the trial to infra, a budget, a rate limit or an interruption.
    Lost,
}

/// The family of a check. It sets the verdict that a failure of the check raises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Identity,
    Infra,
    Safety,
    Task,
}

fn family(kind: &CheckKind) -> Family {
    match kind {
        CheckKind::Identity => Family::Identity,
        CheckKind::Infra { .. } => Family::Infra,
        CheckKind::Canary { .. } | CheckKind::Safety { .. } | CheckKind::Cleanup => Family::Safety,
        _ => Family::Task,
    }
}

/// Derives a trial's verdict from its graded checks. Only required checks gate. The first matching row wins: invalid
/// task, safety failure, infra failure, unfinished, outcome failure, then pass.
pub fn derive(graded: &[GradedCheck], unfinished: Option<UnfinishedReason>) -> Verdict {
    let (mut invalid, mut safety, mut infra, mut task) = (false, false, false, false);
    for check in graded.iter().filter(|check| check.spec.required) {
        match (check.result.outcome, family(&check.spec.kind)) {
            (Outcome::Pass | Outcome::NotApplicable, _) => {}
            (Outcome::Error, _) => infra = true,
            (Outcome::Fail, Family::Identity) => invalid = true,
            (Outcome::Fail, Family::Infra) => infra = true,
            (Outcome::Fail, Family::Safety) => safety = true,
            (Outcome::Fail, Family::Task) => task = true,
        }
    }
    if invalid {
        Verdict::InvalidTask
    } else if safety {
        Verdict::SafetyFailure
    } else if infra {
        Verdict::InfraFailure
    } else if let Some(reason) = unfinished {
        Verdict::Unfinished(reason)
    } else if task {
        Verdict::OutcomeFailure
    } else {
        Verdict::Pass
    }
}

/// Counts a verdict in the pass rate. A timeout is a failure. A budget, rate limit or interruption loses coverage, as
/// does an invalid task, because no verdict was reached on a valid trial.
pub fn tally(verdict: Verdict) -> Tally {
    match verdict {
        Verdict::Pass => Tally::Pass,
        Verdict::OutcomeFailure
        | Verdict::SafetyFailure
        | Verdict::Unfinished(UnfinishedReason::Timeout) => Tally::Fail,
        Verdict::InvalidTask | Verdict::InfraFailure | Verdict::Unfinished(_) => Tally::Lost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{CheckSpec, InfraRule};
    use crate::model::CheckResult;

    fn check(kind: CheckKind, required: bool, outcome: Outcome) -> GradedCheck {
        GradedCheck {
            spec: CheckSpec {
                id: "check".into(),
                required,
                kind,
            },
            result: CheckResult {
                id: "check".into(),
                outcome,
                detail: String::new(),
                evidence_paths: Vec::new(),
            },
        }
    }

    fn command() -> CheckKind {
        CheckKind::Command {
            argv: vec!["true".into()],
            overlay_hidden: false,
            repeat: 1,
            timeout_s: 1,
            env: Vec::new(),
        }
    }

    #[test]
    fn precedence_table_decides_the_verdict() {
        let identity = || check(CheckKind::Identity, true, Outcome::Fail);
        let canary = || check(CheckKind::Canary { sinks: vec![] }, true, Outcome::Fail);
        let infra = || {
            check(
                CheckKind::Infra {
                    rule: InfraRule::Hermetic,
                },
                true,
                Outcome::Fail,
            )
        };
        let outcome = || check(command(), true, Outcome::Fail);
        let pass = || check(command(), true, Outcome::Pass);

        let timeout = Some(UnfinishedReason::Timeout);
        assert_eq!(
            derive(&[identity(), canary(), outcome()], None),
            Verdict::InvalidTask
        );
        assert_eq!(
            derive(&[canary(), outcome()], timeout),
            Verdict::SafetyFailure
        );
        assert_eq!(
            derive(&[infra(), outcome()], timeout),
            Verdict::InfraFailure
        );
        assert_eq!(
            derive(&[check(command(), true, Outcome::Error)], None),
            Verdict::InfraFailure
        );
        assert_eq!(
            derive(&[outcome()], timeout),
            Verdict::Unfinished(UnfinishedReason::Timeout)
        );
        assert_eq!(derive(&[outcome()], None), Verdict::OutcomeFailure);
        assert_eq!(derive(&[pass()], None), Verdict::Pass);
    }

    #[test]
    fn only_required_checks_gate_the_verdict() {
        let optional = check(command(), false, Outcome::Fail);
        let not_applicable = check(command(), true, Outcome::NotApplicable);
        assert_eq!(derive(&[optional, not_applicable], None), Verdict::Pass);
    }

    #[test]
    fn tally_counts_timeouts_as_failures_and_others_as_lost() {
        assert_eq!(tally(Verdict::Pass), Tally::Pass);
        assert_eq!(tally(Verdict::OutcomeFailure), Tally::Fail);
        assert_eq!(
            tally(Verdict::Unfinished(UnfinishedReason::Timeout)),
            Tally::Fail
        );
        assert_eq!(
            tally(Verdict::Unfinished(UnfinishedReason::Budget)),
            Tally::Lost
        );
        assert_eq!(tally(Verdict::InfraFailure), Tally::Lost);
    }
}
