//! The local pull request worker (`local_pr_create.rs`): on by default, it pushes the
//! workspace branch to a real bare origin and opens and records one pull request. The host is a `FakeGitHub`,
//! and every pass takes its clock as a parameter, so no test sleeps.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::landing::PrState;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::{Project, VerificationRun, Workspace};
use orchestrator_core::task::{Attempt, AttemptState, TaskEvent};
use orchestrator_git::commit_trailers::CandidateTrailers;
use orchestrator_git::github::{GitHub, GitHubError, PullRequestView, RepoRef};
use orchestrator_git::github_fake::{Call, FakeGitHub, Method};
use orchestrator_store::{ProjectDefaultsRow, SettingsPatch, Store};
use serde_json::json;

use crate::executor::stamp_candidate;

use super::landing::BACKOFF_CAP_MS;
use super::local_pr_create::{local_body, MAX_BODY_CHARS, PERMANENT_RETRY_MS};
use super::pr_create_tests::{commit, git};
use super::DaemonApi;

const NOW: u64 = 1_800_000_000_000;
const TASK: &str = "task-local-pr";
const BRANCH: &str = "moa/local-export";
const BASE: &str = "main";
const REQUESTER: &str = "requester-login";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000001";

/// A project with a bare origin, and a succeeded local task whose worktree is one commit past `BASE`.
struct Local {
    _data: tempfile::TempDir,
    _root: tempfile::TempDir,
    project: PathBuf,
    workspace: PathBuf,
    origin: PathBuf,
    base_commit: String,
    head: String,
    github: Arc<FakeGitHub>,
    repo: RepoRef,
    api: DaemonApi,
}

fn local() -> Local {
    local_at(true)
}

/// `local`, with its candidate stamped with the task's trailers the way the executor stamps it, or left
/// as the test made it.
fn local_at(stamped: bool) -> Local {
    let data = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q", "-b", BASE]);
    let base_commit = commit(&project, "base.txt", "base");
    let origin = root.path().join("origin.git");
    git(
        root.path(),
        &["init", "-q", "--bare", "-b", BASE, origin.to_str().unwrap()],
    );
    git(
        &project,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&project, &["push", "-q", "origin", BASE]);
    let workspace = data.path().join("workspace");
    git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            BRANCH,
            workspace.to_str().unwrap(),
            &base_commit,
        ],
    );
    let head = commit(&workspace, "export.txt", "export");
    let github = Arc::new(FakeGitHub::new());
    let repo = RepoRef::parse("acme", "widgets").unwrap();
    github.set_repo(repo.clone());
    let api = DaemonApi::with_github(data.path(), github.clone() as Arc<dyn GitHub>).unwrap();
    // The stamp is recorded in the store the daemon reads, as the executor records it (DPES-741).
    let head = if stamped {
        stamp(&api, &workspace, &base_commit)
    } else {
        head
    };
    github.set_branch_head(&repo, BRANCH, &head);
    let project_id = project.to_str().unwrap().to_owned();
    api.store
        .register_project(&Project {
            id: project_id.clone(),
            root_path: project_id.clone(),
            settings: json!({}),
        })
        .unwrap();
    set_mode(&api, &project_id, "direct-pr");
    succeeded_local_task(&api, &project_id, &workspace, &base_commit, &head);
    Local {
        _data: data,
        _root: root,
        project,
        workspace,
        origin,
        base_commit,
        head,
        github,
        repo,
        api,
    }
}

fn set_mode(api: &DaemonApi, project: &str, mode: &str) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: project.to_owned(),
            mode: mode.to_owned(),
            base_branch: Some(BASE.to_owned()),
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

