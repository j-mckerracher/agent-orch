//! Acceptance tests of the approval-gated pull request for a cloud candidate (DPES-880 S3). A local
//! bare remote takes the push, a fake host takes the create and the read back, and the real store
//! holds the receipt.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use orchestrator_core::approval::{ApprovalAction, ApprovalActionKind, ParameterDigest};
use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
use orchestrator_core::authorization;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, ExecutionTarget, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::TaskEvent;
use orchestrator_core::work_item::{Criterion, SourceKind, WorkItem, WorkSource};
use orchestrator_git::github::{GitHub, GitHubError, RepoRef};
use orchestrator_git::github_fake::{CreatedPullRequest, FakeGitHub, Method};
use orchestrator_store::{
    HandoffReceipt, HandoffState, ProjectDefaultsRow, SettingsPatch, SqliteStore, Store,
};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::DaemonApi;

const TASK: &str = "task-pr";
const RUN: &str = "run_0123456789abcdef0123456789abcdef";
const BRANCH: &str = "moa/cloud-candidate";
const JIRA: &str = "DPES-880";
const CHECK_APPROVAL: &str = "candidate-check-1";

fn git(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
        .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(dir: &Path, file: &str, contents: &str) -> String {
    fs::write(dir.join(file), contents).unwrap();
    git(dir, &["add", file]);
    git(dir, &["commit", "-q", "-m", file]);
    git(dir, &["rev-parse", "HEAD"])
}

struct Pr {
    _data: tempfile::TempDir,
    _root: tempfile::TempDir,
    project: PathBuf,
    workspace: PathBuf,
    origin: PathBuf,
    base: String,
    candidate: String,
    github: Arc<FakeGitHub>,
    api: DaemonApi,
    actor: orchestrator_core::approval::Actor,
    allowlist: orchestrator_core::approval::ApproverAllowlist,
}

/// A project whose main branch is `base` on the remote, and a granted cloud candidate of `candidate`
/// checked out in a worktree on `BRANCH`.
fn ready() -> Pr {
    let data = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    fs::create_dir_all(&project).unwrap();
    git(&project, &["init", "-q", "-b", "main"]);
    let base = commit(&project, "base.txt", "base");
    let origin = data.path().join("origin.git");
    git(
        data.path(),
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            origin.to_str().unwrap(),
        ],
    );
    git(
        &project,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&project, &["push", "-q", "origin", "main"]);
    git(&project, &["checkout", "-q", "-b", "candidate-source"]);
    let candidate = commit(&project, "feature.txt", "feature");
    git(&project, &["checkout", "-q", "main"]);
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
            &candidate,
        ],
    );

    let github = Arc::new(FakeGitHub::new());
    let repo = RepoRef::parse("acme", "widgets").unwrap();
    github.set_repo(repo.clone());
    github.set_branch_head(&repo, BRANCH, &candidate);
    let api = DaemonApi::with_github(data.path(), github.clone() as Arc<dyn GitHub>).unwrap();
    let project_id = project.to_str().unwrap().to_owned();
    api.store
        .register_project(&Project {
            id: project_id.clone(),
            root_path: project_id.clone(),
            settings: json!({}),
        })
        .unwrap();
    api.store
        .update_orchestrator_settings(&SettingsPatch {
            chat_pr_delivery: Some(true),
            ..Default::default()
        })
        .unwrap();
    set_mode(&api, &project_id, "direct-pr");
    cloud_task(&api, &project_id, &base, &candidate, &workspace);
    let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
    let pr = Pr {
        _data: data,
        _root: root,
        project,
        workspace,
        origin,
        base,
        candidate,
        github,
        api,
        actor,
        allowlist,
    };
    grant_candidate_check(&pr);
    pr
}

/// Sets the project's mode. Cloud execution is on for every pull request mode, as the store requires.
fn set_mode(api: &DaemonApi, project: &str, mode: &str) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: project.to_owned(),
            mode: mode.to_owned(),
            base_branch: Some("main".to_owned()),
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: mode != "local-only",
        })
        .unwrap();
}

