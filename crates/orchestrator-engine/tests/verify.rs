use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent, TaskState};
use orchestrator_engine::verify::{pending_verifications, verify_attempt, Verified};
use orchestrator_git::{create_task_worktree, BranchPrefix, Repository, Treehouse};
use orchestrator_store::{ProjectDefaultsRow, SqliteStore, Store};
use serde_json::{json, Value};
use tempfile::TempDir;

const TASK: &str = "task-1";
const ATTEMPT: &str = "a1";

/// Base for tasks that never launch a worktree; any valid commit id will do.
const UNLAUNCHED_BASE: &str = "1111111111111111111111111111111111111111";

/// The treehouse binary from `AGENT_ORCH_TREEHOUSE_PROGRAM`, with its private home under `data_dir`.
fn bundled_treehouse(data_dir: &Path) -> Treehouse {
    let program = std::env::var_os("AGENT_ORCH_TREEHOUSE_PROGRAM").unwrap_or_else(|| {
        panic!(
            "AGENT_ORCH_TREEHOUSE_PROGRAM is not set; fetch treehouse with \
             `node apps/desktop/scripts/prepare-treehouse-sidecar.mjs --dest target/treehouse` \
             and point the variable at the binary"
        )
    });
    Treehouse::new(program, data_dir).expect("treehouse private home")
}

/// A task whose candidate is committed in its own worktree.
struct Candidate {
    store: SqliteStore,
    sha: String,
    _root: TempDir,
}

fn candidate(verification: VerificationPolicy) -> Candidate {
    candidate_with_profile(verification, AssignmentProfile::Standard)
}

fn candidate_with_profile(
    verification: VerificationPolicy,
    profile: AssignmentProfile,
) -> Candidate {
    candidate_editing(verification, profile, "candidate.rs")
}

/// A candidate whose one commit changes `path`, so a test chooses the surface it classifies to.
fn candidate_editing(
    verification: VerificationPolicy,
    profile: AssignmentProfile,
    path: &str,
) -> Candidate {
    let root = tempfile::tempdir().expect("create isolated directory");
    let primary = root.path().join("primary");
    fs::create_dir_all(&primary).expect("create primary checkout");
    git(&primary, &["init", "--quiet", "-b", "main"]);
    git(&primary, &["config", "user.name", "Engine Test"]);
    git(
        &primary,
        &["config", "user.email", "engine@example.invalid"],
    );
    commit_file(&primary, "base.txt", "base\n", "base");
    let repository = Repository::new(&primary).expect("validate primary repository");
    let worktrees_root = root.path().join("worktrees");
    fs::create_dir_all(&worktrees_root).expect("create worktree root");
    let store = SqliteStore::new(&root.path().join("store.sqlite")).expect("open store");
    let base = git(&primary, &["rev-parse", "HEAD"]);
    create_task(
        &store,
        &project(&primary, json!({})),
        verification,
        &base,
        profile,
    );
    let treehouse = bundled_treehouse(root.path());
    let worktree = create_task_worktree(
        &repository,
        TASK,
        "main",
        &worktrees_root,
        &BranchPrefix::default(),
        &treehouse,
        TASK,
    )
    .expect("create task worktree");
    let sha = commit_file(worktree.path(), path, "candidate\n", "candidate");
    store
        .add_workspace(&Workspace {
            id: "workspace-1".into(),
            task_id: TASK.into(),
            path: worktree.path().display().to_string(),
            branch: worktree.branch().into(),
            base_commit: worktree.base_sha().into(),
        })
        .expect("record workspace");
    Candidate {
        store,
        sha,
        _root: root,
    }
}

/// A task whose project runs in place, so no worktree or commit exists.
fn in_place(verification: VerificationPolicy) -> (TempDir, SqliteStore) {
    in_place_with_profile(verification, AssignmentProfile::Standard)
}

fn in_place_with_profile(
    verification: VerificationPolicy,
    profile: AssignmentProfile,
) -> (TempDir, SqliteStore) {
    let root = tempfile::tempdir().expect("create isolated directory");
    let store = SqliteStore::new(&root.path().join("store.sqlite")).expect("open store");
    create_task(
        &store,
        &project(root.path(), json!({"in_place": true})),
        verification,
        UNLAUNCHED_BASE,
        profile,
    );
    (root, store)
}

fn project(root_path: &Path, settings: Value) -> Project {
    Project {
        id: "project-1".into(),
        root_path: root_path.display().to_string(),
        settings,
    }
}

