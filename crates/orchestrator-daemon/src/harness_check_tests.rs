//! DPES-696: the harness check. The fake Codex makes its own commit, or none, so these tests cover
//! the check's launch, verdict, single run and cleanup with no real CLI or credentials.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

use crate::api::DaemonApi;
use crate::executor::tests::{wait_until, Fixture, THREAD_STARTED, TURN_COMPLETED};
use orchestrator_ipc::{RpcError, RpcHandler};

fn check(api: &DaemonApi, agent: &str) -> Value {
    api.dispatch("agents.harness_check", json!({ "agent": agent }))
        .unwrap()
}

fn status(api: &DaemonApi, agent: &str) -> Value {
    api.dispatch("agents.harness_check_status", json!({ "agent": agent }))
        .unwrap()
}

fn settled(api: &DaemonApi, agent: &str) -> Value {
    let mut record = Value::Null;
    wait_until("the harness check settles", || {
        record = status(api, agent);
        record["state"] != "running"
    });
    record
}

/// The scratch directory the fake agent ran in: the parent of the worktree it recorded.
fn scratch_of(worktree_marker: &Path) -> PathBuf {
    let worktree = fs::read_to_string(worktree_marker).unwrap();
    Path::new(worktree.trim()).parent().unwrap().to_owned()
}

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap()
}

fn project_state(repo: &Path) -> [String; 3] {
    [
        git_stdout(repo, &["rev-parse", "HEAD"]),
        git_stdout(repo, &["branch", "--list"]),
        git_stdout(repo, &["worktree", "list", "--porcelain"]),
    ]
}

fn committing_run(worktree_marker: &Path) -> String {
    format!(
        "pwd -P > '{}'\n\
         echo ok > harness-check.txt\n\
         git add harness-check.txt\n\
         git commit -q -m 'harness check'\n\
         {THREAD_STARTED}{TURN_COMPLETED}",
        worktree_marker.display()
    )
}

#[test]
fn a_passing_check_commits_in_a_scratch_worktree_and_leaves_the_project_untouched() {
    let fixture = Fixture::new();
    let worktree_marker = fixture.marker("worktree.txt");
    let program = fixture.script("fake-codex", &committing_run(&worktree_marker));
    let api = fixture.api(&program);
    let project_before = project_state(&fixture.repo);

    assert_eq!(status(&api, "codex")["state"], "idle");
    assert_eq!(check(&api, "codex")["state"], "running");
    let record = settled(&api, "codex");

    assert_eq!(record["state"], "passed");
    assert_eq!(
        record["reason"],
        "Passed: the harness committed in a scratch repository."
    );
    assert!(record["checked_at_ms"].as_u64().is_some());
    assert!(!scratch_of(&worktree_marker).exists());
    assert_eq!(project_state(&fixture.repo), project_before);
}

#[test]
fn a_run_that_completes_without_a_commit_fails_and_removes_its_scratch_directory() {
    let fixture = Fixture::new();
    let worktree_marker = fixture.marker("worktree.txt");
    let program = fixture.script(
        "fake-codex",
        &format!(
            "pwd -P > '{}'\n{THREAD_STARTED}{TURN_COMPLETED}",
            worktree_marker.display()
        ),
    );
    let api = fixture.api(&program);

    check(&api, "codex");
    let record = settled(&api, "codex");

    assert_eq!(record["state"], "failed");
    assert_eq!(record["reason"], "the run ended without a new commit");
    assert!(!scratch_of(&worktree_marker).exists());
}

#[test]
fn a_run_that_exits_before_completing_its_turn_fails_with_its_exit_status() {
    let fixture = Fixture::new();
    let program = fixture.script("fake-codex", &format!("{THREAD_STARTED}exit 3\n"));
    let api = fixture.api(&program);

    check(&api, "codex");
    let record = settled(&api, "codex");

    assert_eq!(record["state"], "failed");
    assert_eq!(
        record["reason"],
        "the run did not complete: exited with status 3"
    );
}

