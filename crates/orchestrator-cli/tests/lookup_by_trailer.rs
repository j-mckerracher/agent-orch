//! Black-box checks for `orchestrator-cli lookup` (DPES-741). A `Correlation-Id` or `Task` trailer that a stamped
//! candidate commit carries names the task that made it. A value no task carries fails on stderr, and prints nothing.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};
use orchestrator_git::commit_trailers::{finish_stamp, prepare_stamp, CandidateTrailers};
use orchestrator_store::{SqliteStore, Store};
use serde_json::json;

const CLI: &str = env!("CARGO_BIN_EXE_orchestrator-cli");
const STORE_FILE: &str = "store.sqlite";
const TASK: &str = "task-1";
const ATTEMPT: &str = "task-1-attempt-1";
const BRANCH: &str = "task/task-1";
const REQUESTER: &str = "requester-login";
const NAMES_NO_TASK: &str = "0190d6e1-7c2a-7f00-8a00-0000000000ff";

fn task_contract() -> TaskContract {
    TaskContract {
        cloud_overflow: None,
        id: TASK.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "stamped candidate lookup".into(),
        kind: TaskKind::Implement,
        agent: "codex".into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: None,
    }
}

/// Seeds one admitted task with one attempt through the store's public API, mints the attempt's correlation id as a
/// candidate does when it is stamped, and returns that id.
fn seed_task(data_dir: &Path) -> String {
    let store = SqliteStore::new(&data_dir.join(STORE_FILE)).expect("open SQLite store");
    store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/repo".into(),
            settings: json!({}),
        })
        .expect("register project");
    let contract = task_contract();
    let assignment = TaskAssignment::provisional(
        AssignmentProfile::Standard,
        &contract,
        "1111111111111111111111111111111111111111",
    )
    .expect("provisional standard assignment");
    store.create(&contract, &assignment).expect("create task");
    store
        .transition(TASK, TaskEvent::Admit)
        .expect("admit task");
    store
        .add_attempt(
            TASK,
            &Attempt {
                id: ATTEMPT.into(),
                task_id: TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .expect("add attempt");
    store
        .ensure_attempt_correlation_id(TASK, ATTEMPT)
        .expect("mint the attempt's correlation id")
}

/// Runs `git` in `dir` with a fixed author and committer, so each commit is reproducible.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Agent")
        .env("GIT_AUTHOR_EMAIL", "agent@example.com")
        .env("GIT_COMMITTER_NAME", "Agent")
        .env("GIT_COMMITTER_EMAIL", "agent@example.com")
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository whose task branch holds one agent commit above its base, as a candidate does. Returns the base.
fn candidate_repository(dir: &Path) -> String {
    git(dir, &["init", "-q", "-b", "main"]);
    git(
        dir,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let base = git(dir, &["rev-parse", "HEAD"]);
    git(dir, &["checkout", "-q", "-b", BRANCH]);
    fs::write(dir.join("agent.txt"), "agent work\n").expect("write the agent's file");
    git(dir, &["add", "agent.txt"]);
    git(
        dir,
        &[
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "agent work",
        ],
    );
    base
}

/// Stamps the candidate's commit the way the daemon does, with the attempt's correlation id.
fn stamp(repository: &Path, base: &str, correlation_id: &str) {
    let trailers = CandidateTrailers {
        task_id: TASK,
        requester: REQUESTER,
        correlation_id,
    };
    let prepared = prepare_stamp(repository, base, BRANCH, &trailers, &HashSet::new())
        .expect("stamp the candidate");
    finish_stamp(repository, &prepared).expect("move the task branch to the stamped commit");
}

/// The value of one trailer on the task branch's tip commit, as `git log` reads it.
fn trailer(repository: &Path, key: &str) -> String {
    git(
        repository,
        &[
            "log",
            "-1",
            &format!("--format=%(trailers:key={key},valueonly)"),
        ],
    )
}

fn lookup(data_dir: &Path, value: &str) -> Output {
    Command::new(CLI)
        .arg("--data-dir")
        .arg(data_dir)
        .arg("lookup")
        .arg(value)
        .output()
        .expect("run orchestrator-cli lookup")
}

#[test]
fn a_correlation_id_trailer_on_a_stamped_commit_looks_up_its_task() {
    let data = tempfile::tempdir().expect("create data directory");
    let correlation_id = seed_task(data.path());
    let repository = tempfile::tempdir().expect("create repository");
    let base = candidate_repository(repository.path());
    stamp(repository.path(), &base, &correlation_id);

    let carried = trailer(repository.path(), "Correlation-Id");
    assert_eq!(carried, correlation_id);

    let output = lookup(data.path(), &carried);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    assert!(stdout.starts_with(&format!("task: {TASK}\n")), "{stdout}");
    assert!(
        stdout.contains("matched: Correlation-Id trailer"),
        "{stdout}"
    );
}

#[test]
fn a_task_trailer_on_a_stamped_commit_looks_up_its_task() {
    let data = tempfile::tempdir().expect("create data directory");
    let correlation_id = seed_task(data.path());
    let repository = tempfile::tempdir().expect("create repository");
    let base = candidate_repository(repository.path());
    stamp(repository.path(), &base, &correlation_id);

    let carried = trailer(repository.path(), "Task");
    assert_eq!(carried, TASK);

    let output = lookup(data.path(), &carried);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 stdout");
    assert!(stdout.starts_with(&format!("task: {TASK}\n")), "{stdout}");
    assert!(stdout.contains("matched: Task trailer"), "{stdout}");
}

#[test]
fn a_value_no_task_carries_is_refused_on_stderr_with_nothing_on_stdout() {
    let data = tempfile::tempdir().expect("create data directory");
    seed_task(data.path());

    let output = lookup(data.path(), NAMES_NO_TASK);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("no task is named by {NAMES_NO_TASK}")),
        "{stderr}"
    );
}
