//! OMP model catalog and provider sign-in parsing (`omp models --json` and RPC `get_login_providers`).

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

use crate::catalog::{
    display_name, safe_effort, safe_model_id, AgentCatalog, CatalogState, Facet, ModelOption,
};
use crate::modes;
use crate::omp::{LoginProviderStatus, OMP_AGENT};

const MAX_OMP_MODELS: usize = 512;
const MAX_OMP_LEVELS: usize = 16;

/// Parse `omp models --json` stdout into `ModelOption`s.
/// Each entry uses its `selector` (`provider/model`) as `id` and `thinking` as `efforts`.
pub fn parse_omp_models(stdout: &[u8]) -> Option<Vec<ModelOption>> {
    let parsed: Value = serde_json::from_slice(stdout).ok()?;
    let entries = parsed
        .as_array()
        .or_else(|| parsed.get("models").and_then(Value::as_array))?;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let selector = obj
            .get("selector")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && safe_model_id(s));
        let Some(id) = selector else {
            continue;
        };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let name = display_name(
            obj.get("name")
                .or_else(|| obj.get("displayName"))
                .and_then(Value::as_str),
            id,
        );
        let efforts: Vec<String> = obj
            .get("thinking")
            .or_else(|| obj.get("thinkingLevels"))
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|lvl| !lvl.is_empty() && safe_effort(lvl))
                    .map(str::to_owned)
                    .take(MAX_OMP_LEVELS)
                    .collect()
            })
            .unwrap_or_default();
        let default_effort = obj
            .get("defaultThinking")
            .or_else(|| obj.get("default_thinking"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|lvl| !lvl.is_empty() && safe_effort(lvl))
            .map(str::to_owned);
        out.push(ModelOption {
            id: id.to_owned(),
            display_name: name,
            efforts,
            default_effort,
        });
        if out.len() >= MAX_OMP_MODELS {
            break;
        }
    }
    Some(out)
}

/// Parse RPC `get_login_providers` `.data` payload.
pub fn parse_login_providers(data: &Value) -> Option<Vec<LoginProviderStatus>> {
    let list = data
        .get("providers")
        .and_then(Value::as_array)
        .or_else(|| data.as_array())?;
    let mut out = Vec::new();
    for entry in list {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(id);
        let available = obj
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let authenticated = obj
            .get("authenticated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(LoginProviderStatus {
            id: id.to_owned(),
            name: name.to_owned(),
            available,
            authenticated,
        });
    }
    Some(out)
}

/// Filter `models` to those whose `provider/` prefix is in `authenticated_providers`.
pub fn filter_models_by_providers(
    models: Vec<ModelOption>,
    providers: &[LoginProviderStatus],
) -> Vec<ModelOption> {
    let authed: HashSet<&str> = providers
        .iter()
        .filter(|p| p.authenticated)
        .map(|p| p.id.as_str())
        .collect();
    models
        .into_iter()
        .filter(|m| {
            m.id.split_once('/')
                .is_some_and(|(provider, _)| authed.contains(provider))
        })
        .collect()
}

