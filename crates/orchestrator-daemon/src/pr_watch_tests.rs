//! The watch of a worker's pull request (DPES-1108). Each test drives watch passes over a real store
//! and `FakeGitHub`, for a worker that opened its pull request, had it adopted, and ended its turn.
//! A message the pass queues is read back as the worker would read it.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use orchestrator_core::assignment_profile::TaskAssignment;
use orchestrator_core::contract::{ExecutionTarget, VerificationPolicy};
use orchestrator_core::landing::{CheckState, PrState};
use orchestrator_core::pr_feedback::{
    Comment, FailedCheck, Feedback, FeedbackFault, PullRequestEvent, Review, ReviewState, Thread,
};
use orchestrator_core::question::MAX_QUESTION_BYTES;
use orchestrator_core::records::Workspace;
use orchestrator_core::task::{Session, SessionState, TaskEvent, TaskState, WaitReason};
use orchestrator_engine::verify::{verify_attempt_bound, Verified};
use orchestrator_git::github::{CheckDetail, GitHubError, PullRequestView};
use orchestrator_git::github_fake::Method;
use orchestrator_ipc::RpcHandler;
use orchestrator_store::{
    CloudPlacement, CloudPrRepair, DecisionQuestion, DeliveryCheck, DeliveryClaim, PullRequestSeen,
    ReplyKind, SessionWindow, SettingsPatch, WatchState,
};
use serde_json::json;

use super::landing_tests::{landing, now, view, Landing, NUMBER};
use super::monitoring::rfc3339;
use super::pr_adopt_tests::{harness, question_with_key, URL, WORKER_BRANCH};
use super::pr_watch::{
    build_message, plain, plan, Cap, Observed, Plan, CANCEL_TASK, CAP_QUESTION_KEY, KEEP_GOING,
    PR_WATCH_INTERVAL_MS, STOP_WATCHING,
};
use orchestrator_store::Store;

const VIEWER: &str = "octo-cat";
const LINK: &str = "https://github.com/acme/widgets/actions/runs/9/job/2";
const OLD: &str = "2026-11-25T09:00:00Z";

/// Adopts the worker's pull request at `head`, with the forge reading as `VIEWER`.
fn watched(l: &Landing, head: &str) {
    l.github.set_viewer(VIEWER);
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head.to_owned(),
            ..view(NUMBER, WORKER_BRANCH)
        },
    );
    l.api.adopt_pull_requests(now());
}

fn set_head(l: &Landing, head: &str, mergeable: Option<bool>) {
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head.to_owned(),
            mergeable,
            ..view(NUMBER, WORKER_BRANCH)
        },
    );
}

fn script(l: &Landing, feedback: Feedback) {
    l.github.set_feedback_all(&l.repo, NUMBER, Ok(feedback));
}

fn feedback(reviews: Vec<Review>, comments: Vec<Comment>, threads: Vec<Thread>) -> Feedback {
    Feedback {
        reviews,
        comments,
        threads,
        complete: true,
    }
}

fn comment(id: &str, author: &str, body: &str, created_at: &str) -> Comment {
    Comment {
        id: id.to_owned(),
        author: Some(author.to_owned()),
        body: body.to_owned(),
        url: format!("{URL}#issuecomment-{id}"),
        created_at: created_at.to_owned(),
    }
}

fn check(name: &str, state: CheckState) -> CheckDetail {
    CheckDetail {
        name: name.to_owned(),
        state,
        link: Some(LINK.to_owned()),
        workflow: Some("CI".to_owned()),
    }
}

/// A timestamp of this moment, in the form GitHub writes, so an item created now falls inside the
/// session that just ended.
fn just_now() -> String {
    rfc3339(now())
}

fn pass(l: &Landing, at: u64) -> usize {
    l.api.pr_watch_tick(at)
}

fn pr_messages(l: &Landing, task: &str) -> Vec<String> {
    l.api
        .store
        .pending_replies(task)
        .unwrap()
        .into_iter()
        .filter(|reply| reply.kind == ReplyKind::PullRequestEvents)
        .map(|reply| reply.text)
        .collect()
}

/// The worker reads its message and resumes, then ends its turn waiting for its pull request.
fn deliver(l: &Landing, task: &str) {
    let replies: Vec<_> = l
        .api
        .store
        .pending_replies(task)
        .unwrap()
        .into_iter()
        .map(|reply| reply.delivery_token())
        .collect();
    let next = l.api.store.get(task).unwrap().sessions.len() + 1;
    let session = format!("{task}-s{next}");
    let attempt = format!("{task}-attempt-1");
    l.api
        .store
        .begin_resume(
            task,
            &Session {
                id: session.clone(),
                attempt_id: attempt.clone(),
                adapter: "codex".into(),
                state: SessionState::Spawning,
            },
            "agent-session-1",
            &replies,
        )
        .unwrap();
    l.api
        .store
        .update_session_state(task, &session, SessionState::Running)
        .unwrap();
    l.api
        .store
        .enter_waiting(task, &attempt, &session, WaitReason::PullRequest, &[])
        .unwrap();
}

#[test]
fn a_failed_check_resumes_the_waiting_worker_once_and_names_the_check() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(&l, feedback(vec![], vec![], vec![]));

    assert_eq!(pass(&l, now()), 1);
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains("Checks failed on head"),
        "{}",
        messages[0]
    );
    assert!(messages[0].contains(r#""ci / test" in workflow "CI" at "https://github.com/acme/widgets/actions/runs/9/job/2""#), "{}", messages[0]);
    assert!(l.api.store.tasks_ready_to_resume().unwrap().contains(&task));

    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert_eq!(
        pr_messages(&l, &task).len(),
        1,
        "an undelivered message is not repeated"
    );
    deliver(&l, &task);
    pass(&l, now() + 2 * PR_WATCH_INTERVAL_MS);
    assert!(
        pr_messages(&l, &task).is_empty(),
        "a failure is reported once for its head"
    );
}

#[test]
fn a_new_review_comment_resumes_the_waiting_worker_once_with_its_text() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(
        &l,
        feedback(
            vec![],
            vec![comment("IC_1", "bob", "Please split this.", OLD)],
            vec![],
        ),
    );

    assert_eq!(pass(&l, now()), 1);
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains(r#"Comment by "bob" at ""#),
        "{}",
        messages[0]
    );
    assert!(
        messages[0].contains(r#""Please split this.""#),
        "{}",
        messages[0]
    );
    assert!(messages[0].contains(&format!("{URL}#issuecomment-IC_1")));

    deliver(&l, &task);
    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert!(
        pr_messages(&l, &task).is_empty(),
        "a settled comment wakes nothing"
    );
}

#[test]
fn a_conflict_resumes_the_waiting_worker_once_and_names_the_base_branch() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_head(&l, &head, Some(false));
    script(&l, feedback(vec![], vec![], vec![]));

    assert_eq!(pass(&l, now()), 1);
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains(&format!(
            r#"does not merge into base "main" at head {head}."#
        )),
        "{}",
        messages[0]
    );

    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert_eq!(
        pr_messages(&l, &task).len(),
        1,
        "a conflict is reported once per head"
    );
}

