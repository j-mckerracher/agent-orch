//! Per-project defaults served and enforced (DPES-1105 phase 4b). Every test drives an
//! in-process `DaemonApi` over a real store. The project root the proposal tests use is a
//! path that does not exist (`ALPHA`). Unattended admission refuses a missing root whose
//! project has checks (DPES-782), so the two tests that approve a task with checks root
//! `ALPHA` at a real directory. The two tests that register a real repository never submit
//! a task.

use orchestrator_store::{DispatchDefaults, ProjectDefaultsRow, SettingsPatch};

use super::actions::project_code;
use super::actions_task_tests::{
    assert_executed, assert_failed, proposed_task_id, register_project, task_count, ALPHA,
};
use super::actions_tests::{call, new_api, propose, resolve};
use super::projects_defaults::envelope_for;
use super::*;

const OBJECTIVE: &str = "Add unit tests for the retry module.";

fn task_action(code: &str, delivery: &str) -> String {
    task_action_for(code, delivery, OBJECTIVE)
}

/// Two actions with one project, objective and agent share a supersede subject and the newer
/// replaces the older, so a block that holds both asks for different objectives.
fn task_action_for(code: &str, delivery: &str, objective: &str) -> String {
    json!({
        "kind": "task.propose",
        "execution_target": "local",
        "project": code,
        "objective": objective,
        "agent": "codex",
        "delivery": delivery,
    })
    .to_string()
}

/// A scout names no delivery, so the daemon's default for a scout decides it.
fn scout_action(code: &str) -> String {
    json!({
        "kind": "task.propose",
        "execution_target": "local",
        "project": code,
        "objective": OBJECTIVE,
        "agent": "codex",
        "task_kind": "Investigate",
    })
    .to_string()
}

/// `git` resolves wherever the daemon runs and its readiness probe is cheap. These tests
/// never run it.
fn checks() -> Vec<Vec<String>> {
    vec![vec!["git".to_owned(), "--version".to_owned()]]
}

/// Registers `ALPHA` at a real directory, so unattended admission finds its root.
fn register_alpha_in_directory(api: &DaemonApi) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    api.store
        .register_project(&Project {
            id: ALPHA.to_owned(),
            root_path: root.path().display().to_string(),
            settings: json!({}),
        })
        .unwrap();
    root
}

/// Writes the defaults row of `ALPHA`, as the user's `projects.set_defaults` would.
fn set_row(api: &DaemonApi, mode: &str) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: ALPHA.to_owned(),
            mode: mode.to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: checks(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: false,
        })
        .unwrap();
}

fn chat_pr_delivery(api: &DaemonApi, on: bool) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            chat_pr_delivery: Some(on),
            ..SettingsPatch::default()
        })
        .unwrap();
}

/// Params of `projects.set_defaults` for `project_id`, with `overrides` laid over a valid
/// `direct-pr` row.
fn set_params(project_id: &str, key: &str, overrides: Value) -> Value {
    let mut params = json!({
        "project_id": project_id,
        "mode": "direct-pr",
        "base_branch": null,
        "branch_prefix": null,
        "checks": [["cargo", "test"]],
        "merge_method": "squash",
        "idempotency_key": key,
    });
    for (name, value) in overrides.as_object().unwrap() {
        params[name] = value.clone();
    }
    params
}

/// A git repository with one commit on `main`, registered with the daemon.
fn register_real_project(api: &DaemonApi) -> (tempfile::TempDir, String) {
    let repository = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let status = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@example.invalid",
            ])
            .args(args)
            .current_dir(repository.path())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "--initial-branch=main"]);
    git(&["commit", "-q", "--allow-empty", "-m", "initial"]);
    let registered = call(
        api,
        "projects.register",
        json!({"path": repository.path().to_str().unwrap()}),
    )
    .unwrap();
    let id = registered["id"].as_str().unwrap().to_owned();
    (repository, id)
}

