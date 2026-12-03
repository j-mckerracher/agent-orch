//! The task record as the desktop reads it (DPES-1126). The stored record keeps its shape. The
//! daemon adds three facts it derives from the record: the permission level a task runs at, named
//! explicitly so Restricted is never left implicit, a notice when the worker lacked a tool the
//! task's work needs, and what the worker launched as and with.

use orchestrator_agents::workflow_agent;
use orchestrator_agents::OMP_AGENT;
use orchestrator_core::agent_migration::legacy_provider_prefix;
use orchestrator_core::brief::ShellAccess;
use orchestrator_core::contract::{TaskContract, TaskKind};
use orchestrator_store::TaskRecord;
use serde_json::{json, Value};

use crate::executor::worker_environment::shell_access;

/// The task record as JSON, with `permission_level`, `tools_notice` and `launch` beside the stored fields.
pub(crate) fn task_view(record: &TaskRecord) -> Result<Value, serde_json::Error> {
    let mut value = serde_json::to_value(record)?;
    if let Value::Object(fields) = &mut value {
        fields.insert(
            "permission_level".to_owned(),
            json!(record.contract.permission.as_str()),
        );
        fields.insert(
            "tools_notice".to_owned(),
            tools_notice(record).unwrap_or(Value::Null),
        );
        fields.insert("launch".to_owned(), launch(&record.contract));
    }
    Ok(value)
}

/// What the worker launched as and with, read from the stored contract. The provider is the model
/// id's prefix, or the retired agent's own provider when the id has none. A model or effort the
/// task did not choose is `null`: the adapter picked its default and the record does not keep it.
/// The workflow agent and its skill are named only for OMP, which launches with them every time;
/// Claude Code and Copilot launch plain when the installed CLI lacks the flags, which is not
/// recorded, so theirs are `null` and read as unknown.
fn launch(contract: &TaskContract) -> Value {
    let selection = contract.model_selection.as_ref();
    let chosen = selection.and_then(|selection| selection.model.as_deref());
    let (provider, model) = match chosen.and_then(|model| model.split_once('/')) {
        Some((provider, model)) => (Some(provider), Some(model)),
        None => (legacy_provider_prefix(&contract.agent), chosen),
    };
    let with_workflow_agent = contract.agent == OMP_AGENT;
    json!({
        "harness": contract.agent,
        "provider": provider,
        "model": model,
        "effort": selection.and_then(|selection| selection.effort.as_deref()),
        "workflow_agent": with_workflow_agent.then_some(workflow_agent::AGENT_ID),
        "skills": with_workflow_agent.then_some([workflow_agent::SKILL_ID]),
    })
}