/// A succeeded cloud task of a Jira item, whose first run's candidate is `candidate`, checked in a
/// workspace on `BRANCH` pinned to `base`.
fn cloud_task(api: &DaemonApi, project: &str, base: &str, candidate: &str, workspace: &Path) {
    let contract = TaskContract {
        id: TASK.to_owned(),
        project_id: project.to_owned(),
        parent_id: None,
        objective: "Add the export.".to_owned(),
        kind: TaskKind::Implement,
        agent: "pi".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: PermissionLevel::Restricted,
        work_item: Some(WorkItem {
            source: WorkSource {
                kind: SourceKind::Jira,
                reference: Some(JIRA.to_owned()),
            },
            title: "Add the export".to_owned(),
            ask: "Add the export.".to_owned(),
            acceptance_criteria: vec![Criterion {
                text: "The export is written.".to_owned(),
                drafted: false,
                confirmed: true,
            }],
        }),
        execution_target: Some(ExecutionTarget::Cloud),
        title: None,
    };
    let mut assignment =
        TaskAssignment::provisional_in_place(AssignmentProfile::Standard, &contract).unwrap();
    assignment.base_commit = Some(base.to_owned());
    api.store.create(&contract, &assignment).unwrap();
    api.store.transition(TASK, TaskEvent::Admit).unwrap();
    api.store
        .ensure_cloud_request(TASK, "uuid-task-pr")
        .unwrap();
    api.store.start_cloud_run(TASK, RUN).unwrap();
    api.store
        .record_cloud_candidate(TASK, RUN, candidate)
        .unwrap();
    api.store
        .transition(TASK, TaskEvent::VerificationOutcome { passed: true })
        .unwrap();
    api.store
        .add_workspace(&Workspace {
            id: format!("{TASK}-cloud-workspace-1"),
            task_id: TASK.to_owned(),
            path: workspace.display().to_string(),
            branch: BRANCH.to_owned(),
            base_commit: base.to_owned(),
        })
        .unwrap();
    api.store
        .record_verification_result(
            &orchestrator_core::records::VerificationRun {
                id: format!("{TASK}-verification-1"),
                task_id: TASK.to_owned(),
                commit: candidate.to_owned(),
                status: "passed".to_owned(),
                log_path: None,
            },
            1,
            2,
            &json!({"commands": [{"program": "cargo", "status": "Passed", "exit_code": 0, "duration_ms": 5}]}),
        )
        .unwrap();
}

/// The user's grant of the candidate check, as `approvals.resolve` records it.
fn grant_candidate_check(pr: &Pr) {
    let check = authorization::candidate_check(
        TASK,
        RUN,
        &format!("{TASK}-cloud-a1"),
        &pr.base,
        "cloud-review/run-1-a1",
        &pr.candidate,
    );
    let encoded = serde_json::to_vec(&check).unwrap();
    let approval = ApprovalAction::new(
        ApprovalActionKind::CandidateCheck,
        ParameterDigest::from_sha256(Sha256::digest(&encoded).into()),
        &check.candidate_commit,
        &check.task_id,
    )
    .unwrap();
    pr.api
        .store
        .request_approval_with_parameters(
            CHECK_APPROVAL,
            &approval,
            &pr.actor,
            &pr.allowlist,
            &serde_json::to_value(&check).unwrap(),
        )
        .unwrap();
    pr.api
        .store
        .approve_approval(CHECK_APPROVAL, &pr.actor, &pr.allowlist)
        .unwrap();
}

impl Pr {
    fn store(&self) -> &SqliteStore {
        &self.api.store
    }

