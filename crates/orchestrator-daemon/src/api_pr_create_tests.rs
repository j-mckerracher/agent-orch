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
use orchestrator_core::landing::PrState;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::records::{Project, Workspace};
use orchestrator_core::task::TaskEvent;
use orchestrator_core::work_item::{Criterion, SourceKind, WorkItem, WorkSource};
use orchestrator_git::github::{GitHub, GitHubError, NewPullRequest, RepoRef};
use orchestrator_git::github_fake::{CreatedPullRequest, FakeGitHub, Method};
use orchestrator_private_fs::create_private_file;
use orchestrator_store::audit_identity::resolve_local_identity;
use orchestrator_store::siem_export::{self, Exporter, CONFIG_FILE};
use orchestrator_store::StampedCommit;
use orchestrator_store::{
    HandoffBinding, HandoffReceipt, HandoffState, ProjectDefaultsRow, SettingsPatch, SqliteStore,
    Store,
};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::pr_settle::MAX_RETURNS;
use super::DaemonApi;

const TASK: &str = "task-pr";
const RUN: &str = "run_0123456789abcdef0123456789abcdef";
const BRANCH: &str = "moa/cloud-candidate";
/// A commit that is not the candidate's, for a pull request on the branch that names another head.
const OTHER_COMMIT: &str = "1111111111111111111111111111111111111111";
const JIRA: &str = "DPES-880";
const CHECK_APPROVAL: &str = "candidate-check-1";
const CORRELATION: &str = "0190d6e1-7c2a-7f00-8a00-000000000002";