#[test]
fn two_events_in_one_pass_make_one_message() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(
        &l,
        feedback(
            vec![],
            vec![comment("IC_1", "bob", "Also rename it.", OLD)],
            vec![],
        ),
    );

    pass(&l, now());
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("Checks failed on head"));
    assert!(messages[0].contains(r#""Also rename it.""#));
}

#[test]
fn pending_checks_wake_nothing_until_every_check_of_the_head_has_finished() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![
            check("ci / build", CheckState::Pending),
            check("ci / test", CheckState::Failed),
        ],
    );
    script(&l, feedback(vec![], vec![], vec![]));

    pass(&l, now());
    assert!(
        pr_messages(&l, &task).is_empty(),
        "a pending check holds the report"
    );

    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![
            check("ci / build", CheckState::Passed),
            check("ci / test", CheckState::Failed),
        ],
    );
    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert_eq!(pr_messages(&l, &task).len(), 1);
}

#[test]
fn the_workers_own_posts_inside_its_session_wake_nothing() {
    let (l, head, task) = harness();
    watched(&l, &head);
    let own = just_now();
    script(
        &l,
        feedback(
            vec![Review {
                id: "PRR_own".into(),
                reviewer: Some(VIEWER.into()),
                state: ReviewState::Commented,
                body: "Pushed the fix.".into(),
                url: format!("{URL}#pullrequestreview-own"),
                submitted_at: Some(own.clone()),
            }],
            vec![comment("IC_own", VIEWER, "Thanks, fixed.", &own)],
            vec![Thread {
                id: "PRRT_1".into(),
                path: "src/lib.rs".into(),
                line: Some(4),
                is_outdated: false,
                url: format!("{URL}#discussion_r1"),
                comments: vec![comment("PRRC_own", VIEWER, "Done.", &own)],
            }],
        ),
    );

    assert_eq!(pass(&l, now()), 1);
    assert!(
        pr_messages(&l, &task).is_empty(),
        "the worker's replies never wake it"
    );
    assert_eq!(l.api.store.handled_item_keys(&task).unwrap().len(), 3);
}

#[test]
fn an_edit_to_a_settled_item_wakes_nothing() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(
        &l,
        feedback(
            vec![],
            vec![comment("IC_1", "bob", "First version.", OLD)],
            vec![],
        ),
    );
    pass(&l, now());
    deliver(&l, &task);

    script(
        &l,
        feedback(
            vec![],
            vec![comment("IC_1", "bob", "Edited version.", OLD)],
            vec![],
        ),
    );
    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert!(
        pr_messages(&l, &task).is_empty(),
        "an edit keeps the item's id and wakes nothing"
    );
}

#[test]
fn a_human_and_a_bot_review_both_wake_the_waiting_worker() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(
        &l,
        feedback(
            vec![Review {
                id: "PRR_bot".into(),
                reviewer: Some("pr-review-bot".into()),
                state: ReviewState::ChangesRequested,
                body: "Missing a test for the empty case.".into(),
                url: format!("{URL}#pullrequestreview-bot"),
                submitted_at: Some(OLD.into()),
            }],
            vec![],
            vec![],
        ),
    );

    pass(&l, now());
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains(r#"Changes requested by "pr-review-bot""#),
        "{}",
        messages[0]
    );
}

#[test]
fn a_comment_from_the_same_account_outside_the_workers_session_wakes_it() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(
        &l,
        feedback(
            vec![],
            vec![comment(
                "IC_user",
                VIEWER,
                "Please also update the docs.",
                OLD,
            )],
            vec![],
        ),
    );

    pass(&l, now());
    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("Please also update the docs."));
}

#[test]
fn a_pass_queues_a_resume_and_starts_nothing_itself() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(&l, feedback(vec![], vec![], vec![]));

    pass(&l, now());
    assert_eq!(pr_messages(&l, &task).len(), 1);
    assert_eq!(l.api.store.get(&task).unwrap().state, TaskState::Waiting);
    assert_eq!(
        l.api.store.running_attempts().unwrap().len(),
        0,
        "the scheduler starts the resume, not the watch"
    );
}

#[test]
fn a_failed_read_queues_nothing_and_is_tried_again_at_the_interval() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_feedback_all(
        &l.repo,
        NUMBER,
        Err(FeedbackFault::Other {
            message: "unreadable".into(),
        }),
    );
    assert_eq!(pass(&l, now()), 1);
    assert!(pr_messages(&l, &task).is_empty());

    script(
        &l,
        feedback(
            vec![],
            vec![comment("IC_1", "bob", "Now readable.", OLD)],
            vec![],
        ),
    );
    assert_eq!(
        pass(&l, now() + 1),
        0,
        "the task is not due before its interval"
    );
    assert_eq!(pass(&l, now() + PR_WATCH_INTERVAL_MS), 1);
    assert_eq!(pr_messages(&l, &task).len(), 1);
}

#[test]
fn a_rate_limit_pauses_the_watch_for_the_cap() {
    let (l, head, _task) = harness();
    watched(&l, &head);
    l.github.set_feedback_all(
        &l.repo,
        NUMBER,
        Err(FeedbackFault::RateLimited { reset_at_ms: None }),
    );
    assert_eq!(pass(&l, now()), 1);
    assert_eq!(
        pass(&l, now() + 1),
        0,
        "the watch is paused after a rate limit"
    );
    assert_eq!(
        pass(
            &l,
            now() + orchestrator_core::pr_feedback::BACKOFF_CAP_MS + 1
        ),
        1
    );
}

#[test]
fn a_task_that_does_not_wait_for_its_pull_request_is_not_read() {
    let l = super::landing_tests::landing();
    script(&l, feedback(vec![], vec![], vec![]));
    assert_eq!(pass(&l, now()), 0);
    assert!(l.github.feedback_calls().is_empty());
}

fn plan_with(view: &PullRequestView, checks: &[CheckDetail], reported: Option<&str>) -> Plan {
    let empty = feedback(vec![], vec![], vec![]);
    plan(&Observed {
        view,
        checks,
        feedback: &empty,
        viewer: VIEWER,
        windows: &[],
        handled: &BTreeSet::new(),
        ci_reported: reported,
        conflict_reported: None,
    })
}

#[test]
fn the_items_a_worker_wrote_inside_a_session_are_settled_and_the_rest_are_not() {
    let head = "0123456789abcdef0123456789abcdef01234567";
    let pr = PullRequestView {
        head_sha: head.to_owned(),
        ..view(NUMBER, WORKER_BRANCH)
    };
    let windows = vec![SessionWindow {
        starts_at: "2026-11-30T08:58:00Z".into(),
        ends_at: "2026-11-30T09:02:00Z".into(),
    }];
    let feedback = feedback(
        vec![],
        vec![
            comment("IC_own", VIEWER, "Inside.", "2026-11-30T09:00:30Z"),
            comment("IC_later", VIEWER, "Afterwards.", "2026-11-30T10:00:00Z"),
            comment(
                "IC_other",
                "bob",
                "Inside, not theirs.",
                "2026-11-30T09:00:30Z",
            ),
        ],
        vec![],
    );
    let handled = BTreeSet::new();
    let plan = plan(&Observed {
        view: &pr,
        checks: &[],
        feedback: &feedback,
        viewer: VIEWER,
        windows: &windows,
        handled: &handled,
        ci_reported: None,
        conflict_reported: None,
    });
    assert_eq!(plan.absorbed, BTreeSet::from(["comment:IC_own".to_owned()]));
    let reported: Vec<_> = plan
        .events
        .iter()
        .filter_map(PullRequestEvent::item_key)
        .collect();
    assert_eq!(reported, ["comment:IC_later", "comment:IC_other"]);
}