#[test]
fn an_unconfigured_repository_allows_cloud_implementation_without_granting_pr_delivery() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    chat_pr_delivery(&api, false);
    let code = project_code(ALPHA);

    let implement = envelope_for(&api.store, Some(ALPHA), TaskKind::Implement).unwrap();
    assert!(implement.execution_grants(ExecutionTarget::Cloud));
    assert!(!implement.delivery_grants(DeliveryPolicy::PullRequest));
    let investigate = envelope_for(&api.store, Some(ALPHA), TaskKind::Investigate).unwrap();
    assert!(!investigate.execution_grants(ExecutionTarget::Cloud));
    assert_eq!(
        call(&api, "projects.list", Value::Null).unwrap(),
        json!([{"id": ALPHA, "code": code, "mode": "direct-pr", "cloud_execution": true}])
    );
    let defaults = call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap();
    assert_eq!(
        defaults,
        json!({"defaults": {
            "mode": "direct-pr",
            "base_branch": null,
            "branch_prefix": null,
            "checks": [],
            "cloud_execution": true,
            "cloud_overflow": true,
            "focused_checks": [],
            "merge_method": "squash",
            "agent": null,
            "rules": null,
            "configured": false,
            "suggested_checks": [],
        }})
    );
    assert!(
        api.store.project_defaults(ALPHA).unwrap().is_none(),
        "a read writes nothing"
    );

    let ids = propose(
        &api,
        "t1",
        &format!(
            "{}, {}",
            task_action(&code, "LocalReview"),
            task_action_for(
                &code,
                "PullRequest",
                "Open a pull request for the retry module."
            )
        ),
    );
    let approved = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_executed(&approved, &proposed_task_id(&ids[0]));
    assert_eq!(
        approved["proposal"]["target"],
        json!({
            "project_name": "alpha", "machine_busy": false,
            "below_project_default": true, "project_mode": "direct-pr"
        })
    );
    let task = api.store.get(&proposed_task_id(&ids[0])).unwrap();
    assert_eq!(task.contract.verification, VerificationPolicy::None);
    // A proposal made with PR delivery off is refused.
    let denied = resolve(&api, &ids[1], "approve", "k-2").unwrap();
    assert_failed(&denied, "action_denied");
    assert_eq!(denied["proposal"]["denial"], "delivery_not_authorized");
    assert_eq!(task_count(&api), 1);
}

#[test]
fn cloud_opt_out_keeps_the_inherited_verification_policy() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    call(
        &api,
        "settings.set",
        json!({
            "idempotency_key": "machine-checks",
            "policy_defaults": {"mode": "no-mistakes", "checks": checks()},
        }),
    )
    .unwrap();
    let before = call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap();
    let defaults = &before["defaults"];
    assert_eq!(defaults["mode"], "no-mistakes");
    assert_eq!(defaults["checks"], json!(checks()));
    assert_eq!(defaults["cloud_execution"], true);
    assert_eq!(defaults["configured"], false);

    let saved = call(
        &api,
        "projects.set_defaults",
        set_params(
            ALPHA,
            "turn-cloud-off",
            json!({
                "mode": defaults["mode"],
                "checks": defaults["checks"],
                "cloud_execution": false,
            }),
        ),
    )
    .unwrap();
    assert_eq!(saved["defaults"]["mode"], "no-mistakes");
    assert_eq!(saved["defaults"]["checks"], json!(checks()));
    assert_eq!(saved["defaults"]["cloud_execution"], false);
}

#[test]
fn a_local_only_project_with_checks_proposes_tasks_that_run_them() {
    let (_directory, api) = new_api();
    let _root = register_alpha_in_directory(&api);
    set_row(&api, "local-only");
    let code = project_code(ALPHA);
    let saved = VerificationPolicy::Commands {
        commands: checks(),
    };

    let envelope = envelope_for(&api.store, Some(ALPHA), TaskKind::Implement).unwrap();
    assert_eq!(envelope.verification, saved);
    let ids = propose(&api, "t1", &task_action(&code, "LocalReview"));
    let approved = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_executed(&approved, &proposed_task_id(&ids[0]));
    let task = api.store.get(&proposed_task_id(&ids[0])).unwrap();
    assert_eq!(task.contract.verification, saved);
}

#[test]
fn a_scout_that_names_no_delivery_in_a_local_only_project_is_report_only() {
    let (_directory, api) = new_api();
    let _root = register_alpha_in_directory(&api);
    set_row(&api, "local-only");
    let code = project_code(ALPHA);

    let ids = propose(&api, "t1", &scout_action(&code));
    let approved = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_executed(&approved, &proposed_task_id(&ids[0]));
    let task = api.store.get(&proposed_task_id(&ids[0])).unwrap();
    assert_eq!(task.contract.delivery, DeliveryPolicy::ReportOnly);
}

#[test]
fn a_pr_mode_without_the_chat_setting_asks_for_local_review_and_says_so() {
    let (_directory, api) = new_api();
    let _root = register_alpha_in_directory(&api);
    set_row(&api, "direct-pr");
    chat_pr_delivery(&api, false);
    let code = project_code(ALPHA);

    let envelope = envelope_for(&api.store, Some(ALPHA), TaskKind::Implement).unwrap();
    assert!(envelope.delivery_grants(DeliveryPolicy::LocalReview));
    assert!(!envelope.delivery_grants(DeliveryPolicy::PullRequest));

    let ids = propose(
        &api,
        "t1",
        &format!(
            "{}, {}",
            task_action(&code, "LocalReview"),
            task_action_for(
                &code,
                "PullRequest",
                "Open a pull request for the retry module."
            )
        ),
    );
    let approved = resolve(&api, &ids[0], "approve", "k-1").unwrap();
    assert_executed(&approved, &proposed_task_id(&ids[0]));
    let target = &approved["proposal"]["target"];
    assert_eq!(target["below_project_default"], true, "{approved}");
    assert_eq!(target["project_mode"], "direct-pr", "{approved}");
    // The project's checks ride on the task, whatever the setting.
    let task = api.store.get(&proposed_task_id(&ids[0])).unwrap();
    assert_eq!(task.contract.delivery, DeliveryPolicy::LocalReview);
    assert_eq!(
        task.contract.verification,
        VerificationPolicy::Commands { commands: checks() }
    );
    let denied = resolve(&api, &ids[1], "approve", "k-2").unwrap();
    assert_failed(&denied, "action_denied");
    assert_eq!(task_count(&api), 1);
}