    /// The pull request approval the landing pass requested, if any.
    fn requested_pull_request(&self) -> Option<String> {
        self.store()
            .approval_records_for_task(TASK)
            .unwrap()
            .into_iter()
            .find(|record| {
                record.action.kind()
                    == ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate)
            })
            .map(|record| record.id)
    }

    /// The landing pass requests the pull request approval; the user grants it.
    fn request_and_grant(&self) -> String {
        self.api.pr_create_pending();
        let id = self
            .requested_pull_request()
            .expect("the landing pass requested the pull request approval");
        self.store()
            .approve_approval(&id, &self.actor, &self.allowlist)
            .unwrap();
        id
    }

    fn receipt(&self) -> Option<HandoffReceipt> {
        self.store().handoff_receipt(TASK, RUN, 1).unwrap()
    }

    fn created(&self) -> Vec<CreatedPullRequest> {
        self.github.created_pull_requests()
    }

    /// The commit `branch` names on the remote, if the remote has it.
    fn remote_head(&self, branch: &str) -> Option<String> {
        let listing = git(
            &self.project,
            &[
                "ls-remote",
                self.origin.to_str().unwrap(),
                &format!("refs/heads/{branch}"),
            ],
        );
        listing.split_whitespace().next().map(str::to_owned)
    }
}

#[test]
fn the_landing_pass_requests_one_pull_request_approval_for_a_granted_candidate() {
    let pr = ready();
    pr.api.pr_create_pending();
    pr.api.pr_create_pending();

    let requested = pr
        .store()
        .approval_records_for_task(TASK)
        .unwrap()
        .into_iter()
        .filter(|record| {
            record.action.kind()
                == ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate)
        })
        .count();
    assert_eq!(requested, 1);
}

#[test]
fn a_granted_pull_request_pushes_create_only_opens_it_and_records_its_facts() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    let created = pr.created();
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].head, BRANCH);
    assert_eq!(created[0].base, "main");
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    let facts = receipt.pull_request.unwrap();
    assert_eq!(facts.number, 1);
    assert_eq!(facts.url, "https://github.com/acme/widgets/pull/1");
    assert_eq!(facts.repository, "acme/widgets");
    assert_eq!(facts.base_branch, "main");
    assert_eq!(facts.pushed_sha, pr.candidate);
}

#[test]
fn the_pull_request_body_names_the_jira_key_and_candidate_and_no_secret_or_signed_url() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    let created = pr.created();
    let body = &created[0].body;
    assert!(body.contains(JIRA), "{body}");
    assert!(body.contains(&pr.candidate), "{body}");
    for shaped in [
        "Signature=",
        "X-Amz-",
        "X-Goog-",
        "password",
        "ghp_",
        "token=",
    ] {
        assert!(!body.contains(shaped), "body holds {shaped:?}: {body}");
    }
}

#[test]
fn a_second_run_over_the_same_grant_opens_no_second_pull_request() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    assert_eq!(pr.created().len(), 1);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_candidate_whose_head_moved_after_the_grant_is_refused_and_nothing_is_pushed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    git(
        &pr.workspace,
        &[
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "moved after the grant",
        ],
    );

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("sha_mismatch")
    );
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("sha_mismatch"));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

#[test]
fn a_remote_branch_at_another_commit_refuses_the_push_and_opens_nothing() {
    let pr = ready();
    let approval = pr.request_and_grant();
    git(
        &pr.project,
        &[
            "push",
            "-q",
            pr.origin.to_str().unwrap(),
            &format!("{}:refs/heads/{BRANCH}", pr.base),
        ],
    );

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("branch_exists")
    );
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("branch_exists"));
    assert_eq!(pr.remote_head(BRANCH), Some(pr.base.clone()));
    assert!(pr.created().is_empty());
}

#[test]
fn a_local_only_project_requests_no_pull_request_approval() {
    let pr = ready();
    set_mode(&pr.api, pr.project.to_str().unwrap(), "local-only");
    pr.api.pr_create_pending();

    let requested = pr
        .store()
        .approval_records_for_task(TASK)
        .unwrap()
        .into_iter()
        .any(|record| {
            record.action.kind()
                == ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate)
        });
    assert!(!requested);
    assert!(pr.created().is_empty());
}

#[test]
fn an_own_upstream_project_requests_no_pull_request_approval() {
    let pr = ready();
    pr.github
        .set_repo(RepoRef::parse("mc-innersource", "motif-mcao").unwrap());
    pr.api.pr_create_pending();
    assert_eq!(pr.requested_pull_request(), None);
}

