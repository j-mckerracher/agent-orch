//! A project's root and the failure a task on it leaves (DPES-1106). A root that is gone is refused
//! when the card is made and again at approval, and the reason stays on the card. A linked worktree
//! registers its primary checkout, never itself. Every test drives an in-process `DaemonApi`.

use std::path::Path;
use std::process::Command;

use orchestrator_core::orchestrator_action::{Action, ProposeTask};
use orchestrator_core::records::Project;
use orchestrator_core::task_envelope::Denial;
use orchestrator_git::{Error as GitError, Repository};
use orchestrator_store::ProposalState;

use super::actions::{project_code, task_denial};
use super::actions_task_tests::{register_project, ALPHA};
use super::actions_tests::{call, new_api, proposal, propose, resolve};
use super::project_root::{task_root_detail, FakeRoots, RootState};
use super::*;
use crate::base_resolver::{BaseResolver, BASE_UNSELECTABLE};

const OBJECTIVE: &str = "Add unit tests for the retry module.";

/// A base that names no commit, so admission refuses the task as it would for a repository whose
/// base branch is gone.
struct UnresolvableBase;

impl BaseResolver for UnresolvableBase {
    fn resolve(&self, _project_id: &str, _base_branch: Option<&str>) -> Result<String, GitError> {
        Err(GitError::InvalidBaseRef {
            refspec: "HEAD".to_owned(),
            detail: "names no commit".to_owned(),
        })
    }
}

fn git(path: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// The `task.propose` a block holds, as the envelope reads it.
fn proposed(action_json: &str) -> ProposeTask {
    match serde_json::from_str::<Action>(action_json).unwrap() {
        Action::TaskPropose(propose) => *propose,
        _ => panic!("a task.propose"),
    }
}

fn task_json(code: &str) -> String {
    format!(
        r#"{{"kind": "task.propose", "execution_target": "local", "project": "{code}", "objective": "{OBJECTIVE}", "agent": "codex"}}"#
    )
}

fn listed(api: &DaemonApi) -> Vec<Value> {
    call(api, "projects.list", Value::Null)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

fn row_of<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    rows.iter().find(|row| row["id"] == id).unwrap()
}

#[test]
fn a_task_for_a_project_whose_folder_is_gone_is_denied_with_its_label_and_no_path() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let roots = FakeRoots::new().with(ALPHA, RootState::Missing);

    assert_eq!(
        task_denial(&api.store, &roots, &proposed(&task_json(&code))),
        Some(Denial::ProjectUnavailable)
    );
    let detail = task_root_detail(&api.store, &roots, &code).unwrap();
    assert!(detail.contains(&format!("alpha ({code})")), "{detail}");
    assert!(!detail.contains("canary-root"), "{detail}");
}

#[test]
fn a_card_whose_folder_went_missing_is_denied_at_approval_and_names_the_project() {
    let (_directory, mut api) = new_api();
    register_project(&api, ALPHA);
    let code = project_code(ALPHA);
    let ids = propose(&api, "t1", &task_json(&code));
    api.project_roots = Arc::new(FakeRoots::new().with(ALPHA, RootState::Missing));

    let result = resolve(&api, &ids[0], "approve", "approve-after-removal").unwrap();

    assert_eq!(result["proposal"]["denial"], "project_unavailable");
    let stored = proposal(&api, &ids[0]);
    assert_eq!(stored.state, ProposalState::Failed);
    assert_eq!(stored.denial.as_deref(), Some("project_unavailable"));
    let detail = stored.error_detail.unwrap();
    assert!(detail.contains(&format!("alpha ({code})")), "{detail}");
    assert!(!detail.contains(ALPHA), "{detail}");
}

#[test]
fn a_task_that_fails_at_execution_keeps_its_reason_on_the_card_and_in_the_log() {
    let (_directory, mut api) = new_api();
    api.config.diagnostics = orchestrator_diagnostics::Diagnostics::memory();
    api.base_resolver = Arc::new(UnresolvableBase);
    register_project(&api, ALPHA);
    let ids = propose(&api, "t1", &task_json(&project_code(ALPHA)));

    let result = resolve(&api, &ids[0], "approve", "approve-failing-base").unwrap();

    assert_eq!(result["proposal"]["error_code"], "invalid");
    assert_eq!(result["proposal"]["error_detail"], BASE_UNSELECTABLE);
    let stored = proposal(&api, &ids[0]);
    assert_eq!(stored.error_detail.as_deref(), Some(BASE_UNSELECTABLE));
    let lines = api.config.diagnostics.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("action_failed") && line.contains(&ids[0])),
        "{lines:?}"
    );
}

