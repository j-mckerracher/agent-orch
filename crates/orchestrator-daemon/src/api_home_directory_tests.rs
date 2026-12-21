//! The home directory (the Settings page's "Home directory"): what `settings.set` accepts,
//! the in-place project it registers, and what that project grants a task. Every test drives
//! an in-process `DaemonApi` over a real store. No test admits a task into the home project,
//! so no agent CLI starts (the executor run is in `executor_tests.rs`).

use orchestrator_core::orchestrator_action::{parse_block, BlockScope};
use orchestrator_core::records::IN_PLACE_SETTING;

use super::actions::project_code;
use super::actions_task_tests::{chat_submit, register_project, submit_queued, task_count, ALPHA};
use super::actions_tests::new_api;
use super::projects_defaults::envelope_for;
use super::*;

/// A real directory and its canonical form as the daemon saves it.
fn directory() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().unwrap();
    let canonical = home_directory::resolve(directory.path().to_str().unwrap()).unwrap();
    (directory, canonical.to_str().unwrap().to_owned())
}

/// A Git repository and its canonical form as the daemon saves it.
fn repository() -> (tempfile::TempDir, String) {
    let (directory, path) = directory();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&path)
        .status()
        .unwrap();
    assert!(status.success());
    (directory, path)
}

fn set_home(api: &DaemonApi, key: &str, home: Value) -> Result<Value, RpcError> {
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": key, "home_directory": home}),
    )
}

fn get_home(api: &DaemonApi) -> Value {
    api.dispatch("settings.get", Value::Null).unwrap()["home_directory"].clone()
}

fn saved(api: &DaemonApi) -> Option<String> {
    api.store.orchestrator_settings().unwrap().home_directory
}

#[test]
fn resolve_refuses_what_is_not_an_existing_absolute_directory() {
    let (directory, _) = directory();
    let file = directory.path().join("file.txt");
    std::fs::write(&file, "x").unwrap();
    let missing = directory.path().join("missing");
    for typed in [
        "",
        "   ",
        "relative/dir",
        "~someone",
        "~someone/Code",
        "bad\0path",
        missing.to_str().unwrap(),
        file.to_str().unwrap(),
    ] {
        assert_eq!(
            home_directory::resolve(typed),
            Err(RpcError::InvalidParams),
            "{typed:?}"
        );
    }
}

#[test]
fn a_wsl_network_path_is_refused_with_its_code_on_every_platform() {
    for typed in [
        r"\\wsl.localhost\Ubuntu\home\ada\Code",
        r"\\WSL$\Ubuntu\home\ada",
        r"\\?\UNC\wsl.localhost\Ubuntu\home\ada",
    ] {
        assert_eq!(
            home_directory::resolve(typed),
            Err(RpcError::InvalidParamsDetail(
                "home_directory_wsl_path".to_owned()
            )),
            "{typed:?}"
        );
    }
}

#[cfg(windows)]
#[test]
fn a_forward_slash_wsl_path_is_refused_on_windows() {
    for typed in ["//wsl.localhost/Ubuntu/home/ada", "//WSL$/Ubuntu/home/ada"] {
        assert_eq!(
            home_directory::resolve(typed),
            Err(RpcError::InvalidParamsDetail(
                "home_directory_wsl_path".to_owned()
            )),
            "{typed:?}"
        );
    }
}

#[test]
fn classify_unsupported_path_rejects_wsl_unc_variants() {
    use home_directory::{classify_unsupported_path, PathRefusal};
    for windows in [false, true] {
        assert_eq!(
            classify_unsupported_path(r"\\wsl.localhost\Ubuntu", windows),
            Some(PathRefusal::WslNetworkPath)
        );
        assert_eq!(
            classify_unsupported_path(r"\\WSL$\Ubuntu\home\ada", windows),
            Some(PathRefusal::WslNetworkPath)
        );
    }
    assert_eq!(
        classify_unsupported_path("//wsl.localhost/Ubuntu", true),
        Some(PathRefusal::WslNetworkPath)
    );
    assert_eq!(
        classify_unsupported_path("//wsl.localhost/Ubuntu", false),
        None
    );
}

#[test]
fn classify_unsupported_path_rejects_linux_path_on_windows() {
    use home_directory::{classify_unsupported_path, PathRefusal};
    assert_eq!(
        classify_unsupported_path("/home/ada/Code", true),
        Some(PathRefusal::LinuxPathOnWindows)
    );
    assert_eq!(classify_unsupported_path("/home/ada/Code", false), None);
    assert_eq!(classify_unsupported_path(r"C:\Users\ada\Code", true), None);
    assert_eq!(classify_unsupported_path(r"\\server\share\ada", true), None);
    assert_eq!(classify_unsupported_path("//server/share/ada", true), None);
}