#[test]
fn a_failed_head_is_reported_once_and_never_while_a_check_runs() {
    let head = "0123456789abcdef0123456789abcdef01234567";
    let pr = PullRequestView {
        head_sha: head.to_owned(),
        ..view(NUMBER, WORKER_BRANCH)
    };
    let failing = vec![check("ci / test", CheckState::Failed)];
    let expected = PullRequestEvent::ChecksFailed {
        head_sha: head.to_owned(),
        checks: vec![FailedCheck {
            name: "ci / test".to_owned(),
            workflow: Some("CI".to_owned()),
            link: Some(LINK.to_owned()),
        }],
        more: 0,
    };
    assert_eq!(plan_with(&pr, &failing, None).events, vec![expected]);
    assert!(plan_with(&pr, &failing, Some(head)).events.is_empty());
    let still_running = vec![
        check("ci / test", CheckState::Failed),
        check("ci / build", CheckState::Pending),
    ];
    assert!(plan_with(&pr, &still_running, None).events.is_empty());
}

#[test]
fn a_message_key_is_the_same_for_the_same_events_and_fits_its_column() {
    let head = "0123456789abcdef0123456789abcdef01234567";
    let events = vec![PullRequestEvent::ChecksFailed {
        head_sha: head.to_owned(),
        checks: vec![FailedCheck {
            name: "ci / test".to_owned(),
            workflow: None,
            link: None,
        }],
        more: 0,
    }];
    let first = build_message("t-1", head, &events).expect("a message");
    let second = build_message("t-1", head, &events).expect("a message");
    assert_eq!(first.key, second.key);
    assert!(
        first.key.starts_with(&format!("pr:t-1:{head}:")),
        "{}",
        first.key
    );
    let long_task = "t".repeat(200);
    let long = build_message(&long_task, head, &events).expect("a message");
    assert!(long.key.len() <= 160, "{}", long.key);
    assert_eq!(first.ci_sha.as_deref(), Some(head));
    let review_only = build_message(
        "t-1",
        head,
        &[PullRequestEvent::Comment {
            id: "IC_1".to_owned(),
            author: Some("bob".to_owned()),
            body: "Please split this.".to_owned(),
            url: format!("{URL}#issuecomment-IC_1"),
        }],
    )
    .expect("a message");
    assert!(
        review_only.key.starts_with(&format!("pr:t-1:{head}:")),
        "a review-only message keys on the pull request's head: {}",
        review_only.key
    );
    assert_eq!(review_only.ci_sha, None);
}

/// A commit id of forty of one character, for a head the watch reads in turn.
fn sha(digit: char) -> String {
    digit.to_string().repeat(40)
}

fn set_caps(l: &Landing, per_check: u32, per_pull_request: u32) {
    l.api
        .store
        .update_orchestrator_settings(&SettingsPatch {
            pr_resume_max_per_check: Some(per_check),
            pr_resume_max_per_pr: Some(per_pull_request),
            ..SettingsPatch::default()
        })
        .unwrap();
}

/// Reads a head on which the check `ci / test` failed, at `at`.
fn fail_at(l: &Landing, head: &str, at: u64) -> usize {
    set_head(l, head, None);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    pass(l, at)
}

fn answer(l: &Landing, question: &DecisionQuestion, label: &str, key: &str) {
    l.api
        .dispatch(
            "decisions.answer",
            json!({
                "question_id": question.id,
                "answer": label,
                "idempotency_key": key
            }),
        )
        .unwrap();
}

/// Resumes the worker on the first comment, then lets a second comment arrive over a per-pull-request
/// cap of one, so the second pass stops the watch.
fn capped_by_a_second_comment(l: &Landing, task: &str) {
    script(
        l,
        feedback(vec![], vec![comment("IC_1", "bob", "First.", OLD)], vec![]),
    );
    assert_eq!(pass(l, now()), 1);
    deliver(l, task);
    script(
        l,
        feedback(
            vec![],
            vec![
                comment("IC_1", "bob", "First.", OLD),
                comment("IC_2", "bob", "Second.", OLD),
            ],
            vec![],
        ),
    );
    pass(l, now() + PR_WATCH_INTERVAL_MS);
}

fn cloud_repair_fixture(l: &Landing, head: &str, at: u64) -> String {
    cloud_repair_fixture_with_check(l, head, at, &[])
}