/// A succeeded local task that delivers by pull request, with its worktree recorded on `BRANCH`. The verifier
/// passed `head`, the commit the task left.
fn succeeded_local_task(
    api: &DaemonApi,
    project: &str,
    workspace: &Path,
    base_commit: &str,
    head: &str,
) {
    let contract = TaskContract {
        cloud_overflow: None,
        id: TASK.to_owned(),
        project_id: project.to_owned(),
        parent_id: None,
        objective: "Add the export.".to_owned(),
        kind: TaskKind::Implement,
        agent: "codex".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::ApprovalRequired,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: PermissionLevel::Restricted,
        work_item: None,
        execution_target: Some(ExecutionTarget::Local),
        title: Some("Add the export".to_owned()),
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition(TASK, TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            TASK,
            &Attempt {
                id: "attempt-1".into(),
                task_id: TASK.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .transition(TASK, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state(TASK, "attempt-1", AttemptState::Running)
        .unwrap();
    api.store
        .update_attempt_state(TASK, "attempt-1", AttemptState::CandidateReady)
        .unwrap();
    api.store
        .transition(TASK, TaskEvent::CandidateReady)
        .unwrap();
    api.store
        .transition(TASK, TaskEvent::VerificationOutcome { passed: true })
        .unwrap();
    // Each attempt adds its workspace as it starts. Attempt 9 failed and attempt 10 succeeded, the one inserted
    // last. Identifiers sort 9 after 10, so only insertion order names the newest.
    api.store
        .add_workspace(&Workspace {
            id: format!("{TASK}-workspace-9"),
            task_id: TASK.to_owned(),
            path: workspace.with_file_name("attempt-9").display().to_string(),
            branch: "moa/attempt-9".to_owned(),
            base_commit: base_commit.to_owned(),
        })
        .unwrap();
    api.store
        .add_workspace(&Workspace {
            id: format!("{TASK}-workspace-10"),
            task_id: TASK.to_owned(),
            path: workspace.display().to_string(),
            branch: BRANCH.to_owned(),
            base_commit: base_commit.to_owned(),
        })
        .unwrap();
    // The verifier's pass on the candidate. Delivery admits a run that executed commands.
    api.store
        .record_verification_result(
            &VerificationRun {
                id: format!("{TASK}-verification"),
                task_id: TASK.to_owned(),
                commit: head.to_owned(),
                status: "passed".to_owned(),
                log_path: None,
            },
            1,
            2,
            &json!({"commands": [{"argv": ["true"], "status": "passed"}]}),
        )
        .unwrap();
}

/// Stamps the candidate's commits with the task's trailers and records them in the daemon's store, as the executor
/// does before delivery (DPES-741).
fn stamp(api: &DaemonApi, workspace: &Path, base: &str) -> String {
    let trailers = CandidateTrailers {
        task_id: TASK,
        requester: REQUESTER,
        correlation_id: CORRELATION,
    };
    stamp_candidate(&api.store, workspace, base, BRANCH, &trailers).unwrap()
}

fn switch_on(api: &DaemonApi) {
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            auto_create_pull_requests: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
}

/// The commit `BRANCH` holds on the origin, or `None` when the origin has no such branch.
fn origin_head(origin: &Path) -> Option<String> {
    let branch = format!("refs/heads/{BRANCH}");
    let output = Command::new("git")
        .arg("--git-dir")
        .arg(origin)
        .args(["rev-parse", "--verify", "--quiet", &branch])
        .output()
        .unwrap();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The refusal the worker last met for the task, or `None` when it has none to report.
fn refusal(api: &DaemonApi) -> Option<&'static str> {
    api.local_pr
        .lock()
        .unwrap()
        .get(TASK)
        .and_then(|attempt| attempt.reason)
}

#[test]
fn nothing_is_pushed_or_opened_while_the_switch_is_off() {
    let local = local();
    local
        .api
        .store
        .update_orchestrator_settings(&SettingsPatch {
            auto_create_pull_requests: Some(false),
            ..SettingsPatch::default()
        })
        .unwrap();

    local.api.local_pr_create_pending(NOW);

    assert!(local.github.calls().is_empty());
    assert_eq!(origin_head(&local.origin), None);
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn a_candidate_whose_commits_name_no_task_is_refused_before_any_push() {
    let local = local_at(false);
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("unstamped_candidate"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

/// Whether the host was asked to open a pull request.
fn a_pull_request_was_asked_for(github: &FakeGitHub) -> bool {
    github
        .calls()
        .iter()
        .any(|call| matches!(call, Call::CreatePullRequest { .. }))
}

#[test]
fn a_worktree_on_another_branch_is_refused_before_any_push() {
    let local = local();
    switch_on(&local.api);
    git(&local.workspace, &["checkout", "-q", "-b", "elsewhere"]);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("unexpected_branch"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn a_worktree_back_at_its_base_is_refused_as_having_no_changes() {
    let local = local();
    switch_on(&local.api);
    git(
        &local.workspace,
        &["reset", "-q", "--hard", &local.base_commit],
    );

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("no_changes"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn a_candidate_the_target_already_holds_is_refused_as_adding_no_commit() {
    let local = local();
    switch_on(&local.api);
    // The target fast-forwards to the candidate, so the pull request would add nothing the candidate holds.
    let refspec = format!("{}:refs/heads/{BASE}", local.head);
    git(&local.workspace, &["push", "-q", "origin", &refspec]);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("no_task_commits"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn a_shallow_history_is_refused_before_any_push() {
    let local = local();
    switch_on(&local.api);
    // The shared shallow file marks the base as a boundary, which hides the history beneath it.
    fs::write(
        local.project.join(".git").join("shallow"),
        format!("{}\n", local.base_commit),
    )
    .unwrap();

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("truncated_history"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn an_unreachable_remote_is_refused_before_any_push_and_no_pull_request_is_opened() {
    let local = local();
    switch_on(&local.api);
    fs::remove_dir_all(&local.origin).unwrap();

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("remote_unreachable"));
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}

#[test]
fn the_local_pull_request_body_names_its_requester_and_correlation_id() {
    let body = local_body(TASK, "Add the export.", REQUESTER, CORRELATION);
    assert!(body.starts_with(&format!("Opened by MCAO for task {TASK}.")));
    assert!(body.ends_with("\n\nAdd the export."));
    assert!(body.contains(&format!("Requester: `{REQUESTER}`")));
    assert!(body.contains(&format!("Correlation-Id: `{CORRELATION}`")));
    assert!(body.contains("no per-task approval record"));
}

#[test]
fn an_objective_keeps_its_markdown_and_an_unclosed_comment_cannot_hide_the_footer() {
    let objective =
        "Return `Vec<String>` from `a && b`, then close the comment <!-- that is left open";
    let body = local_body(TASK, objective, REQUESTER, CORRELATION);
    assert!(body.ends_with(&format!("\n\n{objective}")));
    let footer = body
        .find(&format!("Correlation-Id: `{CORRELATION}`"))
        .unwrap();
    assert!(footer < body.find("<!--").unwrap());
}

#[test]
fn with_the_switch_on_the_branch_is_pushed_and_its_pull_request_is_opened_and_recorded() {
    let local = local();

    local.api.local_pr_create_pending(NOW);

    assert_eq!(
        origin_head(&local.origin).as_deref(),
        Some(local.head.as_str())
    );
    let created = local.github.created_pull_requests();
    assert_eq!(created.len(), 1);
    assert_eq!(
        (
            created[0].base.as_str(),
            created[0].head.as_str(),
            created[0].title.as_str()
        ),
        (BASE, BRANCH, "Add the export")
    );
    assert!(created[0].body.contains(TASK));
    let row = local
        .api
        .store
        .pull_request(TASK)
        .unwrap()
        .expect("the pull request is recorded");
    assert_eq!(row.number, created[0].number);
    assert_eq!(row.branch, BRANCH);
    assert_eq!(row.head_sha, local.head);
    assert_eq!(row.state, PrState::Open);
    assert_eq!(refusal(&local.api), None);

    // A recorded task is never offered again, so the next pass opens nothing.
    local.api.local_pr_create_pending(NOW + 1);
    assert_eq!(local.github.created_pull_requests().len(), 1);
}

#[test]
fn a_pull_request_already_open_for_the_branch_is_recorded_and_not_opened_again() {
    let local = local();
    local.github.set_pull_request(
        &local.repo,
        PullRequestView {
            number: 9,
            url: "https://github.com/acme/widgets/pull/9".to_owned(),
            state: PrState::Open,
            head_branch: BRANCH.to_owned(),
            base_branch: BASE.to_owned(),
            head_sha: local.head.clone(),
            mergeable: Some(true),
            title: "Add the export".to_owned(),
            checks: Vec::new(),
            merge_sha: None,
            merged_at: None,
            closed_at: None,
            draft: false,
            same_repository: true,
        },
    );
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert!(local.github.created_pull_requests().is_empty());
    assert_eq!(
        local.api.store.pull_request(TASK).unwrap().unwrap().number,
        9
    );
}

/// The branch a worker names its own pull request's head with, when it is not the workspace's.
const WORKER_BRANCH: &str = "feat/DPES-1108_worker-owned";

/// A pull request on this commit from `branch`, numbered `number`.
fn pull_request_at_head(local: &Local, number: u64, branch: &str) -> PullRequestView {
    PullRequestView {
        number,
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        state: PrState::Open,
        head_branch: branch.to_owned(),
        base_branch: BASE.to_owned(),
        head_sha: local.head.clone(),
        mergeable: Some(true),
        title: "Add the export".to_owned(),
        checks: Vec::new(),
        merge_sha: None,
        merged_at: None,
        closed_at: None,
        draft: false,
        same_repository: true,
    }
}

#[test]
fn a_pull_request_a_worker_opened_for_this_commit_is_adopted_under_its_own_branch() {
    let local = local();
    local
        .github
        .set_pull_request(&local.repo, pull_request_at_head(&local, 12, WORKER_BRANCH));
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert!(local.github.created_pull_requests().is_empty());
    let stored = local.api.store.pull_request(TASK).unwrap().unwrap();
    assert_eq!(stored.number, 12);
    assert_eq!(stored.branch, WORKER_BRANCH);
}

#[test]
fn a_pull_request_for_this_commit_from_a_fork_is_not_adopted_and_one_opens() {
    let local = local();
    local
        .github
        .set_pull_request(&local.repo, pull_request_at_head(&local, 12, WORKER_BRANCH));
    local.github.set_cross_repository(&local.repo, 12, true);
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    let created = local.github.created_pull_requests();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].head, BRANCH);
}

#[test]
fn a_remote_branch_at_another_commit_is_refused_and_no_pull_request_is_opened_for_it() {
    let local = local();
    // The origin's branch already holds the base commit, not the task's commit.
    let refspec = format!("{}:refs/heads/{BRANCH}", local.base_commit);
    git(&local.project, &["push", "-q", "origin", &refspec]);
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert!(local.github.created_pull_requests().is_empty());
    assert_eq!(
        origin_head(&local.origin).as_deref(),
        Some(local.base_commit.as_str())
    );
    assert_eq!(refusal(&local.api), Some("branch_exists"));
}

#[test]
fn a_permanent_refusal_is_parked_and_not_retried_on_every_pass() {
    let local = local();
    switch_on(&local.api);
    // Uncommitted work in the worktree: the branch cannot be pushed as it stands.
    fs::write(local.workspace.join("export.txt"), "uncommitted").unwrap();

    local.api.local_pr_create_pending(NOW);
    let first = local.github.calls().len();
    assert_eq!(refusal(&local.api), Some("dirty_worktree"));

    // Inside the long wait, nothing is read or sent again.
    local.api.local_pr_create_pending(NOW + 1_000);
    assert_eq!(local.github.calls().len(), first);

    // After it, the task is tried once more, and the worktree is still dirty.
    local.api.local_pr_create_pending(NOW + PERMANENT_RETRY_MS);
    assert_eq!(local.github.calls().len(), first + 1);
    assert_eq!(refusal(&local.api), Some("dirty_worktree"));

    // Once the uncommitted change is gone, the next try opens the pull request.
    git(&local.workspace, &["checkout", "--", "export.txt"]);
    local
        .api
        .local_pr_create_pending(NOW + 2 * PERMANENT_RETRY_MS);
    assert_eq!(local.github.created_pull_requests().len(), 1);
    assert_eq!(refusal(&local.api), None);
}

#[test]
fn a_refusal_the_host_may_clear_backs_off_and_is_tried_again() {
    let local = local();
    switch_on(&local.api);
    local
        .github
        .fail_next(Method::RepoOf, GitHubError::NotAvailable);

    local.api.local_pr_create_pending(NOW);
    assert_eq!(refusal(&local.api), Some("host_unavailable"));
    let failed = local.github.calls().len();

    // The first wait is thirty seconds: inside it, nothing is sent.
    local.api.local_pr_create_pending(NOW + 29_000);
    assert_eq!(local.github.calls().len(), failed);
    assert!(local.github.created_pull_requests().is_empty());

    local.api.local_pr_create_pending(NOW + 30_000);
    assert_eq!(local.github.created_pull_requests().len(), 1);
    assert_eq!(refusal(&local.api), None);
}

#[test]
fn a_project_that_is_local_only_is_never_offered_a_pull_request() {
    let local = local();
    switch_on(&local.api);
    set_mode(&local.api, local.project.to_str().unwrap(), "local-only");

    local.api.local_pr_create_pending(NOW);

    assert!(local.github.calls().is_empty());
    assert_eq!(origin_head(&local.origin), None);
    // Parked for the long window, so the next pass does not read it again.
    assert_eq!(
        local
            .api
            .local_pr
            .lock()
            .unwrap()
            .get(TASK)
            .map(|attempt| attempt.retry_at_ms),
        Some(NOW + PERMANENT_RETRY_MS)
    );
}

#[test]
fn the_pull_request_may_target_motif_mcao_itself() {
    let local = local();
    let mcao = RepoRef::parse("mc-innersource", "motif-mcao").unwrap();
    local.github.set_repo(mcao.clone());
    local.github.set_branch_head(&mcao, BRANCH, &local.head);
    switch_on(&local.api);
    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), None);
    assert!(origin_head(&local.origin).is_some());
    assert_eq!(local.github.created_pull_requests().len(), 1);
}

#[test]
fn the_branch_published_is_the_newest_attempts_workspace_not_an_earlier_one() {
    let local = local();
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(
        origin_head(&local.origin).as_deref(),
        Some(local.head.as_str())
    );
    let earlier = Command::new("git")
        .current_dir(&local.origin)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            "refs/heads/moa/attempt-9",
        ])
        .output()
        .unwrap();
    assert!(
        !earlier.status.success(),
        "the earlier attempt was published"
    );
}

#[test]
fn a_candidate_whose_head_was_not_verified_is_never_published() {
    let local = local();
    switch_on(&local.api);
    // A commit made after the verifier passed the candidate is not what it checked.
    commit(&local.workspace, "later.txt", "later");

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("no_verification"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(local.github.created_pull_requests().is_empty());
}

#[test]
fn a_pull_request_for_another_head_is_not_recorded_as_this_candidate() {
    let local = local();
    local.github.set_pull_request(
        &local.repo,
        PullRequestView {
            number: 9,
            url: "https://github.com/acme/widgets/pull/9".to_owned(),
            state: PrState::Open,
            head_branch: BRANCH.to_owned(),
            base_branch: BASE.to_owned(),
            head_sha: "0".repeat(40),
            mergeable: Some(true),
            title: "Add the export".to_owned(),
            checks: Vec::new(),
            merge_sha: None,
            merged_at: None,
            closed_at: None,
            draft: false,
            same_repository: true,
        },
    );
    switch_on(&local.api);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("pull_request_mismatch"));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
    assert!(local.github.created_pull_requests().is_empty());
}

#[test]
fn a_rate_limit_pauses_the_local_worker_and_every_other_github_caller() {
    let local = local();
    switch_on(&local.api);
    local
        .github
        .fail_next(Method::RepoOf, GitHubError::RateLimited);

    local.api.local_pr_create_pending(NOW);
    assert_eq!(refusal(&local.api), Some("rate_limited"));
    let first = local.github.calls().len();

    // Inside the pause nothing is sent, by this worker or by the landing poller.
    local.api.local_pr_create_pending(NOW + 60_000);
    assert_eq!(local.github.calls().len(), first);

    // After it, the task is tried again.
    local.api.local_pr_create_pending(NOW + BACKOFF_CAP_MS);
    assert_eq!(local.github.created_pull_requests().len(), 1);
}

#[test]
fn a_credential_cut_by_the_body_bound_is_not_published() {
    // The bound falls after the password and before the `@` that makes the URL a credential: a body cut there
    // keeps the password and passes the URL screen, so the whole objective is screened first.
    let cred = "test-pass";
    let url = format!("https://user:{cred}@github.com/acme/widgets");
    let filler: String = "lorem ipsum "
        .chars()
        .cycle()
        .take(MAX_BODY_CHARS - "https://user:".len() - cred.len())
        .collect();
    assert_eq!(
        local_body(TASK, &format!("{filler}{url}"), REQUESTER, CORRELATION),
        local_body(TASK, "", REQUESTER, CORRELATION)
    );
}

#[test]
fn local_pr_create_holds_while_required_audit_sink_is_unavailable_and_recovers() {
    let local = local();
    switch_on(&local.api);
    let config = json!({
        "enabled": true,
        "required": true,
        "endpoint": "https://ingest.example.com/v1/ingest/audit-batches",
        "signing_principal_id": "firstmate-test",
        "signing_key_id": "ed25519-test-1",
        "key_path": local._data.path().join("siem-signing.key").to_str().unwrap(),
        "home": {
            "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
            "timezone": "UTC",
            "user_id": "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
            "identity_source": "github_login",
            "role": "orchestrator",
        },
    });
    fs::write(
        local._data.path().join("siem-export.json"),
        config.to_string(),
    )
    .unwrap();

    local.api.local_pr_create_pending(NOW);
    assert_eq!(refusal(&local.api), Some("audit_sink_unavailable"));
    assert!(local.github.calls().is_empty());
    assert!(local.github.created_pull_requests().is_empty());

    // Treated as transient (30s base backoff, not PERMANENT_RETRY_MS): still waiting at +10s,
    // recovers once required is cleared after the 30s backoff elapses.
    let mut released = config;
    released["required"] = json!(false);
    fs::write(
        local._data.path().join("siem-export.json"),
        released.to_string(),
    )
    .unwrap();

    local.api.local_pr_create_pending(NOW + 10_000);
    assert!(local.github.created_pull_requests().is_empty());

    local.api.local_pr_create_pending(NOW + 30_000);
    assert_eq!(local.github.created_pull_requests().len(), 1);
}

#[test]
fn a_target_the_remote_does_not_advertise_is_refused_as_missing_before_any_push() {
    let local = local();
    switch_on(&local.api);
    // The origin loses its base branch, so there is no target to open the pull request against.
    let branch = format!("refs/heads/{BASE}");
    git(&local.origin, &["--git-dir=.", "update-ref", "-d", &branch]);

    local.api.local_pr_create_pending(NOW);

    assert_eq!(refusal(&local.api), Some("target_missing"));
    assert_eq!(origin_head(&local.origin), None);
    assert!(!a_pull_request_was_asked_for(&local.github));
    assert!(local.api.store.pull_request(TASK).unwrap().is_none());
}
