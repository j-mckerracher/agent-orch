//! `mcp_servers.list`, `mcp_servers.add`, `mcp_servers.set_enabled`, `mcp_servers.remove`, and
//! `mcp_servers.discover`, driven in process. Discovery is checked on temporary config files.

use super::actions::project_code;
use super::actions_task_tests::{register_project, ALPHA};
use super::actions_tests::{call, new_api};
use super::mcp_discover::{discover_from_sources, Format, ScanSource};
use super::*;
use orchestrator_ipc::{Capability, USER_ONLY_METHODS};
use std::path::Path;

fn http_params(name: &str, key: &str, scope: Value) -> Value {
    json!({
        "idempotency_key": key,
        "name": name,
        "transport": {
            "kind": "http",
            "url": "https://mcp.example.com/v1",
            "headers": [{"name": "Authorization", "value": "Bearer s3cret-token"}],
        },
        "scope": scope,
    })
}

#[test]
fn mcp_servers_add_lists_names_and_never_values() {
    let (_dir, api) = new_api();
    assert!(api.capabilities().contains(&Capability::McpServers));
    assert_eq!(
        call(&api, "mcp_servers.list", Value::Null).unwrap(),
        json!({ "servers": [] })
    );

    let created = call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-1", json!({ "kind": "machine" })),
    )
    .unwrap();
    assert_eq!(created["created"], true);
    let server = &created["server"];
    assert_eq!(server["name"], "jira");
    assert_eq!(server["enabled"], true);
    assert_eq!(server["scope"], json!({ "kind": "machine" }));
    assert_eq!(
        server["transport"],
        json!({
            "kind": "http",
            "url": "https://mcp.example.com/v1",
            "header_names": ["Authorization"],
        })
    );

    let listed = call(&api, "mcp_servers.list", json!({})).unwrap();
    assert_eq!(listed["servers"], json!([server]));
    assert!(!listed.to_string().contains("s3cret-token"));
}

#[test]
fn mcp_servers_add_replays_its_key_and_refuses_another_definition_under_it() {
    let (_dir, api) = new_api();
    let params = http_params("jira", "mcp-k-2", json!({ "kind": "machine" }));
    let first = call(&api, "mcp_servers.add", params.clone()).unwrap();
    let replay = call(&api, "mcp_servers.add", params).unwrap();
    assert_eq!(first, replay);
    assert_eq!(
        call(
            &api,
            "mcp_servers.add",
            http_params("other", "mcp-k-2", json!({ "kind": "machine" })),
        )
        .unwrap_err(),
        RpcError::IdempotencyConflict
    );
    let listed = call(&api, "mcp_servers.list", json!({})).unwrap();
    assert_eq!(listed["servers"].as_array().unwrap().len(), 1);
}

#[test]
fn mcp_servers_add_refuses_a_reserved_name_and_a_duplicate_in_the_same_scope() {
    let (_dir, api) = new_api();
    assert_eq!(
        call(
            &api,
            "mcp_servers.add",
            http_params("MCAO", "mcp-k-3", json!({ "kind": "machine" })),
        )
        .unwrap_err(),
        RpcError::InvalidParamsDetail("That name is reserved for MCAO.".to_owned())
    );

    call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-4", json!({ "kind": "machine" })),
    )
    .unwrap();
    assert_eq!(
        call(
            &api,
            "mcp_servers.add",
            http_params("jira", "mcp-k-5", json!({ "kind": "machine" })),
        )
        .unwrap_err(),
        RpcError::Conflict
    );
}

#[test]
fn mcp_servers_add_takes_the_same_name_in_a_project_scope_and_checks_the_project() {
    let (_dir, api) = new_api();
    register_project(&api, ALPHA);
    let alpha_code = project_code(ALPHA);
    call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-6", json!({ "kind": "machine" })),
    )
    .unwrap();
    let scoped = call(
        &api,
        "mcp_servers.add",
        http_params(
            "jira",
            "mcp-k-7",
            json!({ "kind": "project", "id": alpha_code }),
        ),
    )
    .unwrap();
    assert_eq!(
        scoped["server"]["scope"],
        json!({ "kind": "project", "id": alpha_code })
    );

    assert_eq!(
        call(
            &api,
            "mcp_servers.add",
            http_params(
                "other",
                "mcp-k-8",
                json!({ "kind": "project", "id": "p-00000000" }),
            ),
        )
        .unwrap_err(),
        RpcError::NotFound
    );
}

#[test]
fn mcp_servers_add_refuses_a_plain_http_url_to_a_remote_host() {
    let (_dir, api) = new_api();
    let refused = call(
        &api,
        "mcp_servers.add",
        json!({
            "idempotency_key": "mcp-k-9",
            "name": "insecure",
            "transport": { "kind": "sse", "url": "http://mcp.example.com/sse" },
            "scope": { "kind": "machine" },
        }),
    )
    .unwrap_err();
    assert!(matches!(refused, RpcError::InvalidParamsDetail(_)));
}