/// Build an [`AgentCatalog`] for OMP from parsed models and login provider statuses.
pub fn build_omp_catalog(
    models: Option<Vec<ModelOption>>,
    providers: Option<Vec<LoginProviderStatus>>,
) -> AgentCatalog {
    let omp_modes = modes::groups(OMP_AGENT);
    let Some(providers) = providers else {
        return AgentCatalog {
            agent: OMP_AGENT.to_owned(),
            provider: None,
            state: CatalogState::Unknown,
            detail: "Could not read OMP login providers. Retry shortly.".to_owned(),
            models: Facet {
                state: CatalogState::Unknown,
                detail: "OMP login provider status was unavailable.".to_owned(),
                items: Vec::new(),
            },
            efforts: Facet {
                state: CatalogState::Unknown,
                detail: "thinking levels are reported per model".to_owned(),
                items: Vec::new(),
            },
            modes: omp_modes,
        };
    };

    let any_authed = providers.iter().any(|p| p.authenticated);
    if !any_authed {
        return AgentCatalog {
            agent: OMP_AGENT.to_owned(),
            provider: None,
            state: CatalogState::AuthenticationFailed,
            detail: "Sign in to at least one provider in OMP to select a model.".to_owned(),
            models: Facet {
                state: CatalogState::AuthenticationFailed,
                detail: "No authenticated OMP provider.".to_owned(),
                items: Vec::new(),
            },
            efforts: Facet {
                state: CatalogState::AuthenticationFailed,
                detail: "thinking levels are reported per model".to_owned(),
                items: Vec::new(),
            },
            modes: omp_modes,
        };
    }

    let Some(all_models) = models else {
        return AgentCatalog {
            agent: OMP_AGENT.to_owned(),
            provider: None,
            state: CatalogState::Unknown,
            detail: "Could not read `omp models --json`. Retry shortly.".to_owned(),
            models: Facet {
                state: CatalogState::Unknown,
                detail: "OMP model catalog was unreadable.".to_owned(),
                items: Vec::new(),
            },
            efforts: Facet {
                state: CatalogState::Unknown,
                detail: "thinking levels are reported per model".to_owned(),
                items: Vec::new(),
            },
            modes: omp_modes,
        };
    };

    let filtered = filter_models_by_providers(all_models, &providers);
    AgentCatalog {
        agent: OMP_AGENT.to_owned(),
        provider: None,
        state: CatalogState::Available,
        detail: "Listed by OMP (`omp models --json`), filtered to authenticated providers."
            .to_owned(),
        models: Facet {
            state: CatalogState::Available,
            detail: "Filtered to authenticated providers.".to_owned(),
            items: filtered,
        },
        efforts: Facet {
            state: CatalogState::Unsupported,
            detail: "thinking levels are reported per model".to_owned(),
            items: Vec::new(),
        },
        modes: omp_modes,
    }
}

/// Run `omp models --json` with a timeout and parse its stdout.
pub async fn probe_omp_models(
    program: &Path,
    working_dir: &Path,
    timeout: Duration,
) -> Option<Vec<ModelOption>> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["models", "--json"])
        .current_dir(working_dir)
        .env("OMP_NO_UPDATE_CHECK", "1")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    let output = tokio::time::timeout(timeout, cmd.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_omp_models(&output.stdout)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_and_filters_models_by_authenticated_providers() {
        let raw = json!([
            {
                "selector": "anthropic/claude-sonnet-4-5",
                "name": "Claude Sonnet 4.5",
                "thinking": ["low", "medium", "high"],
                "defaultThinking": "medium"
            },
            {
                "selector": "openai-codex/gpt-5",
                "name": "GPT-5",
                "thinking": ["low", "high"]
            }
        ])
        .to_string();
        let models = parse_omp_models(raw.as_bytes()).expect("models");
        assert_eq!(models.len(), 2);

        let providers = parse_login_providers(&json!({
            "providers": [
                {"id": "anthropic", "name": "Anthropic", "available": true, "authenticated": true},
                {"id": "openai-codex", "name": "OpenAI Codex", "available": true, "authenticated": false}
            ]
        }))
        .expect("providers");

        let catalog = build_omp_catalog(Some(models), Some(providers));
        assert_eq!(catalog.state, CatalogState::Available);
        assert_eq!(catalog.models.items.len(), 1);
        assert_eq!(catalog.models.items[0].id, "anthropic/claude-sonnet-4-5");
        assert_eq!(
            catalog.models.items[0].efforts,
            vec!["low", "medium", "high"]
        );
    }

    #[test]
    fn no_authenticated_providers_returns_auth_failed() {
        let providers = vec![LoginProviderStatus {
            id: "anthropic".to_owned(),
            name: "Anthropic".to_owned(),
            available: true,
            authenticated: false,
        }];
        let catalog = build_omp_catalog(Some(Vec::new()), Some(providers));
        assert_eq!(catalog.state, CatalogState::AuthenticationFailed);
    }
}