pub(super) fn git(dir: &Path, args: &[&str]) -> String {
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

pub(super) fn commit(dir: &Path, file: &str, contents: &str) -> String {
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

/// A project whose main branch is `base` on the remote, and a cloud candidate of `candidate` checked out
/// in a worktree on `BRANCH`. Its candidate check is requested, not granted.
fn candidate_requested() -> Pr {
    candidate_requested_with(true)
}

/// As [`candidate_requested`]. With `stamped` false, the candidate's commit has no record MCAO wrote for it.
fn candidate_requested_with(stamped: bool) -> Pr {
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
    cloud_task(&api, &project_id, &base, &candidate, &workspace, stamped);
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
    request_candidate_check(&pr);
    pr
}

/// `candidate_requested`, with the user's grant of the candidate check.
fn ready() -> Pr {
    ready_with(true)
}

/// As [`ready`]. With `stamped` false, the candidate's commit has no record MCAO wrote for it.
fn ready_with(stamped: bool) -> Pr {
    let pr = candidate_requested_with(stamped);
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
fn cloud_task(
    api: &DaemonApi,
    project: &str,
    base: &str,
    candidate: &str,
    workspace: &Path,
    stamped: bool,
) {
    let contract = TaskContract {
        cloud_overflow: None,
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
    if stamped {
        api.store
            .record_stamped_commits(
                TASK,
                &[StampedCommit {
                    commit: candidate.to_owned(),
                    requester: STARTED_IDENTITY.to_owned(),
                    correlation_id: CORRELATION.to_owned(),
                }],
            )
            .unwrap();
    }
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

/// The candidate check the import requests. It stays pending until the user grants it.
fn request_candidate_check(pr: &Pr) {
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
}

/// The user's grant of the candidate check, as `approvals.resolve` records it.
fn grant_candidate_check(pr: &Pr) {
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
fn a_pull_request_that_is_not_granted_is_neither_pushed_nor_opened() {
    let pr = ready();
    pr.api.pr_create_pending();
    pr.api.pr_create_pending();

    let id = pr
        .requested_pull_request()
        .expect("the landing pass requested the pull request approval");
    let state = pr
        .store()
        .approval_records_for_task(TASK)
        .unwrap()
        .into_iter()
        .find(|record| record.id == id)
        .map(|record| record.state);
    assert!(matches!(
        state,
        Some(orchestrator_core::approval::ApprovalState::Requested)
    ));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

#[test]
fn a_candidate_whose_check_is_not_granted_is_neither_requested_pushed_nor_opened() {
    let pr = candidate_requested();
    pr.api.pr_create_pending();
    pr.api.pr_create_pending();

    assert_eq!(pr.requested_pull_request(), None);
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

#[test]
fn a_candidate_whose_newest_check_failed_is_not_offered_a_pull_request() {
    let pr = ready();
    pr.store()
        .record_verification_result(
            &orchestrator_core::records::VerificationRun {
                id: format!("{TASK}-verification-2"),
                task_id: TASK.to_owned(),
                commit: pr.candidate.clone(),
                status: "failed".to_owned(),
                log_path: None,
            },
            3,
            4,
            &json!({"commands": [{"program": "cargo", "status": "Failed", "exit_code": 1, "duration_ms": 5}]}),
        )
        .unwrap();
    pr.api.pr_create_pending();

    assert_eq!(pr.requested_pull_request(), None);
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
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
fn the_pull_request_body_names_the_task_and_the_approval() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    let created = pr.created();
    let body = &created[0].body;
    assert!(body.contains(&format!("Task: `{TASK}`")), "{body}");
    assert!(body.contains(&format!("Approval: `{approval}`")), "{body}");
    assert!(body.contains(JIRA), "{body}");
    assert!(
        body.contains(&format!("Correlation-Id: `{CORRELATION}`")),
        "{body}"
    );
}

#[test]
fn the_pull_request_body_names_the_cloud_run_and_the_checks_it_passed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    let created = pr.created();
    let body = &created[0].body;
    assert!(
        body.contains(&format!("cloud run `{RUN}`, attempt 1")),
        "{body}"
    );
    assert!(body.contains("Import status: verified."), "{body}");
    assert!(
        body.contains("Overall verification result: passed."),
        "{body}"
    );
    assert!(
        body.contains("Verification commands recorded: 1. All are listed."),
        "{body}"
    );
    assert!(body.contains("- cargo - passed, exit 0, 5 ms"), "{body}");
}

#[test]
fn the_pull_request_body_names_the_requester_as_its_accounts_pseudonym() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    // The pseudonym the audit envelope records for this account in this home. A reviewer can
    // join the two with it.
    let pseudonym = resolve_local_identity(pr._data.path(), pr.actor.id())
        .unwrap()
        .user_id;
    let body = &pr.created()[0].body;
    assert!(
        body.contains(&format!("Requester: `{pseudonym}`")),
        "{body}"
    );
    assert!(
        !body.contains(pr.actor.id()),
        "the account name is in the body: {body}"
    );
    assert!(!body.contains('@'), "{body}");
}

const STARTED_IDENTITY: &str =
    "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

#[test]
fn the_pull_request_body_names_the_identity_the_export_started_with() {
    let mut pr = ready();
    pr.api.config.export_user_id = Some(STARTED_IDENTITY.to_owned());
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    // The account's own pseudonym differs from the export's identity, so a body naming the account would fail.
    let derived = resolve_local_identity(pr._data.path(), pr.actor.id())
        .unwrap()
        .user_id;
    assert_ne!(derived, STARTED_IDENTITY);
    let body = &pr.created()[0].body;
    assert!(
        body.contains(&format!("Requester: `{STARTED_IDENTITY}`")),
        "{body}"
    );
}

#[test]
fn the_body_keeps_the_identity_the_export_started_with_after_the_export_is_disabled() {
    let mut pr = ready();
    pr.api.config.export_user_id = Some(STARTED_IDENTITY.to_owned());
    // The export is switched off in the file while the daemon runs. Deliveries read no config, so the body
    // still names the identity the running exporter emits.
    write_sink_config(&pr, false, false);
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    let body = &pr.created()[0].body;
    assert!(
        body.contains(&format!("Requester: `{STARTED_IDENTITY}`")),
        "{body}"
    );
}

#[test]
fn a_requester_other_than_the_home_user_keeps_its_own_pseudonym() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let action = pr
        .api
        .store
        .approval_records_for_task(TASK)
        .unwrap()
        .into_iter()
        .find(|record| record.id == approval)
        .expect("the granted approval")
        .action;
    let others = [
        (
            "approval-requested-by-another-user",
            orchestrator_core::approval::Actor::User("other-user".to_owned()),
        ),
        (
            "approval-requested-by-an-agent",
            orchestrator_core::approval::Actor::Agent("agent-1".to_owned()),
        ),
    ];
    for (id, requested_by) in others {
        pr.api
            .store
            .request_approval(id, &action, &requested_by, &pr.allowlist)
            .unwrap();
        let named =
            super::pr_create::requester(&pr.api.store, pr._data.path(), Some(STARTED_IDENTITY), id)
                .unwrap();
        let own = resolve_local_identity(pr._data.path(), requested_by.id())
            .unwrap()
            .user_id;
        assert_eq!(named, own);
        assert_ne!(named, STARTED_IDENTITY);
    }
}

#[test]
fn the_delivery_persists_a_uuid_v7_correlation_id_on_its_receipt() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    let receipt = pr.store().handoff_receipt(TASK, RUN, 1).unwrap().unwrap();
    let id = receipt
        .correlation_id
        .expect("a delivery carries a correlation id");
    assert_eq!(
        uuid::Uuid::parse_str(&id).unwrap().get_version_num(),
        7,
        "{id}"
    );
}

#[test]
fn a_requester_the_key_cannot_name_refuses_before_any_push_and_a_retry_opens_the_pull_request() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // A file that is not a key: the requester cannot be named, so the pass refuses before anything is pushed.
    let key = pr._data.path().join("local-identity.key");
    std::fs::write(&key, b"not a key").unwrap();
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("internal"));
    assert!(pr.created().is_empty());
    let receipt = pr.store().handoff_receipt(TASK, RUN, 1).unwrap().unwrap();
    assert_eq!(receipt.state, HandoffState::Adopted);
    // Repair the key. The next pass names the requester and opens the pull request.
    std::fs::remove_file(&key).unwrap();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    assert_eq!(pr.created().len(), 1);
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
fn a_disabled_sink_does_not_hold_a_grant_even_when_marked_required() {
    let pr = ready();
    write_sink_config(&pr, false, true);
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn an_enabled_sink_that_is_not_required_does_not_hold_a_grant() {
    let pr = ready();
    write_sink_config(&pr, true, false);
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_required_sink_that_is_not_armed_refuses_the_grant_before_any_push_or_create() {
    let pr = ready();
    write_sink_config(&pr, true, false);
    let approval = pr.request_and_grant();
    write_sink_config(&pr, true, true);
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("audit_sink_unavailable")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
    assert!(pr.receipt().is_none());
}

#[test]
fn a_required_sink_releases_the_grant_once_the_exporter_has_armed_the_spool() {
    let pr = ready();
    write_sink_config(&pr, true, true);
    let config = siem_export::load_config(pr._data.path()).unwrap().unwrap();
    let _exporter = Exporter::new(pr.api.store.clone(), config).unwrap();
    let approval = pr.request_and_grant();
    pr.api.create_pull_request(TASK, &approval).unwrap();
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_required_sink_whose_spool_refuses_writes_holds_the_push_and_the_pull_request() {
    let pr = ready();
    write_sink_config(&pr, true, true);
    let config = siem_export::load_config(pr._data.path()).unwrap().unwrap();
    let _exporter = Exporter::new(pr.api.store.clone(), config).unwrap();
    let approval = pr.request_and_grant();
    refuse_spool_inserts(&pr._data.path().join("store.sqlite"));
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("audit_sink_unavailable")
    );
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

/// Makes every insert into the audit spool fail, as an unwritable spool does. The trigger lives in the
/// database, so the daemon's writable probe sees the refusal the exporter would.
fn refuse_spool_inserts(database: &Path) {
    use sqlx::Connection;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    runtime.block_on(async {
        let options = sqlx::sqlite::SqliteConnectOptions::new().filename(database);
        let mut connection = sqlx::SqliteConnection::connect_with(&options)
            .await
            .expect("second connection");
        sqlx::query(
            "CREATE TRIGGER refuse_spool_inserts BEFORE INSERT ON siem_spool \
             BEGIN SELECT RAISE(ABORT, 'read only'); END",
        )
        .execute(&mut connection)
        .await
        .expect("create the insert refusal");
    });
}

/// Writes `siem-export.json` into the fixture's data directory. The key file is real and owner-only, so an
/// exporter can start on it.
fn write_sink_config(pr: &Pr, enabled: bool, required: bool) {
    let key_path = pr._data.path().join("siem-signing.key");
    create_private_file(&key_path).unwrap();
    fs::write(&key_path, SIGNING_SEED_BASE64).unwrap();
    let config = json!({
        "enabled": enabled,
        "required": required,
        "endpoint": "https://ingest.example.com/v1/ingest/audit-batches",
        "signing_principal_id": "firstmate-test",
        "signing_key_id": "ed25519-test-1",
        "key_path": key_path.to_str().unwrap(),
        "home": {
            "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
            "timezone": "UTC",
            "user_id": "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
            "identity_source": "github_login",
            "role": "firstmate",
        },
    });
    fs::write(pr._data.path().join(CONFIG_FILE), config.to_string()).unwrap();
}

/// Base64 of 32 bytes of 0x07, the seed the exporter reads from the key file.
const SIGNING_SEED_BASE64: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";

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

// ----- settling the receipts an earlier attempt left in flight (DPES-880 S4) -----

fn repo() -> RepoRef {
    RepoRef::parse("acme", "widgets").unwrap()
}

/// The binding the executor claims for the candidate's receipt.
fn binding(pr: &Pr) -> HandoffBinding {
    HandoffBinding {
        task_id: TASK.to_owned(),
        run_id: RUN.to_owned(),
        attempt: 1,
        base_sha: pr.base.clone(),
        candidate_sha: pr.candidate.clone(),
        branch: BRANCH.to_owned(),
    }
}

/// The host opens the candidate's pull request, and the executor's reply is lost: the receipt stays
/// `pr_pending`, the branch is pushed, and the pull request is open. Returns the granted approval.
fn lost_reply_after_the_pull_request_opened(pr: &Pr) -> String {
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    approval
}

/// A `pre-receive` hook on the remote that leaves a marker file for every push it receives.
#[cfg(unix)]
fn push_marker(pr: &Pr) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let marker = pr._data.path().join("pushed");
    let hook = pr.origin.join("hooks").join("pre-receive");
    fs::write(&hook, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    marker
}

#[test]
fn a_pull_request_opened_before_a_lost_reply_is_recorded_by_the_settle() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    let facts = receipt.pull_request.unwrap();
    assert_eq!(facts.number, 1);
    assert_eq!(facts.url, "https://github.com/acme/widgets/pull/1");
    assert_eq!(facts.repository, "acme/widgets");
    assert_eq!(facts.base_branch, "main");
    assert_eq!(facts.pushed_sha, pr.candidate);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_pull_request_at_another_head_fails_the_receipt_with_a_reason() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    pr.github.set_head(&repo(), 1, &pr.base);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_head_mismatch"));
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_pull_request_into_another_base_fails_the_receipt_as_a_readback_mismatch() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.base_branch = "release".to_owned();
    pr.github.set_pull_request(&repo(), view);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("readback_mismatch"));
}

#[test]
fn a_closed_pull_request_on_the_branch_fails_the_receipt_as_closed() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.state = PrState::Closed;
    view.closed_at = Some("2026-11-29T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_closed"));
}

#[test]
fn a_merged_pull_request_on_the_branch_fails_the_receipt_as_merged() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.state = PrState::Merged;
    view.merge_sha = Some(pr.candidate.clone());
    view.merged_at = Some("2026-11-29T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_merged"));
}

