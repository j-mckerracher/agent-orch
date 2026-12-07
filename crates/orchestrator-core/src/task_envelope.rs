//! The envelope a task proposed from chat is checked against (DPES-1105).
//!
//! A `task.propose` action asks the app to create a task. The agent chooses the
//! objective, kind, agent, delivery, dependencies and attempt limits, and each is
//! checked by the contract. Autonomy and verification never come from the agent:
//! [`task_proposal`] takes both from the envelope, so chat can never raise them.
//! The envelope is least-authority; [`task_envelope_for`] widens it only from a
//! project's defaults and the `chat_pr_delivery` setting. A permission above Auto
//! is not an envelope field; it is refused from autonomous runs by
//! `autonomy_check` and shown on the card.
//! A refused proposal gets a [`Denial`] key and never reaches the user as an
//! approvable card.
//!
//! Design: `docs/design/orchestrator-actions.md`.

use crate::authorization::Authorization;
use crate::contract::{
    validate_proposal, AutonomyPolicy, CloudOverflowConsent, DeliveryPolicy, ExecutionTarget,
    TaskKind, TaskProposal, Validation, VerificationPolicy,
};
use crate::landing::MergeRefusal;
use crate::orchestrator_action::ProposeTask;
use crate::project_mode::ProjectDefaults;

/// `error_code` of a proposal the envelope refused.
pub const ACTION_DENIED: &str = "action_denied";
/// Retries for a chat-proposed task. Equals the desktop form's default.
pub const CHAT_TASK_MAX_RETRIES: u32 = 1;
/// Repair attempts for a chat-proposed task. Equals the desktop form's default.
pub const CHAT_TASK_MAX_REPAIRS: u32 = 1;

/// What a task proposed from chat may ask for: approval required, report-only
/// or local-review delivery, and no verification commands. Pull-request
/// delivery is added by [`task_envelope_for`] only, for a pull-request project
/// with `chat_pr_delivery` on.
pub fn chat_task_envelope() -> Authorization {
    Authorization {
        autonomy: AutonomyPolicy::ApprovalRequired,
        delivery: [DeliveryPolicy::ReportOnly, DeliveryPolicy::LocalReview]
            .into_iter()
            .collect(),
        verification: VerificationPolicy::None,
        execution: [ExecutionTarget::Local].into_iter().collect(),
    }
}

/// The envelope for a task in an in-place project (the home directory). Such a task changes
/// the directory itself and produces no candidate to review or land, so it can only end in a
/// report. The fixed chat envelope otherwise.
pub fn in_place_envelope() -> Authorization {
    report_only(chat_task_envelope())
}

/// The envelope for a task of `kind` in a project with `defaults` (`None` means no row).
/// `chat_pr_delivery` is the global setting that lets chat ask for a pull request; it
/// is off by default and only the user turns it on.
///
/// Least authority first: approval always required; an `Investigate` task (a scout)
/// is `{ReportOnly}` with no verification in every mode; an `Implement` task gets
/// `{ReportOnly, LocalReview}`, plus `PullRequest` only for a pull-request mode with
/// `chat_pr_delivery` on, and the project's verification. A pull-request mode with the
/// setting off changes the card, never what chat may ask.
/// A pull-request project that turns on cloud execution adds `Cloud` to an `Implement` task only;
/// a local-only project never gets it, stored or not. An `Investigate` task never runs in the
/// cloud, because its result has no candidate commit to import.
pub fn task_envelope_for(
    defaults: Option<&ProjectDefaults>,
    chat_pr_delivery: bool,
    kind: TaskKind,
) -> Authorization {
    let local = chat_task_envelope();
    let Some(defaults) = defaults else {
        return match kind {
            TaskKind::Implement => local,
            TaskKind::Investigate => report_only(local),
        };
    };
    match kind {
        TaskKind::Investigate => report_only(local),
        TaskKind::Implement => {
            let mut envelope = Authorization {
                verification: defaults.verification(),
                ..local
            };
            if chat_pr_delivery && defaults.mode.delivery() == DeliveryPolicy::PullRequest {
                envelope.delivery.insert(DeliveryPolicy::PullRequest);
            }
            // A stored grant never reaches a local-only project (DPES-882 decision 003).
            if defaults.cloud_execution && defaults.mode.delivery() == DeliveryPolicy::PullRequest {
                envelope.execution.insert(ExecutionTarget::Cloud);
            }
            envelope
        }
    }
}

