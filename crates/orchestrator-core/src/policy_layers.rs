//! Layered task policy (DPES-692). Delivery and verification resolve task > project > machine:
//!
//! - A task's own explicit choice wins, field by field. An absent field inherits.
//! - A project's stored row decides both values in full, as [`ProjectDefaults`] derives them
//!   from its mode and checks. There is no per-field inherit below a row.
//! - Otherwise the machine default applies. Nothing stored is [`PolicyDefaults::LOCAL`]:
//!   `local-only` with no checks, the behavior before these layers existed.
//! - An in-place project (the home directory) has no candidate to review or land, so what it
//!   inherits is clamped to report-only with no gate, reported as the project layer. An
//!   explicit task choice is not clamped here; the daemon's in-place refusal decides it.
//!
//! Pure rules: the daemon reads the stored layers and calls [`resolve`]; this module does no
//! I/O. Chat proposals do not read the machine default. They keep the project row and the
//! `chat_pr_delivery` setting (see `task_envelope_for`).

use serde::{Deserialize, Serialize};

use crate::contract::{DeliveryPolicy, VerificationPolicy};
use crate::project_mode::{
    validate_checks, verification_for, DefaultsError, ProjectDefaults, ProjectMode,
};

/// The machine-wide task policy: a mode and its checks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyDefaults {
    pub mode: ProjectMode,
    /// Argument arrays, never a shell string.
    #[serde(default)]
    pub checks: Vec<Vec<String>>,
}

impl PolicyDefaults {
    /// What a machine with no stored default behaves as.
    pub const LOCAL: Self = Self {
        mode: ProjectMode::LocalOnly,
        checks: Vec::new(),
    };

    pub fn delivery(&self) -> DeliveryPolicy {
        self.mode.delivery()
    }

    pub fn verification(&self) -> VerificationPolicy {
        verification_for(self.mode, &self.checks)
    }

    /// Bounds on the checks, and checks present for the modes that run them.
    pub fn validate(&self) -> Result<(), DefaultsError> {
        validate_checks(self.mode, &self.checks)
    }
}

/// Which layer supplied a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Layer {
    Task,
    Project,
    /// A role's primary provider, or its backup while that primary's provider is out of usage.
    /// Named by the role, so it outranks the machine default (DPES-1106).
    Role,
    Machine,
}

/// A resolved value and the layer that supplied it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Resolved<T> {
    pub value: T,
    pub layer: Layer,
}

/// What a task explicitly chose. `None` inherits from the layers below.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskChoice {
    pub delivery: Option<DeliveryPolicy>,
    pub verification: Option<VerificationPolicy>,
}

/// The effective delivery and verification of one task, each with the layer that supplied it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EffectivePolicy {
    pub delivery: Resolved<DeliveryPolicy>,
    pub verification: Resolved<VerificationPolicy>,
}

/// Resolves delivery and verification. `project` is the project's stored row, or `None` when
/// it has none; `in_place` is whether the project runs in the home directory.
pub fn resolve(
    task: &TaskChoice,
    project: Option<&ProjectDefaults>,
    machine: &PolicyDefaults,
    in_place: bool,
) -> EffectivePolicy {
    let (layer, delivery, verification) = if in_place {
        (
            Layer::Project,
            DeliveryPolicy::ReportOnly,
            VerificationPolicy::None,
        )
    } else {
        match project {
            Some(row) => (Layer::Project, row.mode.delivery(), row.verification()),
            None => (Layer::Machine, machine.delivery(), machine.verification()),
        }
    };
    EffectivePolicy {
        delivery: match task.delivery {
            Some(value) => Resolved {
                value,
                layer: Layer::Task,
            },
            None => Resolved {
                value: delivery,
                layer,
            },
        },
        verification: match &task.verification {
            Some(value) => Resolved {
                value: value.clone(),
                layer: Layer::Task,
            },
            None => Resolved {
                value: verification,
                layer,
            },
        },
    }
}