#[test]
fn a_draft_pull_request_on_the_branch_fails_the_receipt_as_draft() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.draft = true;
    pr.github.set_pull_request(&repo(), view);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_draft"));
}

#[test]
fn a_closed_pull_request_is_recorded_only_once_the_required_sink_can_take_it() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.state = PrState::Closed;
    view.closed_at = Some("2026-11-29T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);
    write_sink_config(&pr, true, true);

    // The required sink cannot take the refusal yet, so the receipt stays pending and is not failed.
    pr.api.settle_pull_request_receipts(NOW);
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );

    // Once the exporter has armed the spool, the same refusal is recorded. The held pass cooled the receipt down for
    // 60 s on its own pass clock, which reads a little past NOW; WAIT is well past that, as in the other settle tests.
    let config = siem_export::load_config(pr._data.path()).unwrap().unwrap();
    let _exporter = Exporter::new(pr.api.store.clone(), config).unwrap();
    pr.api.settle_pull_request_receipts(NOW + WAIT);
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_closed"));
}

#[test]
fn a_draft_pull_request_for_the_candidate_commit_waits_as_adopted_and_opens_once_ready() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.draft = true;
    pr.github.set_pull_request(&repo(), view.clone());
    let created = pr.created().len();

    // A draft is a wait: the receipt stays adopted with no reason, and nothing is pushed or created.
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("draft_pending")
    );
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Adopted);
    assert_eq!(receipt.reason, None);
    assert_eq!(pr.created().len(), created);

    // Once the same pull request is ready, the same receipt adopts it.
    view.draft = false;
    pr.github.set_pull_request(&repo(), view);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Ok(()));
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrOpened)
    );
    assert_eq!(pr.created().len(), created);
}