#[test]
fn a_check_past_its_time_limit_fails_and_removes_its_scratch_directory() {
    let fixture = Fixture::new();
    let scratch_root = fixture.marker("scratch-root");
    fs::create_dir(&scratch_root).unwrap();
    let program = fixture.script("fake-codex", &format!("{THREAD_STARTED}exec sleep 60\n"));
    let api = fixture.api_with(&program, |config| {
        config.harness_check_timeout = Duration::from_secs(1);
        config.harness_check_scratch_root = scratch_root.clone();
    });

    check(&api, "codex");
    let record = settled(&api, "codex");

    assert_eq!(record["state"], "failed");
    assert_eq!(
        record["reason"],
        "the run did not finish within the check's time limit"
    );
    assert_eq!(fs::read_dir(&scratch_root).unwrap().count(), 0);
}

#[test]
fn a_check_requested_while_one_runs_returns_that_run_and_starts_no_second_agent() {
    let fixture = Fixture::new();
    let runs = fixture.marker("runs.txt");
    let program = fixture.script(
        "fake-codex",
        &format!(
            "echo run >> '{}'\nsleep 1\n{THREAD_STARTED}{TURN_COMPLETED}",
            runs.display()
        ),
    );
    let api = fixture.api(&program);

    assert_eq!(check(&api, "codex")["state"], "running");
    assert_eq!(check(&api, "codex")["state"], "running");
    settled(&api, "codex");

    assert_eq!(fs::read_to_string(&runs).unwrap().lines().count(), 1);
}

#[test]
fn a_check_for_an_agent_that_runs_no_tasks_is_refused_before_any_run_starts() {
    let fixture = Fixture::new();
    let api = fixture.api(&fixture.marker("unused-codex"));

    let error = api
        .dispatch("agents.harness_check", json!({ "agent": "pi" }))
        .unwrap_err();

    assert!(matches!(error, RpcError::InvalidParams));
}

#[test]
fn a_copilot_check_whose_executable_is_missing_fails_with_the_launch_reason() {
    let fixture = Fixture::new();
    let api = fixture.api(&fixture.marker("unused-codex"));

    check(&api, "github-copilot");
    let record = settled(&api, "github-copilot");

    assert_eq!(record["state"], "failed");
    assert!(record["reason"]
        .as_str()
        .unwrap()
        .starts_with("the run did not start: "));
}

#[test]
fn idle_shutdown_waits_for_a_running_check_to_record_its_verdict() {
    let fixture = Fixture::new();
    let runs = fixture.marker("runs.txt");
    let program = fixture.script(
        "fake-codex",
        &format!(
            "echo run >> '{}'\nsleep 1\n{THREAD_STARTED}{TURN_COMPLETED}",
            runs.display()
        ),
    );
    let api = fixture.api(&program);

    check(&api, "codex");

    assert!(!api.try_begin_idle_shutdown());
    assert_eq!(settled(&api, "codex")["state"], "failed");
    wait_until("idle shutdown is accepted once the check ends", || {
        api.try_begin_idle_shutdown()
    });
}

fn failed_reason_for_run(commands: &str) -> Value {
    let fixture = Fixture::new();
    let program = fixture.script(
        "fake-codex",
        &format!("{commands}{THREAD_STARTED}{TURN_COMPLETED}"),
    );
    let api = fixture.api(&program);

    check(&api, "codex");
    settled(&api, "codex")
}

#[test]
fn a_commit_on_another_branch_fails_the_check() {
    let record = failed_reason_for_run(
        "git checkout -q -b elsewhere\n\
         echo ok > harness-check.txt\n\
         git add harness-check.txt\n\
         git commit -q -m 'harness check'\n",
    );

    assert_eq!(record["state"], "failed");
    assert_eq!(
        record["reason"],
        "the commit is not on the harness-check branch"
    );
}

#[test]
fn a_commit_whose_harness_check_file_holds_other_text_fails_the_check() {
    let record = failed_reason_for_run(
        "echo nope > harness-check.txt\n\
         git add harness-check.txt\n\
         git commit -q -m 'harness check'\n",
    );

    assert_eq!(record["state"], "failed");
    assert_eq!(
        record["reason"],
        "the commit does not hold harness-check.txt containing ok"
    );
}

#[test]
fn a_commit_without_the_harness_check_file_fails_the_check() {
    let record = failed_reason_for_run(
        "echo ok > other.txt\n\
         git add other.txt\n\
         git commit -q -m 'harness check'\n",
    );

    assert_eq!(record["state"], "failed");
    assert_eq!(
        record["reason"],
        "the commit does not hold harness-check.txt containing ok"
    );
}