#[cfg(windows)]
#[test]
fn strip_verbatim_handles_unc_prefix() {
    use std::path::PathBuf;
    assert_eq!(
        home_directory::strip_verbatim(PathBuf::from(r"\\?\UNC\server\share\ada")),
        PathBuf::from(r"\\server\share\ada")
    );
    assert_eq!(
        home_directory::strip_verbatim(PathBuf::from(r"\\?\C:\Users\ada")),
        PathBuf::from(r"C:\Users\ada")
    );
}

#[test]
fn a_leading_tilde_is_the_users_home() {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|home| !home.is_empty());
    let Some(Ok(expected)) = home.map(|home| home_directory::resolve(home.to_str().unwrap()))
    else {
        return;
    };
    assert_eq!(home_directory::resolve("~").unwrap(), expected);
    assert_eq!(home_directory::resolve(" ~/ ").unwrap(), expected);
}

#[test]
fn setting_the_home_directory_registers_it_as_an_in_place_project_and_get_returns_the_path() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    assert_eq!(get_home(&api), Value::Null);

    let set = set_home(&api, "home-1", json!(path)).unwrap();

    assert_eq!(set["home_directory"], json!(path));
    assert_eq!(get_home(&api), json!(path));
    assert_eq!(saved(&api), Some(path.clone()));
    let project = api.store.get_project(&path).unwrap();
    assert_eq!(project.root_path, path);
    assert!(project.is_in_place());
    // The list says so, and no other project is marked: the app limits a task's delivery from it.
    register_project(&api, ALPHA);
    let listed = api.dispatch("projects.list", Value::Null).unwrap();
    let rows = listed.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(
            row.get("in_place") == Some(&json!(true)),
            row["id"] == json!(path)
        );
    }
}

#[test]
fn clearing_the_home_directory_keeps_the_project_and_a_retry_with_the_same_key_replays() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    let first = set_home(&api, "home-2", json!(path)).unwrap();

    let cleared = set_home(&api, "home-3", Value::Null).unwrap();
    assert_eq!(cleared["home_directory"], Value::Null);
    assert_eq!(saved(&api), None);
    // Tasks already in the project keep their project.
    assert!(api.store.get_project(&path).unwrap().is_in_place());

    // The first request's key answers as it did, and writes nothing.
    assert_eq!(set_home(&api, "home-2", json!(path)).unwrap(), first);
    assert_eq!(saved(&api), None);
}

#[test]
fn a_directory_that_is_not_there_is_refused_registers_nothing_and_leaves_the_key_free() {
    let (_data, api) = new_api();
    let (home, path) = directory();
    let missing = home.path().join("missing");

    assert_eq!(
        set_home(&api, "home-4", json!(missing.to_str().unwrap())),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        set_home(&api, "home-4", json!("relative")),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(saved(&api), None);
    assert_eq!(api.store.list_projects().unwrap(), Vec::new());

    // The refused request did not claim the key.
    set_home(&api, "home-4", json!(path)).unwrap();
    assert_eq!(saved(&api), Some(path));
}

#[test]
fn a_directory_that_is_already_a_project_stays_the_project_it_is() {
    let (_data, api) = new_api();
    let (_repository, path) = directory();
    register_project(&api, &path);

    set_home(&api, "home-5", json!(path)).unwrap();

    assert_eq!(saved(&api), Some(path.clone()));
    assert!(
        !api.store.get_project(&path).unwrap().is_in_place(),
        "a Git project stays a worktree project"
    );
}

#[test]
fn a_git_home_directory_registers_as_a_worktree_project() {
    let (_data, api) = new_api();
    let (_repository, path) = repository();

    set_home(&api, "home-10", json!(path)).unwrap();

    assert_eq!(saved(&api), Some(path.clone()));
    assert!(!api.store.get_project(&path).unwrap().is_in_place());
}

#[test]
fn an_in_place_flag_on_a_git_repo_is_cleared_at_startup() {
    let (data, api) = new_api();
    let (_repository, repo) = repository();
    let (_home, home) = directory();
    for path in [&repo, &home] {
        api.store
            .register_project(&Project {
                id: path.clone(),
                root_path: path.clone(),
                settings: json!({ IN_PLACE_SETTING: true }),
            })
            .unwrap();
    }
    api.shutdown();

    let restarted = DaemonApi::new(data.path()).unwrap();

    assert!(!restarted.store.get_project(&repo).unwrap().is_in_place());
    assert!(restarted.store.get_project(&home).unwrap().is_in_place());
    restarted.shutdown();
}

#[test]
fn a_removed_project_at_the_directory_comes_back() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    register_project(&api, &path);
    api.store.archive_project(&path).unwrap();
    assert!(api.store.project_is_archived(&path).unwrap());

    set_home(&api, "home-6", json!(path)).unwrap();

    assert!(!api.store.project_is_archived(&path).unwrap());
}