#[test]
fn a_waiting_draft_retargeted_to_another_base_is_refused_as_exists() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.draft = true;
    pr.github.set_pull_request(&repo(), view.clone());
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("draft_pending")
    );

    // The draft is retargeted to another base. It no longer matches this candidate, so it is refused as another
    // pull request on the branch rather than waiting for a base that will not come back.
    view.base_branch = "release".to_owned();
    pr.github.set_pull_request(&repo(), view);
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("pr_exists")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_exists"));
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_draft_closed_on_the_candidate_branch_ends_the_receipt_as_closed() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.draft = true;
    pr.github.set_pull_request(&repo(), view.clone());
    let created = pr.created().len();
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("draft_pending")
    );

    // The user closes the draft. Nothing is opened behind that decision: the receipt ends as closed.
    view.state = PrState::Closed;
    view.closed_at = Some("2026-12-03T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("pr_closed")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_closed"));
    assert_eq!(pr.created().len(), created);
}

#[test]
fn a_closed_pull_request_on_the_branch_for_another_commit_is_refused_as_exists() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    // Its head is another commit, so it is not this candidate's pull request, even though it is closed.
    pr.github.set_head(&repo(), 1, OTHER_COMMIT);
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.state = PrState::Closed;
    view.closed_at = Some("2026-12-03T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("pr_exists")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_exists"));
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_commit_search_result_that_moved_before_its_view_is_retried_not_refused() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    // The commit search finds the pull request, and then it moves to another commit before it is read.
    let github = pr.github.clone();
    pr.github
        .on_next_find_by_head_commit(move || github.set_head(&repo(), 1, OTHER_COMMIT));

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("lookup_moved")
    );

    // A result that moved is not a refusal of the candidate: the receipt stays adopted and nothing is created.
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Adopted);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_closed_pull_request_at_a_renamed_repository_page_is_retried_not_classified() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    // The host answers from a renamed repository, and the pull request is closed. Its page is not this repository's,
    // so it says nothing about this candidate.
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.url = "https://github.com/acme/renamed/pull/1".to_owned();
    view.state = PrState::Closed;
    view.closed_at = Some("2026-12-03T10:00:00Z".to_owned());
    pr.github.set_pull_request(&repo(), view);

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("lookup_moved")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Adopted);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_replayed_settle_and_executor_pass_creates_no_second_pull_request() {
    let pr = ready();
    let approval = lost_reply_after_the_pull_request_opened(&pr);

    pr.api.settle_pull_request_receipts(NOW);
    pr.api.settle_pull_request_receipts(NOW);
    pr.api.create_pull_request(TASK, &approval).unwrap();
    pr.api.pr_create_pending();

    assert_eq!(pr.created().len(), 1);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_restart_settles_each_receipt_once() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    let github = pr.github.clone() as Arc<dyn GitHub>;
    let restarted = DaemonApi::with_github(pr._data.path(), github).unwrap();

    restarted.settle_pull_request_receipts(NOW);
    let reads = pr.github.calls().len();
    restarted.settle_pull_request_receipts(NOW);

    assert_eq!(
        pr.github.calls().len(),
        reads,
        "a settled receipt was read again"
    );
    let receipt = restarted
        .store
        .handoff_receipt(TASK, RUN, 1)
        .unwrap()
        .unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn an_unreachable_host_leaves_the_receipt_in_flight_until_the_next_pass() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    pr.github
        .fail_next(Method::FindByBranch, GitHubError::Timeout);

    pr.api.settle_pull_request_receipts(NOW);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);

    pr.api.settle_pull_request_receipts(NOW);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[cfg(unix)]
#[test]
fn a_settle_waits_then_returns_a_branch_at_the_candidate_to_adopted_and_pushes_nothing() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    let pushes = push_marker(&pr);

    pr.api.settle_pull_request_receipts(NOW);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);
    pr.api.settle_pull_request_receipts(NOW + WAIT);

    assert!(!pushes.exists(), "the settle pushed to the remote");
    assert!(pr.created().is_empty());
    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert_eq!(pr.receipt().unwrap().state, HandoffState::Adopted);
}

#[cfg(unix)]
#[test]
fn a_receipt_issued_before_any_push_returns_to_adopted_after_its_wait_and_nothing_is_pushed() {
    let pr = ready();
    pr.request_and_grant();
    pr.store().claim_handoff_receipt(&binding(&pr)).unwrap();
    pr.store()
        .advance_handoff_receipt(TASK, RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    assert!(pr
        .store()
        .issue_handoff_pr(TASK, RUN, 1, None, None)
        .unwrap());
    let pushes = push_marker(&pr);

    settle_until_returned(&pr);

    assert!(!pushes.exists(), "the settle pushed to the remote");
    assert!(pr.created().is_empty());
    assert_eq!(pr.remote_head(BRANCH), None);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::Adopted);
}

#[test]
fn a_remote_branch_at_another_commit_with_no_pull_request_fails_the_receipt() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    let other = format!("{}:refs/heads/{BRANCH}", pr.base);
    git(
        &pr.project,
        &["push", "-q", "--force", pr.origin.to_str().unwrap(), &other],
    );

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("branch_exists"));
    assert!(pr.created().is_empty());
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
fn a_candidate_commit_without_a_stamped_record_asks_for_no_approval_and_pushes_nothing() {
    let pr = ready_with(false);
    pr.api.pr_create_pending();
    assert_eq!(pr.requested_pull_request(), None);
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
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

/// The settle pass's clock in these tests. The wait is longer than the longest wait the pass ever sets.
const NOW: u64 = 1_000_000_000;
const WAIT: u64 = 16 * 60 * 1000;

/// Settles at `NOW`, which sets the first wait, and again once that wait is over, which returns the receipt.
fn settle_until_returned(pr: &Pr) {
    pr.api.settle_pull_request_receipts(NOW);
    pr.api.settle_pull_request_receipts(NOW + WAIT);
}

/// Sets the project's base branch, as a later settings change would.
fn set_base(api: &DaemonApi, project: &str, base: Option<&str>) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: project.to_owned(),
            mode: "direct-pr".to_owned(),
            base_branch: base.map(str::to_owned),
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: true,
        })
        .unwrap();
}

