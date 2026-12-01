//! Read-time normalizer for legacy persisted agent and model identifiers (DPES-1234).
//!
//! No SQLite schema migration is needed because agent columns have no CHECK constraints.
//! Legacy values (`codex`, `claude-code`, `github-copilot`, `pi`) normalize to `omp`
//! plus their provider prefix (`openai-codex`, `anthropic`, `github-copilot`, or `None`).

use crate::contract::ModelSelection;

/// Canonical agent identifier for the bundled OMP harness.
pub const OMP_AGENT_ID: &str = "omp";

/// Claude aliases that cannot map deterministically to one concrete provider/model id.
const CLAUDE_ALIASES: [&str; 3] = ["opus", "sonnet", "haiku"];

/// Result of normalizing a legacy `(agent, model)` pair at read time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NormalizedAgentSelection {
    pub agent: String,
    pub provider_prefix: Option<&'static str>,
    pub model: Option<String>,
    /// True when a legacy Claude alias (such as `opus`) was cleared to `None`
    /// and the UI should show a one-time notice asking the user to re-select a model.
    pub needs_model_reselect: bool,
}

/// Map a stored agent id (legacy or current) to its canonical OMP provider prefix.
pub fn legacy_provider_prefix(agent: &str) -> Option<&'static str> {
    match agent.trim().to_ascii_lowercase().as_str() {
        "codex" => Some("openai-codex"),
        "claude-code" | "claude code" => Some("anthropic"),
        "github-copilot" | "github copilot" => Some("github-copilot"),
        _ => None,
    }
}

/// True when `agent` is one of the retired legacy harness ids.
pub fn is_legacy_agent(agent: &str) -> bool {
    matches!(
        agent.trim().to_ascii_lowercase().as_str(),
        "codex" | "claude-code" | "claude code" | "github-copilot" | "github copilot" | "pi"
    )
}

/// Normalize any legacy or current agent id to `"omp"` (unknown ids are returned trimmed as-is).
pub fn normalize_agent_id(agent: &str) -> String {
    let trimmed = agent.trim();
    if trimmed.eq_ignore_ascii_case(OMP_AGENT_ID) || is_legacy_agent(trimmed) {
        OMP_AGENT_ID.to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Normalize a legacy `(agent, model)` pair to `agent = "omp"` and `provider/model`.
pub fn normalize_agent_and_model(agent: &str, model: Option<&str>) -> NormalizedAgentSelection {
    let normalized_agent = normalize_agent_id(agent);
    let prefix = legacy_provider_prefix(agent);
    let trimmed_model = model.map(str::trim).filter(|m| !m.is_empty());

    let (normalized_model, needs_model_reselect) = match (prefix, trimmed_model) {
        (_, None) => (None, false),
        (None, Some(m)) => {
            if agent.trim().eq_ignore_ascii_case("pi") {
                (None, false)
            } else {
                (Some(m.to_owned()), false)
            }
        }
        (Some(p), Some(m)) => {
            if m.contains('/') {
                (Some(m.to_owned()), false)
            } else if p == "anthropic"
                && CLAUDE_ALIASES
                    .iter()
                    .any(|alias| m.eq_ignore_ascii_case(alias))
            {
                (None, true)
            } else {
                (Some(format!("{p}/{m}")), false)
            }
        }
    };

    NormalizedAgentSelection {
        agent: normalized_agent,
        provider_prefix: prefix,
        model: normalized_model,
        needs_model_reselect,
    }
}

/// Normalize a [`ModelSelection`] stored under `legacy_agent`.
pub fn normalize_model_selection(
    legacy_agent: &str,
    selection: &ModelSelection,
) -> (ModelSelection, bool) {
    let norm = normalize_agent_and_model(legacy_agent, selection.model.as_deref());
    (
        ModelSelection {
            model: norm.model,
            effort: selection.effort.clone(),
        },
        norm.needs_model_reselect,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_codex_and_copilot_models_with_provider_prefix() {
        let codex = normalize_agent_and_model("codex", Some("gpt-5"));
        assert_eq!(codex.agent, "omp");
        assert_eq!(codex.model.as_deref(), Some("openai-codex/gpt-5"));
        assert!(!codex.needs_model_reselect);

        let copilot = normalize_agent_and_model("github-copilot", Some("claude-sonnet-4.6"));
        assert_eq!(copilot.agent, "omp");
        assert_eq!(
            copilot.model.as_deref(),
            Some("github-copilot/claude-sonnet-4.6")
        );
        assert!(!copilot.needs_model_reselect);

        // Idempotent when already prefixed.
        let already = normalize_agent_and_model("codex", Some("openai-codex/gpt-5"));
        assert_eq!(already.model.as_deref(), Some("openai-codex/gpt-5"));
    }

    #[test]
    fn claude_aliases_clear_model_and_flag_reselect_notice() {
        for alias in ["opus", "sonnet", "haiku"] {
            let norm = normalize_agent_and_model("claude-code", Some(alias));
            assert_eq!(norm.agent, "omp");
            assert_eq!(norm.model, None);
            assert!(norm.needs_model_reselect);
        }

        let concrete = normalize_agent_and_model("claude-code", Some("claude-sonnet-4-5"));
        assert_eq!(
            concrete.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert!(!concrete.needs_model_reselect);
    }

    #[test]
    fn pi_clears_model_and_maps_to_omp() {
        let pi = normalize_agent_and_model("pi", Some("anything"));
        assert_eq!(pi.agent, "omp");
        assert_eq!(pi.provider_prefix, None);
        assert_eq!(pi.model, None);
        assert!(!pi.needs_model_reselect);
    }
}
