use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

use orchestrator_core::assignment_profile::{AssignmentProfile, DecisionStage, TaskAssignment};
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent, TaskState};
use orchestrator_core::verification_selection::run_admits_delivery;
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

/// A candidate whose commits change every path in `paths`, so a test chooses the surfaces it classifies to.
fn candidate_changing(
    verification: VerificationPolicy,
    profile: AssignmentProfile,
    paths: &[&str],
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
    let sha = paths
        .iter()
        .map(|path| commit_file(worktree.path(), path, "candidate\n", "candidate"))
        .last()
        .expect("candidate changes at least one path");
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

/// A candidate whose one commit changes `path`, so a test chooses the surface it classifies to.
fn candidate_editing(
    verification: VerificationPolicy,
    profile: AssignmentProfile,
    path: &str,
) -> Candidate {
    candidate_changing(verification, profile, &[path])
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
        cloud_overflow: None,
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
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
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

    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    assert_eq!(
        candidate.store.get(TASK).unwrap().state,
        TaskState::Succeeded
    );
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].0.commit, candidate.sha);
    assert_eq!(runs[0].0.status, "not_run");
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

    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    assert_eq!(store.get(TASK).unwrap().state, TaskState::Succeeded);
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.commit, "");
    assert_eq!(runs[0].0.status, "not_run");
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
            cloud_execution: false,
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

    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "not_run");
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

    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "not_run");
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

    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "not_run");
    assert_eq!(
        runs[0].1["details"]["selection"]["reason"],
        "tests not required"
    );
}

/// Checks that pass on any candidate, so each row's outcome comes from selection, escalation and
/// completion rather than from a failing command. `two_checks` keeps a failing second check for the
/// per-layer tests.
fn matrix_checks() -> Vec<Vec<String>> {
    vec![
        git_argv(&["rev-parse", "--verify", "--quiet", "HEAD"]),
        git_argv(&["rev-parse", "--verify", "--quiet", "refs/heads/main"]),
    ]
}

/// One fixture assignment and the diff it runs with. `ci` is the CI classifier's profile for the
/// diff, or `None` when it is unresolved. `effective` is what the engine must select: the stored
/// profile raised to what the diff needs, never lowered. `escalation` is the record the run must
/// carry, or `None` when the stored profile stands. `commands` is how many contract checks run.
struct MatrixRow {
    name: &'static str,
    profile: AssignmentProfile,
    diff: &'static [&'static str],
    ci: Option<AssignmentProfile>,
    effective: AssignmentProfile,
    escalation: Option<ExpectedEscalation>,
    commands: usize,
}

struct ExpectedEscalation {
    status: &'static str,
    reason: &'static str,
    paths: &'static [&'static str],
}

