//! The storage RPCs and the retention passes (DPES-1220). A pass runs at a time the test chooses, so
//! a finished task is old enough and a slot is idle for as long as the case needs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use orchestrator_core::records::Project;
use orchestrator_core::retention::{RetentionSettings, DAY_MS};
use orchestrator_git::{
    create_task_worktree, release_task_worktree, BranchPrefix, Released, Repository, Treehouse,
};

use super::actions_task_tests::{register_project, submit_queued, ALPHA};
use super::actions_tests::{call, new_api};
use super::*;
use crate::executor::unix_now_ms;

/// A task cancelled while queued, which archiving accepts.
fn cancelled_task(api: &DaemonApi, key: &str) -> String {
    let id = submit_queued(api, key, "Cancel me");
    call(
        api,
        "tasks.cancel",
        json!({"task_id": id, "idempotency_key": format!("cancel-{key}")}),
    )
    .unwrap();
    id
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} failed");
}

/// A repository with one commit and a dependency folder ignored, registered as a project. Returns
/// its root, which is the project id.
fn repository_project(api: &DaemonApi, directory: &Path) -> String {
    let repo = directory.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    fs::write(
        repo.join(".git").join("info").join("exclude"),
        "node_modules/\n",
    )
    .unwrap();
    git(&repo, &["add", "README.md"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    let root = Repository::new(&repo).unwrap().path().display().to_string();
    api.store
        .register_project(&Project {
            id: root.clone(),
            root_path: root.clone(),
            settings: json!({}),
        })
        .unwrap();
    root
}

/// Leases a slot of `repo`'s pool for `holder`, as a task start does, and returns its path.
fn lease(api: &DaemonApi, repo: &str, holder: &str) -> PathBuf {
    fs::create_dir_all(&api.config.worktrees_root).unwrap();
    let root = fs::canonicalize(&api.config.worktrees_root).unwrap();
    let treehouse = Treehouse::new(&api.config.treehouse_program, &api.config.data_dir).unwrap();
    let repository = Repository::new(Path::new(repo)).unwrap();
    let worktree = create_task_worktree(
        &repository,
        holder,
        "HEAD",
        &root,
        &BranchPrefix::default(),
        &treehouse,
        holder,
    )
    .unwrap();
    worktree.path().to_path_buf()
}

/// Returns a leased slot to the pool, as a task's return does, and records it used at `used_ms`.
fn release(api: &DaemonApi, repo: &str, slot: &Path, holder: &str, used_ms: u64) {
    let root = fs::canonicalize(&api.config.worktrees_root).unwrap();
    let treehouse = Treehouse::new(&api.config.treehouse_program, &api.config.data_dir).unwrap();
    assert_eq!(
        release_task_worktree(&treehouse, &root, slot, holder).unwrap(),
        Released::Returned
    );
    let path = slot.display().to_string();
    api.store.record_worktree_use(&path, repo, used_ms).unwrap();
    api.store.mark_worktree_released(&path, used_ms).unwrap();
}

#[test]
fn registration_recovery_looks_up_the_primary_checkout_of_a_treehouse_slot() {
    let (directory, api) = new_api();
    let repo = repository_project(&api, directory.path());
    let slot = lease(&api, &repo, "registration");
    let path = slot.to_str().unwrap();
    assert_eq!(api.register_repository(path).unwrap(), repo);
    let effect = super::actions::register_effect(&api, path).unwrap();
    release(&api, &repo, &slot, "registration", 1);
    assert_eq!(effect, Some(super::actions::project_code(&repo)));
}

#[test]
fn registration_effect_reports_missing_and_non_directory_folders_as_no_effect() {
    let (directory, api) = new_api();
    let missing = directory.path().join("gone");
    let file = directory.path().join("not-a-folder");
    fs::write(&file, "not a repository").unwrap();

    assert!(matches!(
        super::actions::register_effect(&api, missing.to_str().unwrap()),
        Ok(None)
    ));
    assert!(matches!(
        super::actions::register_effect(&api, file.to_str().unwrap()),
        Ok(None)
    ));
}

/// Writes a dependency folder of `bytes` bytes into `slot`.
fn dependency_folder(slot: &Path, bytes: usize) {
    let folder = slot.join("node_modules").join("pkg");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("index.js"), vec![b'x'; bytes]).unwrap();
}

fn set_retention(api: &DaemonApi, key: &str, retention: Value) {
    api.dispatch(
        "settings.set",
        json!({"idempotency_key": key, "retention": retention}),
    )
    .unwrap();
}

#[test]
fn storage_usage_reports_the_database_and_serves_the_kept_report_until_refreshed() {
    let (_directory, api) = new_api();

    let report = call(&api, "storage.usage", Value::Null).unwrap();

    assert!(report["database_bytes"].as_u64().unwrap() > 0);
    assert_eq!(report["task_status_bytes"], 0);
    assert_eq!(report["cap_mb"], 250);
    assert_eq!(report["by_kind"].as_array().unwrap().len(), 7);
    let kept = call(&api, "storage.usage", json!({})).unwrap();
    assert_eq!(kept["measured_at_ms"], report["measured_at_ms"]);
    let refreshed = call(&api, "storage.usage.refresh", json!({})).unwrap();
    assert!(refreshed["measured_at_ms"].as_u64() >= report["measured_at_ms"].as_u64());
    assert_eq!(
        call(&api, "storage.usage", json!({"unexpected": true})),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn storage_usage_counts_the_task_status_folders() {
    let (directory, api) = new_api();
    let folder = directory
        .path()
        .join("task-status")
        .join("task-1")
        .join("1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("status.txt"), vec![b's'; 4096]).unwrap();

    let report = call(&api, "storage.usage.refresh", json!({})).unwrap();

    assert!(report["task_status_bytes"].as_u64().unwrap() >= 4096);
}

#[test]
fn storage_usage_measures_the_worktree_pool_of_each_project() {
    let (directory, api) = new_api();
    let repo = repository_project(&api, directory.path());
    let slot = lease(&api, &repo, "task-measured");
    dependency_folder(&slot, 2048);
    api.store
        .record_worktree_use(&slot.display().to_string(), &repo, unix_now_ms())
        .unwrap();

    let report = call(&api, "storage.usage.refresh", json!({})).unwrap();

    let repos = report["worktrees_by_repo"].as_array().unwrap();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0]["slot_count"], 1);
    let deps = repos[0]["deps_bytes"].as_u64().unwrap();
    assert!(deps >= 2048);
    assert!(repos[0]["total_bytes"].as_u64().unwrap() >= deps);
}

#[test]
fn storage_preview_lists_the_store_kinds_and_the_worktree_and_status_estimates() {
    let (_directory, api) = new_api();

    let preview = call(
        &api,
        "storage.preview",
        json!({"retention": RetentionSettings::default()}),
    )
    .unwrap();

    let items = preview["items"].as_array().unwrap();
    let kinds: Vec<&str> = items
        .iter()
        .map(|item| item["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "conversation_entries",
            "session_activity",
            "decision_log",
            "session_handoffs",
            "memory",
            "tasks",
            "worktrees",
            "task_status",
        ]
    );
    let total: u64 = items
        .iter()
        .map(|item| item["estimated_bytes"].as_u64().unwrap())
        .sum();
    assert_eq!(preview["total_estimated_bytes"], total);
    let mut bad = serde_json::to_value(RetentionSettings::default()).unwrap();
    bad["transcript_days"] = json!(5);
    assert_eq!(
        call(&api, "storage.preview", json!({"retention": bad})),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        call(
            &api,
            "storage.preview",
            json!({"retention": {"max_live_sessions": 8}})
        ),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        call(&api, "storage.preview", json!({})),
        Err(RpcError::InvalidParams)
    );
    assert_eq!(
        call(
            &api,
            "storage.preview",
            json!({"retention": RetentionSettings::default(), "extra": 1})
        ),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn storage_cleanup_runs_a_pass_and_a_second_one_removes_nothing() {
    let (_directory, api) = new_api();

    let first = call(&api, "storage.cleanup", Value::Null).unwrap();
    let second = call(&api, "storage.cleanup", Value::Null).unwrap();

    assert!(first["ran_at_ms"].as_u64().unwrap() > 0);
    for field in [
        "tasks_pruned",
        "deps_dirs_removed",
        "worktree_slots_removed",
        "transcript_rows_removed",
        "activity_rows_removed",
    ] {
        assert_eq!(second[field], 0, "{field}");
    }
    assert_eq!(
        call(&api, "storage.cleanup", json!({"unexpected": true})),
        Err(RpcError::InvalidParams)
    );
}

#[test]
fn retention_pass_removes_the_status_folders_of_pruned_tasks_and_a_second_pass_does_nothing() {
    let (directory, api) = new_api();
    register_project(&api, ALPHA);
    let task = cancelled_task(&api, "k-done");
    call(
        &api,
        "tasks.archive",
        json!({"task_ids": [&task], "idempotency_key": "archive-1"}),
    )
    .unwrap();
    let folder = directory.path().join("task-status").join(&task).join("1");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("status.txt"), vec![b's'; 4096]).unwrap();
    // Well past the 90 days a finished task is kept by default.
    let later = unix_now_ms() + 100 * DAY_MS;

    let report = api.retention.run_pass_now(later).unwrap();

    assert_eq!(report.tasks_pruned, 1);
    assert!(report.freed_task_status_bytes >= 4096);
    assert!(!directory.path().join("task-status").join(&task).exists());
    let again = api.retention.run_pass_now(later).unwrap();
    assert_eq!(again.tasks_pruned, 0);
    assert_eq!(again.freed_task_status_bytes, 0);
}

#[test]
fn retention_pass_removes_idle_dependency_folders_and_leaves_dirty_and_leased_slots_alone() {
    let (directory, api) = new_api();
    let repo = repository_project(&api, directory.path());
    let now = unix_now_ms();
    let long_ago = now - 60 * DAY_MS;
    // Only dependency folders are cleaned: the slots themselves are kept.
    let deps_only = RetentionSettings {
        idle_worktree_days: None,
        ..RetentionSettings::default()
    };
    set_retention(&api, "retention-deps", json!(deps_only));

    // Three slots held at once, so each case has its own folder. A returned slot is handed to the
    // next lease, so none is returned before all three are leased.
    let idle = lease(&api, &repo, "task-idle");
    let dirty = lease(&api, &repo, "task-dirty");
    let leased = lease(&api, &repo, "task-leased");
    for slot in [&idle, &dirty, &leased] {
        dependency_folder(slot, 1000);
    }
    // Idle and clean: its dependency folder goes.
    release(&api, &repo, &idle, "task-idle", long_ago);
    // Idle, then changed by hand: treehouse lists it dirty, so it stays.
    release(&api, &repo, &dirty, "task-dirty", long_ago);
    fs::write(dirty.join("README.md"), "changed\n").unwrap();
    // Leased: a task holds it, so the store does not list it as idle.
    api.store
        .record_worktree_use(&leased.display().to_string(), &repo, long_ago)
        .unwrap();

    let report = api.retention.run_pass_now(now).unwrap();

    assert_eq!(report.deps_dirs_removed, 1);
    assert!(report.freed_worktree_bytes >= 1000);
    assert_eq!(report.worktree_slots_removed, 0);
    assert!(!idle.join("node_modules").exists());
    assert!(dirty.join("node_modules").exists());
    assert_eq!(
        fs::read_to_string(dirty.join("README.md")).unwrap(),
        "changed\n"
    );
    assert!(leased.join("node_modules").exists());
    let again = api.retention.run_pass_now(now).unwrap();
    assert_eq!(again.deps_dirs_removed, 0);
    assert_eq!(again.worktree_slots_removed, 0);
}

#[test]
fn retention_pass_destroys_an_idle_clean_slot_past_the_worktree_setting() {
    let (directory, api) = new_api();
    let repo = repository_project(&api, directory.path());
    let now = unix_now_ms();
    let idle = lease(&api, &repo, "task-gone");
    dependency_folder(&idle, 1000);
    // Idle for 60 days, past the default 30-day worktree setting.
    release(&api, &repo, &idle, "task-gone", now - 60 * DAY_MS);

    let report = api.retention.run_pass_now(now).unwrap();

    assert_eq!(report.worktree_slots_removed, 1);
    assert!(report.freed_worktree_bytes >= 1000);
    assert!(!idle.exists());
    assert!(api.store.worktree_slots(&repo).unwrap().is_empty());
}

#[test]
fn retention_thread_starts_and_stops_without_hanging() {
    let (_directory, api) = new_api();
    api.retention.start();
    // Stopping joins the thread, so this returns once any pass it started has finished.
    api.retention.stop();
}