fn cloud_repair_fixture_with_check(l: &Landing, head: &str, at: u64, check: &[&str]) -> String {
    let store = &l.api.store;
    let mut defaults = store.project_defaults(&l.project).unwrap().unwrap();
    defaults.cloud_execution = true;
    defaults.base_branch = Some("main".into());
    if !check.is_empty() {
        defaults.checks = vec![check.iter().map(|arg| (*arg).to_owned()).collect()];
    }
    store.set_project_defaults(&defaults).unwrap();
    store
        .update_orchestrator_settings(&SettingsPatch {
            cloud_first: Some(true),
            autonomous_actions: Some(true),
            auto_create_pull_requests: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    let mut contract = store.get(&l.task).unwrap().contract;
    contract.id = "cloud-parent".into();
    if !check.is_empty() {
        contract.verification = VerificationPolicy::Commands {
            commands: defaults.checks,
        };
    }
    let assignment = crate::base_resolver::test_assignment(&contract);
    let task = contract.id.clone();
    store
        .create_from_orchestrator(&contract, &assignment)
        .unwrap();
    store.transition(&task, TaskEvent::Admit).unwrap();
    assert!(store
        .place_on_cloud(&task, &CloudPlacement::cloud_first(head.into()))
        .unwrap());
    assert!(store
        .record_delivery_repository(&task, &l.repo.to_string())
        .unwrap());
    store.ensure_cloud_request(&task, "parent-request").unwrap();
    store.start_cloud_run(&task, "parent-run").unwrap();
    store
        .record_delivery_claim(
            &task,
            &DeliveryClaim {
                branch: WORKER_BRANCH.into(),
                pushed_sha: head.into(),
                opened_pr: None,
            },
        )
        .unwrap();
    store
        .settle_delivery_check(&task, DeliveryCheck::Verified, 0)
        .unwrap();
    store
        .record_cloud_candidate(&task, "parent-run", head)
        .unwrap();
    store
        .transition(&task, TaskEvent::VerificationNotRun)
        .unwrap();
    let seen = PullRequestSeen {
        task_id: task.clone(),
        project_id: l.project.clone(),
        number: NUMBER,
        branch: WORKER_BRANCH.into(),
        base_branch: "main".into(),
        state: PrState::Open,
        head_sha: head.into(),
        mergeable: Some(true),
        checks: Vec::new(),
        title: "Cloud-delivered change".into(),
        merged_at: None,
        closed_at: None,
    };
    store
        .observe_pull_request(&seen, at.try_into().unwrap())
        .unwrap();
    store
        .bind_pull_request_repo(&task, l.repo.owner(), l.repo.name())
        .unwrap();

    l.github.set_viewer(VIEWER);
    set_head(l, head, Some(true));
    script(
        l,
        feedback(vec![], vec![comment("IC_1", "bob", "First.", OLD)], vec![]),
    );
    assert_eq!(pass(l, at), 1);
    task
}

fn admit_cloud_repair(l: &Landing, task: &str, head: &str) -> CloudPrRepair {
    let store = &l.api.store;
    let [pending]: [_; 1] = store
        .cloud_pr_repair_messages(0, 4)
        .unwrap()
        .try_into()
        .unwrap();
    let repair = CloudPrRepair {
        task_id: "repair-child".into(),
        parent_id: task.into(),
        message_id: pending.message_id,
        repository: l.repo.to_string(),
        number: NUMBER,
        branch: WORKER_BRANCH.into(),
        head_sha: head.into(),
        base_branch: "main".into(),
        merge_from_sha: None,
    };
    let parent = store.get(task).unwrap();
    let profile = parent.assignment.unwrap().profile();
    let mut contract = parent.contract;
    contract.id = repair.task_id.clone();
    contract.parent_id = Some(task.into());
    contract.execution_target = Some(ExecutionTarget::Cloud);
    let assignment = TaskAssignment::provisional(profile, &contract, head).unwrap();
    assert!(store
        .queue_cloud_pr_repair(&repair, &contract, &assignment, 4)
        .unwrap());
    repair
}

fn finish_cloud_repair(l: &Landing, repair: &CloudPrRepair, candidate: &str) {
    let store = &l.api.store;
    store
        .ensure_cloud_request(&repair.task_id, "repair-request")
        .unwrap();
    store
        .start_cloud_run(&repair.task_id, "repair-run")
        .unwrap();
    store
        .record_cloud_candidate(&repair.task_id, "repair-run", candidate)
        .unwrap();
    store
        .transition(&repair.task_id, TaskEvent::VerificationNotRun)
        .unwrap();
}

#[test]
fn a_saved_repair_rechecks_current_authorization_before_each_replay() {
    use super::cloud::{LaunchFailure, Uploader};
    use orchestrator_cloud::{submit, Error as CloudError};
    use orchestrator_core::execution_guard::CloudRefusal;

    struct NeverSend;
    impl Uploader for NeverSend {
        fn upload(&self, _: &submit::SubmitRequest) -> Result<serde_json::Value, CloudError> {
            panic!("a revoked repair must not send")
        }
        fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
            panic!("a replay must not reselect its source")
        }
    }

    let mut l = landing();
    l.api.config.cloud = crate::executor::CloudConfig {
        origin: Some("https://control.example.invalid".into()),
        invoker: Some("invoker@project.iam.gserviceaccount.com".into()),
        bucket: Some("bucket-one".into()),
    };
    let head = sha('a');
    let parent = cloud_repair_fixture(&l, &head, now());
    let repair = admit_cloud_repair(&l, &parent, &head);
    let stored = "018f0000-0000-7000-8000-000000000001";
    l.api
        .store
        .ensure_cloud_request(&repair.task_id, stored)
        .unwrap();
    let archive = l.data.path().join("source.tar");
    std::fs::write(&archive, b"source").unwrap();
    let export = orchestrator_cloud::source::SourceExport {
        base_sha: head,
        source_digest: "b".repeat(64),
        task_digest: "c".repeat(64),
        archive_path: archive.clone(),
        archive_sha256: format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(b"source")),
        archive_size: 6,
    };
    let request = submit::SubmitRequest {
        source: submit::SubmitSource::Reference {
            repository: repair.repository.clone(),
            export,
            publication: submit::ReferencePublication::CandidateOnly {
                merge_from_sha: None,
            },
        },
        target: "target-one".into(),
        harness: "deepagents".into(),
        model: "gemini-3.8-flash".into(),
        thinking: "low".into(),
        toolchain_profile: "profile-one".into(),
        max_runtime_seconds: 60,
        task_id: repair.task_id.clone(),
        workflow_correlation: repair.task_id.clone(),
        origin_repository: repair.repository.clone(),
        managed_assignment: Some(submit::ManagedAssignment {
            target_branch: repair.base_branch.clone(),
            delivery_mode: "no-mistakes".into(),
            helper_allowance: vec![],
        }),
        assignment_id: None,
        request_uuid: Some(stored.into()),
        requester: None,
        dependencies: None,
    };
    super::cloud::save_replay(l.data.path(), l.repo_dir.path(), &request, None).unwrap();
    l.api
        .store
        .set_cloud_outcome_unknown(&repair.task_id, true)
        .unwrap();
    assert!(super::cloud::check_saved_repair(&l.api.store, &repair.task_id, &request).is_ok());
    l.api
        .store
        .update_orchestrator_settings(&SettingsPatch {
            autonomous_actions: Some(false),
            ..SettingsPatch::default()
        })
        .unwrap();
    assert!(matches!(
        super::cloud::check_saved_repair(&l.api.store, &repair.task_id, &request),
        Err(LaunchFailure::Refused(CloudRefusal::RepairPaused))
    ));
    let params = serde_json::from_value(json!({"task_id": repair.task_id})).unwrap();
    assert!(
        matches!(l.api.submit_cloud_run_for_task_with(&params, || Ok(NeverSend)),
        Err(orchestrator_ipc::RpcError::InvalidParamsDetail(reason)) if reason == "cloud_repair_paused")
    );
    let task = l.api.store.get(&repair.task_id).unwrap();
    assert!(matches!(
        super::cloud::launch(
            &l.api.store,
            &l.api.config,
            &repair.task_id,
            &task,
            None,
            || Ok(NeverSend)
        ),
        Err(LaunchFailure::Refused(CloudRefusal::RepairPaused))
    ));
    super::cloud::submit_cloud_run_with(&l.api.store, &l.api.config, &repair.task_id, || {
        Ok(NeverSend)
    });
    assert_eq!(
        l.api.store.get(&repair.task_id).unwrap().state,
        TaskState::Queued
    );
    assert_eq!(
        l.api
            .store
            .cloud_request_uuid(&repair.task_id)
            .unwrap()
            .as_deref(),
        Some(stored)
    );
    assert!(l.api.store.cloud_outcome_unknown(&repair.task_id).unwrap());
    l.api
        .store
        .update_orchestrator_settings(&SettingsPatch {
            autonomous_actions: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    l.api
        .stop_pr_watch_for_user(&parent, NUMBER, now())
        .unwrap();
    assert!(super::cloud::check_saved_repair(&l.api.store, &repair.task_id, &request).is_err());
    assert!(l
        .api
        .submit_cloud_run_for_task_with(&params, || Ok(NeverSend))
        .is_err());
    let task = l.api.store.get(&repair.task_id).unwrap();
    assert!(super::cloud::launch(
        &l.api.store,
        &l.api.config,
        &repair.task_id,
        &task,
        None,
        || Ok(NeverSend)
    )
    .is_err());
}

#[test]
fn the_cloud_watch_caps_the_next_batch_only_after_the_first_repair_settles() {
    let l = landing();
    let at = now();
    let head = sha('a');
    set_caps(&l, 3, 1);
    let task = cloud_repair_fixture(&l, &head, at);
    script(
        &l,
        feedback(
            vec![],
            vec![
                comment("IC_1", "bob", "First.", OLD),
                comment("IC_2", "bob", "Second.", OLD),
            ],
            vec![],
        ),
    );

    pass(&l, at + PR_WATCH_INTERVAL_MS);
    assert!(question_with_key(&l, CAP_QUESTION_KEY).is_none());
    let repair = admit_cloud_repair(&l, &task, &head);
    pass(&l, at + 2 * PR_WATCH_INTERVAL_MS);
    assert!(question_with_key(&l, CAP_QUESTION_KEY).is_none());
    assert!(l.api.store.cloud_pr_repair_authorized(&repair).unwrap());

    assert!(l
        .api
        .store
        .settle_cloud_pr_repair(&repair.task_id, "unchanged")
        .unwrap());
    pass(&l, at + 3 * PR_WATCH_INTERVAL_MS);
    let cap = question_with_key(&l, CAP_QUESTION_KEY).unwrap();
    assert_eq!(cap.task_id.as_deref(), Some(task.as_str()));
    let watch = l.api.store.pull_request_watch(&task).unwrap().unwrap();
    assert_eq!(watch.resumes_total, 1);
}

#[test]
fn pause_and_stop_revoke_publication_before_the_claim() {
    let l = landing();
    let head = sha('a');
    let task = cloud_repair_fixture(&l, &head, now());
    let repair = admit_cloud_repair(&l, &task, &head);
    let store = &l.api.store;
    let candidate = sha('b');
    finish_cloud_repair(&l, &repair, &candidate);

    for (key, patch) in [
        ("pause-cloud-repair", json!({"work_paused": true})),
        (
            "disable-cloud-publication",
            json!({"work_paused": false, "auto_create_pull_requests": false}),
        ),
    ] {
        let mut request = patch;
        request["idempotency_key"] = json!(key);
        l.api.dispatch("settings.set", request).unwrap();
        assert!(!store
            .claim_cloud_pr_repair_publication(&repair, &candidate)
            .unwrap());
    }
    l.api
        .dispatch(
            "settings.set",
            json!({
                "idempotency_key": "reenable-cloud-publication",
                "auto_create_pull_requests": true,
            }),
        )
        .unwrap();

    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();
    assert!(!store
        .claim_cloud_pr_repair_publication(&repair, &candidate)
        .unwrap());
    let watch = store.pull_request_watch(&task).unwrap().unwrap();
    assert_eq!(watch.watch_state, WatchState::Stopped);
}

#[test]
fn a_publication_claim_keeps_one_exact_candidate_when_the_watch_stops() {
    let l = landing();
    let head = sha('a');
    let task = cloud_repair_fixture(&l, &head, now());
    let repair = admit_cloud_repair(&l, &task, &head);
    let store = &l.api.store;
    let candidate = sha('b');
    finish_cloud_repair(&l, &repair, &candidate);

    assert!(store
        .claim_cloud_pr_repair_publication(&repair, &candidate)
        .unwrap());
    assert!(!store
        .claim_cloud_pr_repair_publication(&repair, &sha('c'))
        .unwrap());
    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();
    assert_eq!(
        store
            .cloud_pr_repair_publication_claim(&repair.task_id)
            .unwrap(),
        Some(candidate)
    );
}

#[test]
fn a_recovered_publication_claim_stops_the_watch_when_the_write_cannot_be_confirmed() {
    let l = landing();
    let at = now();
    let head = sha('a');
    let task = cloud_repair_fixture(&l, &head, at);
    let repair = admit_cloud_repair(&l, &task, &head);
    let candidate = sha('b');
    let store = &l.api.store;
    finish_cloud_repair(&l, &repair, &candidate);
    assert!(store
        .claim_cloud_pr_repair_publication(&repair, &candidate)
        .unwrap());

    l.api.cloud_pr_repair_pass();
    let watch = store.pull_request_watch(&task).unwrap().unwrap();
    assert_eq!(watch.watch_state, WatchState::Stopped);
    assert!(watch.stopped_reason.unwrap().contains("could not confirm"));
    assert!(store.open_cloud_pr_repairs("", 4).unwrap().is_empty());
}

#[test]
fn a_recovered_publication_claim_checks_the_exact_candidate_even_while_paused() {
    let l = landing();
    let at = now();
    let head = sha('a');
    let task = cloud_repair_fixture(&l, &head, at);
    let repair = admit_cloud_repair(&l, &task, &head);
    let candidate = sha('b');
    let store = &l.api.store;
    finish_cloud_repair(&l, &repair, &candidate);
    assert!(store
        .claim_cloud_pr_repair_publication(&repair, &candidate)
        .unwrap());
    store
        .update_orchestrator_settings(&SettingsPatch {
            work_paused: Some(true),
            ..SettingsPatch::default()
        })
        .unwrap();
    set_head(&l, &candidate, Some(true));

    l.api.cloud_pr_repair_pass();
    assert!(store.open_cloud_pr_repairs("", 4).unwrap().is_empty());
    let watch = store.pull_request_watch(&task).unwrap().unwrap();
    assert_eq!(watch.watch_state, WatchState::Active);
}

const WHITESPACE_CHECK: &[&str] = &["git", "diff", "--check"];
const GITHUB_ORIGIN: &str = "https://github.com/acme/widgets.git";

fn repair_git(repo: &Path, args: &[&str]) -> String {
    let output = orchestrator_git::slot_git_command(repo)
        .args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.test",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

struct RepairRepository {
    landing: Landing,
    origin: tempfile::TempDir,
}

impl RepairRepository {
    fn new() -> Self {
        let landing = landing();
        let origin = tempfile::tempdir().unwrap();
        repair_git(origin.path(), &["init", "--bare", "-q", "-b", "main"]);
        repair_git(
            landing.repo_dir.path(),
            &["remote", "add", "origin", GITHUB_ORIGIN],
        );
        Self { landing, origin }
    }

    fn git(&self, args: &[&str]) -> String {
        repair_git(self.landing.repo_dir.path(), args)
    }

    fn commit(&self, path: &str, contents: &str) -> String {
        let target = self.landing.repo_dir.path().join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, contents).unwrap();
        self.git(&["add", "--", path]);
        self.git(&["commit", "-qm", "Update"]);
        self.git(&["rev-parse", "HEAD"])
    }

    fn put(&self, sha: &str, branch: &str) {
        self.git(&[
            "push",
            "--no-verify",
            "--",
            self.origin.path().to_str().unwrap(),
            &format!("{sha}:refs/heads/{branch}"),
        ]);
    }

    fn remote_head(&self, branch: &str) -> String {
        repair_git(
            self.origin.path(),
            &["rev-parse", &format!("refs/heads/{branch}")],
        )
    }

    fn parent(&self, head: &str, base: &str, check: &[&str]) -> String {
        self.put(base, "main");
        self.put(head, WORKER_BRANCH);
        cloud_repair_fixture_with_check(&self.landing, head, now(), check)
    }

    fn pass(&self, grant_ready: bool) {
        self.landing.api.cloud_pr_repair_pass_with_endpoint(
            |validated| {
                assert_eq!(validated, GITHUB_ORIGIN);
                self.origin.path().to_str().unwrap().to_owned()
            },
            || grant_ready,
        );
    }

    fn admitted(&self) -> CloudPrRepair {
        let [repair]: [_; 1] = self
            .landing
            .api
            .store
            .open_cloud_pr_repairs("", 4)
            .unwrap()
            .try_into()
            .expect("one repair admitted by the pass");
        repair
    }

    fn verify(&self, repair: &CloudPrRepair, candidate: &str) -> Verified {
        let store = &self.landing.api.store;
        store
            .ensure_cloud_request(&repair.task_id, "repair-request")
            .unwrap();
        store
            .start_cloud_run(&repair.task_id, "repair-run")
            .unwrap();
        let attempt = store
            .record_cloud_candidate(&repair.task_id, "repair-run", candidate)
            .unwrap();

        let branch = format!("agent/{}", repair.task_id);
        let checkout = self.landing.data.path().join("repair-checkout");
        self.git(&[
            "worktree",
            "add",
            "-q",
            "-b",
            &branch,
            checkout.to_str().unwrap(),
            candidate,
        ]);
        store
            .add_workspace(&Workspace {
                id: "repair-workspace-1".into(),
                task_id: repair.task_id.clone(),
                path: checkout.to_str().unwrap().to_owned(),
                branch,
                base_commit: repair.head_sha.clone(),
            })
            .unwrap();
        verify_attempt_bound(
            store,
            &repair.task_id,
            &attempt,
            Some(candidate),
            &AtomicBool::new(false),
            None,
        )
        .unwrap()
    }

    fn verify_passed(&self, repair: &CloudPrRepair, candidate: &str) {
        let result = self.verify(repair, candidate);
        assert!(matches!(result, Verified::Passed { .. }), "{result:?}");
    }

    fn assert_outcome(&self, parent: &str, candidate: &str, outcome: &str) {
        let store = &self.landing.api.store;
        assert!(store.open_cloud_pr_repairs("", 4).unwrap().is_empty());
        let events = store.task_events_after(parent, 0, 500).unwrap();
        let kinds: Vec<_> = events
            .iter()
            .filter_map(|event| {
                let kind = event.kind.strip_prefix("delivery.cloud_pr_repair_")?;
                assert_eq!(event.payload["candidate_commit"], candidate);
                Some(kind)
            })
            .collect();
        if outcome == "published" {
            assert_eq!(kinds, ["claimed", "published"]);
        } else {
            assert_eq!(kinds, [outcome]);
        }
    }

    fn assert_watch(&self, parent: &str, state: WatchState, reason: &str) {
        let watch = self
            .landing
            .api
            .store
            .pull_request_watch(parent)
            .unwrap()
            .unwrap();
        assert_eq!(watch.watch_state, state);
        let actual = watch.stopped_reason.as_deref().unwrap_or_default();
        assert!(actual.contains(reason), "watch reason was {actual:?}");
    }
}

#[test]
fn a_fresh_verified_repair_publishes_once_after_a_temporary_forge_outage() {
    let repo = RepairRepository::new();
    let head = repo.commit("code.txt", "before\n");
    let parent = repo.parent(&head, &head, WHITESPACE_CHECK);
    repo.pass(true);
    let repair = repo.admitted();
    let candidate = repo.commit("code.txt", "after\n");
    repo.verify_passed(&repair, &candidate);
    let l = &repo.landing;
    l.github.fail_next(Method::View, GitHubError::Timeout);

    repo.pass(true);

    assert_eq!(repo.remote_head(WORKER_BRANCH), head);
    assert_eq!(repo.admitted(), repair);
    assert_eq!(
        l.api
            .store
            .cloud_pr_repair_publication_claim(&repair.task_id)
            .unwrap(),
        None
    );
    repo.assert_watch(&parent, WatchState::Active, "waiting for GitHub");

    repo.pass(true);
    repo.pass(true);

    assert_eq!(repo.remote_head(WORKER_BRANCH), candidate);
    assert_eq!(repo.remote_head("main"), head);
    repo.assert_outcome(&parent, &candidate, "published");
    let watch = l.api.store.pull_request_watch(&parent).unwrap().unwrap();
    assert_eq!(watch.stopped_reason, None);
}

#[test]
fn verified_repairs_with_protected_edits_or_opaque_verification_stay_in_review() {
    for (path, check) in [
        (".github/workflows/ci.yml", WHITESPACE_CHECK),
        ("code.txt", &["git", "status", "--short"][..]),
    ] {
        let repo = RepairRepository::new();
        let head = repo.commit("code.txt", "before\n");
        let parent = repo.parent(&head, &head, check);
        repo.pass(true);
        let repair = repo.admitted();
        let candidate = repo.commit(path, "after\n");
        repo.verify_passed(&repair, &candidate);

        repo.pass(true);

        assert_eq!(repo.remote_head(WORKER_BRANCH), head, "{path}");
        repo.assert_watch(
            &parent,
            WatchState::Stopped,
            "verification inputs may differ",
        );
        repo.assert_outcome(&parent, &candidate, "failed");
    }
}

#[test]
fn a_succeeded_repair_without_admitted_verification_evidence_does_not_publish() {
    let repo = RepairRepository::new();
    let head = repo.commit("code.txt", "before\n");
    let parent = repo.parent(&head, &head, &[]);
    repo.pass(true);
    let repair = repo.admitted();
    let candidate = repo.commit("code.txt", "after\n");
    let result = repo.verify(&repair, &candidate);
    assert!(matches!(result, Verified::NotRun { .. }), "{result:?}");

    repo.pass(true);

    assert_eq!(repo.remote_head(WORKER_BRANCH), head);
    repo.assert_watch(&parent, WatchState::Stopped, "Cloud repair failed");
    repo.assert_outcome(&parent, &candidate, "failed");
}

#[test]
fn a_verified_repair_cannot_publish_if_the_forge_head_moves_after_the_first_read() {
    let repo = RepairRepository::new();
    let head = repo.commit("code.txt", "before\n");
    let parent = repo.parent(&head, &head, WHITESPACE_CHECK);
    repo.pass(true);
    let repair = repo.admitted();
    let candidate = repo.commit("code.txt", "after\n");
    repo.verify_passed(&repair, &candidate);
    let l = &repo.landing;
    l.github
        .move_head_after_next_view(&l.repo, NUMBER, &sha('f'));

    repo.pass(true);

    assert_eq!(repo.remote_head(WORKER_BRANCH), head);
    repo.assert_watch(&parent, WatchState::Stopped, "no longer matches");
    repo.assert_outcome(&parent, &candidate, "stale");
}

#[test]
fn unavailable_repair_access_holds_admission_then_retries_the_same_message() {
    let repo = RepairRepository::new();
    let head = repo.commit("code.txt", "before\n");
    let parent = repo.parent(&head, &head, WHITESPACE_CHECK);
    let store = &repo.landing.api.store;
    let pending = store.cloud_pr_repair_messages(0, 4).unwrap();

    repo.pass(false);

    assert!(store.open_cloud_pr_repairs("", 4).unwrap().is_empty());
    assert_eq!(store.cloud_pr_repair_messages(0, 4).unwrap(), pending);
    repo.assert_watch(
        &parent,
        WatchState::Active,
        "waiting for GitHub repair access",
    );

    repo.pass(true);

    assert_eq!(repo.admitted().message_id, pending[0].message_id);
    let watch = store.pull_request_watch(&parent).unwrap().unwrap();
    assert_eq!(watch.stopped_reason, None);
}

#[test]
fn a_changed_pull_request_target_stops_admission_instead_of_holding_it() {
    let repo = RepairRepository::new();
    let head = repo.commit("code.txt", "before\n");
    let parent = repo.parent(&head, &head, WHITESPACE_CHECK);
    let l = &repo.landing;
    l.github.set_pull_request(
        &l.repo,
        PullRequestView {
            head_sha: head,
            base_branch: "release".into(),
            ..view(NUMBER, WORKER_BRANCH)
        },
    );

    repo.pass(true);

    assert!(l.api.store.open_cloud_pr_repairs("", 4).unwrap().is_empty());
    repo.assert_watch(&parent, WatchState::Stopped, "pull request target changed");
}

#[test]
fn a_conflict_repair_uses_the_base_pinned_at_admission_and_refuses_an_advanced_base() {
    for advance_base in [false, true] {
        let repo = RepairRepository::new();
        let root = repo.commit("conflict.txt", "common\n");
        let base = repo.commit("conflict.txt", "base\n");
        repo.git(&["checkout", "--detach", &root]);
        let head = repo.commit("conflict.txt", "head\n");
        let parent = repo.parent(&head, &base, WHITESPACE_CHECK);
        set_head(&repo.landing, &head, Some(false));

        repo.pass(true);

        let repair = repo.admitted();
        assert_eq!(repair.merge_from_sha.as_deref(), Some(base.as_str()));
        repo.commit("conflict.txt", "resolved\n");
        let tree = repo.git(&["write-tree"]);
        let candidate = repo.git(&[
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-p",
            &base,
            "-m",
            "Resolve the pinned conflict",
        ]);
        repo.verify_passed(&repair, &candidate);
        if advance_base {
            repo.git(&["checkout", "--detach", &base]);
            let newer_base = repo.commit("upstream.txt", "new base\n");
            repo.put(&newer_base, "main");
        }

        repo.pass(true);

        if advance_base {
            assert_eq!(repo.remote_head(WORKER_BRANCH), head);
            repo.assert_watch(&parent, WatchState::Stopped, "no longer matches");
            repo.assert_outcome(&parent, &candidate, "stale");
        } else {
            assert_eq!(repo.remote_head(WORKER_BRANCH), candidate);
            repo.assert_outcome(&parent, &candidate, "published");
        }
    }
}

#[test]
fn a_check_that_keeps_failing_stops_at_its_cap_and_asks_the_user() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(&l, feedback(vec![], vec![], vec![]));
    set_caps(&l, 2, 10);

    fail_at(&l, &head, now());
    deliver(&l, &task);
    fail_at(&l, &sha('b'), now() + PR_WATCH_INTERVAL_MS);
    deliver(&l, &task);
    fail_at(&l, &sha('c'), now() + 2 * PR_WATCH_INTERVAL_MS);

    assert!(
        pr_messages(&l, &task).is_empty(),
        "the capped resume queues nothing"
    );
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");
    assert_eq!(question.task_id.as_deref(), Some(task.as_str()));
    assert!(
        question
            .question
            .contains(r#""ci / test" failed 2 resumes in a row"#),
        "{}",
        question.question
    );
    assert!(question.question.contains(LINK), "{}", question.question);
    let labels: Vec<&str> = question
        .options
        .iter()
        .map(|option| option.label.as_str())
        .collect();
    assert_eq!(labels, [KEEP_GOING, STOP_WATCHING, CANCEL_TASK]);
    let watch = l
        .api
        .store
        .pull_request_watch(&task)
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.stopped_reason.as_deref(), Some("per_check_cap"));
}

#[test]
fn a_check_that_passes_on_a_later_head_starts_its_streak_over() {
    let (l, head, task) = harness();
    watched(&l, &head);
    script(&l, feedback(vec![], vec![], vec![]));
    set_caps(&l, 2, 10);
    fail_at(&l, &head, now());
    deliver(&l, &task);

    set_head(&l, &sha('b'), None);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Passed)],
    );
    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    assert!(pr_messages(&l, &task).is_empty());

    fail_at(&l, &sha('c'), now() + 2 * PR_WATCH_INTERVAL_MS);
    assert_eq!(
        pr_messages(&l, &task).len(),
        1,
        "a failure after a pass is the first of its streak"
    );
    assert!(question_with_key(&l, CAP_QUESTION_KEY).is_none());
    deliver(&l, &task);

    fail_at(&l, &sha('d'), now() + 3 * PR_WATCH_INTERVAL_MS);
    assert_eq!(
        pr_messages(&l, &task).len(),
        1,
        "the second failure in a row is still under the cap"
    );
    deliver(&l, &task);

    fail_at(&l, &sha('e'), now() + 4 * PR_WATCH_INTERVAL_MS);
    assert!(pr_messages(&l, &task).is_empty());
    assert!(question_with_key(&l, CAP_QUESTION_KEY).is_some());
}

