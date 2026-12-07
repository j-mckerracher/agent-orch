//! Reviewer view of the approvals on one task (DPES-742). Each row names the approver of a grant
//! that was approved, including one later superseded, and carries the state of the approval.

use super::*;
use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::authorization::ActionKind;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_store::Store;
use serde_json::json;

const TASK: &str = "task-1";
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            settings: json!({}),
        })
        .unwrap();
    let contract = TaskContract {
        cloud_overflow: None,
        id: TASK.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Review a candidate".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    (directory, api)
}

fn pull_request_action(digest: u8) -> ApprovalAction {
    ApprovalAction::new(
        ApprovalActionKind::Delivery(ActionKind::PullRequestCreate),
        ParameterDigest::from_sha256([digest; 32]),
        COMMIT,
        TASK,
    )
    .unwrap()
}

#[test]
fn approvals_for_task_names_the_approver_of_a_superseded_grant() {
    let (_directory, api) = new_api();
    let allowlist = ApproverAllowlist::new("local-user", Vec::<String>::new()).unwrap();
    let agent = Actor::Agent("agent-1".into());
    let user = Actor::User("local-user".into());
    api.store
        .request_approval("approval-1", &pull_request_action(1), &agent, &allowlist)
        .unwrap();
    api.store
        .approve_approval("approval-1", &user, &allowlist)
        .unwrap();
    api.store
        .request_approval("approval-2", &pull_request_action(2), &agent, &allowlist)
        .unwrap();
    api.store
        .reject_approval("approval-2", &user, &allowlist)
        .unwrap();
    api.store
        .request_approval("approval-3", &pull_request_action(3), &agent, &allowlist)
        .unwrap();

    assert_eq!(
        api.dispatch("approvals.for_task", json!({ "task_id": TASK }))
            .unwrap(),
        json!([
            {
                "approval_id": "approval-1",
                "action_kind": "delivery.pull_request_create",
                "state": "superseded",
                "approved_by": { "kind": "user", "id": "local-user" },
                "authority": { "allowlist_entry": "user:local-user", "policy_digest": allowlist.policy_digest() }
            },
            {
                "approval_id": "approval-2",
                "action_kind": "delivery.pull_request_create",
                "state": "rejected",
                "approved_by": null,
                "authority": null
            },
            {
                "approval_id": "approval-3",
                "action_kind": "delivery.pull_request_create",
                "state": "requested",
                "approved_by": null,
                "authority": null
            }
        ])
    );
}

#[test]
fn approvals_for_task_is_an_empty_list_for_an_unknown_task() {
    let (_directory, api) = new_api();

    assert_eq!(
        api.dispatch("approvals.for_task", json!({ "task_id": "no-such-task" }))
            .unwrap(),
        json!([])
    );
}

#[test]
fn approvals_for_task_refuses_a_malformed_task_id() {
    let (_directory, api) = new_api();

    for params in [
        json!({}),
        json!({ "task_id": 7 }),
        json!({ "task_id": "" }),
        json!({ "task_id": TASK, "extra": true }),
    ] {
        assert_eq!(
            api.dispatch("approvals.for_task", params).unwrap_err(),
            RpcError::InvalidParams
        );
    }
}
