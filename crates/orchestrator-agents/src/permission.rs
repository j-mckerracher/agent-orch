//! Which permission levels each agent's task launch maps (DPES-1105).
//! The level type is `orchestrator_core::permission::PermissionLevel`.
//!
//! Tasks map Extended for Claude Code, GitHub Copilot and OMP only, because Codex
//! has no tool allowlist to express it. Chats resolve through `crate::modes`. The
//! mapping and its flags are in `docs/design/agent-permission-levels.md`.

use orchestrator_core::permission::PermissionLevel;

/// The agents a task can run on: those with a task mapping above Restricted.
pub const TASK_AGENTS: [&str; 4] = ["codex", "claude-code", "github-copilot", "omp"];

/// The name of the argument mapping a task launch runs with, recorded on its
/// launch event. `None` when the agent has no task mapping for the level, which
/// submission refuses (Extended on Codex).
pub fn task_profile(agent: &str, level: PermissionLevel) -> Option<&'static str> {
    use PermissionLevel::{Auto, Extended, Full, Restricted};
    match (agent, level) {
        ("codex", Restricted) => Some("codex:restricted:task:v1"),
        ("codex", Auto) => Some("codex:auto:task:v1"),
        ("codex", Full) => Some("codex:full:task:v1"),
        ("claude-code", Restricted) => Some("claude-code:restricted:task:v1"),
        ("claude-code", Extended) => Some("claude-code:extended:task:v1"),
        ("claude-code", Auto) => Some("claude-code:auto:task:v1"),
        ("claude-code", Full) => Some("claude-code:full:task:v1"),
        ("github-copilot", Restricted) => Some("github-copilot:restricted:task:v1"),
        ("github-copilot", Extended) => Some("github-copilot:extended:task:v1"),
        ("github-copilot", Auto) => Some("github-copilot:auto:task:v1"),
        ("github-copilot", Full) => Some("github-copilot:full:task:v1"),
        ("omp", Restricted) => Some("omp:restricted:task:v1"),
        ("omp", Extended) => Some("omp:extended:task:v1"),
        ("omp", Auto) => Some("omp:auto:task:v1"),
        ("omp", Full) => Some("omp:full:task:v1"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_profiles_map_every_level_except_extended_on_codex() {
        for agent in ["codex", "claude-code", "github-copilot", "omp"] {
            for level in [
                PermissionLevel::Restricted,
                PermissionLevel::Auto,
                PermissionLevel::Full,
            ] {
                let profile = task_profile(agent, level).unwrap();
                assert!(profile.starts_with(agent), "{profile}");
                assert!(profile.contains(":task:"), "{profile}");
            }
        }
        assert_eq!(task_profile("codex", PermissionLevel::Extended), None);
        for agent in ["claude-code", "github-copilot", "omp"] {
            assert!(task_profile(agent, PermissionLevel::Extended).is_some());
        }
        assert_eq!(task_profile("pi", PermissionLevel::Restricted), None);
    }

    #[test]
    fn omp_task_profiles_name_each_permission_level() {
        assert_eq!(
            task_profile("omp", PermissionLevel::Restricted),
            Some("omp:restricted:task:v1")
        );
        assert_eq!(
            task_profile("omp", PermissionLevel::Extended),
            Some("omp:extended:task:v1")
        );
        assert_eq!(
            task_profile("omp", PermissionLevel::Auto),
            Some("omp:auto:task:v1")
        );
        assert_eq!(
            task_profile("omp", PermissionLevel::Full),
            Some("omp:full:task:v1")
        );
    }

    #[test]
    fn task_agents_are_exactly_the_agents_with_a_task_mapping() {
        for agent in ["codex", "claude-code", "github-copilot", "omp", "pi"] {
            assert_eq!(
                TASK_AGENTS.contains(&agent),
                task_profile(agent, PermissionLevel::Auto).is_some(),
                "{agent}"
            );
        }
    }
}