#[test]
fn the_per_pull_request_cap_stops_resumes_for_reviews_and_asks_the_user() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_caps(&l, 3, 2);
    script(
        &l,
        feedback(vec![], vec![comment("IC_1", "bob", "First.", OLD)], vec![]),
    );
    pass(&l, now());
    deliver(&l, &task);
    script(
        &l,
        feedback(
            vec![],
            vec![
                comment("IC_1", "bob", "First.", OLD),
                comment("IC_2", "bob", "Second.", OLD),
            ],
            vec![],
        ),
    );
    pass(&l, now() + PR_WATCH_INTERVAL_MS);
    deliver(&l, &task);
    script(
        &l,
        feedback(
            vec![],
            vec![
                comment("IC_1", "bob", "First.", OLD),
                comment("IC_2", "bob", "Second.", OLD),
                comment("IC_3", "bob", "Third.", OLD),
            ],
            vec![],
        ),
    );
    pass(&l, now() + 2 * PR_WATCH_INTERVAL_MS);

    assert!(pr_messages(&l, &task).is_empty());
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");
    assert!(
        question
            .question
            .contains("has caused 2 resumes, the most MCAO allows (2)"),
        "{}",
        question.question
    );
    assert!(
        question.question.contains("1 review or comment items"),
        "{}",
        question.question
    );
    let watch = l
        .api
        .store
        .pull_request_watch(&task)
        .unwrap()
        .expect("a watch row");
    assert_eq!(
        watch.stopped_reason.as_deref(),
        Some("per_pull_request_cap")
    );
}