#[test]
fn an_in_place_project_takes_only_report_only_delivery() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    set_home(&api, "home-7", json!(path)).unwrap();

    // What the user's own submit asks for is refused, and nothing is queued.
    let mut request = chat_submit("in-place-submit", "Tidy the notes.");
    request.contract.project_id = path.clone();
    assert!(matches!(
        api.dispatch("tasks.submit", serde_json::to_value(&request).unwrap()),
        Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("ReportOnly")
    ));
    assert_eq!(task_count(&api), 0);

    // The envelope the reply sink checks a model's proposal against grants nothing else.
    let envelope = envelope_for(&api.store, Some(&path), TaskKind::Implement).unwrap();
    assert!(envelope.delivery_grants(DeliveryPolicy::ReportOnly));
    assert!(!envelope.delivery_grants(DeliveryPolicy::LocalReview));
    assert!(!envelope.delivery_grants(DeliveryPolicy::PullRequest));
}

#[test]
fn a_proposal_for_the_home_project_is_stored_with_report_only_delivery() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    let (_other, other) = directory();
    set_home(&api, "home-8", json!(path)).unwrap();
    register_project(&api, &other);
    let block = |project: &str| {
        let held = format!(
            "```mcao-actions\n{{\"mcao_actions\": 1, \"actions\": [{{\"kind\": \"task.propose\", \"project\": \"{}\", \"objective\": \"Tidy the notes.\", \"agent\": \"codex\"}}]}}\n```",
            project_code(project)
        );
        parse_block(&held, BlockScope::Global).unwrap()
    };
    let digest = |block: orchestrator_core::orchestrator_action::ActionBlock| {
        block.actions()[0].canonical(None).json
    };

    let home = digest(home_directory::with_in_place_delivery(
        &api.store,
        block(&path),
    ));
    let other = digest(home_directory::with_in_place_delivery(
        &api.store,
        block(&other),
    ));

    assert!(home.contains(r#""delivery":"ReportOnly""#), "{home}");
    assert!(other.contains("LocalReview"), "{other}");
}

#[test]
fn a_task_that_ran_in_place_has_no_workspace_to_review_or_land() {
    let (_data, api) = new_api();
    let (_home, path) = directory();
    // The task is in a project whose root does not exist, so it fails before an agent starts.
    register_project(&api, ALPHA);
    let task_id = submit_queued(&api, "in-place-task", "Tidy the notes.");
    api.store
        .add_workspace(&Workspace::in_place(
            "in-place-workspace".to_owned(),
            task_id.clone(),
            path,
        ))
        .unwrap();

    assert_eq!(
        api.selected_workspace(&task_id, None),
        Err(RpcError::NotFound)
    );
    assert_eq!(
        api.selected_workspace(&task_id, Some("in-place-workspace")),
        Err(RpcError::NotFound)
    );
}

#[test]
fn projects_remove_archives_project_blocks_on_active_tasks_clears_home_and_rejects_unknown() {
    let (_data, api) = new_api();
    let (_home, home_path) = directory();
    set_home(&api, "pr-home", json!(home_path)).unwrap();
    register_project(&api, ALPHA);

    // Active task blocks removal with Conflict.
    let _task_id = submit_queued(&api, "pr-task", "Active work.");
    assert_eq!(
        api.dispatch(
            "projects.remove",
            json!({"project_id": ALPHA, "idempotency_key": "pr-1"}),
        ),
        Err(RpcError::Conflict)
    );

    // Removing the home project archives it, hides it from projects.list, and clears home_directory.
    let removed = api
        .dispatch(
            "projects.remove",
            json!({"project_id": home_path, "idempotency_key": "pr-2"}),
        )
        .unwrap();
    assert_eq!(removed, json!({"id": home_path, "removed": true}));
    assert_eq!(saved(&api), None);
    let listed = api.dispatch("projects.list", Value::Null).unwrap();
    let ids: Vec<&str> = listed
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["id"].as_str())
        .collect();
    assert!(!ids.contains(&home_path.as_str()));
    assert!(ids.contains(&ALPHA));
    // Re-removing with a fresh key is idempotent (removed: false).
    assert_eq!(
        api.dispatch(
            "projects.remove",
            json!({"project_id": home_path, "idempotency_key": "pr-3"}),
        )
        .unwrap(),
        json!({"id": home_path, "removed": false})
    );

    // Unknown project returns NotFound.
    assert_eq!(
        api.dispatch(
            "projects.remove",
            json!({"project_id": "/no/such/project", "idempotency_key": "pr-4"}),
        ),
        Err(RpcError::NotFound)
    );
}