#[test]
fn omitted_implementation_delivery_binds_the_permitted_default_before_approval() {
    use orchestrator_core::orchestrator_action::BlockScope;

    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let delivery = |mut task: Value| {
        task["kind"] = json!("task.propose");
        task["project"] = json!(code);
        task["execution_target"] = json!("local");
        task["objective"] = json!(OBJECTIVE);
        task["agent"] = json!("codex");
        let body = json!({"mcao_actions": 1, "actions": [task]});
        let held = format!("```mcao-actions\n{body}\n```");
        let card = projects_defaults::parse_proposals(&api.store, &held, BlockScope::Global)
            .unwrap()
            .actions()[0]
            .canonical(None);
        serde_json::from_str::<Value>(&card.json).unwrap()["delivery"].clone()
    };
    assert_eq!(delivery(json!({})), "PullRequest");
    assert_eq!(delivery(json!({"delivery":"LocalReview"})), "LocalReview");
    assert_eq!(delivery(json!({"task_kind":"Investigate"})), "ReportOnly");
    chat_pr_delivery(&api, false);
    assert_eq!(delivery(json!({})), "LocalReview");
    chat_pr_delivery(&api, true);
    set_row(&api, "direct-pr");
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            auto_create_pull_requests: Some(false),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
    assert_eq!(delivery(json!({})), "LocalReview");
    assert!(
        !projects_defaults::envelope_for(&api.store, Some(ALPHA), TaskKind::Implement)
            .unwrap()
            .delivery_grants(DeliveryPolicy::PullRequest)
    );
    set_row(&api, "local-only");
    assert_eq!(delivery(json!({})), "LocalReview");
}

#[test]
fn a_pr_mode_with_the_chat_setting_allows_pull_request_delivery() {
    let (_directory, api) = new_api();
    let _root = register_alpha_in_directory(&api);
    set_row(&api, "direct-pr");
    chat_pr_delivery(&api, true);
    let code = project_code(ALPHA);

    let ids = propose(&api, "t1", &task_action(&code, "PullRequest"));
    let approved = resolve(&api, &ids[0], "approve", "k-1").unwrap();

    assert_executed(&approved, &proposed_task_id(&ids[0]));
    assert!(approved["proposal"]["target"]
        .get("below_project_default")
        .is_none());
    let task = api.store.get(&proposed_task_id(&ids[0])).unwrap();
    assert_eq!(task.contract.delivery, DeliveryPolicy::PullRequest);
    assert_eq!(
        task.contract.verification,
        VerificationPolicy::Commands { commands: checks() }
    );
    // Approval is still required: the autonomy never rises.
    assert_eq!(task.contract.autonomy, AutonomyPolicy::ApprovalRequired);
}

#[test]
fn lowering_the_setting_between_propose_and_approve_denies_the_card() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_row(&api, "no-mistakes");
    chat_pr_delivery(&api, true);
    let code = project_code(ALPHA);
    let ids = propose(&api, "t1", &task_action(&code, "PullRequest"));

    chat_pr_delivery(&api, false);
    let denied = resolve(&api, &ids[0], "approve", "k-1").unwrap();

    assert_failed(&denied, "action_denied");
    assert_eq!(denied["proposal"]["denial"], "delivery_not_authorized");
    assert_eq!(task_count(&api), 0, "nothing was created");
    // A denied card is never executable, even after the setting is raised again.
    chat_pr_delivery(&api, true);
    assert_eq!(
        resolve(&api, &ids[0], "approve", "k-2"),
        Err(RpcError::ProposalNotPending)
    );
    assert_eq!(task_count(&api), 0);
}

#[test]
fn lowering_the_mode_between_propose_and_approve_denies_the_card() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_row(&api, "direct-pr");
    chat_pr_delivery(&api, true);
    let code = project_code(ALPHA);
    let ids = propose(&api, "t1", &task_action(&code, "PullRequest"));

    api.store.reset_project_defaults(ALPHA).unwrap();
    let denied = resolve(&api, &ids[0], "approve", "k-1").unwrap();

    assert_failed(&denied, "action_denied");
    assert_eq!(task_count(&api), 0);
}