fn assignment_for(
    contract: &TaskContract,
    base: &str,
    profile: AssignmentProfile,
) -> TaskAssignment {
    TaskAssignment::provisional(profile, contract, base).expect("provisional assignment")
}

/// Registers the project, creates the task, and drives it to `Verifying` with
/// a `CandidateReady` attempt.
fn create_task(
    store: &SqliteStore,
    project: &Project,
    verification: VerificationPolicy,
    base: &str,
    profile: AssignmentProfile,
) {
    store.register_project(project).expect("register project");
    let contract = TaskContract {
        id: TASK.into(),
        project_id: project.id.clone(),
        parent_id: None,
        objective: "verify candidate".into(),
        kind: TaskKind::Implement,
        agent: "test-agent".into(),
        dependencies: Vec::new(),
        verification,
        delivery: DeliveryPolicy::LocalReview,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 1,
        max_repairs: 1,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
    };
    store
        .create(&contract, &assignment_for(&contract, base, profile))
        .expect("create task");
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
        .transition(TASK, TaskEvent::ExecutionStarted)
        .expect("start execution");
    store
        .update_attempt_state(TASK, ATTEMPT, AttemptState::Running)
        .expect("run attempt");
    store
        .transition(TASK, TaskEvent::CandidateReady)
        .expect("record candidate");
    store
        .update_attempt_state(TASK, ATTEMPT, AttemptState::CandidateReady)
        .expect("record candidate attempt");
}

/// A contract gate running one Git command, which runs on every platform.
fn git_gate(args: &[&str]) -> VerificationPolicy {
    VerificationPolicy::Commands {
        commands: vec![git_argv(args)],
    }
}

fn git_argv(args: &[&str]) -> Vec<String> {
    std::iter::once("git")
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect()
}

fn git(directory: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(args)
        .output()
        .expect("run Git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit_file(worktree: &Path, path: &str, contents: &str, message: &str) -> String {
    let file = worktree.join(path);
    fs::create_dir_all(file.parent().unwrap()).expect("create candidate directory");
    fs::write(file, contents).expect("write candidate file");
    git(worktree, &["add", "--", path]);
    git(worktree, &["commit", "--quiet", "-m", message]);
    git(worktree, &["rev-parse", "HEAD"])
}

#[test]
fn no_gate_candidate_succeeds_with_gate_none_evidence() {
    let candidate = candidate(VerificationPolicy::None);
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::Succeeded
    );
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0.commit, candidate.sha);
    assert_eq!(runs[0].0.status, "passed");
    assert_eq!(runs[0].1["details"]["gate"], "none");
}

#[test]
fn passing_command_succeeds_the_attempt() {
    let candidate = candidate(git_gate(&["rev-parse", "--verify", "--quiet", "HEAD"]));
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::Succeeded
    );
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "passed");
    assert_eq!(runs[0].1["details"]["gate"], "commands");
    assert_eq!(runs[0].1["details"]["commands"][0]["status"], "Passed");
}

#[test]
fn failing_command_fails_the_attempt_with_its_reason() {
    let candidate = candidate(git_gate(&[
        "rev-parse",
        "--verify",
        "--quiet",
        "refs/heads/missing",
    ]));
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    let Verified::Failed { run_id, reason } = verified else {
        panic!("expected failure, got {verified:?}");
    };
    assert!(run_id.starts_with("a1-verification-"), "{run_id}");
    assert_eq!(
        reason,
        "one or more validation commands failed or were not trusted"
    );
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::VerificationFailed
    );
    let attempts = candidate.store.attempts_for_task(TASK).unwrap();
    assert_eq!(attempts[0].state, AttemptState::Failed);
    assert_eq!(attempts[0].failure_reason.as_deref(), Some(reason.as_str()));
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "failed");
}

#[test]
fn cancel_flag_records_nothing_and_reports_interrupted() {
    let candidate = candidate(git_gate(&["rev-parse", "--verify", "--quiet", "HEAD"]));
    let cancel = AtomicBool::new(true);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert_eq!(verified, Verified::Interrupted);
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::Verifying
    );
    let attempts = candidate.store.attempts_for_task(TASK).unwrap();
    assert_eq!(attempts[0].state, AttemptState::CandidateReady);
    assert!(candidate
        .store
        .verification_results_for_task(TASK)
        .unwrap()
        .is_empty());
}

