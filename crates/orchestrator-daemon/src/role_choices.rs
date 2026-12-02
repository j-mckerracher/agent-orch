//! The provider and model each role runs with (DPES-1106). A role's backup takes over while the
//! provider of its primary reports that it is out of usage. Only new tasks and turns are resolved
//! here; a task's admitted contract is never rewritten.

use std::time::Instant;

use orchestrator_core::assignment_profile::AgentSource;
use orchestrator_core::contract::{ModelSelection, TaskKind};
use orchestrator_store::{AgentChoice, DispatchDefaults};

use crate::provider_limits::ProviderLimits;

/// The choice a task of `kind` runs with when its role names one: the scout primary, or a backup
/// in use. `None` leaves the agent to the task's own choice, the project's, or the implementation
/// default.
pub(crate) fn task_choice(
    defaults: &DispatchDefaults,
    kind: TaskKind,
    limits: &ProviderLimits,
    now: Instant,
) -> Option<AgentChoice> {
    let (own, backup) = task_slots(defaults, kind);
    role_choice(defaults, own, backup, limits, now)
}

/// The backup a fresh launch of `agent` runs on instead. Only the role's own primary is covered, and
/// only for an agent a role chose: a task that named its agent runs it to the end (DPES-1106).
pub(crate) fn launch_backup(
    defaults: &DispatchDefaults,
    kind: TaskKind,
    agent: &str,
    source: AgentSource,
    limits: &ProviderLimits,
    now: Instant,
) -> Option<AgentChoice> {
    if source != AgentSource::Role {
        return None;
    }
    let (own, backup) = task_slots(defaults, kind);
    if primary_agent(defaults, own) != Some(agent) {
        return None;
    }
    backup_in_use(Some(agent), backup, limits, now).cloned()
}

/// The choice a workstream or project conversation runs with when its turn names none. A primary of
/// its own runs until its provider is out of usage. Without one, the Global default runs: `global` is
/// the agent it would run, and the backup stands in only while that provider is out of usage. `None`
/// leaves the turn to the Global default.
pub(crate) fn sub_orchestrator_choice(
    defaults: &DispatchDefaults,
    global: Option<&AgentChoice>,
    limits: &ProviderLimits,
    now: Instant,
) -> Option<AgentChoice> {
    let backup = defaults.sub_orchestrator.backup.as_ref();
    match defaults.sub_orchestrator.primary.as_ref() {
        Some(primary) => backup_in_use(Some(&primary.agent), backup, limits, now)
            .or(Some(primary))
            .cloned(),
        None => backup_in_use(
            global.map(|global| global.agent.as_str()),
            backup,
            limits,
            now,
        )
        .cloned(),
    }
}

/// The selection a role's choice runs with. `None` when it names none, so the provider's own
/// default model and effort run.
pub(crate) fn selection_of(choice: &AgentChoice) -> Option<ModelSelection> {
    let named = choice.selection.model.is_some() || choice.selection.effort.is_some();
    named.then(|| choice.selection.clone())
}

/// The role's name in the audit record of a failover.
pub(crate) fn role_name(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Implement => "implementation",
        TaskKind::Investigate => "scout",
    }
}

/// The selection of the backup a session ran on, while the role still names `agent` as its backup.
/// Settings may have changed since the session started; then the provider's own default runs.
pub(crate) fn backup_selection(
    defaults: &DispatchDefaults,
    kind: TaskKind,
    agent: &str,
) -> Option<ModelSelection> {
    let (_, backup) = task_slots(defaults, kind);
    backup
        .filter(|backup| backup.agent == agent)
        .and_then(selection_of)
}

fn task_slots(
    defaults: &DispatchDefaults,
    kind: TaskKind,
) -> (Option<&AgentChoice>, Option<&AgentChoice>) {
    match kind {
        TaskKind::Implement => (None, defaults.implementation_backup.as_ref()),
        TaskKind::Investigate => (
            defaults.scout.primary.as_ref(),
            defaults.scout.backup.as_ref(),
        ),
    }
}

/// The agent a role's primary runs: its own, or the implementation default when it names none.
fn primary_agent<'a>(
    defaults: &'a DispatchDefaults,
    own: Option<&'a AgentChoice>,
) -> Option<&'a str> {
    own.map(|own| own.agent.as_str())
        .or(defaults.default_agent.as_deref())
}

/// The backup, when the primary's provider is out of usage and the backup's is not.
fn backup_in_use<'a>(
    primary: Option<&str>,
    backup: Option<&'a AgentChoice>,
    limits: &ProviderLimits,
    now: Instant,
) -> Option<&'a AgentChoice> {
    let (primary, backup) = (primary?, backup?);
    (limits.is_limited(primary, now) && !limits.is_limited(&backup.agent, now)).then_some(backup)
}

