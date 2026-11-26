//! `cli_permissions.list`, `cli_permissions.grant`, and `cli_permissions.revoke`, driven in
//! process.

use super::actions::project_code;
use super::actions_task_tests::{register_project, ALPHA};
use super::actions_tests::{call, new_api};
use super::*;
use orchestrator_core::cli_permission::{CliDuration, GUARDED_CLIS};
use orchestrator_ipc::{Capability, USER_ONLY_METHODS};

#[test]
fn cli_permissions_list_returns_default_policy() {
    let (_dir, api) = new_api();
    assert!(api.capabilities().contains(&Capability::CliPermissions));

    let result = call(&api, "cli_permissions.list", Value::Null).unwrap();
    assert_eq!(result["grants"], json!([]));
    assert_eq!(result["more"], json!(false));
    assert_eq!(result["policy"]["guarded_clis"], json!(GUARDED_CLIS));
    let durations: Vec<&str> = CliDuration::ALL.iter().map(|d| d.as_str()).collect();
    assert_eq!(result["policy"]["durations"], json!(durations));
}

#[test]
fn cli_permissions_grant_supports_machine_and_project_scopes_timed_and_forever_and_replays() {
    let (_dir, api) = new_api();
    register_project(&api, ALPHA);
    let alpha_code = project_code(ALPHA);

    let machine_params = json!({
        "cli": "gh",
        "scope": { "kind": "machine" },
        "duration": "30d",
        "idempotency_key": "cli-k-1",
    });
    let created = call(&api, "cli_permissions.grant", machine_params.clone()).unwrap();
    let replay = call(&api, "cli_permissions.grant", machine_params).unwrap();
    assert_eq!(created, replay);

    let grant = &created["grant"];
    assert_eq!(grant["cli"], "gh");
    assert_eq!(grant["scope"], json!({ "kind": "machine" }));
    assert_eq!(grant["duration"], "30d");
    assert_eq!(grant["status"], "active");
    assert!(grant["expires_at_ms"].as_u64().is_some());
    assert_eq!(grant["revoked_at_ms"], Value::Null);

    let project_params = json!({
        "cli": "kubectl",
        "scope": { "kind": "project", "id": alpha_code },
        "duration": "forever",
        "idempotency_key": "cli-k-2",
    });
    let proj_created = call(&api, "cli_permissions.grant", project_params).unwrap();
    let proj_grant = &proj_created["grant"];
    assert_eq!(proj_grant["cli"], "kubectl");
    assert_eq!(
        proj_grant["scope"],
        json!({ "kind": "project", "id": alpha_code, "label": "alpha" })
    );
    assert_eq!(proj_grant["duration"], "forever");
    assert_eq!(proj_grant["expires_at_ms"], Value::Null);
    assert_eq!(proj_grant["status"], "active");

    let docker_params = json!({
        "cli": "docker",
        "scope": { "kind": "machine" },
        "duration": "1d",
        "idempotency_key": "cli-k-3",
    });
    let docker = call(&api, "cli_permissions.grant", docker_params).unwrap();
    assert_eq!(docker["grant"]["cli"], "docker");
    assert_eq!(docker["grant"]["status"], "active");

    let listed = call(&api, "cli_permissions.list", json!({})).unwrap();
    assert_eq!(listed["grants"].as_array().unwrap().len(), 3);
}

#[test]
fn cli_permissions_grant_rejects_invalid_cli_duration_and_unknown_project() {
    let (_dir, api) = new_api();
    register_project(&api, ALPHA);

    assert_eq!(
        call(
            &api,
            "cli_permissions.grant",
            json!({
                "cli": "gh pr",
                "scope": { "kind": "machine" },
                "duration": "1h",
                "idempotency_key": "bad-cli",
            }),
        )
        .unwrap_err(),
        RpcError::GrantInvalid
    );
    assert_eq!(
        call(
            &api,
            "cli_permissions.grant",
            json!({
                "cli": "gh",
                "scope": { "kind": "machine" },
                "duration": "99y",
                "idempotency_key": "bad-dur",
            }),
        )
        .unwrap_err(),
        RpcError::GrantInvalid
    );
    assert_eq!(
        call(
            &api,
            "cli_permissions.grant",
            json!({
                "cli": "gh",
                "scope": { "kind": "project", "id": "p-00000000" },
                "duration": "1d",
                "idempotency_key": "bad-proj",
            }),
        )
        .unwrap_err(),
        RpcError::GrantNotFound
    );
}

#[test]
fn cli_permissions_revoke_revokes_once_is_idempotent_and_missing_returns_not_found() {
    let (_dir, api) = new_api();

    let created = call(
        &api,
        "cli_permissions.grant",
        json!({
            "cli": "aws",
            "scope": { "kind": "machine" },
            "duration": "1d",
            "idempotency_key": "revoke-create",
        }),
    )
    .unwrap();
    let grant_id = created["grant"]["id"].as_str().unwrap().to_owned();

    let revoke_params = json!({
        "grant_id": grant_id,
        "idempotency_key": "revoke-1",
    });
    let revoked = call(&api, "cli_permissions.revoke", revoke_params.clone()).unwrap();
    assert_eq!(revoked["grant"]["status"], "revoked");
    assert!(revoked["grant"]["revoked_at_ms"].as_u64().is_some());

    let replay = call(&api, "cli_permissions.revoke", revoke_params).unwrap();
    assert_eq!(replay, revoked);

    // Active-only list excludes the revoked grant; include_ended brings it back.
    let active_only = call(&api, "cli_permissions.list", json!({})).unwrap();
    assert!(active_only["grants"].as_array().unwrap().is_empty());
    let with_ended = call(
        &api,
        "cli_permissions.list",
        json!({ "include_ended": true }),
    )
    .unwrap();
    assert_eq!(with_ended["grants"].as_array().unwrap().len(), 1);
    assert_eq!(with_ended["grants"][0]["status"], "revoked");

    assert_eq!(
        call(
            &api,
            "cli_permissions.revoke",
            json!({
                "grant_id": "cli-grant-does-not-exist",
                "idempotency_key": "revoke-missing",
            }),
        )
        .unwrap_err(),
        RpcError::GrantNotFound
    );
}

#[test]
fn cli_permissions_writes_are_in_user_only_methods() {
    assert!(USER_ONLY_METHODS.contains(&"cli_permissions.grant"));
    assert!(USER_ONLY_METHODS.contains(&"cli_permissions.revoke"));
    assert!(!USER_ONLY_METHODS.contains(&"cli_permissions.list"));
}