#[test]
fn a_crash_after_the_issue_and_before_the_push_retries_into_exactly_one_pull_request() {
    let pr = ready();
    pr.request_and_grant();
    pr.store().claim_handoff_receipt(&binding(&pr)).unwrap();
    pr.store()
        .advance_handoff_receipt(TASK, RUN, 1, HandoffState::Adopted, None)
        .unwrap();
    // The crash: the receipt is pr_pending, and nothing was pushed.
    assert!(pr
        .store()
        .issue_handoff_pr(TASK, RUN, 1, None, None)
        .unwrap());
    assert_eq!(pr.remote_head(BRANCH), None);
    settle_until_returned(&pr);

    pr.api.pr_create_pending();

    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_crash_after_the_push_and_before_the_create_retries_into_exactly_one_pull_request() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    // The crash: the branch is pushed, and no pull request exists yet.
    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert!(pr.created().is_empty());
    settle_until_returned(&pr);

    pr.api.pr_create_pending();

    assert_eq!(pr.remote_head(BRANCH), Some(pr.candidate.clone()));
    assert_eq!(pr.created().len(), 1);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_settle_reconciles_against_the_repository_and_base_the_approval_named() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    // The project's base changes after the approval; the pull request still merges into the approved one.
    set_base(&pr.api, pr.project.to_str().unwrap(), Some("release"));

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().base_branch, "main");
}

#[test]
fn a_moved_origin_fails_the_receipt_instead_of_reading_another_repository() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    // The origin now names another repository, so the branch cannot be read where it was pushed.
    pr.github
        .set_repo(RepoRef::parse("acme", "elsewhere").unwrap());

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("repository_moved"));
    assert!(pr.created().is_empty());
}

#[test]
fn an_absent_then_present_pull_request_is_recorded_by_the_executor_without_a_second_create() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    // The settle finds no pull request, so the receipt is returned to adopted.
    settle_until_returned(&pr);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::Adopted);
    // The lost create lands, and the host shows the pull request only now.
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();

    pr.api.create_pull_request(TASK, &approval).unwrap();

    assert_eq!(pr.created().len(), 1);
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
}

#[test]
fn a_rate_limited_read_pauses_the_settle_pass_until_the_pause_is_over() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    pr.github
        .fail_next(Method::FindByBranch, GitHubError::RateLimited);

    pr.api.settle_pull_request_receipts(NOW);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);
    let reads = pr.github.calls().len();
    pr.api.settle_pull_request_receipts(NOW + 60_000);
    assert_eq!(
        pr.github.calls().len(),
        reads,
        "a paused pass read the host"
    );

    pr.api.settle_pull_request_receipts(NOW + WAIT);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_receipt_returned_too_often_fails_with_retry_exhausted() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    let mut now = NOW;
    for _ in 0..MAX_RETURNS {
        // The wait is over: the receipt goes back to adopted, and the executor's create fails again.
        pr.api.settle_pull_request_receipts(now);
        now += WAIT;
        pr.api.settle_pull_request_receipts(now);
        pr.github
            .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
        assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    }
    // The budget is spent: the next settle that finds the branch not landed fails the receipt.
    pr.api.settle_pull_request_receipts(now);
    now += WAIT;
    pr.api.settle_pull_request_receipts(now);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("retry_exhausted"));
    assert!(pr.created().is_empty());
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

#[test]
fn a_pull_request_found_on_a_retry_is_recorded_even_when_the_base_has_moved() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    // The lost create lands and shows only now, and the target base moves on the remote after it.
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    commit(&pr.project, "moved.txt", "moved");
    git(&pr.project, &["push", "-q", "origin", "HEAD:main"]);

    pr.api.create_pull_request(TASK, &approval).unwrap();

    assert_eq!(pr.created().len(), 1);
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
}

#[test]
fn a_fresh_receipt_refuses_a_pull_request_already_on_the_branch() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // A pull request on the branch that no attempt of this task created.
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    // Its head is another commit, so it is not this candidate's pull request.
    pr.github.set_head(&repo(), 1, OTHER_COMMIT);

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("pr_exists")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_exists"));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_fresh_receipt_adopts_a_pull_request_already_open_for_its_commit() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // A pull request for this commit that no attempt of this task created, the way a worker opens one.
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();

    pr.api.create_pull_request(TASK, &approval).unwrap();

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_requester_the_key_cannot_name_still_adopts_the_pull_request_open_for_its_commit() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // The requester cannot be named. Adoption publishes no body, so the open pull request is still adopted.
    let key = pr._data.path().join("local-identity.key");
    std::fs::write(&key, b"not a key").unwrap();
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();

    pr.api.create_pull_request(TASK, &approval).unwrap();

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_fresh_receipt_adopts_a_pull_request_on_another_branch_and_records_it_for_landing() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let alt_branch = "feat/worker-own-branch";
    pr.github.set_branch_head(&repo(), alt_branch, &pr.candidate);
    let request = NewPullRequest {
        base: "main",
        head: alt_branch,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    pr.api.create_pull_request(TASK, &approval).unwrap();

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
    let observed = pr
        .store()
        .pull_request(TASK)
        .unwrap()
        .expect("adopted pull request persisted for landing observer");
    assert_eq!(observed.number, 1);
    assert_eq!(observed.branch, alt_branch);
}