#[test]
fn keeping_going_resets_the_caps_and_resumes_the_worker_once_with_the_pending_events() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_caps(&l, 3, 1);
    capped_by_a_second_comment(&l, &task);
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");

    answer(&l, &question, KEEP_GOING, "pr-cap-keep-going");

    let messages = pr_messages(&l, &task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains("Second."), "{}", messages[0]);
    assert!(l.api.store.tasks_ready_to_resume().unwrap().contains(&task));
    let watch = l
        .api
        .store
        .pull_request_watch(&task)
        .unwrap()
        .expect("a watch row");
    assert_eq!(
        watch.resumes_total, 1,
        "the caps start over, then count this resume"
    );
    assert_eq!(watch.stopped_reason, None);
}

#[test]
fn stopping_at_a_cap_fails_the_wait_and_keeps_the_worktree() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_caps(&l, 3, 1);
    capped_by_a_second_comment(&l, &task);
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");

    answer(&l, &question, STOP_WATCHING, "pr-cap-stop");

    let failed = l.api.store.get(&task).unwrap();
    assert_eq!(failed.state, TaskState::Failed);
    assert_eq!(
        failed.attempts[0].failure_reason.as_deref(),
        Some("MCAO stopped watching PR #7 at its resume cap, and left the PR to you")
    );
    assert!(!l.api.store.workspaces_for_task(&task).unwrap().is_empty());
}