#[test]
fn projects_list_marks_a_project_whose_folder_is_gone_and_leaves_a_healthy_one_unmarked() {
    let (directory, mut api) = new_api();
    let gone = directory.path().join("gone").display().to_string();
    let healthy = directory.path().join("healthy").display().to_string();
    for root in [&gone, &healthy] {
        api.store
            .register_project(&Project {
                id: root.clone(),
                root_path: root.clone(),
                settings: json!({}),
            })
            .unwrap();
    }
    api.project_roots = Arc::new(FakeRoots::new().with(&gone, RootState::Missing));

    let rows = listed(&api);

    assert_eq!(row_of(&rows, &gone)["root_state"], "missing");
    assert!(row_of(&rows, &healthy).get("root_state").is_none());
}

#[test]
fn a_root_that_is_not_a_repository_is_refused_and_a_linked_worktree_is_not() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);
    let action = proposed(&task_json(&project_code(ALPHA)));
    let not_git = FakeRoots::new().with(ALPHA, RootState::NotGit);
    let linked = FakeRoots::new().with(ALPHA, RootState::LinkedWorktree);

    assert_eq!(
        task_denial(&api.store, &not_git, &action),
        Some(Denial::ProjectUnavailable)
    );
    assert_eq!(task_denial(&api.store, &linked, &action), None);
}

#[test]
fn projects_list_names_a_root_that_is_not_git_and_a_linked_worktree() {
    let (directory, mut api) = new_api();
    let plain = directory.path().join("plain").display().to_string();
    let slot = directory.path().join("slot").display().to_string();
    for root in [&plain, &slot] {
        api.store
            .register_project(&Project {
                id: root.clone(),
                root_path: root.clone(),
                settings: json!({}),
            })
            .unwrap();
    }
    api.project_roots = Arc::new(
        FakeRoots::new()
            .with(&plain, RootState::NotGit)
            .with(&slot, RootState::LinkedWorktree),
    );

    let rows = listed(&api);

    assert_eq!(row_of(&rows, &plain)["root_state"], "not_git");
    assert_eq!(row_of(&rows, &slot)["root_state"], "linked_worktree");
}

#[test]
fn projects_list_gives_each_row_the_code_of_its_id() {
    let (_directory, api) = new_api();
    register_project(&api, ALPHA);

    let rows = listed(&api);

    assert_eq!(row_of(&rows, ALPHA)["code"], project_code(ALPHA));
}

#[test]
fn projects_register_names_the_primary_checkout_when_given_a_linked_worktree() {
    let directory = tempfile::tempdir().unwrap();
    let main = directory.path().join("main");
    let linked = directory.path().join("linked");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            linked.to_str().unwrap(),
        ],
    );
    let (_api_directory, api) = new_api();
    let main_id = Repository::new(&main).unwrap().path().display().to_string();

    let registered = call(
        &api,
        "projects.register",
        json!({"path": linked.display().to_string()}),
    )
    .unwrap();

    assert_eq!(registered["id"], main_id);
    assert!(!listed(&api)
        .iter()
        .any(|row| row["id"] == linked.display().to_string()));
}

#[test]
fn projects_register_refuses_a_linked_worktree_of_a_bare_repository_with_its_reason() {
    let directory = tempfile::tempdir().unwrap();
    let seed = directory.path().join("seed");
    let linked = directory.path().join("linked");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    git(&seed, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        directory.path(),
        &["clone", "-q", "--bare", "seed", "bare.git"],
    );
    git(
        &directory.path().join("bare.git"),
        &["worktree", "add", "-q", linked.to_str().unwrap(), "main"],
    );
    let (_api_directory, api) = new_api();

    let refused = call(
        &api,
        "projects.register",
        json!({"path": linked.display().to_string()}),
    );

    assert!(matches!(
        refused,
        Err(RpcError::InvalidParamsDetail(detail)) if detail == BARE_REPOSITORY
    ));
}

#[test]
fn projects_register_refuses_a_folder_that_is_not_a_work_tree_with_its_reason() {
    let directory = tempfile::tempdir().unwrap();
    let (_api_directory, api) = new_api();

    let refused = call(
        &api,
        "projects.register",
        json!({"path": directory.path().display().to_string()}),
    );

    assert!(matches!(
        refused,
        Err(RpcError::InvalidParamsDetail(detail)) if detail == NOT_A_WORK_TREE
    ));
}

#[test]
fn a_treehouse_slot_registers_its_primary_checkout_and_never_the_slot() {
    let pools = tempfile::tempdir().unwrap();
    let sources = tempfile::tempdir().unwrap();
    let main = sources.path().join("main");
    let slot = pools.path().join("repo-aaaaaa").join("1").join("repo");
    std::fs::create_dir_all(&main).unwrap();
    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
    git(
        &main,
        &["worktree", "add", "-q", "--detach", slot.to_str().unwrap()],
    );
    let (_api_directory, mut api) = new_api();
    api.config.treehouse_pools = vec![pools.path().to_owned()];
    let main_id = Repository::new(&main).unwrap().path().display().to_string();

    let rows = listed(&api);

    let ids: Vec<&str> = rows.iter().filter_map(|row| row["id"].as_str()).collect();
    assert_eq!(ids, vec![main_id.as_str()]);
}