#[test]
fn a_returned_receipt_reconciles_against_the_destination_its_approval_named() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    // The lost create lands at the approved base, and the project's base moves after the approval.
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    set_base(&pr.api, pr.project.to_str().unwrap(), Some("release"));

    pr.api.create_pull_request(TASK, &approval).unwrap();

    assert_eq!(pr.created().len(), 1);
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().base_branch, "main");
}

#[test]
fn a_returned_receipt_whose_destination_changed_fails_when_no_pull_request_is_visible() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    set_base(&pr.api, pr.project.to_str().unwrap(), Some("release"));

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("approval_moved")
    );

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("approval_moved"));
    assert!(pr.created().is_empty());
}

#[test]
fn a_returned_receipt_is_not_reconciled_while_a_required_sink_is_held() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    write_sink_config(&pr, true, true);

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("audit_sink_unavailable")
    );

    assert_eq!(pr.receipt().unwrap().state, HandoffState::Adopted);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_held_sink_requests_no_approval_and_reads_no_base_branch() {
    let mut pr = ready();
    pr.api.config.diagnostics = orchestrator_diagnostics::Diagnostics::memory();
    set_base(&pr.api, pr.project.to_str().unwrap(), None);
    write_sink_config(&pr, true, true);

    pr.api.pr_create_pending();
    assert!(pr.requested_pull_request().is_none());
    assert!(pr.api.config.diagnostics.lines().iter().any(|line| {
        line.contains("\"event\":\"pr_refused\"")
            && line.contains(&format!("\"task_id\":\"{TASK}\""))
            && line.contains("\"reason\":\"audit_sink_unavailable\"")
    }));
    // Releasing the sink does not bypass the task's retry window.
    write_sink_config(&pr, true, false);
    pr.api.pr_create_pending();
    assert!(pr.requested_pull_request().is_none());
}

#[test]
fn enabling_required_during_remote_preflight_stops_before_issuing_receipt_and_push() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let data_dir = pr._data.path().to_path_buf();
    pr.github.on_next_find_by_branch(move || {
        let key_path = data_dir.join("siem-signing.key");
        create_private_file(&key_path).unwrap();
        fs::write(&key_path, SIGNING_SEED_BASE64).unwrap();
        let config = json!({
            "enabled": true,
            "required": true,
            "endpoint": "https://ingest.example.com/v1/ingest/audit-batches",
            "signing_principal_id": "firstmate-test",
            "signing_key_id": "ed25519-test-1",
            "key_path": key_path.to_str().unwrap(),
            "home": {
                "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
                "timezone": "UTC",
                "user_id": "hmac-sha256:0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
                "identity_source": "github_login",
                "role": "orchestrator",
            },
        });
        fs::write(data_dir.join("siem-export.json"), config.to_string()).unwrap();
    });

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("audit_sink_unavailable")
    );
    assert_eq!(pr.receipt().map(|r| r.state), Some(HandoffState::Adopted));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

#[test]
fn a_held_sink_logs_once_per_hold_and_again_after_it_recovers() {
    let mut pr = ready();
    pr.api.config.diagnostics = orchestrator_diagnostics::Diagnostics::memory();
    let logged = |p: &Pr| {
        p.api
            .config
            .diagnostics
            .lines()
            .iter()
            .filter(|line| line.contains("\"event\":\"audit_sink_unavailable\""))
            .count()
    };
    write_sink_config(&pr, true, true);
    pr.api.pr_create_pending();
    pr.api.pr_create_pending();
    assert_eq!(logged(&pr), 1);

    // Expire the retry window so the candidate runs again on the next pass.
    pr.api.pr_create.lock().unwrap().retry_at.clear();
    write_sink_config(&pr, true, false);
    pr.api.pr_create_pending();
    pr.api.pr_create.lock().unwrap().retry_at.clear();
    write_sink_config(&pr, true, true);
    pr.api.pr_create_pending();
    assert_eq!(logged(&pr), 2);
}
#[test]
fn an_unheld_sink_requests_the_approval_against_the_remote_default_branch() {
    let pr = ready();
    set_base(&pr.api, pr.project.to_str().unwrap(), None);
    write_sink_config(&pr, true, false);

    pr.api.pr_create_pending();

    assert!(pr.requested_pull_request().is_some());
}

#[test]
fn a_held_sink_leaves_a_returned_receipt_to_the_landing_pass_until_it_is_released() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
    write_sink_config(&pr, true, true);

    pr.api.pr_create_pending();
    assert_eq!(pr.receipt().unwrap().state, HandoffState::Adopted);

    write_sink_config(&pr, true, false);
    pr.api.pr_create_pending();
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrOpened);
}

#[test]
fn a_held_sink_leaves_a_discarded_receipt_to_the_landing_pass_until_it_is_released() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // The origin is unreadable, so the claim is written and the attempt stops before the push.
    let parked = pr.origin.with_extension("parked");
    fs::rename(&pr.origin, &parked).unwrap();
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("remote_unreachable")
    );
    fs::rename(&parked, &pr.origin).unwrap();
    discard(&pr);
    write_sink_config(&pr, true, true);

    pr.api.pr_create_pending();
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Pending)
    );

    write_sink_config(&pr, true, false);
    pr.api.pr_create_pending();
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("withdrawn"));
}

#[test]
fn a_pull_request_number_above_the_store_limit_fails_the_receipt() {
    let pr = ready();
    lost_reply_after_the_pull_request_opened(&pr);
    // An open pull request numbered past the store's cap is the highest on the branch, so the lookup finds it.
    let mut view = pr.github.pull_request(&repo(), 1).unwrap();
    view.number = 1_000_000;
    view.url = format!("https://github.com/{}/pull/1000000", repo());
    pr.github.set_pull_request(&repo(), view);

    pr.api.settle_pull_request_receipts(NOW);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("pr_facts_refused"));
}

