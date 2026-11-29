use super::*;
use orchestrator_core::records::Project;
use serde_json::json;

/// A project rooted at an existing directory, so only the commands under test decide readiness.
fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: directory.path().display().to_string(),
            settings: json!({}),
        })
        .unwrap();
    (directory, api)
}

/// A standard codex task at `permission` whose only verification is `commands`.
fn submit(api: &DaemonApi, permission: &str, commands: Value) -> Result<Value, RpcError> {
    api.dispatch(
        "tasks.submit",
        json!({
            "idempotency_key": format!("readiness-{permission}"),
            "contract": {
                "execution_target": "local",
                "project_id": "project-1",
                "parent_id": null,
                "objective": "verification readiness",
                "kind": "Implement",
                "agent": "codex",
                "dependencies": [],
                "verification": {"Commands": {"commands": commands}},
                "delivery": "ReportOnly",
                "autonomy": "WorkspaceWrites",
                "max_retries": 0,
                "max_repairs": 0,
                "permission": permission,
                "profile": "standard"
            }
        }),
    )
}

#[test]
fn an_unattended_task_is_refused_when_a_command_cannot_run() {
    let (_directory, api) = new_api();
    let result = submit(&api, "restricted", json!([["fm782-no-such-tool", "check"]]));
    let Err(RpcError::InvalidParamsDetail(detail)) = result else {
        panic!("expected a readiness refusal");
    };
    assert!(detail.contains("`fm782-no-such-tool check`"), "{detail}");
    assert!(
        detail.contains("not found on the verifier's PATH"),
        "{detail}"
    );
    assert!(
        detail.contains("docs/verification-profiles.md#unattended-readiness"),
        "{detail}"
    );
}

#[test]
fn an_attended_task_is_admitted_even_when_a_command_cannot_run() {
    let (_directory, api) = new_api();
    submit(&api, "full", json!([["fm782-no-such-tool", "check"]])).unwrap();
}

#[test]
fn an_unattended_task_is_admitted_when_its_commands_are_ready() {
    let (_directory, api) = new_api();
    submit(&api, "restricted", json!([["git", "--version"]])).unwrap();
}

/// A Full task whose only command cannot run: an approval no user watched refuses it, as an attended submit
/// does not, because Full runs unattended under a grant or the orchestrator's own approval.
#[test]
fn an_approved_full_task_is_refused_when_a_command_cannot_run_unattended() {
    let (_directory, api) = new_api();
    let request: TaskSubmitParams = serde_json::from_value(json!({
        "idempotency_key": "readiness-approved",
        "contract": {
            "execution_target": "local",
            "project_id": "project-1",
            "parent_id": null,
            "objective": "verification readiness",
            "kind": "Implement",
            "agent": "codex",
            "dependencies": [],
            "verification": {"Commands": {"commands": [["fm782-no-such-tool", "check"]]}},
            "delivery": "ReportOnly",
            "autonomy": "WorkspaceWrites",
            "max_retries": 0,
            "max_repairs": 0,
            "permission": "full",
            "profile": "standard"
        }
    }))
    .unwrap();
    let Err(RpcError::InvalidParamsDetail(detail)) =
        api.checked_contract_without_catalog(&request, "readiness-approved", true)
    else {
        panic!("expected a readiness refusal");
    };
    assert!(detail.contains("`fm782-no-such-tool check`"), "{detail}");
    assert!(api
        .checked_contract_without_catalog(&request, "readiness-attended", false)
        .is_ok());
}