/// The notice an implementation task gets when its level gave the worker no shell that can run
/// the project's tests. Read-only work needs no such shell and gets no notice. The text is the
/// daemon's own: nothing the agent wrote reaches it.
fn tools_notice(record: &TaskRecord) -> Option<Value> {
    let contract = &record.contract;
    if contract.kind != TaskKind::Implement {
        return None;
    }
    let (tools, reason) = match shell_access(&contract.agent, contract.permission) {
        ShellAccess::None => (
            vec!["shell"],
            "This task ran at restricted permission, which gives the worker no shell. It could \
             not run the project's tests.",
        ),
        ShellAccess::ReadOnlyGit => (
            vec!["shell beyond read-only git"],
            "This task ran at extended permission, where the worker's shell runs read-only git \
             only. It could not run the project's tests.",
        ),
        ShellAccess::Checked | ShellAccess::Unchecked => return None,
    };
    Some(json!({"kind": "lacked_tools", "tools": tools, "reason": reason}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use orchestrator_core::contract::{AutonomyPolicy, DeliveryPolicy, VerificationPolicy};
    use orchestrator_core::permission::PermissionLevel;
    use orchestrator_core::task::TaskState;

    fn record(kind: TaskKind, agent: &str, permission: PermissionLevel) -> TaskRecord {
        TaskRecord {
            contract: orchestrator_core::contract::TaskContract {
                id: "t-1".into(),
                project_id: "/repo".into(),
                parent_id: None,
                objective: "Add a parser test.".into(),
                kind,
                agent: agent.into(),
                dependencies: Vec::new(),
                verification: VerificationPolicy::None,
                delivery: DeliveryPolicy::LocalReview,
                autonomy: AutonomyPolicy::WorkspaceWrites,
                max_retries: 0,
                max_repairs: 0,
                model_selection: None,
                permission,
                work_item: None,
                execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
                title: None,
            },
            assignment: None,
            state: TaskState::Created,
            attempts: Vec::new(),
            sessions: Vec::new(),
            events: Vec::new(),
            version: 0,
        }
    }

    #[test]
    fn every_task_names_its_level_and_a_restricted_one_is_not_implicit() {
        let view = task_view(&record(
            TaskKind::Investigate,
            "claude-code",
            PermissionLevel::Restricted,
        ))
        .unwrap();
        assert_eq!(view["permission_level"], "restricted");
        assert_eq!(view["tools_notice"], Value::Null);
        // The stored contract still omits a Restricted level, as before.
        assert!(view["contract"].get("permission").is_none());
    }

    #[test]
    fn an_implement_task_without_a_shell_gets_a_lacked_tools_notice() {
        let view = task_view(&record(
            TaskKind::Implement,
            "claude-code",
            PermissionLevel::Restricted,
        ))
        .unwrap();
        assert_eq!(view["tools_notice"]["kind"], "lacked_tools");
        assert_eq!(view["tools_notice"]["tools"], json!(["shell"]));
        assert!(view["tools_notice"]["reason"]
            .as_str()
            .unwrap()
            .contains("restricted permission"));
    }

    #[test]
    fn an_implement_task_at_extended_says_its_shell_reads_git_only() {
        let view = task_view(&record(
            TaskKind::Implement,
            "github-copilot",
            PermissionLevel::Extended,
        ))
        .unwrap();
        assert_eq!(view["permission_level"], "extended");
        assert_eq!(
            view["tools_notice"]["tools"],
            json!(["shell beyond read-only git"])
        );
    }

    #[test]
    fn an_implement_task_with_a_checked_shell_gets_no_notice() {
        let view = task_view(&record(
            TaskKind::Implement,
            "claude-code",
            PermissionLevel::Auto,
        ))
        .unwrap();
        assert_eq!(view["permission_level"], "auto");
        assert_eq!(view["tools_notice"], Value::Null);
    }

    fn choosing(mut record: TaskRecord, model: Option<&str>, effort: Option<&str>) -> TaskRecord {
        record.contract.model_selection = Some(orchestrator_core::contract::ModelSelection {
            model: model.map(str::to_owned),
            effort: effort.map(str::to_owned),
        });
        record
    }

    #[test]
    fn an_omp_task_names_its_harness_provider_model_effort_workflow_agent_and_skill() {
        let record = choosing(
            record(TaskKind::Implement, "omp", PermissionLevel::Auto),
            Some("anthropic/claude-opus-4-5"),
            Some("high"),
        );
        assert_eq!(
            task_view(&record).unwrap()["launch"],
            json!({
                "harness": "omp",
                "provider": "anthropic",
                "model": "claude-opus-4-5",
                "effort": "high",
                "workflow_agent": "pstack:workflow-agent",
                "skills": ["workflow-router"],
            })
        );
    }

    #[test]
    fn a_model_the_task_did_not_choose_stays_null_and_a_model_id_with_slashes_splits_once() {
        let unchosen = record(TaskKind::Implement, "omp", PermissionLevel::Auto);
        let launch = &task_view(&unchosen).unwrap()["launch"];
        assert_eq!(launch["provider"], Value::Null);
        assert_eq!(launch["model"], Value::Null);
        assert_eq!(launch["effort"], Value::Null);

        let routed = choosing(unchosen, Some("openrouter/anthropic/claude-opus-4-5"), None);
        let launch = &task_view(&routed).unwrap()["launch"];
        assert_eq!(launch["provider"], "openrouter");
        assert_eq!(launch["model"], "anthropic/claude-opus-4-5");
    }

    #[test]
    fn a_retired_agent_gets_its_provider_and_no_workflow_agent_claim() {
        let record = choosing(
            record(TaskKind::Implement, "claude-code", PermissionLevel::Auto),
            Some("claude-opus-4-5"),
            None,
        );
        assert_eq!(
            task_view(&record).unwrap()["launch"],
            json!({
                "harness": "claude-code",
                "provider": "anthropic",
                "model": "claude-opus-4-5",
                "effort": null,
                "workflow_agent": null,
                "skills": null,
            })
        );
    }
}