#[test]
fn a_paused_pass_creates_no_pull_request() {
    let pr = ready();
    pr.request_and_grant();
    // A rate limit a poller hit a moment ago: the pass must not create while the pause holds.
    pr.api.pause(crate::executor::unix_now_ms());

    pr.api.pr_create_pending();

    assert!(pr.created().is_empty());
    assert!(pr.receipt().is_none());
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

fn discard(pr: &Pr) {
    assert!(pr.store().discard_task_candidate(TASK).unwrap());
}

#[test]
fn a_discarded_pending_receipt_fails_on_the_landing_pass_and_pushes_nothing() {
    let pr = ready();
    let approval = pr.request_and_grant();
    // The origin cannot be read, so the claim is written and the attempt stops before the push.
    let parked = pr.origin.with_extension("parked");
    fs::rename(&pr.origin, &parked).unwrap();
    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("remote_unreachable")
    );
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Pending)
    );
    fs::rename(&parked, &pr.origin).unwrap();
    discard(&pr);

    pr.api.pr_create_pending();

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("withdrawn"));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert!(pr.created().is_empty());
}

#[test]
fn a_discarded_adopted_receipt_fails_on_the_landing_pass_while_its_replacement_is_requested() {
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
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
    assert!(pr.pending_pull_request().is_some());
    discard(&pr);

    pr.api.pr_create_pending();

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("withdrawn"));
    assert_eq!(pr.remote_head(BRANCH), None);
    assert_eq!(pr.created().len(), 0);
}

#[test]
fn a_discard_is_refused_while_a_pr_pending_create_is_unresolved() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );

    let refused = pr.store().discard_task_candidate(TASK);

    assert_eq!(
        refused
            .err()
            .and_then(|error| orchestrator_store::ArchiveError::of(&error)),
        Some(orchestrator_store::ArchiveError::CreateUnresolved)
    );
    assert!(!pr.store().task_discarded(TASK).unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
}

#[test]
fn a_discard_is_refused_while_a_returned_create_is_unresolved() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);

    let refused = pr.store().discard_task_candidate(TASK);

    assert_eq!(
        refused
            .err()
            .and_then(|error| orchestrator_store::ArchiveError::of(&error)),
        Some(orchestrator_store::ArchiveError::CreateUnresolved)
    );
    assert!(!pr.store().task_discarded(TASK).unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
}

#[test]
fn an_archive_is_refused_while_a_pr_pending_create_is_unresolved() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));

    let refused = pr.store().archive_tasks(&[TASK.to_owned()]);

    assert_eq!(
        refused
            .err()
            .and_then(|error| orchestrator_store::ArchiveError::of(&error)),
        Some(orchestrator_store::ArchiveError::CreateUnresolved)
    );
    assert!(!pr.store().task_archived(TASK).unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
}

#[test]
fn an_archive_is_refused_while_a_returned_create_is_unresolved() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);

    let refused = pr.store().archive_tasks(&[TASK.to_owned()]);

    assert_eq!(
        refused
            .err()
            .and_then(|error| orchestrator_store::ArchiveError::of(&error)),
        Some(orchestrator_store::ArchiveError::CreateUnresolved)
    );
    assert!(!pr.store().task_archived(TASK).unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
}

fn granted_action(pr: &Pr, approval: &str) -> ApprovalAction {
    pr.store()
        .approval_records_for_task(TASK)
        .unwrap()
        .into_iter()
        .find(|record| record.id == approval)
        .unwrap()
        .action
}

fn adopted_receipt(pr: &Pr) {
    pr.store().claim_handoff_receipt(&binding(pr)).unwrap();
    pr.store()
        .advance_handoff_receipt(TASK, RUN, 1, HandoffState::Adopted, None)
        .unwrap();
}

fn project_of(pr: &Pr) -> String {
    pr.project.to_str().unwrap().to_owned()
}

#[test]
fn a_commit_refuses_a_base_cleared_after_the_read() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let action = granted_action(&pr, &approval);
    adopted_receipt(&pr);
    // The base was read as `main`, and it is cleared before the commit point.
    pr.store()
        .update_project_defaults(
            &project_of(&pr),
            &orchestrator_store::ProjectDefaultsPatch {
                base_branch: Some(None),
                ..Default::default()
            },
        )
        .unwrap();

    assert!(!pr
        .store()
        .issue_handoff_pr(
            TASK,
            RUN,
            1,
            Some((&approval, &action)),
            Some(("main", Some("main"))),
        )
        .unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
}

#[test]
fn a_commit_refuses_a_project_that_went_local_only_after_the_read() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let action = granted_action(&pr, &approval);
    adopted_receipt(&pr);
    set_mode(&pr.api, &project_of(&pr), "local-only");

    assert!(!pr
        .store()
        .issue_handoff_pr(
            TASK,
            RUN,
            1,
            Some((&approval, &action)),
            Some(("main", Some("main"))),
        )
        .unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
}

#[test]
fn a_commit_moves_the_receipt_while_the_read_still_holds() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let action = granted_action(&pr, &approval);
    adopted_receipt(&pr);

    assert!(pr
        .store()
        .issue_handoff_pr(
            TASK,
            RUN,
            1,
            Some((&approval, &action)),
            Some(("main", Some("main"))),
        )
        .unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
}

#[test]
fn a_commit_that_records_an_existing_pr_ignores_the_destination_settings() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let action = granted_action(&pr, &approval);
    adopted_receipt(&pr);
    pr.store()
        .update_project_defaults(
            &project_of(&pr),
            &orchestrator_store::ProjectDefaultsPatch {
                base_branch: Some(None),
                ..Default::default()
            },
        )
        .unwrap();

    assert!(pr
        .store()
        .issue_handoff_pr(TASK, RUN, 1, Some((&approval, &action)), None)
        .unwrap());
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::PrPending)
    );
}

