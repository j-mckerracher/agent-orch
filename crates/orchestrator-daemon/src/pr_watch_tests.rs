//! The watch of a worker's pull request (DPES-1108). Each test drives watch passes over a real store
//! and `FakeGitHub`, for a worker that opened its pull request, had it adopted, and ended its turn.
//! A message the pass queues is read back as the worker would read it.

use std::collections::BTreeSet;

use orchestrator_core::landing::CheckState;
use orchestrator_core::pr_feedback::{
    Comment, FailedCheck, Feedback, FeedbackFault, PullRequestEvent, Review, ReviewState, Thread,
};
use orchestrator_core::task::{Session, SessionState, TaskState, WaitReason};
use orchestrator_git::github::{CheckDetail, PullRequestView};
use orchestrator_store::{ReplyKind, SessionWindow};

use super::landing_tests::{now, view, Landing, NUMBER};
use super::monitoring::rfc3339;
use super::pr_adopt_tests::{harness, URL, WORKER_BRANCH};
use super::pr_watch::{build_message, plan, Observed, Plan, PR_WATCH_INTERVAL_MS};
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
    let ids: Vec<i64> = l
        .api
        .store
        .pending_replies(task)
        .unwrap()
        .into_iter()
        .map(|reply| reply.id)
        .collect();
    let session = format!("{task}-s2");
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
            &ids,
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