#[test]
fn mcp_servers_set_enabled_and_remove_change_the_stored_server() {
    let (_dir, api) = new_api();
    let created = call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-10", json!({ "kind": "machine" })),
    )
    .unwrap();
    let id = created["server"]["id"].as_str().unwrap().to_owned();

    let off = call(
        &api,
        "mcp_servers.set_enabled",
        json!({ "idempotency_key": "mcp-k-11", "server_id": id, "enabled": false }),
    )
    .unwrap();
    assert_eq!(off["server"]["enabled"], false);

    let removed = call(
        &api,
        "mcp_servers.remove",
        json!({ "idempotency_key": "mcp-k-12", "server_id": id }),
    )
    .unwrap();
    assert_eq!(removed, json!({ "removed": true, "server_id": id }));
    let gone = call(
        &api,
        "mcp_servers.remove",
        json!({ "idempotency_key": "mcp-k-13", "server_id": id }),
    )
    .unwrap();
    assert_eq!(gone, json!({ "removed": false, "server_id": id }));
    assert_eq!(
        call(
            &api,
            "mcp_servers.set_enabled",
            json!({ "idempotency_key": "mcp-k-14", "server_id": id, "enabled": true }),
        )
        .unwrap_err(),
        RpcError::NotFound
    );
}

#[test]
fn mcp_servers_methods_are_all_user_only() {
    for method in [
        "mcp_servers.list",
        "mcp_servers.add",
        "mcp_servers.set_enabled",
        "mcp_servers.remove",
        "mcp_servers.discover",
    ] {
        assert!(USER_ONLY_METHODS.contains(&method), "{method}");
    }
}

#[test]
fn task_launches_run_the_project_servers_at_auto_and_full_only() {
    let (_dir, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-20", json!({ "kind": "machine" })),
    )
    .unwrap();
    call(
        &api,
        "mcp_servers.add",
        http_params("jira", "mcp-k-21", json!({ "kind": "project", "id": code })),
    )
    .unwrap();
    call(
        &api,
        "mcp_servers.add",
        http_params("wiki", "mcp-k-22", json!({ "kind": "project", "id": code })),
    )
    .unwrap();
    let launched = |permission| {
        crate::executor::external_mcp_for_task_launch(&api.store, permission, ALPHA)
            .unwrap()
            .into_iter()
            .map(|server| (server.name, server.scope.kind_str()))
            .collect::<Vec<_>>()
    };
    assert!(launched(PermissionLevel::Restricted).is_empty());
    assert!(launched(PermissionLevel::Extended).is_empty());
    assert_eq!(
        launched(PermissionLevel::Auto),
        [
            ("jira".to_owned(), "project"),
            ("wiki".to_owned(), "project")
        ]
    );
    assert_eq!(
        launched(PermissionLevel::Full),
        launched(PermissionLevel::Auto)
    );
}

/// A config file named `name` in `dir`. The reply shows it as `~/<name>`, so an expectation does
/// not depend on the temporary folder.
fn scan_source(
    dir: &Path,
    name: &str,
    source: &'static str,
    label: &'static str,
    format: Format,
) -> ScanSource {
    ScanSource {
        source,
        label,
        path: dir.join(name),
        display_path: format!("~/{name}"),
        format,
    }
}

#[test]
fn discovery_reads_json_and_codex_toml_and_never_returns_a_value() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(".claude.json"),
        r#"{
  "numStartups": 3,
  "mcpServers": {
    "atlassian": {
      "type": "http",
      "url": "https://mcp.atlassian.com/v1/mcp",
      "headers": { "Authorization": "Bearer s3cret-header" }
    },
    "blank": { "url": "", "command": "node", "args": ["srv.js"] },
    "docs": {
      "command": "npx",
      "args": ["-y", "docs-server"],
      "env": { "DOCS_TOKEN": "s3cret-env" }
    },
    "legacy": { "type": "sse", "url": "https://sse.example.com/mcp" },
    "Mcao": { "command": "mcao" },
    "nothing": { "type": "http" }
  }
}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("config.toml"),
        r#"[mcp_servers.github]
url = "https://api.githubcopilot.com/mcp/"
http_headers = { "X-Team" = "s3cret-team" }
env_http_headers = { "Authorization" = "GITHUB_AUTH" }

[mcp_servers.local]
command = "uvx"
args = ["codex-server"]
env = { LOCAL_KEY = "s3cret-local" }
env_vars = ["HOME_TOKEN"]

