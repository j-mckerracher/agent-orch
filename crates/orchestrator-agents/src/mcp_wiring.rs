//! How a CLI is told about the MCP servers a launch runs (DPES-1105 phase 6b, DPES-940).
//!
//! Two kinds of server reach a CLI. The internal read-only server, `mcao`, is the daemon's own
//! `--mcp-relay` child; its environment holds the per-turn secret, so a [`McpWiring`] never
//! prints it and never leaves the process except in the argv of the one turn's CLI. External
//! servers are the enabled definitions stored in MCAO; their header and variable values are
//! secrets too, and reach the CLI only in that same argv. Claude Code, Copilot and Codex are wired.

use std::fmt;

use orchestrator_core::mcp_server::{McpKeyValue, McpServerRecord, McpTransport};
use serde_json::{json, Map, Value};

use crate::catalog::toml_basic_string;

/// The name the server is registered under; tool names are `mcp__mcao__<tool>`.
pub const MCP_SERVER_NAME: &str = "mcao";

/// The read-only tools the server offers.
pub const MCP_TOOLS: [&str; 13] = [
    "task_detail",
    "session_events",
    "task_report",
    "tasks_list",
    "projects_list",
    "workstreams_list",
    "reports_list",
    "pulls_list",
    "conversation_messages",
    "pending_attention",
    "recent_proposals",
    "knowledge_list",
    "knowledge_get",
];

/// The action tool: a card the turn proposes, which the daemon stores and runs at once when its
/// bounds allow (DPES-1360). Offered only where [`McpWiring::propose`] is set.
pub const PROPOSE_TOOL: &str = "propose_action";

/// The cloud-agent trigger tool: proposes a cloud implementation task with protocol-valid defaults
/// and runs it through the same bounds and audit trail as [`PROPOSE_TOOL`]. Offered only where
/// [`McpWiring::propose`] is set.
pub const TRIGGER_CLOUD_TOOL: &str = "trigger_cloud_agent";

/// Write-tier MCP tools offered only to turns that may propose actions.
pub const ACTION_TOOLS: [&str; 2] = [PROPOSE_TOOL, TRIGGER_CLOUD_TOOL];

/// What a CLI needs to start the relay. Debug redacts the environment values.
pub struct McpWiring {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Whether the server offers [`PROPOSE_TOOL`] to this turn.
    pub propose: bool,
}

impl fmt::Debug for McpWiring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpWiring")
            .field("command", &self.command)
            .field("args", &self.args)
            .field("env", &"[REDACTED]")
            .field("propose", &self.propose)
            .finish()
    }
}

impl McpWiring {
    /// The `mcao` entry. Built by serde_json, so a quote or backslash in the executable path is
    /// escaped, never concatenated.
    fn entry(&self, server_type: &str) -> Value {
        let env: Map<String, Value> = self
            .env
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        json!({ "type": server_type, "command": self.command, "args": self.args, "env": env })
    }
}

/// The value of Claude's `--mcp-config`: the internal server as `mcao`, then each external server
/// by name. A stdio server is `stdio`; `http` and `sse` servers keep their URL. `None` when there
/// are no servers at all.
pub fn claude_mcp_config_json(
    internal: Option<&McpWiring>,
    external: &[McpServerRecord],
) -> Option<String> {
    mcp_config_json(internal, external, "stdio")
}

/// The value of Copilot's `--additional-mcp-config`: the same servers, with stdio as `local`.
pub fn copilot_mcp_config_json(
    internal: Option<&McpWiring>,
    external: &[McpServerRecord],
) -> Option<String> {
    mcp_config_json(internal, external, "local")
}

fn mcp_config_json(
    internal: Option<&McpWiring>,
    external: &[McpServerRecord],
    stdio: &str,
) -> Option<String> {
    if internal.is_none() && external.is_empty() {
        return None;
    }
    let mut servers = Map::new();
    if let Some(wiring) = internal {
        servers.insert(MCP_SERVER_NAME.into(), wiring.entry(stdio));
    }
    for record in external {
        servers.insert(record.name.clone(), external_entry(record, stdio));
    }
    Some(json!({ "mcpServers": servers }).to_string())
}