#[test]
fn cancelling_at_a_cap_cancels_the_task() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_caps(&l, 3, 1);
    capped_by_a_second_comment(&l, &task);
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");

    answer(&l, &question, CANCEL_TASK, "pr-cap-cancel");

    assert_eq!(l.api.store.get(&task).unwrap().state, TaskState::Cancelled);
}

#[test]
fn a_cap_question_that_is_closed_without_an_answer_is_raised_again_by_the_next_pass() {
    let (l, head, task) = harness();
    watched(&l, &head);
    set_caps(&l, 3, 1);
    capped_by_a_second_comment(&l, &task);
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");
    l.api
        .store
        .reconcile_question(&question.id, "superseded by the user")
        .unwrap();
    assert!(question_with_key(&l, CAP_QUESTION_KEY).is_none());

    pass(&l, now() + 2 * PR_WATCH_INTERVAL_MS);

    assert!(
        question_with_key(&l, CAP_QUESTION_KEY).is_some(),
        "a watch at its cap always has an open question"
    );
}

#[test]
fn a_long_piece_of_evidence_is_cut_so_the_question_keeps_its_answers() {
    let cap = Cap::new("per_check_cap", &"é".repeat(2 * MAX_QUESTION_BYTES));

    assert!(
        cap.question.len() <= MAX_QUESTION_BYTES,
        "{}",
        cap.question.len()
    );
    assert!(cap.question.ends_with("Cancel cancels the task."));
    assert_eq!(cap.reason, "per_check_cap");
}

