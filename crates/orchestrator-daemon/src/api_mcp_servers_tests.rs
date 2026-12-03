//! `mcp_servers.list`, `mcp_servers.add`, `mcp_servers.set_enabled`, and `mcp_servers.remove`,
//! driven in process.

use super::actions::project_code;
use super::actions_task_tests::{register_project, ALPHA};
use super::actions_tests::{call, new_api};
use super::*;
use orchestrator_ipc::{Capability, USER_ONLY_METHODS};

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
fn mcp_servers_writes_are_user_only_and_the_list_is_open() {
    for method in [
        "mcp_servers.add",
        "mcp_servers.set_enabled",
        "mcp_servers.remove",
    ] {
        assert!(USER_ONLY_METHODS.contains(&method), "{method}");
    }
    assert!(!USER_ONLY_METHODS.contains(&"mcp_servers.list"));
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