#[test]
fn cancel_flag_records_nothing_even_when_the_candidate_is_unusable() {
    let root = tempfile::tempdir().expect("create isolated directory");
    let store = SqliteStore::new(&root.path().join("store.sqlite")).expect("open store");
    create_task(
        &store,
        &project(root.path(), json!({})),
        VerificationPolicy::None,
        UNLAUNCHED_BASE,
        AssignmentProfile::Standard,
    );
    let cancel = AtomicBool::new(true);

    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    assert_eq!(verified, Verified::Interrupted);
    assert_eq!(store.get(TASK).unwrap().state, TaskState::Verifying);
    assert!(store
        .verification_results_for_task(TASK)
        .unwrap()
        .is_empty());
}

#[test]
fn unusable_candidate_fails_the_attempt_so_it_can_be_retried() {
    let root = tempfile::tempdir().expect("create isolated directory");
    let store = SqliteStore::new(&root.path().join("store.sqlite")).expect("open store");
    create_task(
        &store,
        &project(root.path(), json!({})),
        VerificationPolicy::None,
        UNLAUNCHED_BASE,
        AssignmentProfile::Standard,
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    let Verified::Failed { run_id, reason } = verified else {
        panic!("expected failure, got {verified:?}");
    };
    assert!(run_id.starts_with("a1-verification-"), "{run_id}");
    assert_eq!(reason, "task has no recorded workspace");
    assert_eq!(
        store.get(TASK).unwrap().state,
        TaskState::VerificationFailed
    );
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "rejected");
    assert_eq!(
        runs[0].1["details"]["reason"],
        "task has no recorded workspace"
    );
}

#[test]
fn in_place_project_records_a_synthetic_run() {
    let (_root, store) = in_place(VerificationPolicy::None);
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    assert_eq!(store.get(TASK).unwrap().state, TaskState::Succeeded);
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.commit, "");
    assert_eq!(runs[0].0.status, "passed");
    assert_eq!(runs[0].1["details"]["gate"], "none");
    assert_eq!(runs[0].1["details"]["reason"], "in_place");
}

#[test]
fn in_place_project_with_a_gate_fails_the_run() {
    let (_root, store) = in_place(git_gate(&["rev-parse", "--verify", "--quiet", "HEAD"]));
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(
        matches!(&verified, Verified::Failed { reason, .. }
            if reason == "verification commands cannot run in an in-place project"),
        "{verified:?}"
    );
    assert_eq!(
        store.get(TASK).unwrap().state,
        TaskState::VerificationFailed
    );
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "rejected");
}

#[test]
fn cancelled_candidate_is_superseded_and_writes_nothing() {
    let candidate = candidate(VerificationPolicy::None);
    candidate
        .store
        .cancel_verifying_task(TASK)
        .expect("cancel verifying task");
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert_eq!(verified, Verified::Superseded);
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::Cancelled
    );
    assert!(candidate
        .store
        .verification_results_for_task(TASK)
        .unwrap()
        .is_empty());
}

#[test]
fn pending_verifications_lists_only_candidates_awaiting_verification() {
    let (_root, store) = in_place(VerificationPolicy::None);
    let cancel = AtomicBool::new(false);
    assert_eq!(
        pending_verifications(&store).expect("list pending"),
        vec![(TASK.to_owned(), ATTEMPT.to_owned())]
    );

    verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(pending_verifications(&store)
        .expect("list pending")
        .is_empty());
}

fn two_checks() -> Vec<Vec<String>> {
    vec![
        git_argv(&["rev-parse", "--verify", "--quiet", "HEAD"]),
        git_argv(&[
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/heads/no-such-branch",
        ]),
    ]
}

fn focus_first_check(store: &SqliteStore) {
    let checks = two_checks();
    let focused_checks = vec![checks[0].clone()];
    store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: store.get(TASK).unwrap().contract.project_id,
            mode: "local-only".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks,
            focused_checks,
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
        })
        .expect("store focused checks");
}

#[test]
fn docs_only_task_runs_no_checks_and_records_why() {
    let candidate = candidate_editing(
        VerificationPolicy::Commands {
            commands: two_checks(),
        },
        AssignmentProfile::DocsOnly,
        "docs/candidate.md",
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "passed");
    assert_eq!(runs[0].1["details"]["gate"], "none");
    assert_eq!(runs[0].1["details"]["selection"]["commands"], json!([]));
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "tests not required"
    );
    let admitted = candidate.store.get(TASK).unwrap().assignment.unwrap();
    assert_eq!(
        runs[0].1["details"]["selection"]["decision"],
        serde_json::to_value(admitted.reference(TASK)).unwrap()
    );
    assert!(candidate
        .store
        .delivery_verification_matches(TASK, &runs[0].0.id, &candidate.sha)
        .unwrap());
}

