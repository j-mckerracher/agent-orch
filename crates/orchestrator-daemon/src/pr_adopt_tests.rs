//! Adoption of the pull requests a worker reported (DPES-1108). Each test drives an in-process
//! `DaemonApi` over a real store with `FakeGitHub`, with a real Git work tree that has one commit
//! and an `origin` remote, so the worktree's HEAD and the endpoint are the ones the checks read.

use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget};
use orchestrator_core::permission::PermissionLevel;
use orchestrator_core::task::{Attempt, Session, SessionState, WaitReason};
use orchestrator_core::worker_status::PullRequestReport;
use orchestrator_git::github::PullRequestView;
use orchestrator_store::{ProjectDefaultsRow, Store};

use super::landing_tests::{landing, now, view, Landing, BRANCH, NUMBER, OTHER};
use super::*;

const URL: &str = "https://github.com/acme/widgets/pull/7";
const WORKER_BRANCH: &str = "feat/DPES-1108_pr-wait";
/// Long enough for a claim to pass the wait for the host to list its pull request.
const AFTER_THE_PENDING_WINDOW_MS: u64 = 11 * 60 * 1000;

/// Runs `git` in `dir` and returns its trimmed standard output.
fn git(dir: &str, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// Gives the project's work tree one commit and the GitHub origin, and returns the commit.
fn commit_head(project: &str) -> String {
    git(
        project,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/widgets.git",
        ],
    );
    git(
        project,
        &[
            "-c",
            "user.name=MCAO Test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    git(project, &["rev-parse", "HEAD"])
}

/// Pins the project's base branch, so the base check reads no remote.
fn set_base(api: &DaemonApi, project: &str) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: project.to_owned(),
            mode: "no-mistakes".to_owned(),
            base_branch: Some("main".to_owned()),
            branch_prefix: None,
            checks: vec![vec!["cargo".to_owned(), "test".to_owned()]],
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: false,
        })
        .unwrap();
}

/// A Codex Implement task that delivers by pull request and waits for it, with the claim its worker
/// made for `url` on `branch`.
fn waiting_task(api: &DaemonApi, project: &str, id: &str, branch: &str, url: &str) -> String {
    let contract = TaskContract {
        id: id.to_owned(),
        project_id: project.to_owned(),
        parent_id: None,
        objective: format!("Add tests ({id})"),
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
        title: None,
    };
    let attempt = format!("{id}-attempt-1");
    let session = format!("{id}-s1");
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition(id, TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            id,
            &Attempt {
                id: attempt.clone(),
                task_id: id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .transition(id, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state(id, &attempt, AttemptState::Running)
        .unwrap();
    api.store
        .add_session(
            id,
            &Session {
                id: session.clone(),
                attempt_id: attempt.clone(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(id, &session, SessionState::Running)
        .unwrap();
    api.store
        .add_workspace(&Workspace {
            id: format!("workspace-{id}"),
            task_id: id.to_owned(),
            path: project.to_owned(),
            branch: branch.to_owned(),
            base_commit: "0".repeat(40),
        })
        .unwrap();
    api.store
        .record_pull_request_claims(
            id,
            &attempt,
            &[PullRequestReport {
                url: url.to_owned(),
                head_branch: branch.to_owned(),
            }],
            i64::try_from(now()).unwrap(),
        )
        .unwrap();
    api.store
        .enter_waiting(id, &attempt, &session, WaitReason::PullRequest, &[])
        .unwrap();
    id.to_owned()
}

/// A harness whose project is a committed work tree on GitHub with a waiting pull request task.
fn harness() -> (Landing, String, String) {
    let l = landing();
    let head = commit_head(&l.project);
    set_base(&l.api, &l.project);
    let task = waiting_task(&l.api, &l.project, "waiting-1", WORKER_BRANCH, URL);
    (l, head, task)
}

fn reply_texts(l: &Landing, task: &str) -> Vec<String> {
    l.api
        .store
        .pending_replies(task)
        .unwrap()
        .into_iter()
        .map(|reply| reply.text)
        .collect()
}

#[test]
fn a_pull_request_the_worker_reported_is_adopted_and_no_second_one_is_opened() {
    let (l, head, task) = harness();
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head,
            ..view(NUMBER, WORKER_BRANCH)
        },
    );

    l.api.adopt_pull_requests(now());

    let row = l
        .api
        .store
        .pull_request(&task)
        .unwrap()
        .expect("an adopted row");
    assert_eq!(row.number, NUMBER);
    assert_eq!(row.branch, WORKER_BRANCH);
    assert!(row.adopted);
    assert!(l.github.created_pull_requests().is_empty());
    assert!(l.api.store.claims_to_check(10).unwrap().is_empty());
    assert!(reply_texts(&l, &task).is_empty());
}

#[test]
fn a_claim_into_another_base_is_refused_and_the_worker_is_told_why() {
    let (l, head, task) = harness();
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head,
            base_branch: "develop".to_owned(),
            ..view(NUMBER, WORKER_BRANCH)
        },
    );

    l.api.adopt_pull_requests(now());

    assert!(l.api.store.pull_request(&task).unwrap().is_none());
    assert!(l.api.store.claims_to_check(10).unwrap().is_empty());
    let replies = reply_texts(&l, &task);
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert!(
        replies[0].contains("does not target the project's base branch"),
        "{replies:?}"
    );
    assert!(replies[0].contains(URL), "{replies:?}");
}

#[test]
fn a_claim_that_does_not_name_the_worktrees_head_is_refused_with_its_reason() {
    let (l, _head, task) = harness();
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: OTHER.to_owned(),
            ..view(NUMBER, WORKER_BRANCH)
        },
    );

    l.api.adopt_pull_requests(now());

    assert!(l.api.store.pull_request(&task).unwrap().is_none());
    let replies = reply_texts(&l, &task);
    assert!(
        replies
            .iter()
            .any(|text| text.contains("its head commit is not your worktree's HEAD")),
        "{replies:?}"
    );
}