/// Each stored profile against a diff inside it, a diff that must escalate, and a diff that tries to
/// lower it. `docs-only` has no lower profile to try. CI never classifies a diff as `small`, so the
/// `small` lowering diff is docs-only, the same classification as its inside diff.
const MATRIX: &[MatrixRow] = &[
    MatrixRow {
        name: "docs-only: prose stays docs-only",
        profile: AssignmentProfile::DocsOnly,
        diff: &["docs/guide.md"],
        ci: Some(AssignmentProfile::DocsOnly),
        effective: AssignmentProfile::DocsOnly,
        escalation: None,
        commands: 0,
    },
    MatrixRow {
        name: "docs-only: source diff escalates to standard",
        profile: AssignmentProfile::DocsOnly,
        diff: &["crates/example/src/lib.rs", "docs/guide.md"],
        ci: Some(AssignmentProfile::Standard),
        effective: AssignmentProfile::Standard,
        escalation: Some(ExpectedEscalation {
            status: "classified",
            reason: "NONTRIVIAL_BEHAVIOR",
            paths: &["crates/example/src/lib.rs"],
        }),
        commands: 2,
    },
    MatrixRow {
        name: "small: prose stays small with focused checks",
        profile: AssignmentProfile::Small,
        diff: &["docs/guide.md"],
        ci: Some(AssignmentProfile::DocsOnly),
        effective: AssignmentProfile::Small,
        escalation: None,
        commands: 1,
    },
    MatrixRow {
        name: "small: source diff escalates to standard",
        profile: AssignmentProfile::Small,
        diff: &["crates/example/src/lib.rs"],
        ci: Some(AssignmentProfile::Standard),
        effective: AssignmentProfile::Standard,
        escalation: Some(ExpectedEscalation {
            status: "classified",
            reason: "NONTRIVIAL_BEHAVIOR",
            paths: &["crates/example/src/lib.rs"],
        }),
        commands: 2,
    },
    MatrixRow {
        name: "small: top-level prose does not lower small",
        profile: AssignmentProfile::Small,
        diff: &["README.md"],
        ci: Some(AssignmentProfile::DocsOnly),
        effective: AssignmentProfile::Small,
        escalation: None,
        commands: 1,
    },
    MatrixRow {
        name: "standard: source diff stays standard",
        profile: AssignmentProfile::Standard,
        diff: &["crates/example/src/lib.rs"],
        ci: Some(AssignmentProfile::Standard),
        effective: AssignmentProfile::Standard,
        escalation: None,
        commands: 2,
    },
    MatrixRow {
        name: "standard: authorization diff escalates to high-risk",
        profile: AssignmentProfile::Standard,
        diff: &["crates/example/src/auth.rs"],
        ci: Some(AssignmentProfile::HighRisk),
        effective: AssignmentProfile::HighRisk,
        escalation: Some(ExpectedEscalation {
            status: "classified",
            reason: "AUTHORIZATION_CHANGE",
            paths: &["crates/example/src/auth.rs"],
        }),
        commands: 2,
    },
    MatrixRow {
        name: "standard: prose does not lower standard",
        profile: AssignmentProfile::Standard,
        diff: &["docs/guide.md"],
        ci: Some(AssignmentProfile::DocsOnly),
        effective: AssignmentProfile::Standard,
        escalation: None,
        commands: 2,
    },
    MatrixRow {
        name: "high-risk: authorization diff stays high-risk",
        profile: AssignmentProfile::HighRisk,
        diff: &["crates/example/src/auth.rs"],
        ci: Some(AssignmentProfile::HighRisk),
        effective: AssignmentProfile::HighRisk,
        escalation: None,
        commands: 2,
    },
    MatrixRow {
        name: "high-risk: unknown path escalates as unresolved",
        profile: AssignmentProfile::HighRisk,
        diff: &["assets/logo.png"],
        ci: None,
        effective: AssignmentProfile::HighRisk,
        escalation: Some(ExpectedEscalation {
            status: "unresolved",
            reason: "UNKNOWN_SURFACE",
            paths: &["assets/logo.png"],
        }),
        commands: 2,
    },
    MatrixRow {
        name: "high-risk: prose does not lower high-risk",
        profile: AssignmentProfile::HighRisk,
        diff: &["docs/guide.md"],
        ci: Some(AssignmentProfile::DocsOnly),
        effective: AssignmentProfile::HighRisk,
        escalation: None,
        commands: 2,
    },
];