/// The standing cloud-overflow consent for a proposal targeting `target` (DPES-1296). It is
/// `Some` only when the daemon and the project both have overflow on, the envelope grants the
/// cloud, and the task is local: a cloud task has nothing to overflow.
pub fn standing_cloud_overflow(
    daemon_on: bool,
    project_on: bool,
    envelope: &Authorization,
    target: Option<ExecutionTarget>,
) -> Option<CloudOverflowConsent> {
    let wanted = daemon_on && project_on && target == Some(ExecutionTarget::Local);
    let granted = envelope.execution_grants(ExecutionTarget::Cloud);
    (wanted && granted).then(CloudOverflowConsent::standing)
}

fn report_only(envelope: Authorization) -> Authorization {
    Authorization {
        delivery: [DeliveryPolicy::ReportOnly].into_iter().collect(),
        verification: VerificationPolicy::None,
        ..envelope
    }
}

/// The proposal [`validate_proposal`] checks. The agent chooses the objective,
/// kind, agent, delivery, dependencies and attempt limits; the chat defaults stand
/// in for limits it leaves out. Autonomy and verification come from `envelope`.
pub fn task_proposal(action: &ProposeTask, envelope: &Authorization) -> TaskProposal {
    TaskProposal {
        objective: action.objective.clone(),
        kind: action.task_kind,
        agent: action.agent.clone(),
        dependencies: action.dependencies.clone(),
        verification: envelope.verification.clone(),
        delivery: action.delivery,
        autonomy: envelope.autonomy,
        max_retries: action.max_retries.unwrap_or(CHAT_TASK_MAX_RETRIES),
        max_repairs: action.max_repairs.unwrap_or(CHAT_TASK_MAX_REPAIRS),
        execution_target: action.execution_target,
        cloud_overflow: action.cloud_overflow.clone(),
    }
}

/// Why the envelope refused a proposal. [`Denial::as_str`] is the stable key
/// stored in `action_proposals.denial`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial {
    Autonomy,
    Verification,
    Delivery,
    /// The envelope does not grant the task's execution target.
    Execution,
    /// The proposal names no execution target, so it is not read as an ungranted target.
    ExecutionTargetMissing,
    Contract,
    /// A `delivery.merge` that would be refused now. The key is the refusal's code, such as
    /// `checks_red`.
    Merge(MergeRefusal),
    /// A `memory.set` naming a document this conversation may not write (DPES-1108 phase 6).
    /// The key is the denial's own.
    Memory(crate::memory::MemoryDenial),
    /// The project has no usable repository at its root: the folder is gone, or it is not a Git
    /// repository. A task there could not run, so it is refused at card time (DPES-1106).
    ProjectUnavailable,
}

impl Denial {
    /// Stable key, such as `delivery_not_authorized`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Autonomy => "autonomy_not_authorized",
            Self::Verification => "verification_not_authorized",
            Self::Delivery => "delivery_not_authorized",
            Self::Execution => "execution_not_authorized",
            Self::ExecutionTargetMissing => "execution_target_missing",
            Self::Contract => "contract_invalid",
            Self::Merge(refusal) => refusal.code(),
            Self::Memory(denial) => denial.as_str(),
            Self::ProjectUnavailable => "project_unavailable",
        }
    }
}

/// Runs [`validate_proposal`] on the proposal built from `action`.
pub fn check_task(action: &ProposeTask, envelope: &Authorization) -> Result<(), Denial> {
    refuse(&task_proposal(action, envelope), envelope)
}