/// One external server's entry. Its environment or headers are left out when there are none.
fn external_entry(record: &McpServerRecord, stdio: &str) -> Value {
    match &record.transport {
        McpTransport::Http { url, headers } => remote_entry("http", url, headers),
        McpTransport::Sse { url, headers } => remote_entry("sse", url, headers),
        McpTransport::Stdio { command, args, env } => {
            let mut entry = json!({ "type": stdio, "command": command, "args": args });
            if !env.is_empty() {
                entry["env"] = key_values(env);
            }
            entry
        }
    }
}

fn remote_entry(kind: &str, url: &str, headers: &[McpKeyValue]) -> Value {
    let mut entry = json!({ "type": kind, "url": url });
    if !headers.is_empty() {
        entry["headers"] = key_values(headers);
    }
    entry
}

fn key_values(pairs: &[McpKeyValue]) -> Value {
    Value::Object(
        pairs
            .iter()
            .map(|pair| (pair.name.clone(), Value::String(pair.value.clone())))
            .collect(),
    )
}

/// The tools the internal server offers a turn: the read-only ones, and the action tools when the
/// turn is offered them.
fn internal_tools(internal: Option<&McpWiring>) -> Vec<&'static str> {
    match internal {
        None => Vec::new(),
        Some(wiring) => MCP_TOOLS
            .into_iter()
            .chain(wiring.propose.then_some(ACTION_TOOLS).into_iter().flatten())
            .collect(),
    }
}

/// The `--allowedTools` entries: the tools of the internal server, when there is one, then every
/// tool of each external server, as `mcp__<name>__*`.
pub fn claude_mcp_allowed_tools(
    internal: Option<&McpWiring>,
    external: &[McpServerRecord],
) -> Vec<String> {
    let mut rules: Vec<String> = internal_tools(internal)
        .into_iter()
        .map(|tool| format!("mcp__{MCP_SERVER_NAME}__{tool}"))
        .collect();
    rules.extend(
        external
            .iter()
            .map(|record| format!("mcp__{}__*", record.name)),
    );
    rules
}

/// The `--allow-tool` rules: one `mcao(<tool>)` per tool of the internal server, then each external
/// server's name, which Copilot reads as every tool of that server. `-p` denies any tool no rule
/// allows.
pub fn copilot_mcp_allow_rules(
    internal: Option<&McpWiring>,
    external: &[McpServerRecord],
) -> Vec<String> {
    let mut rules: Vec<String> = internal_tools(internal)
        .into_iter()
        .map(|tool| format!("{MCP_SERVER_NAME}({tool})"))
        .collect();
    rules.extend(external.iter().map(|record| record.name.clone()));
    rules
}

/// The `-c` overrides that register the servers with Codex. Codex reads `mcp_servers.<name>` from
/// its config and a `-c` override sets any key, so no file is needed. Each value is a TOML literal.
pub fn codex_mcp_args(internal: Option<&McpWiring>, external: &[McpServerRecord]) -> Vec<String> {
    let mut overrides = Vec::new();
    if let Some(wiring) = internal {
        let server = format!("mcp_servers.{MCP_SERVER_NAME}");
        overrides.push(format!(
            "{server}.command={}",
            toml_basic_string(&wiring.command)
        ));
        overrides.push(format!("{server}.args={}", toml_array(&wiring.args)));
        let env = wiring
            .env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()));
        overrides.push(format!("{server}.env={}", toml_table(env)));
    }
    for record in external {
        let server = format!("mcp_servers.{}", record.name);
        let mut entries: Vec<String> = vec!["enabled = true".to_owned()];
        match &record.transport {
            McpTransport::Stdio { command, args, env } => {
                entries.push(format!("command = {}", toml_basic_string(command)));
                entries.push(format!("args = {}", toml_array(args)));
                if !env.is_empty() {
                    entries.push(format!("env = {}", toml_table(key_pairs(env))));
                }
            }
            McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
                entries.push(format!("url = {}", toml_basic_string(url)));
                if !headers.is_empty() {
                    entries.push(format!("http_headers = {}", toml_table(key_pairs(headers))));
                }
            }
        }
        overrides.push(format!("{server}={{{}}}", entries.join(", ")));
    }
    overrides
        .into_iter()
        .flat_map(|value| ["-c".to_owned(), value])
        .collect()
}