[mcp_servers.off]
command = "off-server"
enabled = false
"#,
    )
    .unwrap();
    let sources = [
        scan_source(
            dir.path(),
            ".claude.json",
            "claude-code",
            "Claude Code",
            Format::Json(&["mcpServers"]),
        ),
        scan_source(dir.path(), "config.toml", "codex", "Codex", Format::Toml),
    ];

    let reply = discover_from_sources(&sources);

    assert_eq!(
        reply["servers"],
        json!([
            {
                "name": "atlassian",
                "source": "claude-code",
                "source_label": "Claude Code",
                "source_path": "~/.claude.json",
                "transport": {
                    "kind": "http",
                    "url": "https://mcp.atlassian.com/v1/mcp",
                    "header_names": ["Authorization"],
                },
            },
            {
                "name": "blank",
                "source": "claude-code",
                "source_label": "Claude Code",
                "source_path": "~/.claude.json",
                "transport": {
                    "kind": "stdio",
                    "command": "node",
                    "args": ["srv.js"],
                    "env_names": [],
                },
            },
            {
                "name": "docs",
                "source": "claude-code",
                "source_label": "Claude Code",
                "source_path": "~/.claude.json",
                "transport": {
                    "kind": "stdio",
                    "command": "npx",
                    "args": ["-y", "docs-server"],
                    "env_names": ["DOCS_TOKEN"],
                },
            },
            {
                "name": "legacy",
                "source": "claude-code",
                "source_label": "Claude Code",
                "source_path": "~/.claude.json",
                "transport": {
                    "kind": "sse",
                    "url": "https://sse.example.com/mcp",
                    "header_names": [],
                },
            },
            {
                "name": "github",
                "source": "codex",
                "source_label": "Codex",
                "source_path": "~/config.toml",
                "transport": {
                    "kind": "http",
                    "url": "https://api.githubcopilot.com/mcp/",
                    "header_names": ["Authorization", "X-Team"],
                },
            },
            {
                "name": "local",
                "source": "codex",
                "source_label": "Codex",
                "source_path": "~/config.toml",
                "transport": {
                    "kind": "stdio",
                    "command": "uvx",
                    "args": ["codex-server"],
                    "env_names": ["HOME_TOKEN", "LOCAL_KEY"],
                },
            },
        ])
    );
    assert_eq!(
        reply["scanned_sources"],
        json!([
            {
                "source": "claude-code",
                "label": "Claude Code",
                "path": "~/.claude.json",
                "found": true,
                "server_count": 4,
            },
            {
                "source": "codex",
                "label": "Codex",
                "path": "~/config.toml",
                "found": true,
                "server_count": 2,
            },
        ])
    );
    let text = reply.to_string();
    for secret in [
        "s3cret-header",
        "s3cret-env",
        "s3cret-team",
        "s3cret-local",
        "GITHUB_AUTH",
    ] {
        assert!(!text.contains(secret), "{secret} was returned");
    }
}

#[test]
fn discovery_treats_missing_and_malformed_files_as_no_servers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("broken.json"), r#"{"mcpServers": {"#).unwrap();
    std::fs::write(dir.path().join("broken.toml"), "[mcp_servers.x").unwrap();
    std::fs::write(
        dir.path().join("cursor.json"),
        r#"{"mcpServers": {"fs": {"command": "fs-mcp"}}}"#,
    )
    .unwrap();
    let json_keys = Format::Json(&["mcpServers"]);
    let sources = [
        scan_source(
            dir.path(),
            "missing.json",
            "claude-desktop",
            "Claude Desktop",
            json_keys,
        ),
        scan_source(
            dir.path(),
            "broken.json",
            "copilot",
            "GitHub Copilot CLI",
            json_keys,
        ),
        scan_source(dir.path(), "broken.toml", "codex", "Codex", Format::Toml),
        scan_source(dir.path(), "cursor.json", "cursor", "Cursor", json_keys),
    ];

    let reply = discover_from_sources(&sources);

    assert_eq!(
        reply["servers"],
        json!([{
            "name": "fs",
            "source": "cursor",
            "source_label": "Cursor",
            "source_path": "~/cursor.json",
            "transport": { "kind": "stdio", "command": "fs-mcp", "args": [], "env_names": [] },
        }])
    );
    assert_eq!(
        reply["scanned_sources"],
        json!([
            {
                "source": "claude-desktop",
                "label": "Claude Desktop",
                "path": "~/missing.json",
                "found": false,
                "server_count": 0,
            },
            {
                "source": "copilot",
                "label": "GitHub Copilot CLI",
                "path": "~/broken.json",
                "found": true,
                "server_count": 0,
            },
            {
                "source": "codex",
                "label": "Codex",
                "path": "~/broken.toml",
                "found": true,
                "server_count": 0,
            },
            {
                "source": "cursor",
                "label": "Cursor",
                "path": "~/cursor.json",
                "found": true,
                "server_count": 1,
            },
        ])
    );
}

#[test]
fn vscode_reads_its_servers_key_and_the_mcp_servers_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("servers.json"),
        r#"{"servers": {"figma": {"type": "http", "url": "https://mcp.figma.com/mcp"}}}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("mcp.json"),
        r#"{"mcpServers": {"figma": {"url": "https://mcp.figma.com/mcp"}}}"#,
    )
    .unwrap();
    let keys = Format::Json(&["servers", "mcpServers"]);
    let sources = [
        scan_source(dir.path(), "servers.json", "vscode", "VS Code", keys),
        scan_source(dir.path(), "mcp.json", "vscode", "VS Code", keys),
    ];

    let reply = discover_from_sources(&sources);

    assert_eq!(reply["servers"][0]["name"], "figma");
    assert_eq!(reply["servers"][1]["name"], "figma");
    assert_eq!(reply["scanned_sources"][0]["server_count"], 1);
    assert_eq!(reply["scanned_sources"][1]["server_count"], 1);
}