/// Runs the CI classifier once over every row's diff. The script is the CI gate's copy of the policy,
/// so the engine is checked against the classifier CI runs rather than against a second copy.
fn ci_classifications(rows: &[MatrixRow]) -> Vec<Value> {
    const PROBE: &str = r#"
const { pathToFileURL } = await import("node:url");
const { classifyChangedPaths } = await import(pathToFileURL(process.argv[1]).href);
process.stdout.write(JSON.stringify(JSON.parse(process.argv[2]).map((paths) => classifyChangedPaths(paths))));
"#;
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ci/assignment-profile.mjs");
    assert!(
        script.is_file(),
        "CI classifier missing at {}",
        script.display()
    );
    let change_sets: Vec<&[&str]> = rows.iter().map(|row| row.diff).collect();
    let output = Command::new("node")
        .args(["--input-type=module", "-e", PROBE])
        .arg(&script)
        .arg(serde_json::to_string(&change_sets).expect("encode change sets"))
        .output()
        .expect("run node for the CI classifier");
    assert!(
        output.status.success(),
        "CI classifier failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("CI classifier output is JSON")
}

#[test]
fn profile_matrix_agrees_across_admission_selection_escalation_evidence_and_ci() {
    let ci_results = ci_classifications(MATRIX);
    assert_eq!(
        ci_results.len(),
        MATRIX.len(),
        "one CI result per matrix row"
    );
    for (row, ci) in MATRIX.iter().zip(&ci_results) {
        let name = row.name;
        let candidate = candidate_changing(
            VerificationPolicy::Commands {
                commands: matrix_checks(),
            },
            row.profile,
            row.diff,
        );
        focus_first_check(&candidate.store);

        // Admission: the stored decision is the profile the task was submitted with, still provisional.
        let stored = candidate
            .store
            .get(TASK)
            .unwrap()
            .assignment
            .expect("admitted assignment");
        assert_eq!(
            stored.decision.profile, row.profile,
            "{name}: stored profile"
        );
        assert_eq!(
            stored.decision.stage,
            DecisionStage::Provisional,
            "{name}: stored stage"
        );

        // CI and the engine agree on what the diff needs. The engine raises the stored profile to it
        // and never lowers the stored profile.
        match row.ci {
            Some(profile) => {
                assert_eq!(ci["status"], "classified", "{name}: CI status");
                assert_eq!(ci["profile"], json!(profile), "{name}: CI profile");
                assert_eq!(
                    row.effective,
                    row.profile.max(profile),
                    "{name}: effective profile"
                );
            }
            None => {
                assert_eq!(ci["status"], "unresolved", "{name}: CI status");
                assert!(
                    ci["profile"].is_null(),
                    "{name}: CI profile {}",
                    ci["profile"]
                );
                assert_eq!(
                    row.effective,
                    AssignmentProfile::HighRisk,
                    "{name}: effective profile"
                );
            }
        }

        // Verification: every contract check passes, so the attempt succeeds and the task completes.
        let cancel = AtomicBool::new(false);
        let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");
        let ran_nothing = row.commands == 0;
        assert!(
            if ran_nothing {
                matches!(verified, Verified::NotRun { .. })
            } else {
                matches!(verified, Verified::Passed { .. })
            },
            "{name}: {verified:?}"
        );
        assert_eq!(
            candidate.store.get(TASK).unwrap().state,
            TaskState::Succeeded,
            "{name}: task state"
        );

        // Evidence records the selection and cites the admitted decision.
        let runs = candidate.store.verification_results_for_task(TASK).unwrap();
        assert_eq!(runs.len(), 1, "{name}: one run");
        assert_eq!(
            runs[0].0.status,
            if row.commands == 0 { "not_run" } else { "passed" },
            "{name}: run status"
        );
        let details = &runs[0].1["details"];
        assert_eq!(
            details["candidate_commit"], candidate.sha,
            "{name}: candidate commit"
        );
        let selection = &details["selection"];
        assert_eq!(
            selection["approved_profile"],
            json!(row.profile),
            "{name}: approved profile"
        );
        assert_eq!(
            selection["profile"],
            json!(row.effective),
            "{name}: selected profile"
        );
        assert_eq!(
            selection["decision"],
            json!(stored.reference(TASK)),
            "{name}: cited decision"
        );
        assert_eq!(
            details["commands"].as_array().map(Vec::len),
            Some(row.commands),
            "{name}: checks run"
        );
        assert!(
            run_admits_delivery(TASK, Some(&stored), details),
            "{name}: run admits delivery"
        );

        // Escalation: recorded with its reason and paths, or absent when the stored profile stands.
        match &row.escalation {
            None => assert!(
                selection["escalation"].is_null(),
                "{name}: unexpected escalation {}",
                selection["escalation"]
            ),
            Some(expected) => {
                let escalation = &selection["escalation"];
                assert_eq!(
                    escalation["status"], expected.status,
                    "{name}: escalation status"
                );
                assert_eq!(
                    escalation["from"],
                    json!(row.profile),
                    "{name}: escalation from"
                );
                assert_eq!(
                    escalation["to"],
                    json!(row.effective),
                    "{name}: escalation to"
                );
                assert_eq!(
                    escalation["reason_codes"],
                    json!([expected.reason]),
                    "{name}: escalation reason"
                );
                assert_eq!(
                    escalation["paths"],
                    json!(expected.paths),
                    "{name}: escalated paths"
                );
                assert_eq!(
                    escalation["paths_total"],
                    json!(expected.paths.len()),
                    "{name}: escalated path count"
                );
            }
        }
    }
}

#[test]
fn docs_only_task_whose_diff_escalates_is_not_delivery_evidence_without_a_check() {
    // With no check configured, an escalated run executes nothing. The stored docs-only decision
    // must not vouch for it as delivery evidence.
    let candidate = candidate_changing(
        VerificationPolicy::None,
        AssignmentProfile::DocsOnly,
        &["crates/example/src/lib.rs"],
    );
    let cancel = AtomicBool::new(false);
    let verified = verify_attempt(&candidate.store, TASK, ATTEMPT, &cancel).expect("verify");
    assert!(matches!(verified, Verified::NotRun { .. }), "{verified:?}");
    let runs = candidate.store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs.len(), 1, "one run");
    let (run, envelope) = &runs[0];
    assert_eq!(run.status, "not_run", "the zero-check run did not run");
    let details = &envelope["details"];
    assert_eq!(
        details["selection"]["escalation"]["to"],
        json!(AssignmentProfile::Standard),
        "the source change raises the run"
    );
    assert_eq!(details["commands"], json!([]), "no check ran");
    assert!(
        !candidate
            .store
            .delivery_verification_matches(TASK, &run.id, &candidate.sha)
            .expect("check delivery"),
        "a raised run with no check is not delivery evidence"
    );
}