fn key_pairs(pairs: &[McpKeyValue]) -> impl Iterator<Item = (&str, &str)> {
    pairs
        .iter()
        .map(|pair| (pair.name.as_str(), pair.value.as_str()))
}

fn toml_array(items: &[String]) -> String {
    let body: Vec<String> = items.iter().map(|item| toml_basic_string(item)).collect();
    format!("[{}]", body.join(", "))
}

fn toml_table<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let body: Vec<String> = pairs
        .map(|(name, value)| format!("{} = {}", toml_basic_string(name), toml_basic_string(value)))
        .collect();
    format!("{{{}}}", body.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::mcp_server::McpServerScope;

    fn wiring(command: &str) -> McpWiring {
        McpWiring {
            command: command.to_owned(),
            args: vec!["--mcp-relay".into(), "--port".into(), "4242".into()],
            env: vec![("MCAO_MCP_SECRET".into(), "s3cr3t-value".into())],
            propose: false,
        }
    }

    fn server(name: &str, transport: McpTransport) -> McpServerRecord {
        McpServerRecord {
            id: format!("id-{name}"),
            name: name.to_owned(),
            transport,
            scope: McpServerScope::Machine,
            enabled: true,
            created_at_ms: 1,
            updated_at_ms: 1,
        }
    }

    fn pair(name: &str, value: &str) -> McpKeyValue {
        McpKeyValue {
            name: name.to_owned(),
            value: value.to_owned(),
        }
    }

    #[test]
    fn claude_config_json_has_the_one_server_and_the_env() {
        let json = claude_mcp_config_json(Some(&wiring("/usr/bin/daemon")), &[]).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let servers = value["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        let server = &servers["mcao"];
        assert_eq!(server["type"], "stdio");
        assert_eq!(server["command"], "/usr/bin/daemon");
        assert_eq!(
            server["args"],
            serde_json::json!(["--mcp-relay", "--port", "4242"])
        );
        assert_eq!(
            server["env"],
            serde_json::json!({"MCAO_MCP_SECRET": "s3cr3t-value"})
        );
    }

    #[test]
    fn copilot_config_json_has_one_local_server_with_the_same_command_args_and_env() {
        let json = copilot_mcp_config_json(Some(&wiring("/usr/bin/daemon")), &[]).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        let servers = value["mcpServers"].as_object().unwrap();
        assert_eq!(servers.len(), 1);
        let server = &servers["mcao"];
        assert_eq!(server["type"], "local");
        assert_eq!(server["command"], "/usr/bin/daemon");
        assert_eq!(
            server["args"],
            serde_json::json!(["--mcp-relay", "--port", "4242"])
        );
        assert_eq!(
            server["env"],
            serde_json::json!({"MCAO_MCP_SECRET": "s3cr3t-value"})
        );
    }

    #[test]
    fn server_config_json_round_trips_windows_paths_and_quotes() {
        for command in [
            r"C:\Program Files\MCAO\orchestrator-daemon.exe",
            r#"C:\Users\a "quoted" dir\daemon.exe"#,
            "/tmp/with space/and\"quote/daemon",
        ] {
            for json in [
                claude_mcp_config_json(Some(&wiring(command)), &[]).unwrap(),
                copilot_mcp_config_json(Some(&wiring(command)), &[]).unwrap(),
            ] {
                let value: Value = serde_json::from_str(&json).unwrap();
                assert_eq!(value["mcpServers"]["mcao"]["command"], command, "{json}");
            }
        }
    }

    #[test]
    fn no_server_means_no_config_and_no_rules() {
        assert_eq!(claude_mcp_config_json(None, &[]), None);
        assert_eq!(copilot_mcp_config_json(None, &[]), None);
        assert!(claude_mcp_allowed_tools(None, &[]).is_empty());
        assert!(copilot_mcp_allow_rules(None, &[]).is_empty());
        assert!(codex_mcp_args(None, &[]).is_empty());
    }

    #[test]
    fn the_allowed_tools_name_each_tool_under_the_server() {
        assert_eq!(
            claude_mcp_allowed_tools(Some(&wiring("/bin/daemon")), &[]),
            [
                "mcp__mcao__task_detail",
                "mcp__mcao__session_events",
                "mcp__mcao__task_report",
                "mcp__mcao__tasks_list",
                "mcp__mcao__projects_list",
                "mcp__mcao__workstreams_list",
                "mcp__mcao__reports_list",
                "mcp__mcao__pulls_list",
                "mcp__mcao__conversation_messages",
                "mcp__mcao__pending_attention",
                "mcp__mcao__recent_proposals",
                "mcp__mcao__knowledge_list",
                "mcp__mcao__knowledge_get"
            ]
        );
    }

    #[test]
    fn the_copilot_allow_rules_name_each_tool_under_the_server() {
        assert_eq!(
            copilot_mcp_allow_rules(Some(&wiring("/bin/daemon")), &[]),
            [
                "mcao(task_detail)",
                "mcao(session_events)",
                "mcao(task_report)",
                "mcao(tasks_list)",
                "mcao(projects_list)",
                "mcao(workstreams_list)",
                "mcao(reports_list)",
                "mcao(pulls_list)",
                "mcao(conversation_messages)",
                "mcao(pending_attention)",
                "mcao(recent_proposals)",
                "mcao(knowledge_list)",
                "mcao(knowledge_get)"
            ]
        );
    }

    #[test]
    fn the_action_tool_is_allowed_only_to_a_turn_the_server_offers_it() {
        let offered = McpWiring {
            propose: true,
            ..wiring("/bin/daemon")
        };
        let claude = claude_mcp_allowed_tools(Some(&offered), &[]);
        assert_eq!(
            &claude[claude.len() - 2..],
            &[
                "mcp__mcao__propose_action".to_owned(),
                "mcp__mcao__trigger_cloud_agent".to_owned(),
            ]
        );
        let copilot = copilot_mcp_allow_rules(Some(&offered), &[]);
        assert_eq!(
            &copilot[copilot.len() - 2..],
            &[
                "mcao(propose_action)".to_owned(),
                "mcao(trigger_cloud_agent)".to_owned(),
            ]
        );
        let read_only = wiring("/bin/daemon");
        for tool in ACTION_TOOLS {
            assert!(!claude_mcp_allowed_tools(Some(&read_only), &[])
                .iter()
                .any(|rule| rule.contains(tool)));
            assert!(!copilot_mcp_allow_rules(Some(&read_only), &[])
                .iter()
                .any(|rule| rule.contains(tool)));
        }
    }

    #[test]
    fn external_servers_join_the_internal_one_in_the_claude_config() {
        let remote = server(
            "jira",
            McpTransport::Http {
                url: "https://mcp.example.com/v1".to_owned(),
                headers: vec![pair("Authorization", "Bearer t")],
            },
        );
        let bare = server(
            "bare",
            McpTransport::Stdio {
                command: "/bin/bare".to_owned(),
                args: vec!["--x".to_owned()],
                env: Vec::new(),
            },
        );
        let local = server(
            "local",
            McpTransport::Stdio {
                command: "/bin/local".to_owned(),
                args: Vec::new(),
                env: vec![pair("TOKEN", "v")],
            },
        );
        let sse = server(
            "events",
            McpTransport::Sse {
                url: "http://127.0.0.1:9/sse".to_owned(),
                headers: Vec::new(),
            },
        );
        let value: Value = serde_json::from_str(
            &claude_mcp_config_json(
                Some(&wiring("/usr/bin/daemon")),
                &[remote, bare, local, sse],
            )
            .unwrap(),
        )
        .unwrap();
        let servers = &value["mcpServers"];
        assert_eq!(servers["mcao"]["type"], "stdio");
        assert_eq!(
            servers["jira"],
            serde_json::json!({
                "type": "http",
                "url": "https://mcp.example.com/v1",
                "headers": {"Authorization": "Bearer t"}
            })
        );
        assert_eq!(
            servers["bare"],
            serde_json::json!({"type": "stdio", "command": "/bin/bare", "args": ["--x"]})
        );
        assert_eq!(
            servers["local"],
            serde_json::json!({
                "type": "stdio",
                "command": "/bin/local",
                "args": [],
                "env": {"TOKEN": "v"}
            })
        );
        assert_eq!(
            servers["events"],
            serde_json::json!({"type": "sse", "url": "http://127.0.0.1:9/sse"})
        );
    }

    #[test]
    fn copilot_config_json_marks_stdio_local_and_keeps_remote_types() {
        let remote = server(
            "jira",
            McpTransport::Sse {
                url: "https://mcp.example.com/sse".to_owned(),
                headers: vec![pair("X-Key", "k")],
            },
        );
        let stdio = server(
            "tool",
            McpTransport::Stdio {
                command: "/bin/tool".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
            },
        );
        let json = copilot_mcp_config_json(None, &[remote, stdio]).unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            value["mcpServers"]["jira"],
            serde_json::json!({
                "type": "sse",
                "url": "https://mcp.example.com/sse",
                "headers": {"X-Key": "k"}
            })
        );
        assert_eq!(
            value["mcpServers"]["tool"],
            serde_json::json!({"type": "local", "command": "/bin/tool", "args": []})
        );
    }

    #[test]
    fn external_servers_get_a_wildcard_tool_rule_or_a_server_name_rule() {
        let remote = server(
            "jira",
            McpTransport::Http {
                url: "https://mcp.example.com/v1".to_owned(),
                headers: Vec::new(),
            },
        );
        assert_eq!(
            claude_mcp_allowed_tools(Some(&wiring("/bin/daemon")), std::slice::from_ref(&remote))
                .last(),
            Some(&"mcp__jira__*".to_owned())
        );
        assert_eq!(
            copilot_mcp_allow_rules(None, std::slice::from_ref(&remote)),
            ["jira"]
        );
    }

    #[test]
    fn codex_overrides_set_each_field_an_external_server_has() {
        let remote = server(
            "jira",
            McpTransport::Http {
                url: "https://mcp.example.com/v1".to_owned(),
                headers: vec![pair("Authorization", "Bearer t")],
            },
        );
        let stdio = server(
            "tool",
            McpTransport::Stdio {
                command: "/bin/tool".to_owned(),
                args: vec!["a".to_owned(), "b".to_owned()],
                env: vec![pair("K", "v")],
            },
        );
        let bare = server(
            "bare",
            McpTransport::Stdio {
                command: "/bin/bare".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
            },
        );
        assert_eq!(
            codex_mcp_args(None, &[remote, stdio, bare]),
            [
                "-c",
                r#"mcp_servers.jira={enabled = true, url = "https://mcp.example.com/v1", http_headers = {"Authorization" = "Bearer t"}}"#,
                "-c",
                r#"mcp_servers.tool={enabled = true, command = "/bin/tool", args = ["a", "b"], env = {"K" = "v"}}"#,
                "-c",
                r#"mcp_servers.bare={enabled = true, command = "/bin/bare", args = []}"#,
            ]
        );
    }

    #[test]
    fn wiring_debug_redacts_the_secret() {
        let shown = format!("{:?}", wiring("/usr/bin/daemon"));
        assert!(!shown.contains("s3cr3t-value"), "{shown}");
        assert!(shown.contains("REDACTED"), "{shown}");
    }
}