#[test]
fn code_task_with_no_checks_verifies_but_its_run_is_not_delivery_evidence() {
    let candidate = candidate(VerificationPolicy::None);
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].1["details"]["commands"], json!([]));
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "no verification gate configured"
    );
    assert!(!candidate
        .store
        .delivery_verification_matches(TASK, &runs[0].0.id, &candidate.sha)
        .unwrap());
}

#[test]
fn docs_task_that_edits_code_is_escalated_and_runs_the_standard_set() {
    let candidate = candidate_with_profile(
        VerificationPolicy::Commands {
            commands: vec![git_argv(&["rev-parse", "--verify", "--quiet", "HEAD"])],
        },
        AssignmentProfile::DocsOnly,
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    let selection = &runs[0].1["details"]["selection"];
    assert_eq!(selection["profile"], "standard");
    assert_eq!(selection["approved_profile"], "docs-only");
    assert_eq!(selection["commands"].as_array().map(Vec::len), Some(1));
    assert_eq!(selection["escalation"]["status"], "classified");
    assert_eq!(selection["escalation"]["from"], "docs-only");
    assert_eq!(selection["escalation"]["to"], "standard");
    assert_eq!(
        selection["escalation"]["reason_codes"],
        json!(["NONTRIVIAL_BEHAVIOR"])
    );
    assert_eq!(selection["escalation"]["paths"], json!(["candidate.rs"]));
}

#[test]
fn untracked_code_file_is_escalated_and_refused_as_uncommitted_work() {
    let candidate = candidate_editing(
        VerificationPolicy::Commands {
            commands: vec![git_argv(&["rev-parse", "--verify", "--quiet", "HEAD"])],
        },
        AssignmentProfile::DocsOnly,
        "docs/candidate.md",
    );
    let workspace = candidate
        .store
        .workspaces_for_task(TASK)
        .unwrap()
        .pop()
        .expect("task workspace");
    let untracked = Path::new(&workspace.path).join("src/extra.rs");
    fs::create_dir_all(untracked.parent().unwrap()).unwrap();
    fs::write(&untracked, "pub fn extra() {}\n").unwrap();
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    // The clean-worktree guard refuses the candidate, but the classifier still counts the
    // untracked file and the refused run records the escalation.
    let Verified::Failed { reason, .. } = &verified else {
        panic!("an untracked file must refuse the candidate, got {verified:?}");
    };
    assert_eq!(reason, "worktree has uncommitted changes: ?? src/extra.rs");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "rejected");
    let escalation = &runs[0].1["details"]["selection"]["escalation"];
    assert_eq!(escalation["to"], "standard");
    assert_eq!(escalation["paths"], json!(["src/extra.rs"]));
}

#[test]
fn standard_task_that_edits_docs_keeps_its_checks() {
    let candidate = candidate_editing(
        VerificationPolicy::Commands {
            commands: vec![git_argv(&["rev-parse", "--verify", "--quiet", "HEAD"])],
        },
        AssignmentProfile::Standard,
        "docs/candidate.md",
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    let selection = &runs[0].1["details"]["selection"];
    assert_eq!(selection["profile"], "standard");
    assert_eq!(selection["commands"].as_array().map(Vec::len), Some(1));
    assert_eq!(selection["escalation"], json!(null));
}

#[test]
fn small_task_runs_only_its_focused_checks() {
    let candidate = candidate_editing(
        VerificationPolicy::Commands {
            commands: two_checks(),
        },
        AssignmentProfile::Small,
        "docs/candidate.md",
    );
    focus_first_check(&candidate.store);
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(
        runs[0].1["details"]["commands"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "small task: focused checks"
    );
}

#[test]
fn standard_task_runs_every_check_and_fails_on_any_failure() {
    let candidate = candidate_with_profile(
        VerificationPolicy::Commands {
            commands: two_checks(),
        },
        AssignmentProfile::Standard,
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Failed { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(
        runs[0].1["details"]["commands"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "full command set"
    );
}

#[test]
fn docs_only_in_place_project_passes_without_running_its_gate() {
    let (_root, store) = in_place_with_profile(
        VerificationPolicy::Commands {
            commands: two_checks(),
        },
        AssignmentProfile::DocsOnly,
    );
    let cancel = AtomicBool::new(false);

    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    assert!(matches!(verified, Verified::Passed { .. }), "{verified:?}");
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "passed");
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "tests not required"
    );
}