#[test]
fn a_moved_base_is_refused_before_anything_is_pushed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    commit(&pr.project, "moved.txt", "moved");
    git(&pr.project, &["push", "-q", "origin", "HEAD:main"]);
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("base_moved")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Failed)
    );
}

#[test]
fn a_dirty_candidate_worktree_is_refused_and_nothing_is_pushed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    fs::write(pr.workspace.join("stray.txt"), "not committed").unwrap();
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("dirty_worktree")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Failed)
    );
}

#[test]
fn a_push_url_that_differs_from_the_fetch_url_is_refused_and_nothing_is_pushed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    git(
        &pr.project,
        &["remote", "set-url", "--push", "origin", "/elsewhere.git"],
    );
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("remote_push_url")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Failed)
    );
}

#[test]
fn a_create_whose_reply_is_lost_leaves_the_receipt_pending_and_is_never_repeated() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github.lose_next_create_reply();
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("in_flight")
    );
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_failed_read_back_leaves_the_receipt_pending_and_is_never_repeated() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::View, GitHubError::Failed("gh_failed"));
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("in_flight")
    );
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_withdrawal_during_the_host_lookup_refuses_before_any_push_or_create() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let store = pr.api.store.clone();
    pr.github.on_next_find_by_branch(move || {
        store.discard_task_candidate(TASK).unwrap();
    });
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("withdrawn")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Failed)
    );
}

impl Pr {
    /// The pull request approval the landing pass requested and no one has granted or superseded.
    fn pending_pull_request(&self) -> Option<String> {
        self.store()
            .approval_records_for_task(TASK)
            .unwrap()
            .into_iter()
            .find(|record| {
                record.action.kind()
                    == ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate)
                    && record.state == orchestrator_core::approval::ApprovalState::Requested
            })
            .map(|record| record.id)
    }
}

#[test]
fn a_superseded_grant_during_the_lookup_waits_for_a_replacement_and_completes_the_same_receipt() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let store = pr.api.store.clone();
    let candidate = pr.candidate.clone();
    pr.github.on_next_find_by_branch(move || {
        let other = ApprovalAction::new(
            ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate),
            ParameterDigest::from_sha256([9; 32]),
            candidate,
            TASK,
        )
        .unwrap();
        let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
        store
            .request_approval("supersede", &other, &actor, &allowlist)
            .unwrap();
    });
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("approval_moved")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
    // The landing pass asks for a replacement of the same action; its grant completes the same receipt.
    pr.api.pr_create_pending();
    let replacement = pr
        .pending_pull_request()
        .expect("the replacement is requested");
    pr.store()
        .approve_approval(&replacement, &pr.actor, &pr.allowlist)
        .unwrap();
    pr.api.create_pull_request(TASK, &replacement).unwrap();
    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrOpened)
    );
}

#[test]
fn a_destination_change_during_the_lookup_waits_for_a_replacement_grant_and_keeps_the_receipt_adopted(
) {
    let pr = ready();
    let approval = pr.request_and_grant();
    // A release branch at the candidate's base, so the replacement destination's base check passes.
    let refspec = format!("{}:refs/heads/release", pr.base);
    git(&pr.project, &["push", "-q", "origin", refspec.as_str()]);
    let store = pr.api.store.clone();
    let project = pr.project.to_str().unwrap().to_owned();
    pr.github.on_next_find_by_branch(move || {
        store
            .update_project_defaults(
                &project,
                &orchestrator_store::ProjectDefaultsPatch {
                    base_branch: Some(Some("release".to_owned())),
                    ..Default::default()
                },
            )
            .unwrap();
    });
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("approval_moved")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
    // The landing pass asks for a grant of the new destination; that grant completes the same receipt.
    pr.api.pr_create_pending();
    let replacement = pr
        .pending_pull_request()
        .expect("the new destination is requested");
    pr.store()
        .approve_approval(&replacement, &pr.actor, &pr.allowlist)
        .unwrap();
    pr.api.create_pull_request(TASK, &replacement).unwrap();
    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(pr.created()[0].base, "release");
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrOpened)
    );
}