#[test]
fn remote_text_in_a_question_drops_the_characters_a_question_refuses() {
    assert_eq!(plain("ci\u{202E} / test\u{0007}"), "ci / test");
}

#[test]
fn a_user_stop_ends_the_watch_and_leaves_the_task_as_it_was() {
    let (l, head, task) = harness();
    watched(&l, &head);
    let state = l.api.store.get(&task).unwrap().state;

    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();

    let watch = l
        .api
        .store
        .pull_request_watch(&task)
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.watch_state, orchestrator_store::WatchState::Stopped);
    assert_eq!(watch.stopped_reason.as_deref(), Some("user_stopped"));
    assert_eq!(
        l.api.store.get(&task).unwrap().state,
        state,
        "a stop fails and cancels nothing"
    );
    let events = l.api.store.task_events_after(&task, 0, 500).unwrap();
    let stopped: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "pr.watch_stopped")
        .collect();
    assert_eq!(stopped.len(), 1, "one journal row for the stop");
    assert_eq!(stopped[0].payload["pr_number"], json!(NUMBER));
    assert_eq!(stopped[0].payload["reason"], json!("user_stopped"));
}

#[test]
fn a_user_stop_refuses_another_pull_request_and_is_idempotent() {
    let (l, head, task) = harness();
    watched(&l, &head);

    let refused = l.api.stop_pr_watch_for_user(&task, NUMBER + 1, now());
    assert!(
        matches!(
            refused,
            Err(super::actions::ActionError::Refused(
                "pull_request_number_mismatch",
                _
            ))
        ),
        "{refused:?}"
    );
    let watch = l.api.store.pull_request_watch(&task).unwrap();
    assert!(
        watch.is_none_or(|watch| watch.watch_state == orchestrator_store::WatchState::Active),
        "a refused stop changes nothing"
    );

    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();
    l.api
        .stop_pr_watch_for_user(&task, NUMBER, now() + 1)
        .expect("a second stop succeeds");
    let events = l.api.store.task_events_after(&task, 0, 500).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "pr.watch_stopped")
            .count(),
        1,
        "only the stop that changed the watch is journaled"
    );
}

#[test]
fn a_stopped_watch_reads_nothing_and_queues_nothing_afterwards() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(&l, feedback(vec![], vec![], vec![]));

    assert_eq!(
        pass(&l, now() + PR_WATCH_INTERVAL_MS),
        0,
        "the watch set leaves a stopped watch out"
    );
    assert!(pr_messages(&l, &task).is_empty());
}

#[test]
fn a_message_queued_before_the_stop_does_not_resume_the_task() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(&l, feedback(vec![], vec![], vec![]));
    assert_eq!(pass(&l, now()), 1);
    assert!(
        l.api.store.tasks_ready_to_resume().unwrap().contains(&task),
        "the queued message resumes the task"
    );

    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();

    assert!(
        !l.api.store.tasks_ready_to_resume().unwrap().contains(&task),
        "a stopped watch resumes nothing"
    );
}

#[test]
fn pulls_list_reports_the_watch_state_and_its_resumes() {
    let (l, head, task) = harness();
    watched(&l, &head);
    l.api.stop_pr_watch_for_user(&task, NUMBER, now()).unwrap();

    let listed = l.api.pulls_list_at(json!({}), now()).unwrap();

    let row = &listed["pulls"][0];
    assert_eq!(row["task_id"], json!(task));
    assert_eq!(row["branch"], json!(WORKER_BRANCH));
    assert_eq!(row["watch_state"], json!("stopped"));
    assert_eq!(row["stopped_reason"], json!("user_stopped"));
    assert_eq!(row["resumes_total"], json!(0));
}

/// A babysit session of a finished task takes the pull request's undelivered events, then exits. Its
/// attempt is the task's latest one, which is the attempt a babysit always runs under.
fn babysit_session_exits(l: &Landing, task: &str, number: u32) {
    let replies: Vec<i64> = l
        .api
        .store
        .pending_replies(task)
        .unwrap()
        .into_iter()
        .filter(|reply| reply.kind == ReplyKind::PullRequestEvents)
        .map(|reply| reply.id)
        .collect();
    let record = l.api.store.get(task).unwrap();
    let attempt = record.attempts.last().unwrap().id.clone();
    let session = format!("{task}-babysit-{number}");
    l.api
        .store
        .begin_babysit(
            task,
            &Session {
                id: session.clone(),
                attempt_id: attempt,
                adapter: "claude-code".into(),
                state: SessionState::Spawning,
            },
            &replies,
        )
        .unwrap();
    l.api
        .store
        .update_session_state(task, &session, SessionState::Exited)
        .unwrap();
}

#[test]
fn a_finished_task_whose_pull_request_fails_a_check_queues_a_babysit_message() {
    let l = landing();
    let t = now();
    l.tick(t);
    assert!(!l.row().adopted, "the daemon opened this pull request");
    l.github.set_viewer(VIEWER);
    l.github.set_check_details(
        &l.repo,
        NUMBER,
        vec![check("ci / test", CheckState::Failed)],
    );
    script(&l, feedback(vec![], vec![], vec![]));

    assert_eq!(pass(&l, t), 1);
    let messages = pr_messages(&l, &l.task);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].contains("Checks failed on head"),
        "{}",
        messages[0]
    );
    let ready = l.api.store.tasks_ready_to_babysit().unwrap();
    assert!(ready.contains(&l.task));

    babysit_session_exits(&l, &l.task, 1);
    let ready = l.api.store.tasks_ready_to_babysit().unwrap();
    assert!(!ready.contains(&l.task), "the babysit took the message");
    assert_eq!(
        l.api.store.get(&l.task).unwrap().state,
        TaskState::Succeeded,
        "a babysit leaves its task Succeeded"
    );
}

#[test]
fn a_finished_task_whose_check_keeps_failing_stops_at_its_cap() {
    let l = landing();
    let t = now();
    l.tick(t);
    l.github.set_viewer(VIEWER);
    script(&l, feedback(vec![], vec![], vec![]));
    set_caps(&l, 2, 10);

    fail_at(&l, &sha('a'), t);
    babysit_session_exits(&l, &l.task, 1);
    fail_at(&l, &sha('b'), t + PR_WATCH_INTERVAL_MS);
    babysit_session_exits(&l, &l.task, 2);
    fail_at(&l, &sha('c'), t + 2 * PR_WATCH_INTERVAL_MS);

    assert!(
        pr_messages(&l, &l.task).is_empty(),
        "the capped watch queues nothing"
    );
    let question = question_with_key(&l, CAP_QUESTION_KEY).expect("the cap question");
    assert_eq!(question.task_id.as_deref(), Some(l.task.as_str()));
    let watch = l
        .api
        .store
        .pull_request_watch(&l.task)
        .unwrap()
        .expect("a watch row");
    assert_eq!(watch.stopped_reason.as_deref(), Some("per_check_cap"));
}