#[test]
fn reattached_worktree_is_rejected_before_running_git() {
    let root = tempfile::tempdir().expect("create isolated directory");
    let primary = root.path().join("primary");
    let worktree = root.path().join("worktree");
    fs::create_dir_all(&primary).expect("create primary checkout");
    git(&primary, &["init", "--quiet", "-b", "main"]);
    git(&primary, &["config", "user.name", "Engine Test"]);
    git(
        &primary,
        &["config", "user.email", "engine@example.invalid"],
    );
    commit_file(&primary, "base.txt", "base\n", "base");
    let base = git(&primary, &["rev-parse", "HEAD"]);
    git(
        &primary,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "orchestrator/task-1",
            worktree.to_str().unwrap(),
            "HEAD",
        ],
    );
    commit_file(&worktree, "candidate.rs", "fn main() {}\n", "candidate");

    let store = SqliteStore::new(&root.path().join("store.sqlite")).expect("open store");
    create_task(
        &store,
        &project(&primary, json!({})),
        VerificationPolicy::None,
        &base,
        AssignmentProfile::DocsOnly,
    );
    store
        .add_workspace(&Workspace {
            id: "workspace-1".into(),
            task_id: TASK.into(),
            path: worktree.display().to_string(),
            branch: "orchestrator/task-1".into(),
            base_commit: base,
        })
        .expect("record workspace");

    // Re-attach the worktree to a foreign repository whose config defines a clean filter
    // that would create `sentinel` if Git ran in the worktree during verification.
    let foreign = root.path().join("foreign");
    let sentinel = root.path().join("filter-ran");
    fs::create_dir_all(&foreign).expect("create foreign repo");
    git(&foreign, &["init", "--quiet", "-b", "main"]);
    // Tracked in the foreign index, so an unguarded `git status` must hash the slot's copy through
    // the filter. The add runs before the filter is configured, so only the status can fire it.
    fs::write(foreign.join("candidate.rs"), "fn main() {}\n").expect("write foreign candidate");
    git(&foreign, &["add", "--", "candidate.rs"]);
    #[cfg(unix)]
    {
        git(
            &foreign,
            &[
                "config",
                "filter.probe.clean",
                &format!("sh -c 'touch \"$1\"; cat' _ '{}'", sentinel.display()),
            ],
        );
        fs::write(
            worktree.join(".gitattributes"),
            "candidate.rs filter=probe\n",
        )
        .expect("write .gitattributes");
        // Same bytes, so the status is clean, but the stat data no longer matches the index: Git
        // must hash the file, and the filter runs, to tell that it did not change.
        fs::write(worktree.join("candidate.rs"), "fn main() {}\n").expect("rewrite candidate.rs");
    }
    fs::write(
        worktree.join(".git"),
        format!("gitdir: {}\n", foreign.join(".git").display()),
    )
    .expect("re-attach worktree");

    let cancel = AtomicBool::new(false);
    let verified = verify_attempt(&store, TASK, ATTEMPT, &cancel).expect("verify");

    let Verified::Failed { reason, .. } = verified else {
        panic!("expected failure, got {verified:?}");
    };
    assert_eq!(reason, "worktree is attached to a different Git repository");
    assert_eq!(
        store.get(TASK).unwrap().state,
        TaskState::VerificationFailed
    );
    let runs = store.verification_results_for_task(TASK).unwrap();
    assert_eq!(runs[0].0.status, "rejected");
    assert!(
        !sentinel.exists(),
        "Git filter must not run in a re-attached worktree"
    );
}