#[test]
fn a_reject_is_never_rechecked() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = propose(&api, "t1", &task_action(&code, "PullRequest"));

    let rejected = resolve(&api, &ids[0], "reject", "k-1").unwrap();

    assert_eq!(rejected["proposal"]["state"], "rejected", "{rejected}");
}

#[test]
fn projects_set_defaults_refuses_no_mistakes_without_checks() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    let refused = call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "s-1", json!({"mode": "no-mistakes", "checks": []})),
    );

    assert!(
        matches!(refused, Err(RpcError::InvalidParamsDetail(_))),
        "{refused:?}"
    );
    assert!(api.store.project_defaults(ALPHA).unwrap().is_none());
}

#[test]
fn projects_set_defaults_refuses_the_orchestrator_namespace() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    for (index, prefix) in ["orchestrator/", "orchestrator/review/", "no-slash", "a//b/"]
        .into_iter()
        .enumerate()
    {
        let refused = call(
            &api,
            "projects.set_defaults",
            set_params(
                ALPHA,
                &format!("s-{index}"),
                json!({"branch_prefix": prefix}),
            ),
        );
        assert!(
            matches!(refused, Err(RpcError::InvalidParamsDetail(_))),
            "{prefix}"
        );
    }
    assert!(api.store.project_defaults(ALPHA).unwrap().is_none());
}

#[test]
fn projects_set_defaults_refuses_a_base_branch_that_does_not_exist() {
    let (_directory, api) = new_api();
    let (_repository, id) = register_real_project(&api);

    for (index, branch) in ["no-such-branch", "../escape", "-option", "HEAD"]
        .into_iter()
        .enumerate()
    {
        let refused = call(
            &api,
            "projects.set_defaults",
            set_params(&id, &format!("s-{index}"), json!({"base_branch": branch})),
        );
        assert!(
            matches!(refused, Err(RpcError::InvalidParamsDetail(_))),
            "{branch}"
        );
    }
    assert!(
        api.store.project_defaults(&id).unwrap().is_none(),
        "nothing was written"
    );
}

#[test]
fn projects_set_defaults_stores_a_valid_row_once_and_get_returns_it() {
    let (_directory, api) = new_api();
    let (_repository, id) = register_real_project(&api);
    let params = set_params(
        &id,
        "s-1",
        json!({"base_branch": "main", "branch_prefix": "team/"}),
    );

    let first = call(&api, "projects.set_defaults", params.clone()).unwrap();
    let again = call(&api, "projects.set_defaults", params).unwrap();

    assert_eq!(first, again, "a replayed key answers the stored result");
    assert_eq!(
        first,
        json!({"defaults": {
            "mode": "direct-pr",
            "base_branch": "main",
            "branch_prefix": "team/",
            "checks": [["cargo", "test"]],
            "cloud_execution": true,
            "cloud_overflow": true,
            "focused_checks": [],
            "merge_method": "squash",
            "agent": null,
            "rules": null,
            "configured": true,
            "suggested_checks": [],
        }})
    );
    let read = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(read, first);
    let listed = call(&api, "projects.list", Value::Null).unwrap();
    assert_eq!(listed[0]["mode"], "direct-pr");
    assert!(listed[0].get("archived").is_none());
    // An unknown project is not found, and a bad mode is refused.
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            set_params("/no/such/project", "s-2", json!({}))
        ),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            set_params(&id, "s-3", json!({"mode": "yolo"}))
        ),
        Err(RpcError::InvalidParamsDetail(
            "the project mode must be local-only, direct-pr or no-mistakes".to_owned()
        ))
    );
    assert_eq!(
        call(
            &api,
            "projects.get_defaults",
            json!({"project_id": "/no/such/project"})
        ),
        Err(RpcError::NotFound)
    );
}

#[test]
fn get_defaults_suggests_the_root_checks_until_the_user_saves() {
    let (_directory, api) = new_api();
    let (repository, id) = register_real_project(&api);
    let manifest = repository.path().join("Cargo.toml");
    std::fs::write(manifest, "[package]\nname = \"sample\"\n").unwrap();

    let before = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(before["defaults"]["configured"], false);
    assert_eq!(before["defaults"]["checks"], json!([]));
    assert_eq!(before["defaults"]["suggested_checks"], json!([["cargo", "test"]]));

    let params = set_params(&id, "suggest-1", json!({}));
    call(&api, "projects.set_defaults", params).unwrap();
    let after = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(after["defaults"]["configured"], true);
    assert_eq!(after["defaults"]["checks"], json!([["cargo", "test"]]));
    assert_eq!(after["defaults"]["suggested_checks"], json!([["cargo", "test"]]));
}