fn role_choice(
    defaults: &DispatchDefaults,
    own: Option<&AgentChoice>,
    backup: Option<&AgentChoice>,
    limits: &ProviderLimits,
    now: Instant,
) -> Option<AgentChoice> {
    backup_in_use(primary_agent(defaults, own), backup, limits, now)
        .or(own)
        .cloned()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use orchestrator_core::contract::{ModelSelection, TaskKind};
    use orchestrator_store::{AgentChoice, DispatchDefaults};

    use crate::provider_limits::{ProviderLimits, COOLDOWN};

    use super::{launch_backup, sub_orchestrator_choice, task_choice};

    fn choice(agent: &str, model: &str) -> AgentChoice {
        AgentChoice {
            agent: agent.to_owned(),
            selection: ModelSelection {
                model: Some(model.to_owned()),
                effort: None,
            },
        }
    }

    fn implementation_default() -> DispatchDefaults {
        DispatchDefaults {
            default_agent: Some("codex".to_owned()),
            ..DispatchDefaults::default()
        }
    }

    #[test]
    fn an_implementation_task_names_no_choice_while_its_default_is_usable() {
        let mut defaults = implementation_default();
        defaults.implementation_backup = Some(choice("claude-code", "haiku"));
        assert_eq!(
            task_choice(
                &defaults,
                TaskKind::Implement,
                &ProviderLimits::default(),
                Instant::now()
            ),
            None
        );
    }

    #[test]
    fn an_implementation_task_moves_to_its_backup_until_the_cooldown_passes() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("codex", now);
        let mut defaults = implementation_default();
        defaults.implementation_backup = Some(choice("claude-code", "haiku"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Implement, &limits, now),
            Some(choice("claude-code", "haiku"))
        );
        assert_eq!(
            task_choice(&defaults, TaskKind::Implement, &limits, now + COOLDOWN),
            None
        );
    }

    #[test]
    fn a_backup_that_is_also_limited_is_not_used() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("codex", now);
        limits.report("claude-code", now);
        let mut defaults = implementation_default();
        defaults.implementation_backup = Some(choice("claude-code", "haiku"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Implement, &limits, now),
            None
        );
    }

    #[test]
    fn a_limit_on_another_agent_leaves_an_implementation_task_on_its_default() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("claude-code", now);
        let mut defaults = implementation_default();
        defaults.implementation_backup = Some(choice("claude-code", "haiku"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Implement, &limits, now),
            None
        );
    }

    #[test]
    fn a_scout_names_its_own_primary_and_falls_back_to_the_implementation_default() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        let mut defaults = implementation_default();
        assert_eq!(
            task_choice(&defaults, TaskKind::Investigate, &limits, now),
            None
        );
        defaults.scout.primary = Some(choice("claude-code", "sonnet"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Investigate, &limits, now),
            Some(choice("claude-code", "sonnet"))
        );
    }

    #[test]
    fn a_limited_scout_primary_hands_over_to_the_scout_backup() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("claude-code", now);
        let mut defaults = implementation_default();
        defaults.scout.primary = Some(choice("claude-code", "sonnet"));
        defaults.scout.backup = Some(choice("codex", "gpt"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Investigate, &limits, now),
            Some(choice("codex", "gpt"))
        );
    }

    #[test]
    fn a_scout_without_a_primary_uses_its_backup_when_the_implementation_default_is_limited() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("codex", now);
        let mut defaults = implementation_default();
        defaults.scout.backup = Some(choice("claude-code", "haiku"));
        assert_eq!(
            task_choice(&defaults, TaskKind::Investigate, &limits, now),
            Some(choice("claude-code", "haiku"))
        );
    }

    #[test]
    fn a_launch_moves_to_the_backup_only_for_the_roles_own_primary_agent() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        limits.report("claude-code", now);
        let mut defaults = implementation_default();
        defaults.scout.primary = Some(choice("claude-code", "sonnet"));
        defaults.scout.backup = Some(choice("codex", "gpt"));
        assert_eq!(
            launch_backup(
                &defaults,
                TaskKind::Investigate,
                "claude-code",
                orchestrator_core::assignment_profile::AgentSource::Role,
                &limits,
                now
            ),
            Some(choice("codex", "gpt"))
        );
        assert_eq!(
            launch_backup(
                &defaults,
                TaskKind::Investigate,
                "codex",
                orchestrator_core::assignment_profile::AgentSource::Role,
                &limits,
                now
            ),
            None
        );
        assert_eq!(
            launch_backup(
                &defaults,
                TaskKind::Implement,
                "claude-code",
                orchestrator_core::assignment_profile::AgentSource::Role,
                &limits,
                now
            ),
            None
        );
        // A named agent runs to the end, even on the role's own primary with a usable backup.
        assert_eq!(
            launch_backup(
                &defaults,
                TaskKind::Investigate,
                "claude-code",
                orchestrator_core::assignment_profile::AgentSource::Named,
                &limits,
                now
            ),
            None
        );
    }

    #[test]
    fn a_sub_orchestrator_without_a_primary_runs_the_global_default_unless_it_is_limited() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        let mut defaults = implementation_default();
        defaults.sub_orchestrator.backup = Some(choice("claude-code", "haiku"));
        let global = choice("codex", "gpt");
        assert_eq!(
            sub_orchestrator_choice(&defaults, Some(&global), &limits, now),
            None
        );
        limits.report("codex", now);
        assert_eq!(
            sub_orchestrator_choice(&defaults, Some(&global), &limits, now),
            Some(choice("claude-code", "haiku"))
        );
    }

    #[test]
    fn a_sub_orchestrator_primary_runs_until_its_provider_is_limited() {
        let now = Instant::now();
        let limits = ProviderLimits::default();
        let mut defaults = implementation_default();
        defaults.sub_orchestrator.primary = Some(choice("claude-code", "sonnet"));
        defaults.sub_orchestrator.backup = Some(choice("codex", "gpt"));
        assert_eq!(
            sub_orchestrator_choice(&defaults, None, &limits, now),
            Some(choice("claude-code", "sonnet"))
        );
        limits.report("claude-code", now);
        assert_eq!(
            sub_orchestrator_choice(&defaults, None, &limits, now),
            Some(choice("codex", "gpt"))
        );
    }
}
