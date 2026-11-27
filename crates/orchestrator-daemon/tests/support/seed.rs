//! Seeds reviewable tasks into a daemon data directory.
//!
//! Public RPC cannot create a task with a recorded workspace and a passed
//! verification run, so end-to-end tests write them into the store of a daemon
//! that is not running yet and start the real daemon over the same data.
//! Shared by the `seed_review` example (desktop e2e) and the daemon process
//! tests, so both prove the review flow against identically shaped records.
//! Plain std and workspace crates only: it compiles and runs on Unix and Windows.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::{Project, VerificationRun, Workspace};
use orchestrator_core::task::TaskEvent;
use orchestrator_git::{create_task_worktree, BranchPrefix, Repository, Treehouse};
use orchestrator_store::{SqliteStore, Store};
use serde_json::{json, Value};

pub const PROJECT_ID: &str = "e2e-project";

/// Base for seeded tasks no executor launches from; a launching repo passes its real HEAD.
pub const NO_REPO_BASE: &str = "1111111111111111111111111111111111111111";

/// Standard assignment for a seeded task, as `tasks.submit` records one by default.
pub fn assignment_for(contract: &TaskContract, base: &str) -> TaskAssignment {
    TaskAssignment::provisional(AssignmentProfile::Standard, contract, base)
        .expect("provisional standard assignment")
}

/// The treehouse binary the seeded worktrees are leased from, from `AGENT_ORCH_TREEHOUSE_PROGRAM`.
pub fn bundled_treehouse(data_dir: &Path) -> Treehouse {
    let program = std::env::var_os("AGENT_ORCH_TREEHOUSE_PROGRAM").unwrap_or_else(|| {
        panic!(
            "AGENT_ORCH_TREEHOUSE_PROGRAM is not set; fetch treehouse with \
             `node apps/desktop/scripts/prepare-treehouse-sidecar.mjs --dest target/treehouse` \
             and point the variable at the binary"
        )
    });
    Treehouse::new(program, data_dir).expect("treehouse private home")
}

/// A launch is refused before the agent starts unless the home holds the pstack plugin (DPES-1126).
pub fn install_pstack_plugin(home: &Path) {
    let plugin = home.join("pstack");
    std::fs::create_dir_all(plugin.join("agents")).expect("plugin dir");
    std::fs::create_dir_all(plugin.join("workflow-router")).expect("plugin dir");
    std::fs::write(
        plugin.join("agents/workflow-agent.md"),
        "---\nname: workflow-agent\n---\n\nRead the workflow-router skill first.\n",
    )
    .expect("write");
    std::fs::write(plugin.join("workflow-router/SKILL.md"), "# Router\n").expect("write");
    let registry = home.join(".claude/plugins/installed_plugins.json");
    std::fs::create_dir_all(registry.parent().unwrap()).expect("registry dir");
    let installed = json!({
        "plugins": { "pstack@mayo-skills": [{ "installPath": plugin.display().to_string() }] }
    });
    std::fs::write(registry, installed.to_string()).expect("write");
}

/// Runs git with identity, signing and line-ending config pinned so a host's
/// global or system config (Git for Windows defaults to `core.autocrlf=true`)
/// cannot change what is committed.
pub fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=e2e",
            "-c",
            "user.email=e2e@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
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

/// Creates a repository on `main` with one commit.
pub fn init_repo(path: &Path) {
    std::fs::create_dir_all(path).expect("repo dir");
    git(path, &["init", "-q", "-b", "main"]);
    git(path, &["config", "core.autocrlf", "false"]);
    std::fs::write(path.join("README.md"), "fixture repository\n").expect("write");
    git(path, &["add", "README.md"]);
    git(path, &["commit", "-q", "-m", "init"]);
}

/// Seeds one task in `Succeeded` with a worktree holding one candidate commit
/// and a passed verification run for it. Succeeded is irreversible, so the
/// daemon's executor never picks the task up. Returns the seeded identifiers
/// as one JSON object.
pub fn seed_review(data_dir: &Path, repo: &Path, worktrees: &Path, task_id: &str) -> Value {
    let repository = Repository::new(repo).expect("repository");
    let base = repository.resolve_base_ref("HEAD").expect("base");
    let treehouse = bundled_treehouse(data_dir);
    let workspace_id = format!("{task_id}-workspace");
    let worktree = create_task_worktree(
        &repository,
        task_id,
        "main",
        worktrees,
        &BranchPrefix::default(),
        &treehouse,
        &workspace_id,
    )
    .expect("worktree");
    let worktree_path: PathBuf = worktree.path().to_path_buf();
    std::fs::write(worktree_path.join("candidate.txt"), "candidate\n").expect("write");
    git(&worktree_path, &["add", "candidate.txt"]);
    git(&worktree_path, &["commit", "-m", "candidate"]);
    let candidate = git(&worktree_path, &["rev-parse", "HEAD"]);

    let store = SqliteStore::new(&data_dir.join("store.sqlite")).expect("store");
    if store.get_project(PROJECT_ID).is_err() {
        store
            .register_project(&Project {
                id: PROJECT_ID.into(),
                root_path: repo.to_string_lossy().into_owned(),
                settings: json!({}),
            })
            .expect("project");
    }
    let contract = TaskContract {
        id: task_id.into(),
        project_id: PROJECT_ID.into(),
        parent_id: None,
        objective: "Review one candidate".into(),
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
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    };
    store
        .create(&contract, &assignment_for(&contract, &base))
        .expect("task");
    for event in [
        TaskEvent::Admit,
        TaskEvent::ExecutionStarted,
        TaskEvent::CandidateReady,
        TaskEvent::VerificationOutcome { passed: true },
    ] {
        store.transition(task_id, event).expect("transition");
    }
    store
        .add_workspace(&Workspace {
            id: workspace_id.clone(),
            task_id: task_id.into(),
            path: worktree_path.to_string_lossy().into_owned(),
            branch: worktree.branch().into(),
            base_commit: base.clone(),
        })
        .expect("workspace");
    let run_id = format!("{task_id}-verification");
    // A real check runs in the candidate worktree and must pass; the run records that command.
    let check = ["diff", "--check", base.as_str(), candidate.as_str()];
    git(&worktree_path, &check);
    let reference = assignment_for(&contract, &base).reference(task_id);
    store
        .record_verification_result(
            &VerificationRun {
                id: run_id.clone(),
                task_id: task_id.into(),
                commit: candidate.clone(),
                status: "passed".into(),
                log_path: None,
            },
            100,
            200,
            &json!({
                "gate": "commands",
                "status": "passed",
                "selection": {
                    "commands": [["git", "diff", "--check", base, candidate]],
                    "reason": "full command set",
                    "decision": reference,
                },
                "commands": [{
                    "program": "git",
                    "args": ["diff", "--check", base, candidate],
                    "status": "Passed",
                    "exit_code": 0,
                }],
            }),
        )
        .expect("verification");

    json!({
        "project_id": PROJECT_ID,
        "task_id": task_id,
        "workspace_id": workspace_id,
        "verification_run_id": run_id,
        "base_commit": base,
        "candidate_commit": candidate,
        "worktree": worktree_path,
    })
}