#[test]
fn projects_set_defaults_refuses_a_focused_check_that_is_not_configured() {
    let (_directory, api) = new_api();
    let (_repository, id) = register_real_project(&api);
    let params = set_params(&id, "s-1", json!({"focused_checks": [["npm", "test"]]}));

    assert_eq!(
        call(&api, "projects.set_defaults", params),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn projects_set_defaults_keeps_marks_only_while_their_checks_stay_configured() {
    let (_directory, api) = new_api();
    let (_repository, id) = register_real_project(&api);
    let both = json!([["cargo", "test"], ["npm", "test"]]);
    call(
        &api,
        "projects.set_defaults",
        set_params(
            &id,
            "s-1",
            json!({"checks": both, "focused_checks": [["npm", "test"]]}),
        ),
    )
    .unwrap();

    let kept = call(
        &api,
        "projects.set_defaults",
        set_params(&id, "s-2", json!({"checks": [["npm", "test"]]})),
    )
    .unwrap();
    assert_eq!(kept["defaults"]["focused_checks"], json!([["npm", "test"]]));

    let dropped = call(
        &api,
        "projects.set_defaults",
        set_params(&id, "s-3", json!({"checks": [["cargo", "test"]]})),
    )
    .unwrap();
    assert_eq!(dropped["defaults"]["focused_checks"], json!([]));
}

#[test]
fn settings_carry_chat_pr_delivery_and_it_is_on_by_default() {
    let (_directory, api) = new_api();

    let before = call(&api, "settings.get", Value::Null).unwrap();
    assert_eq!(before["chat_pr_delivery"], true);

    let set = call(
        &api,
        "settings.set",
        json!({"idempotency_key": "c-1", "chat_pr_delivery": false}),
    )
    .unwrap();
    assert_eq!(set["chat_pr_delivery"], false);
    assert!(!api.store.orchestrator_settings().unwrap().chat_pr_delivery);
    assert_eq!(
        call(&api, "settings.set", json!({"idempotency_key": "c-2"})),
        Err(RpcError::InvalidParams)
    );
}

/// Writes the machine-wide task policy through `settings.set`, with no checks.
fn set_machine(api: &DaemonApi, mode: &str) {
    call(
        api,
        "settings.set",
        json!({
            "idempotency_key": format!("machine-{mode}"),
            "policy_defaults": {"mode": mode, "checks": []},
        }),
    )
    .unwrap();
}

/// A project row with `local-only` and no checks, which the machine default does not reach.
fn set_local_row(api: &DaemonApi) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: ALPHA.to_owned(),
            mode: "local-only".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: false,
        })
        .unwrap();
}

/// A real directory and its canonical form, as the home directory setting saves it.
fn home_dir() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let canonical = home_directory::resolve(directory.path().to_str().unwrap()).unwrap();
    (directory, canonical.to_str().unwrap().to_owned())
}

/// A `tasks.submit` body that names no delivery or verification, so the task inherits.
fn inheriting_submit(project_id: &str) -> Value {
    json!({
        "idempotency_key": "inherit",
        "contract": {
            "execution_target": "local",
            "project_id": project_id,
            "parent_id": null,
            "objective": OBJECTIVE,
            "kind": "Implement",
            "agent": "codex",
            "dependencies": [],
            "autonomy": "WorkspaceWrites",
            "max_retries": 1,
            "max_repairs": 1,
            "profile": "standard"
        }
    })
}

#[test]
fn effective_policy_layers_task_then_project_then_machine() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    let nothing = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA}),
    )
    .unwrap();
    assert_eq!(
        nothing["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );
    assert_eq!(
        nothing["verification"],
        json!({"value": "None", "layer": "machine"})
    );

    set_machine(&api, "direct-pr");
    assert_eq!(
        call(&api, "settings.get", Value::Null).unwrap()["policy_defaults"],
        json!({"mode": "direct-pr", "checks": []})
    );
    let machine = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA}),
    )
    .unwrap();
    assert_eq!(
        machine["delivery"],
        json!({"value": "PullRequest", "layer": "machine"})
    );

    // A project row decides in full, so the machine default no longer reaches the task.
    set_local_row(&api);
    let project = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA}),
    )
    .unwrap();
    assert_eq!(
        project["delivery"],
        json!({"value": "LocalReview", "layer": "project"})
    );

    // A task's own choice wins over the layers below it, field by field.
    let task = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA, "delivery": "PullRequest"}),
    )
    .unwrap();
    assert_eq!(
        task["delivery"],
        json!({"value": "PullRequest", "layer": "task"})
    );
    assert_eq!(
        task["verification"],
        json!({"value": "None", "layer": "project"})
    );
}