#[test]
fn a_claim_from_a_fork_or_another_repository_is_refused_with_its_reason() {
    let (fork, head, fork_task) = harness();
    fork.github.set_pull_request(
        &fork.repo,
        PullRequestView {
            head_sha: head.clone(),
            same_repository: false,
            ..view(NUMBER, WORKER_BRANCH)
        },
    );
    fork.api.adopt_pull_requests(now());
    assert!(fork.api.store.pull_request(&fork_task).unwrap().is_none());
    assert!(reply_texts(&fork, &fork_task)
        .iter()
        .any(|text| text.contains("its head is in a fork")));

    let (other, head, other_task) = harness();
    other.github.set_pull_request(
        &other.repo,
        PullRequestView {
            head_sha: head,
            url: "https://github.com/other/widgets/pull/7".to_owned(),
            ..view(NUMBER, WORKER_BRANCH)
        },
    );
    other.api.adopt_pull_requests(now());
    assert!(other.api.store.pull_request(&other_task).unwrap().is_none());
    assert!(reply_texts(&other, &other_task)
        .iter()
        .any(|text| text.contains("its URL is not the pull request's own page")));
}

#[test]
fn a_claim_whose_pull_request_is_not_on_the_host_yet_is_checked_again_and_then_refused() {
    let (l, _head, task) = harness();

    l.api.adopt_pull_requests(now());

    assert!(l.api.store.pull_request(&task).unwrap().is_none());
    assert_eq!(l.api.store.claims_to_check(10).unwrap().len(), 1);
    assert!(reply_texts(&l, &task).is_empty());

    l.api
        .adopt_pull_requests(now() + AFTER_THE_PENDING_WINDOW_MS);

    assert!(l.api.store.claims_to_check(10).unwrap().is_empty());
    assert!(reply_texts(&l, &task)
        .iter()
        .any(|text| text.contains("no pull request for that branch was found")));
}

#[test]
fn an_adopted_pull_request_is_read_by_the_poller_while_its_worker_waits() {
    let (l, head, task) = harness();
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head,
            ..view(NUMBER, WORKER_BRANCH)
        },
    );
    l.api.adopt_pull_requests(now());
    l.github.set_head(&l.repo, NUMBER, OTHER);

    l.tick(now());

    let row = l
        .api
        .store
        .pull_request(&task)
        .unwrap()
        .expect("the adopted row");
    assert_eq!(row.head_sha, OTHER);
    assert_eq!(row.branch, WORKER_BRANCH);
}

#[test]
fn a_branch_the_task_did_not_name_is_never_adopted() {
    let (l, head, task) = harness();
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head,
            ..view(NUMBER, BRANCH)
        },
    );

    l.api.adopt_pull_requests(now());

    assert!(l.api.store.pull_request(&task).unwrap().is_none());
    assert!(reply_texts(&l, &task).is_empty());
    assert_eq!(l.api.store.claims_to_check(10).unwrap().len(), 1);
}
