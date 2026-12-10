//! The watch of a worker's pull request (DPES-1108). Each test drives watch passes over a real store
//! and `FakeGitHub`, for a worker that opened its pull request, had it adopted, and ended its turn.
//! A message the pass queues is read back as the worker would read it.

use std::collections::BTreeSet;

use orchestrator_core::landing::CheckState;
use orchestrator_core::pr_feedback::{
    Comment, FailedCheck, Feedback, FeedbackFault, PullRequestEvent, Review, ReviewState, Thread,
};
use orchestrator_core::question::MAX_QUESTION_BYTES;
use orchestrator_core::task::{Session, SessionState, TaskState, WaitReason};
use orchestrator_git::github::{CheckDetail, PullRequestView};
use orchestrator_ipc::RpcHandler;
use orchestrator_store::{DecisionQuestion, ReplyKind, SessionWindow, SettingsPatch};
use serde_json::json;

use super::landing_tests::{Landing, NUMBER, landing, now, view};
use super::monitoring::rfc3339;
use super::pr_adopt_tests::{URL, WORKER_BRANCH, harness, question_with_key};
use super::pr_watch::{
    CANCEL_TASK, CAP_QUESTION_KEY, Cap, KEEP_GOING, Observed, PR_WATCH_INTERVAL_MS, Plan,
    STOP_WATCHING, build_message, plain, plan,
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