/// The lost create lands on the host after the receipt returned.
fn lost_create_lands(pr: &Pr) {
    let request = NewPullRequest {
        base: "main",
        head: BRANCH,
        title: "Add the export",
        body: "body",
    };
    pr.github.create_pull_request(&repo(), &request).unwrap();
}

#[test]
fn a_late_pr_is_recorded_once_delivery_is_switched_off() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    assert_eq!(
        pr.receipt().map(|receipt| receipt.state),
        Some(HandoffState::Adopted)
    );
    lost_create_lands(&pr);
    set_mode(&pr.api, &project_of(&pr), "local-only");

    pr.api.settle_pull_request_receipts(NOW + 2 * WAIT);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_late_pr_is_recorded_once_the_grant_is_superseded_with_no_replacement() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    lost_create_lands(&pr);
    // The grant is superseded by a request that nobody grants, so no current grant remains.
    let other = ApprovalAction::new(
        ApprovalActionKind::Delivery(authorization::ActionKind::PullRequestCreate),
        ParameterDigest::from_sha256([9; 32]),
        pr.candidate.clone(),
        TASK,
    )
    .unwrap();
    let (actor, allowlist) = crate::api::local_approval_policy().unwrap();
    pr.store()
        .request_approval("supersede", &other, &actor, &allowlist)
        .unwrap();

    pr.api.settle_pull_request_receipts(NOW + 2 * WAIT);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::PrOpened);
    assert_eq!(receipt.pull_request.unwrap().number, 1);
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_late_pr_is_recorded_exactly_once() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    lost_create_lands(&pr);
    pr.api.settle_pull_request_receipts(NOW + 2 * WAIT);
    let recorded = pr.receipt().unwrap();
    assert_eq!(recorded.state, HandoffState::PrOpened);

    pr.api.settle_pull_request_receipts(NOW + 3 * WAIT);

    let again = pr.receipt().unwrap();
    assert_eq!(
        (again.state, again.version),
        (recorded.state, recorded.version)
    );
    assert_eq!(pr.created().len(), 1);
}

#[test]
fn a_returned_receipt_with_nothing_on_the_host_fails_once_its_create_cannot_retry() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github
        .fail_next(Method::CreatePullRequest, GitHubError::Timeout);
    assert_eq!(pr.api.create_pull_request(TASK, &approval), Err("unknown"));
    settle_until_returned(&pr);
    set_mode(&pr.api, &project_of(&pr), "local-only");

    pr.api.settle_pull_request_receipts(NOW + 2 * WAIT);

    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Failed);
    assert_eq!(receipt.reason.as_deref(), Some("retry_unavailable"));
    assert!(pr.store().discard_task_candidate(TASK).unwrap());
    assert_eq!(pr.created().len(), 0);
}

#[test]
fn a_held_pending_receipt_waits_out_its_cooldown_before_the_host_is_read_again() {
    let pr = ready();
    let approval = pr.request_and_grant();
    pr.github.lose_next_create_reply();
    assert!(pr.api.create_pull_request(TASK, &approval).is_err());
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);
    write_sink_config(&pr, true, true);
    let config = siem_export::load_config(pr._data.path()).unwrap().unwrap();
    let _exporter = Exporter::new(pr.api.store.clone(), config).unwrap();
    let host_reads = |p: &Pr| {
        p.github
            .calls()
            .iter()
            .filter(|call| {
                matches!(
                    call,
                    orchestrator_git::github_fake::Call::FindByBranch { .. }
                        | orchestrator_git::github_fake::Call::View { .. }
                )
            })
            .count()
    };

    // The hold begins during the first host lookup: an unreadable `required` makes the commit check refuse.
    let before = host_reads(&pr);
    let config_path = pr._data.path().join(CONFIG_FILE);
    pr.github.on_next_find_by_branch(move || {
        fs::write(&config_path, r#"{"enabled": true, "required": "maybe"}"#)
            .expect("hold the sink");
    });
    pr.api.pr_create_pending();
    // The first tick reads the host twice, a find and a view, and then holds at the commit point.
    assert_eq!(host_reads(&pr), before + 2);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);

    // Release before the later ticks, so the outer sink guard passes and only the cooldown can suppress them.
    write_sink_config(&pr, true, true);
    let first = host_reads(&pr);
    pr.api.pr_create_pending();
    pr.api.pr_create_pending();

    assert_eq!(host_reads(&pr), first);
    assert_eq!(pr.receipt().unwrap().state, HandoffState::PrPending);
}

#[test]
fn a_verification_failure_recorded_during_preflight_holds_at_the_issue_boundary() {
    let pr = ready();
    let approval = pr.request_and_grant();
    let store = pr.api.store.clone();
    let commit = pr.candidate.clone();
    pr.github.on_next_find_by_branch(move || {
        store
            .record_verification_result(
                &orchestrator_core::records::VerificationRun {
                    id: format!("{TASK}-verification-2"),
                    task_id: TASK.to_owned(),
                    commit: commit.clone(),
                    status: "failed".to_owned(),
                    log_path: None,
                },
                3,
                4,
                &json!({"commands": [{"program": "cargo", "status": "Failed", "exit_code": 1, "duration_ms": 5}]}),
            )
            .expect("record failing verification during preflight");
    });

    assert_eq!(
        pr.api.create_pull_request(TASK, &approval),
        Err("verification_failed")
    );
    let receipt = pr.receipt().unwrap();
    assert_eq!(receipt.state, HandoffState::Adopted);
    assert_eq!(receipt.hold_reason.as_deref(), Some("verification_failed"));
    assert_eq!(pr.created().len(), 0);
}