/// The agent a task runs: its own choice, else the project's saved agent, else the agent its role
/// names, else the machine's dispatch default. A blank name is no choice at its layer.
pub fn resolve_agent(
    task: Option<&str>,
    project: Option<&str>,
    role: Option<&str>,
    machine: Option<&str>,
) -> Option<Resolved<String>> {
    [
        (task, Layer::Task),
        (project, Layer::Project),
        (role, Layer::Role),
        (machine, Layer::Machine),
    ]
    .into_iter()
    .find_map(|(agent, layer)| {
        let agent = agent.filter(|agent| !agent.trim().is_empty())?;
        Some(Resolved {
            value: agent.to_owned(),
            layer,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands() -> Vec<Vec<String>> {
        vec![vec!["cargo".to_owned(), "test".to_owned()]]
    }

    fn gate() -> VerificationPolicy {
        VerificationPolicy::Commands {
            commands: commands(),
        }
    }

    fn machine(mode: ProjectMode, checks: Vec<Vec<String>>) -> PolicyDefaults {
        PolicyDefaults { mode, checks }
    }

    fn project(mode: ProjectMode, checks: Vec<Vec<String>>) -> ProjectDefaults {
        ProjectDefaults {
            mode,
            checks,
            ..ProjectDefaults::LOCAL
        }
    }

    fn resolved<T>(value: T, layer: Layer) -> Resolved<T> {
        Resolved { value, layer }
    }

    #[test]
    fn a_task_choice_wins_over_the_project_row_and_the_machine_default() {
        let task = TaskChoice {
            delivery: Some(DeliveryPolicy::ReportOnly),
            verification: Some(VerificationPolicy::None),
        };
        let effective = resolve(
            &task,
            Some(&project(ProjectMode::NoMistakes, commands())),
            &machine(ProjectMode::DirectPr, commands()),
            false,
        );
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::ReportOnly, Layer::Task)
        );
        assert_eq!(
            effective.verification,
            resolved(VerificationPolicy::None, Layer::Task)
        );
    }

    #[test]
    fn a_task_choice_is_field_wise_and_the_other_field_inherits() {
        let task = TaskChoice {
            delivery: Some(DeliveryPolicy::ReportOnly),
            verification: None,
        };
        let effective = resolve(
            &task,
            Some(&project(ProjectMode::NoMistakes, commands())),
            &PolicyDefaults::LOCAL,
            false,
        );
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::ReportOnly, Layer::Task)
        );
        assert_eq!(effective.verification, resolved(gate(), Layer::Project));
    }

    #[test]
    fn a_project_row_decides_both_values_over_the_machine_default() {
        let effective = resolve(
            &TaskChoice::default(),
            Some(&project(ProjectMode::LocalOnly, Vec::new())),
            &machine(ProjectMode::DirectPr, commands()),
            false,
        );
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::LocalReview, Layer::Project)
        );
        assert_eq!(
            effective.verification,
            resolved(VerificationPolicy::None, Layer::Project)
        );
    }

    #[test]
    fn without_a_project_row_the_machine_default_applies() {
        let effective = resolve(
            &TaskChoice::default(),
            None,
            &machine(ProjectMode::DirectPr, commands()),
            false,
        );
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::PullRequest, Layer::Machine)
        );
        assert_eq!(effective.verification, resolved(gate(), Layer::Machine));
    }

    #[test]
    fn nothing_stored_is_local_review_with_no_verification() {
        let effective = resolve(&TaskChoice::default(), None, &PolicyDefaults::LOCAL, false);
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::LocalReview, Layer::Machine)
        );
        assert_eq!(
            effective.verification,
            resolved(VerificationPolicy::None, Layer::Machine)
        );
    }

    #[test]
    fn an_in_place_project_clamps_what_it_inherits_and_reports_the_project_layer() {
        let effective = resolve(
            &TaskChoice::default(),
            None,
            &machine(ProjectMode::DirectPr, commands()),
            true,
        );
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::ReportOnly, Layer::Project)
        );
        assert_eq!(
            effective.verification,
            resolved(VerificationPolicy::None, Layer::Project)
        );
    }

    #[test]
    fn an_in_place_clamp_leaves_an_explicit_task_choice_alone() {
        let task = TaskChoice {
            delivery: Some(DeliveryPolicy::PullRequest),
            verification: Some(gate()),
        };
        let effective = resolve(&task, None, &PolicyDefaults::LOCAL, true);
        assert_eq!(
            effective.delivery,
            resolved(DeliveryPolicy::PullRequest, Layer::Task)
        );
        assert_eq!(effective.verification, resolved(gate(), Layer::Task));
    }

    #[test]
    fn no_mistakes_refuses_a_machine_default_without_checks() {
        assert_eq!(
            machine(ProjectMode::NoMistakes, Vec::new()).validate(),
            Err(DefaultsError::ChecksRequired)
        );
        assert_eq!(
            machine(ProjectMode::NoMistakes, commands()).validate(),
            Ok(())
        );
        assert_eq!(
            machine(ProjectMode::DirectPr, Vec::new()).validate(),
            Ok(())
        );
        assert_eq!(
            machine(ProjectMode::LocalOnly, Vec::new()).validate(),
            Ok(())
        );
    }

    #[test]
    fn a_task_agent_wins_over_the_project_and_machine_agents() {
        assert_eq!(
            resolve_agent(Some("codex"), Some("pi"), None, Some("claude-code")),
            Some(resolved("codex".to_owned(), Layer::Task))
        );
    }

    #[test]
    fn a_project_agent_wins_over_the_machine_agent() {
        assert_eq!(
            resolve_agent(None, Some("pi"), None, Some("claude-code")),
            Some(resolved("pi".to_owned(), Layer::Project))
        );
    }

    #[test]
    fn the_machine_agent_applies_when_no_task_or_project_names_one() {
        assert_eq!(
            resolve_agent(None, None, None, Some("claude-code")),
            Some(resolved("claude-code".to_owned(), Layer::Machine))
        );
    }

    #[test]
    fn a_blank_agent_is_no_choice_at_any_layer() {
        assert_eq!(
            resolve_agent(Some("  "), Some(""), None, Some("claude-code")),
            Some(resolved("claude-code".to_owned(), Layer::Machine))
        );
    }

    #[test]
    fn no_agent_at_any_layer_resolves_to_none() {
        assert_eq!(resolve_agent(None, None, None, None), None);
    }

    #[test]
    fn a_role_agent_wins_over_the_machine_agent_but_not_the_project_agent() {
        assert_eq!(
            resolve_agent(None, None, Some("codex"), Some("claude-code")),
            Some(resolved("codex".to_owned(), Layer::Role))
        );
        assert_eq!(
            resolve_agent(None, Some("pi"), Some("codex"), Some("claude-code")),
            Some(resolved("pi".to_owned(), Layer::Project))
        );
    }
}