/// Maps the verdict on `proposal` to a denial. A `Denied` verdict names no
/// field, so the key comes from comparing the fields in the order
/// `validate_proposal` checks them: autonomy, verification, delivery, then execution.
/// An `Invalid` verdict is a contract denial.
fn refuse(proposal: &TaskProposal, envelope: &Authorization) -> Result<(), Denial> {
    match validate_proposal(proposal, envelope) {
        Validation::Accept => Ok(()),
        Validation::Invalid(_) => Err(Denial::Contract),
        Validation::Denied { .. } => Err(if proposal.autonomy != envelope.autonomy {
            Denial::Autonomy
        } else if proposal.verification != envelope.verification {
            Denial::Verification
        } else if !envelope.delivery_grants(proposal.delivery) {
            Denial::Delivery
        } else if proposal.execution_target.is_none() {
            Denial::ExecutionTargetMissing
        } else {
            Denial::Execution
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_mode::ProjectMode;

    #[test]
    fn a_merge_denial_key_is_the_refusal_code_and_fits_the_stored_limit() {
        for refusal in MergeRefusal::ALL {
            let key = Denial::Merge(refusal).as_str();
            assert_eq!(key, refusal.code());
            assert!((1..=64).contains(&key.len()), "{key}");
        }
    }

    fn propose(delivery: DeliveryPolicy) -> ProposeTask {
        ProposeTask {
            cloud_overflow: None,
            project: "p-3fa9c1d2".to_owned(),
            objective: "Add unit tests for the retry module.".to_owned(),
            title: None,
            agent: "codex".to_owned(),
            task_kind: TaskKind::Implement,
            delivery,
            workstream_id: None,
            workstream_ref: None,
            objective_id: None,
            promote_from: None,
            request: None,
            model: None,
            effort: None,
            permission: None,
            dependencies: Vec::new(),
            parent_id: None,
            work_item: None,
            work_class: None,
            max_retries: None,
            max_repairs: None,
            profile: None,
            execution_target: Some(ExecutionTarget::Local),
        }
    }

    #[test]
    fn cloud_is_granted_only_to_implement_tasks_of_a_project_that_turns_it_on() {
        let on = ProjectDefaults {
            mode: ProjectMode::DirectPr,
            cloud_execution: true,
            ..ProjectDefaults::LOCAL
        };
        let cloud = ExecutionTarget::Cloud;
        assert!(task_envelope_for(Some(&on), false, TaskKind::Implement).execution_grants(cloud));
        assert!(!task_envelope_for(Some(&on), false, TaskKind::Investigate).execution_grants(cloud));
        assert!(
            !task_envelope_for(Some(&ProjectDefaults::LOCAL), false, TaskKind::Implement)
                .execution_grants(cloud)
        );
        assert!(!task_envelope_for(None, false, TaskKind::Implement).execution_grants(cloud));
        assert!(!chat_task_envelope().execution_grants(cloud));
        assert!(!in_place_envelope().execution_grants(cloud));
    }

    #[test]
    fn a_stored_cloud_grant_never_reaches_a_local_only_project() {
        let stored = ProjectDefaults {
            cloud_execution: true,
            ..ProjectDefaults::LOCAL
        };
        for chat_pr_delivery in [false, true] {
            let envelope = task_envelope_for(Some(&stored), chat_pr_delivery, TaskKind::Implement);
            assert!(!envelope.execution_grants(ExecutionTarget::Cloud));
        }
    }

    #[test]
    fn a_cloud_proposal_without_a_grant_is_refused_under_the_execution_key() {
        let mut action = propose(DeliveryPolicy::LocalReview);
        action.execution_target = Some(ExecutionTarget::Cloud);
        assert_eq!(
            check_task(&action, &chat_task_envelope()),
            Err(Denial::Execution)
        );
        assert_eq!(Denial::Execution.as_str(), "execution_not_authorized");
    }

    #[test]
    fn a_proposal_that_names_no_target_is_refused_under_its_own_key() {
        let mut action = propose(DeliveryPolicy::LocalReview);
        action.execution_target = None;
        assert_eq!(
            check_task(&action, &chat_task_envelope()),
            Err(Denial::ExecutionTargetMissing)
        );
        assert_eq!(
            Denial::ExecutionTargetMissing.as_str(),
            "execution_target_missing"
        );
    }

    fn commands() -> VerificationPolicy {
        VerificationPolicy::Commands {
            commands: vec![vec!["cargo".to_owned(), "test".to_owned()]],
        }
    }

    #[test]
    fn the_chat_envelope_grants_review_and_report_delivery_and_nothing_else() {
        let envelope = chat_task_envelope();
        assert_eq!(envelope.autonomy, AutonomyPolicy::ApprovalRequired);
        assert!(!envelope.autonomy.grants_workspace_writes());
        assert_eq!(envelope.verification, VerificationPolicy::None);
        assert_eq!(envelope.delivery.len(), 2);
        assert!(envelope.delivery_grants(DeliveryPolicy::ReportOnly));
        assert!(envelope.delivery_grants(DeliveryPolicy::LocalReview));
        assert!(!envelope.delivery_grants(DeliveryPolicy::PullRequest));
    }

    #[test]
    fn a_project_with_no_defaults_gets_the_chat_envelope_unchanged() {
        for setting in [false, true] {
            assert_eq!(
                task_envelope_for(None, setting, TaskKind::Implement),
                chat_task_envelope()
            );
            assert_eq!(
                task_envelope_for(Some(&ProjectDefaults::LOCAL), setting, TaskKind::Implement),
                chat_task_envelope()
            );
        }
    }

    fn defaults(mode: ProjectMode) -> ProjectDefaults {
        ProjectDefaults {
            mode,
            checks: vec![vec!["cargo".to_owned(), "test".to_owned()]],
            ..ProjectDefaults::LOCAL
        }
    }

    #[test]
    fn the_scout_envelope_is_report_only_in_every_mode() {
        let expected = Authorization {
            autonomy: AutonomyPolicy::ApprovalRequired,
            delivery: [DeliveryPolicy::ReportOnly].into_iter().collect(),
            verification: VerificationPolicy::None,
            execution: [ExecutionTarget::Local].into_iter().collect(),
        };
        for setting in [false, true] {
            assert_eq!(
                task_envelope_for(None, setting, TaskKind::Investigate),
                expected
            );
            for mode in ProjectMode::ALL {
                assert_eq!(
                    task_envelope_for(Some(&defaults(mode)), setting, TaskKind::Investigate),
                    expected,
                    "{mode:?} {setting}"
                );
            }
        }
    }

    #[test]
    fn the_ship_envelope_follows_mode_and_the_pr_setting() {
        let pr_modes = [ProjectMode::DirectPr, ProjectMode::NoMistakes];
        for mode in ProjectMode::ALL {
            let project = defaults(mode);
            for setting in [false, true] {
                let envelope = task_envelope_for(Some(&project), setting, TaskKind::Implement);
                let pr = pr_modes.contains(&mode) && setting;
                assert_eq!(envelope.autonomy, AutonomyPolicy::ApprovalRequired);
                assert_eq!(envelope.verification, project.verification(), "{mode:?}");
                assert!(envelope.delivery_grants(DeliveryPolicy::ReportOnly));
                assert!(envelope.delivery_grants(DeliveryPolicy::LocalReview));
                assert_eq!(
                    envelope.delivery_grants(DeliveryPolicy::PullRequest),
                    pr,
                    "{mode:?} {setting}"
                );
                // The proposal check agrees with the envelope.
                assert_eq!(
                    check_task(&propose(DeliveryPolicy::PullRequest), &envelope),
                    if pr { Ok(()) } else { Err(Denial::Delivery) }
                );
                assert_eq!(
                    check_task(&propose(DeliveryPolicy::LocalReview), &envelope),
                    Ok(())
                );
            }
        }
        // Checks are carried to the proposal for a mode that runs them, never for local-only.
        assert_eq!(
            task_envelope_for(
                Some(&defaults(ProjectMode::LocalOnly)),
                true,
                TaskKind::Implement
            )
            .verification,
            VerificationPolicy::None
        );
        assert_ne!(
            task_envelope_for(
                Some(&defaults(ProjectMode::DirectPr)),
                false,
                TaskKind::Implement
            )
            .verification,
            VerificationPolicy::None
        );
    }

    #[test]
    fn a_pull_request_proposal_is_denied_with_the_delivery_key() {
        let envelope = chat_task_envelope();
        let denied = check_task(&propose(DeliveryPolicy::PullRequest), &envelope);
        assert_eq!(denied, Err(Denial::Delivery));
        assert_eq!(Denial::Delivery.as_str(), "delivery_not_authorized");
        for delivery in [DeliveryPolicy::ReportOnly, DeliveryPolicy::LocalReview] {
            assert_eq!(check_task(&propose(delivery), &envelope), Ok(()));
        }
    }

    #[test]
    fn a_mismatched_autonomy_or_verification_is_denied_with_its_own_key() {
        // The proposal is built from the chat envelope and checked against a wider one.
        let action = propose(DeliveryPolicy::LocalReview);
        let proposal = task_proposal(&action, &chat_task_envelope());

        let writes = Authorization {
            autonomy: AutonomyPolicy::WorkspaceWrites,
            ..chat_task_envelope()
        };
        assert_eq!(refuse(&proposal, &writes), Err(Denial::Autonomy));
        assert_eq!(Denial::Autonomy.as_str(), "autonomy_not_authorized");

        let gated = Authorization {
            verification: commands(),
            ..chat_task_envelope()
        };
        assert_eq!(refuse(&proposal, &gated), Err(Denial::Verification));
        assert_eq!(Denial::Verification.as_str(), "verification_not_authorized");

        // A proposal that asks for more than the chat envelope is denied the same way.
        let mut greedy = proposal.clone();
        greedy.autonomy = AutonomyPolicy::WorkspaceWrites;
        assert_eq!(
            refuse(&greedy, &chat_task_envelope()),
            Err(Denial::Autonomy)
        );
        let mut greedy = proposal;
        greedy.verification = commands();
        assert_eq!(
            refuse(&greedy, &chat_task_envelope()),
            Err(Denial::Verification)
        );
    }

    #[test]
    fn an_empty_objective_is_a_contract_denial() {
        let envelope = chat_task_envelope();
        for objective in ["", "   \n\t", "fix \u{202E}this", "fix\u{7}this"] {
            let action = ProposeTask {
                objective: objective.to_owned(),
                ..propose(DeliveryPolicy::LocalReview)
            };
            assert_eq!(
                check_task(&action, &envelope),
                Err(Denial::Contract),
                "{objective:?}"
            );
        }
        assert_eq!(Denial::Contract.as_str(), "contract_invalid");
    }

    #[test]
    fn a_proposal_carries_its_dependencies_and_attempt_limits_into_the_contract_check() {
        let envelope = chat_task_envelope();
        let self_dependent = ProposeTask {
            dependencies: vec!["task-1".to_owned(), "task-1".to_owned()],
            ..propose(DeliveryPolicy::LocalReview)
        };
        assert_eq!(
            check_task(&self_dependent, &envelope),
            Err(Denial::Contract)
        );
        let too_many_retries = ProposeTask {
            max_retries: Some(11),
            ..propose(DeliveryPolicy::LocalReview)
        };
        assert_eq!(
            check_task(&too_many_retries, &envelope),
            Err(Denial::Contract)
        );
        let task_proposal_limits = task_proposal(
            &ProposeTask {
                max_retries: Some(3),
                max_repairs: Some(2),
                dependencies: vec!["task-9".to_owned()],
                ..propose(DeliveryPolicy::LocalReview)
            },
            &envelope,
        );
        assert_eq!(task_proposal_limits.max_retries, 3);
        assert_eq!(task_proposal_limits.max_repairs, 2);
        assert_eq!(task_proposal_limits.dependencies, vec!["task-9".to_owned()]);
    }

    #[test]
    fn the_denial_key_matches_the_first_check_validate_proposal_fails() {
        let envelope = chat_task_envelope();
        // Fails all four checks at once; each step fixes the one that fired.
        let mut proposal = TaskProposal {
            cloud_overflow: None,
            objective: "  ".to_owned(),
            kind: TaskKind::Implement,
            agent: "codex".to_owned(),
            dependencies: Vec::new(),
            verification: commands(),
            delivery: DeliveryPolicy::PullRequest,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: CHAT_TASK_MAX_RETRIES,
            max_repairs: CHAT_TASK_MAX_REPAIRS,
            execution_target: Some(ExecutionTarget::Local),
        };
        let verdict = |proposal: &TaskProposal| validate_proposal(proposal, &envelope);

        assert!(matches!(verdict(&proposal), Validation::Denied { .. }));
        assert_eq!(refuse(&proposal, &envelope), Err(Denial::Autonomy));
        proposal.autonomy = envelope.autonomy;

        assert!(matches!(verdict(&proposal), Validation::Denied { .. }));
        assert_eq!(refuse(&proposal, &envelope), Err(Denial::Verification));
        proposal.verification = envelope.verification.clone();

        assert!(matches!(verdict(&proposal), Validation::Denied { .. }));
        assert_eq!(refuse(&proposal, &envelope), Err(Denial::Delivery));
        proposal.delivery = DeliveryPolicy::LocalReview;

        assert!(matches!(verdict(&proposal), Validation::Invalid(_)));
        assert_eq!(refuse(&proposal, &envelope), Err(Denial::Contract));
        proposal.objective = "Add unit tests".to_owned();

        assert_eq!(verdict(&proposal), Validation::Accept);
        assert_eq!(refuse(&proposal, &envelope), Ok(()));
    }

    #[test]
    fn task_proposal_takes_autonomy_and_verification_from_the_envelope() {
        let action = ProposeTask {
            task_kind: TaskKind::Investigate,
            delivery: DeliveryPolicy::ReportOnly,
            workstream_id: Some("ws-1".to_owned()),
            ..propose(DeliveryPolicy::ReportOnly)
        };
        let envelopes = [
            chat_task_envelope(),
            Authorization {
                autonomy: AutonomyPolicy::WorkspaceWrites,
                verification: commands(),
                ..chat_task_envelope()
            },
        ];
        for envelope in envelopes {
            let proposal = task_proposal(&action, &envelope);
            assert_eq!(proposal.autonomy, envelope.autonomy);
            assert_eq!(proposal.verification, envelope.verification);
            assert_eq!(proposal.objective, action.objective);
            assert_eq!(proposal.agent, action.agent);
            assert_eq!(proposal.kind, TaskKind::Investigate);
            assert_eq!(proposal.delivery, DeliveryPolicy::ReportOnly);
            assert_eq!(proposal.max_retries, CHAT_TASK_MAX_RETRIES);
            assert_eq!(proposal.max_repairs, CHAT_TASK_MAX_REPAIRS);
            assert!(proposal.dependencies.is_empty());
        }
    }

    #[test]
    fn standing_overflow_needs_both_settings_a_cloud_grant_and_a_local_target() {
        let local = Some(ExecutionTarget::Local);
        let standing = Some(CloudOverflowConsent::standing());
        let pr = ProjectDefaults {
            mode: ProjectMode::DirectPr,
            cloud_execution: true,
            ..ProjectDefaults::LOCAL
        };
        let granted = task_envelope_for(Some(&pr), false, TaskKind::Implement);
        assert_eq!(
            standing_cloud_overflow(true, true, &granted, local),
            standing
        );
        assert_eq!(standing_cloud_overflow(false, true, &granted, local), None);
        assert_eq!(standing_cloud_overflow(true, false, &granted, local), None);
        assert_eq!(
            standing_cloud_overflow(true, true, &granted, Some(ExecutionTarget::Cloud)),
            None
        );
        let investigate = task_envelope_for(Some(&pr), false, TaskKind::Investigate);
        assert_eq!(
            standing_cloud_overflow(true, true, &investigate, local),
            None
        );
        let local_only = ProjectDefaults {
            cloud_execution: true,
            ..ProjectDefaults::LOCAL
        };
        let refused = task_envelope_for(Some(&local_only), false, TaskKind::Implement);
        assert_eq!(standing_cloud_overflow(true, true, &refused, local), None);
    }

    #[test]
    fn a_cloud_overflow_consent_is_refused_without_the_cloud_grant() {
        let action = ProposeTask {
            task_kind: TaskKind::Implement,
            cloud_overflow: Some(CloudOverflowConsent::standing()),
            ..propose(DeliveryPolicy::LocalReview)
        };
        assert_eq!(
            check_task(&action, &chat_task_envelope()),
            Err(Denial::Execution)
        );
        let granted = Authorization {
            execution: [ExecutionTarget::Local, ExecutionTarget::Cloud]
                .into_iter()
                .collect(),
            ..chat_task_envelope()
        };
        assert_eq!(check_task(&action, &granted), Ok(()));
    }
}