#[test]
fn effective_policy_keeps_inherited_delivery_local_when_automatic_prs_are_off() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_row(&api, "direct-pr");
    api.store
        .update_orchestrator_settings(&orchestrator_store::SettingsPatch {
            auto_create_pull_requests: Some(false),
            ..orchestrator_store::SettingsPatch::default()
        })
        .unwrap();
    let resolve = |choice| call(&api, "projects.effective_policy", choice).unwrap();
    assert_eq!(
        resolve(json!({"project_id": ALPHA}))["delivery"],
        json!({"value": "LocalReview", "layer": "project"})
    );
    assert_eq!(
        resolve(json!({"project_id": ALPHA, "delivery": "PullRequest"}))["delivery"],
        json!({"value": "PullRequest", "layer": "task"})
    );
}

#[test]
fn effective_policy_clamps_an_inherited_in_place_policy_not_a_task_choice() {
    let (_directory, api) = new_api();
    let (_home, path) = home_dir();
    call(
        &api,
        "settings.set",
        json!({"idempotency_key": "home-clamp", "home_directory": path}),
    )
    .unwrap();
    set_machine(&api, "direct-pr");

    let inherited = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": path}),
    )
    .unwrap();
    assert_eq!(
        inherited["delivery"],
        json!({"value": "ReportOnly", "layer": "project"})
    );
    assert_eq!(
        inherited["verification"],
        json!({"value": "None", "layer": "project"})
    );

    // An explicit choice is not clamped here; the submit refusal decides it.
    let explicit = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": path, "delivery": "PullRequest"}),
    )
    .unwrap();
    assert_eq!(
        explicit["delivery"],
        json!({"value": "PullRequest", "layer": "task"})
    );
}

#[test]
fn effective_policy_submit_inherits_then_in_place_refuses_an_explicit_choice() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_machine(&api, "direct-pr");

    // The contract the submit builds: the resolved policy, without admitting a task.
    let request: TaskSubmitParams = serde_json::from_value(inheriting_submit(ALPHA)).unwrap();
    let contract = api
        .checked_contract_without_catalog(&request, "inherit-alpha", false)
        .unwrap()
        .contract;
    assert_eq!(contract.delivery, DeliveryPolicy::PullRequest);
    assert_eq!(contract.verification, VerificationPolicy::None);

    // In place, the inherited policy is clamped to report-only, and an explicit
    // PullRequest is still refused as before.
    let (_home, path) = home_dir();
    call(
        &api,
        "settings.set",
        json!({"idempotency_key": "home-submit", "home_directory": path}),
    )
    .unwrap();
    let inherited: TaskSubmitParams = serde_json::from_value(inheriting_submit(&path)).unwrap();
    let clamped = api
        .checked_contract_without_catalog(&inherited, "inherit-home", false)
        .unwrap()
        .contract;
    assert_eq!(clamped.delivery, DeliveryPolicy::ReportOnly);
    assert_eq!(clamped.verification, VerificationPolicy::None);

    let mut explicit_body = inheriting_submit(&path);
    explicit_body["contract"]["delivery"] = json!("PullRequest");
    let explicit: TaskSubmitParams = serde_json::from_value(explicit_body).unwrap();
    assert!(matches!(
        api.checked_contract_without_catalog(&explicit, "explicit-home", false)
            .err(),
        Some(RpcError::InvalidParamsDetail(detail)) if detail.contains("ReportOnly")
    ));
    assert_eq!(task_count(&api), 0);
}

/// Writes the machine's dispatch default agent straight to the store. `settings.set` would
/// probe the agent CLI's catalog, which these tests do not fake.
fn set_machine_agent(api: &DaemonApi, agent: &str) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            dispatch_defaults: Some(DispatchDefaults {
                default_agent: Some(agent.to_owned()),
                providers: Default::default(),
                ..Default::default()
            }),
            ..SettingsPatch::default()
        })
        .unwrap();
}

/// The `projects.set_defaults` body of `ALPHA` with the given mode, checks and agent.
fn defaults_body(key: &str, mode: &str, checks: Value, agent: Value) -> Value {
    json!({
        "project_id": ALPHA,
        "mode": mode,
        "base_branch": null,
        "branch_prefix": null,
        "checks": checks,
        "merge_method": "squash",
        "agent": agent,
        "idempotency_key": key,
    })
}

/// A `tasks.submit` body of `ALPHA` that names `agent`; a blank agent names none.
fn submit_naming(agent: &str) -> TaskSubmitParams {
    let mut body = inheriting_submit(ALPHA);
    body["contract"]["agent"] = json!(agent);
    serde_json::from_value(body).unwrap()
}

#[test]
fn effective_policy_agent_layers_task_then_project_then_machine() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_machine_agent(&api, "claude-code");
    let machine = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA}),
    )
    .unwrap();
    assert_eq!(
        machine["agent"],
        json!({"value": "claude-code", "layer": "machine"})
    );

    call(
        &api,
        "projects.set_defaults",
        defaults_body("agent-codex", "local-only", json!([]), json!("codex")),
    )
    .unwrap();
    assert_eq!(
        call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap()["defaults"]
            ["agent"],
        "codex"
    );
    let project = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA}),
    )
    .unwrap();
    assert_eq!(
        project["agent"],
        json!({"value": "codex", "layer": "project"})
    );

    let task = call(
        &api,
        "projects.effective_policy",
        json!({"project_id": ALPHA, "agent": "pi"}),
    )
    .unwrap();
    assert_eq!(task["agent"], json!({"value": "pi", "layer": "task"}));
}

#[test]
fn submit_takes_the_task_agent_then_the_project_agent_then_the_machine_agent() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_machine_agent(&api, "github-copilot");
    call(
        &api,
        "projects.set_defaults",
        defaults_body("agent-submit", "local-only", json!([]), json!("codex")),
    )
    .unwrap();

    assert_eq!(
        api.checked_contract_without_catalog(&submit_naming("claude-code"), "task-agent", false)
            .unwrap()
            .contract
            .agent,
        "claude-code"
    );
    assert_eq!(
        api.checked_contract_without_catalog(&submit_naming(""), "project-agent", false)
            .unwrap()
            .contract
            .agent,
        "codex"
    );

    call(
        &api,
        "projects.set_defaults",
        defaults_body("agent-clear", "local-only", json!([]), Value::Null),
    )
    .unwrap();
    assert_eq!(
        api.checked_contract_without_catalog(&submit_naming(""), "machine-agent", false)
            .unwrap()
            .contract
            .agent,
        "github-copilot"
    );
}

#[test]
fn set_defaults_refuses_invalid_project_config_with_a_reason_and_stores_nothing() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            defaults_body("refuse-checks", "no-mistakes", json!([]), Value::Null),
        ),
        Err(RpcError::InvalidParamsDetail(
            "no-mistakes needs at least one check command".to_owned()
        ))
    );
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            defaults_body("refuse-agent", "local-only", json!([]), json!("gpt-9")),
        ),
        Err(RpcError::InvalidParamsDetail(
            "the agent is not one this daemon runs".to_owned()
        ))
    );
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            defaults_body("refuse-mode", "yolo", json!([]), Value::Null),
        ),
        Err(RpcError::InvalidParamsDetail(
            "the project mode must be local-only, direct-pr or no-mistakes".to_owned()
        ))
    );
    assert_eq!(
        call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap()["defaults"],
        json!({
            "mode": "direct-pr",
            "base_branch": null,
            "branch_prefix": null,
            "checks": [],
            "cloud_execution": true,
            "cloud_overflow": true,
            "focused_checks": [],
            "merge_method": "squash",
            "agent": null,
            "rules": null,
            "configured": false,
            "suggested_checks": []
        })
    );
}

#[test]
fn set_defaults_refuses_cloud_execution_on_a_local_only_project_and_stores_nothing() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let before = call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap();
    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            set_params(
                ALPHA,
                "refuse-cloud",
                json!({"mode": "local-only", "cloud_execution": true}),
            ),
        ),
        Err(RpcError::InvalidParamsDetail(
            "cloud execution needs a direct-pr or no-mistakes project, not local-only".to_owned()
        ))
    );
    assert_eq!(
        call(&api, "projects.get_defaults", json!({"project_id": ALPHA})).unwrap(),
        before
    );
}

#[test]
fn a_cloud_flag_stored_on_a_local_only_project_grants_no_cloud_execution() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    set_local_row(&api);
    // The invalid save must not change the current local-only policy.
    let refused = api.store.set_project_defaults(&ProjectDefaultsRow {
        project_id: ALPHA.to_owned(),
        mode: "local-only".to_owned(),
        base_branch: None,
        branch_prefix: None,
        checks: Vec::new(),
        focused_checks: Vec::new(),
        merge_method: "squash".to_owned(),
        agent: None,
        rules: None,
        updated_at: String::new(),
        cloud_execution: true,
    });
    assert!(refused.is_err());
    let stored = api.store.project_defaults(ALPHA).unwrap();
    assert!(!stored.is_some_and(|row| row.cloud_execution));
    let envelope = envelope_for(&api.store, Some(ALPHA), TaskKind::Implement).unwrap();
    assert!(!envelope.execution_grants(ExecutionTarget::Cloud));
}

/// The stored cloud grant of `project_id`, as `projects.get_defaults` reports it.
fn cloud_grant(api: &DaemonApi, project_id: &str) -> Value {
    call(
        api,
        "projects.get_defaults",
        json!({"project_id": project_id}),
    )
    .unwrap()["defaults"]["cloud_execution"]
        .clone()
}

#[test]
fn set_defaults_without_cloud_execution_keeps_a_granted_project_granted() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "grant-1", json!({"cloud_execution": true})),
    )
    .unwrap();

    let saved = call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "keep-1", json!({"checks": [["cargo", "check"]]})),
    )
    .unwrap();

    assert_eq!(saved["defaults"]["cloud_execution"], true);
    assert_eq!(cloud_grant(&api, ALPHA), json!(true));
}

#[test]
fn set_defaults_with_explicit_false_revokes_the_cloud_grant() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "grant-1", json!({"cloud_execution": true})),
    )
    .unwrap();

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "revoke-1", json!({"cloud_execution": false})),
    )
    .unwrap();

    assert_eq!(cloud_grant(&api, ALPHA), json!(false));
}

#[test]
fn set_defaults_with_explicit_true_grants_the_cloud_grant() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "grant-1", json!({"cloud_execution": true})),
    )
    .unwrap();

    assert_eq!(cloud_grant(&api, ALPHA), json!(true));
}

#[test]
fn set_defaults_without_cloud_execution_keeps_the_default_and_respects_opt_out() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "keep-1", json!({})),
    )
    .unwrap();

    assert_eq!(cloud_grant(&api, ALPHA), json!(true));

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "off", json!({"cloud_execution": false})),
    )
    .unwrap();
    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "keep-off", json!({})),
    )
    .unwrap();
    assert_eq!(cloud_grant(&api, ALPHA), json!(false));
}

#[test]
fn set_defaults_without_cloud_execution_is_validated_against_the_stored_grant() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "grant-1", json!({"cloud_execution": true})),
    )
    .unwrap();

    assert_eq!(
        call(
            &api,
            "projects.set_defaults",
            set_params(ALPHA, "refuse-1", json!({"mode": "local-only"}))
        ),
        Err(RpcError::InvalidParamsDetail(
            "cloud execution needs a direct-pr or no-mistakes project, not local-only".to_owned()
        ))
    );
    assert_eq!(
        cloud_grant(&api, ALPHA),
        json!(true),
        "a refusal stores nothing"
    );
}

#[test]
fn projects_list_shows_cloud_execution_only_while_granted_on_a_pull_request_mode() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let listed = |api: &DaemonApi| call(api, "projects.list", Value::Null).unwrap()[0].clone();

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "grant-1", json!({"cloud_execution": true})),
    )
    .unwrap();
    assert_eq!(
        listed(&api),
        json!({"id": ALPHA, "code": code, "mode": "direct-pr", "cloud_execution": true})
    );

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "revoke-1", json!({"cloud_execution": false})),
    )
    .unwrap();
    assert_eq!(listed(&api), json!({"id": ALPHA, "code": code, "mode": "direct-pr"}));

    call(
        &api,
        "projects.set_defaults",
        set_params(ALPHA, "local-1", json!({"mode": "local-only", "cloud_execution": false})),
    )
    .unwrap();
    assert_eq!(listed(&api), json!({"id": ALPHA, "code": code, "mode": "local-only"}));
}

#[test]
fn projects_defaults_rules_round_trip_clear_and_reject_invalid() {
    let (_directory, api) = new_api();
    let (_repository, id) = register_real_project(&api);

    let initial = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(initial["defaults"]["rules"], Value::Null);

    let saved = call(
        &api,
        "projects.set_defaults",
        set_params(
            &id,
            "r-1",
            json!({"rules": "  Run cargo check.\r\nNo unwrap.  "}),
        ),
    )
    .unwrap();
    assert_eq!(saved["defaults"]["rules"], "Run cargo check.\nNo unwrap.");
    let fetched = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(fetched["defaults"]["rules"], "Run cargo check.\nNo unwrap.");

    // Reject >4096B and control characters without overwriting stored rules.
    let too_long = "x".repeat(orchestrator_core::rules::MAX_RULES_BYTES + 1);
    for (key, bad) in [("r-long", too_long), ("r-ctrl", "bad\x07bell".to_owned())] {
        assert_eq!(
            call(
                &api,
                "projects.set_defaults",
                set_params(&id, key, json!({"rules": bad})),
            ),
            Err(RpcError::InvalidParams)
        );
    }
    let still = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(still["defaults"]["rules"], "Run cargo check.\nNo unwrap.");

    // Clear via explicit null.
    let cleared_null = call(
        &api,
        "projects.set_defaults",
        set_params(&id, "r-null", json!({"rules": null})),
    )
    .unwrap();
    assert_eq!(cleared_null["defaults"]["rules"], Value::Null);

    // Set again, then clear by omitting `rules`.
    call(
        &api,
        "projects.set_defaults",
        set_params(&id, "r-2", json!({"rules": "Stay focused."})),
    )
    .unwrap();
    let cleared_omitted = call(
        &api,
        "projects.set_defaults",
        set_params(&id, "r-omit", json!({})),
    )
    .unwrap();
    assert_eq!(cleared_omitted["defaults"]["rules"], Value::Null);
    let after = call(&api, "projects.get_defaults", json!({"project_id": id})).unwrap();
    assert_eq!(after["defaults"]["rules"], Value::Null);
}
