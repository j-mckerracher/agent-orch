//! The watch of a worker's pull request (DPES-1108). While a task waits for the pull request its
//! worker opened, a pass reads that pull request and queues one message for the worker when a
//! failed check, a conflict or a reviewer's new text needs it. The worker resumes on that message;
//! MCAO never writes to the forge.
//!
//! A pass reads the head, every check of it, and the feedback with the author's own items kept. It
//! then settles the items the worker wrote itself, meaning the ones created inside a session of the
//! task, so its own replies never wake it, and it reports what is still new. Everything it reports
//! is recorded with the message in one store transaction (see `record_pull_request_pass`), so a
//! reported event reaches the worker once. A failed check or a conflict is reported once per head.
//!
//! The pass runs on the landing thread after the feedback pass, on its own schedule, at most
//! [`PR_WATCH_READS_PER_TICK`] pull requests a pass. A rate limit pauses it. A read that fails
//! stores nothing and is tried again at the watch interval.
//!
//! Two caps bound the resumes (migration 0111). A failing check may resume the worker
//! `pr_resume_max_per_check` times in a row, and a pull request may cause `pr_resume_max_per_pr`
//! resumes in all. A pass that would pass a cap queues nothing, stops the watch, and asks the user
//! through the `pr-cap` question. Keeping going resets the counts and queues the pending events at
//! once; stopping fails the wait and keeps the worktree; cancelling cancels the task.

use std::collections::BTreeSet;

use orchestrator_core::brief::render_pull_request_events;
use orchestrator_core::landing::{CheckState, PrState};
use orchestrator_core::orchestrator_action::is_disallowed_objective_char;
use orchestrator_core::pr_feedback::{
    FailedCheck, Feedback, FeedbackFault, MAX_LISTED_CHECKS, PullRequestEvent,
};
use orchestrator_core::question::{MAX_QUESTION_BYTES, QuestionOption};
use orchestrator_git::github::{CheckDetail, GitHubError, PullRequestView};
use orchestrator_store::{
    PullRequestMessage, PullRequestRow, PullRequestWatch, SessionWindow, WatchState,
};
use sha2::{Digest, Sha256};

use super::actions::ActionError;
use super::idempotency;
use super::landing::{BACKOFF_CAP_MS, lock, trim};
use super::*;

const LOG: &str = "pr_watch";
/// Milliseconds between two watch reads of one pull request. The same wait as a busy poll.
pub(super) const PR_WATCH_INTERVAL_MS: u64 = 120_000;
/// Pull requests one pass reads at most.
pub(super) const PR_WATCH_READS_PER_TICK: usize = 5;
/// Page size when scanning waiting pull requests.
const WATCH_SET_PAGE: i64 = 100;
/// How long the cached `viewer` login is reused before re-reading `gh` (handles `gh auth switch`).
const VIEWER_CACHE_TTL_MS: u64 = 5 * 60 * 1_000;
/// A task id longer than this is replaced by its digest in a message key, so the key fits its column.
const MAX_TASK_KEY_CHARS: usize = 64;
/// Length of a GitHub timestamp, `2026-11-30T09:00:00Z`. Only a timestamp of this shape compares
/// against a session window.
const TIMESTAMP_CHARS: usize = 20;
/// Why one watch read stopped before it wrote anything.
pub(super) enum Stop {
    Host(GitHubError),
    Feedback(FeedbackFault),
    Local(&'static str),
}

impl Stop {
    fn kind(&self) -> &'static str {
        match self {
            Self::Host(error) => match error {
                GitHubError::NotAvailable => "not_available",
                GitHubError::NotSignedIn => "not_signed_in",
                GitHubError::NotFound => "not_found",
                GitHubError::RateLimited => "rate_limited",
                GitHubError::Timeout => "timeout",
                _ => "refused",
            },
            Self::Feedback(fault) => fault.kind(),
            Self::Local(kind) => kind,
        }
    }

    fn rate_limit_reset_ms(&self) -> Option<Option<u64>> {
        match self {
            Self::Host(GitHubError::RateLimited) => Some(None),
            Self::Feedback(FeedbackFault::RateLimited { reset_at_ms }) => {
                Some(reset_at_ms.and_then(|ms| u64::try_from(ms).ok()))
            }
            _ => None,
        }
    }
}

/// What one read of a watched pull request sees, with what the store already settled.
pub(super) struct Observed<'a> {
    pub(super) view: &'a PullRequestView,
    pub(super) checks: &'a [CheckDetail],
    pub(super) feedback: &'a Feedback,
    /// The login the worker posts as.
    pub(super) viewer: &'a str,
    /// The spans in which the task's agent sessions ran.
    pub(super) windows: &'a [SessionWindow],
    /// Items the watch has settled before.
    pub(super) handled: &'a BTreeSet<String>,
    /// The head whose failed checks a message already reported.
    pub(super) ci_reported: Option<&'a str>,
    /// The head whose conflict a message already reported.
    pub(super) conflict_reported: Option<&'a str>,
}

/// What one read found new: the events, in the order the message reports them, and the items the
/// worker wrote itself, which are settled without a message.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) events: Vec<PullRequestEvent>,
    pub(super) absorbed: BTreeSet<String>,
}

/// The new events of one read (DPES-1108). Pure, so the rules read without a forge.
pub(super) fn plan(observed: &Observed<'_>) -> Plan {
    let absorbed = worker_items(observed);
    let unseen = |key: &str| !observed.handled.contains(key) && !absorbed.contains(key);
    let head = observed.view.head_sha.as_str();
    let mut events: Vec<PullRequestEvent> = Vec::new();
    events.extend(failed_checks(observed.checks, head, observed.ci_reported));
    if observed.view.mergeable == Some(false) && observed.conflict_reported != Some(head) {
        events.push(PullRequestEvent::Conflict {
            head_sha: head.to_owned(),
            base_branch: observed.view.base_branch.clone(),
        });
    }
    for review in &observed.feedback.reviews {
        if unseen(&format!("review:{}", review.id)) {
            events.push(PullRequestEvent::Review {
                id: review.id.clone(),
                author: review.reviewer.clone(),
                state: review.state,
                body: review.body.clone(),
                url: review.url.clone(),
            });
        }
    }
    for comment in &observed.feedback.comments {
        if unseen(&format!("comment:{}", comment.id)) {
            events.push(PullRequestEvent::Comment {
                id: comment.id.clone(),
                author: comment.author.clone(),
                body: comment.body.clone(),
                url: comment.url.clone(),
            });
        }
    }
    for thread in &observed.feedback.threads {
        for comment in &thread.comments {
            if unseen(&format!("thread_comment:{}", comment.id)) {
                events.push(PullRequestEvent::ThreadComment {
                    id: comment.id.clone(),
                    thread_id: thread.id.clone(),
                    path: thread.path.clone(),
                    line: thread.line,
                    author: comment.author.clone(),
                    body: comment.body.clone(),
                    url: comment.url.clone(),
                });
            }
        }
    }
    Plan { events, absorbed }
}

/// The failed checks of `head`, once every check of it has finished and at least one failed. A
/// head whose failure was already reported gives nothing.
fn failed_checks(
    checks: &[CheckDetail],
    head: &str,
    reported: Option<&str>,
) -> Option<PullRequestEvent> {
    if checks.is_empty()
        || reported == Some(head)
        || checks
            .iter()
            .any(|check| check.state == CheckState::Pending)
    {
        return None;
    }
    let failed: Vec<&CheckDetail> = checks
        .iter()
        .filter(|check| check.state == CheckState::Failed)
        .collect();
    if failed.is_empty() {
        return None;
    }
    Some(PullRequestEvent::ChecksFailed {
        head_sha: head.to_owned(),
        checks: failed
            .iter()
            .take(MAX_LISTED_CHECKS)
            .map(|check| FailedCheck {
                name: check.name.clone(),
                workflow: check.workflow.clone(),
                link: check.link.clone(),
            })
            .collect(),
        more: failed.len().saturating_sub(MAX_LISTED_CHECKS),
    })
}

/// The keys of the items the worker posted itself: written by the viewer inside a session's span.
/// An item edited later keeps its id and its creation time, so it stays settled.
fn worker_items(observed: &Observed<'_>) -> BTreeSet<String> {
    let mine = |login: Option<&str>| {
        login.is_some_and(|login| login.eq_ignore_ascii_case(observed.viewer))
    };
    let within = |at: &str| {
        at.len() == TIMESTAMP_CHARS
            && observed
                .windows
                .iter()
                .any(|window| at >= window.starts_at.as_str() && at <= window.ends_at.as_str())
    };
    let mut keys = BTreeSet::new();
    for review in &observed.feedback.reviews {
        if mine(review.reviewer.as_deref()) && review.submitted_at.as_deref().is_some_and(within) {
            keys.insert(format!("review:{}", review.id));
        }
    }
    for comment in &observed.feedback.comments {
        if mine(comment.author.as_deref()) && within(&comment.created_at) {
            keys.insert(format!("comment:{}", comment.id));
        }
    }
    for thread in &observed.feedback.threads {
        for comment in &thread.comments {
            if mine(comment.author.as_deref()) && within(&comment.created_at) {
                keys.insert(format!("thread_comment:{}", comment.id));
            }
        }
    }
    keys
}

/// The message for the events a pass reports: the leading events the renderer fits, the items they
/// report, and the heads whose failure or conflict they report. `None` when nothing fits.
pub(super) fn build_message(
    task_id: &str,
    head_sha: &str,
    events: &[PullRequestEvent],
) -> Option<PullRequestMessage> {
    let rendered = render_pull_request_events(events);
    if rendered.reported == 0 {
        return None;
    }
    let mut items = BTreeSet::new();
    let mut ci_sha = None;
    let mut conflict_sha = None;
    for event in &events[..rendered.reported] {
        if let Some(key) = event.item_key() {
            items.insert(key);
        }
        match event {
            PullRequestEvent::ChecksFailed { head_sha, .. } => ci_sha = Some(head_sha.clone()),
            PullRequestEvent::Conflict { head_sha, .. } => conflict_sha = Some(head_sha.clone()),
            _ => {}
        }
    }
    let key = message_key(
        task_id,
        head_sha,
        &items,
        ci_sha.is_some(),
        conflict_sha.is_some(),
    );
    Some(PullRequestMessage {
        key,
        text: rendered.text,
        items,
        ci_sha,
        conflict_sha,
        failing_checks: BTreeSet::new(),
    })
}

/// `pr:<task>:<head>:<digest>`. The digest covers the item keys and the markers the message reports,
/// so the same events under the same head make the same key, and a message is queued once.
fn message_key(
    task_id: &str,
    head: &str,
    items: &BTreeSet<String>,
    ci: bool,
    conflict: bool,
) -> String {
    let mut parts: Vec<String> = items.iter().cloned().collect();
    if ci {
        parts.push(format!("ci:{head}"));
    }
    if conflict {
        parts.push(format!("conflict:{head}"));
    }
    let task = if task_id.len() <= MAX_TASK_KEY_CHARS {
        task_id.to_owned()
    } else {
        digest_hex(task_id)
    };
    format!("pr:{task}:{head}:{}", digest_hex(&parts.join("\n")))
}

/// The first eight bytes of the SHA-256 of `text`, in hex.
fn digest_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The question a watch at a cap raises. Its open question is found by this key within its task.
pub(super) const CAP_QUESTION_KEY: &str = "pr-cap";
/// The answers a cap question offers, in order. [`CAP_ANSWERS`] says what each does.
pub(super) const KEEP_GOING: &str = "Keep going";
pub(super) const STOP_WATCHING: &str = "Stop and leave the PR to me";
pub(super) const CANCEL_TASK: &str = "Cancel";
const CAP_ANSWERS: &str = " Keep going resumes the worker with the pending events and clears the \
    counts. Stop and leave the PR to me fails the task and keeps its worktree. Cancel cancels the task.";
/// Evidence items a cap question names before it counts the rest.
const MAX_CAP_EVIDENCE: usize = 3;

/// The caps on how often pull-request events resume a worker (migration 0111).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResumeCaps {
    /// Resumes in a row one failing check may cause.
    pub(super) per_check: u32,
    /// Resumes a pull request may cause in all.
    pub(super) per_pull_request: u32,
}

/// A cap a resume would pass. The watch stops at it: the store records `reason`, nothing is queued,
/// and the question asks the user.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Cap {
    pub(super) reason: &'static str,
    pub(super) question: String,
}

impl Cap {
    /// A cap with the evidence it stopped on. The answers stay whole; the evidence is cut to fit.
    pub(super) fn new(reason: &'static str, evidence: &str) -> Self {
        let room = MAX_QUESTION_BYTES - CAP_ANSWERS.len();
        let mut question = evidence.to_owned();
        if question.len() > room {
            let mut end = room;
            while !question.is_char_boundary(end) {
                end -= 1;
            }
            question.truncate(end);
        }
        question.push_str(CAP_ANSWERS);
        Self { reason, question }
    }
}

/// The cap a pass's resume would pass, if it would pass one: a failing check whose streak has reached
/// the per-check cap, or a pull request whose resumes have reached the per-pull-request cap. A pass
/// that queues no events passes no cap. Pure, so the rules read without a store.
pub(super) fn cap_reached(
    number: u64,
    caps: ResumeCaps,
    watch: Option<&PullRequestWatch>,
    checks: &[CheckDetail],
    events: &[PullRequestEvent],
) -> Option<Cap> {
    if events.is_empty() {
        return None;
    }
    let reports_failure = events
        .iter()
        .any(|event| matches!(event, PullRequestEvent::ChecksFailed { .. }));
    let breached = if reports_failure {
        breached_checks(caps.per_check, watch, checks)
    } else {
        Vec::new()
    };
    if !breached.is_empty() {
        let evidence = per_check_evidence(number, caps.per_check, &breached);
        return Some(Cap::new("per_check_cap", &evidence));
    }
    let resumes = watch.map_or(0, |watch| watch.resumes_total);
    (resumes >= caps.per_pull_request).then(|| {
        let evidence = per_pull_request_evidence(number, caps.per_pull_request, resumes, events);
        Cap::new("per_pull_request_cap", &evidence)
    })
}

/// Stable streak key for a check: includes the workflow when known so identically named checks
/// from different workflows do not share a streak.
pub(super) fn check_streak_key(check: &CheckDetail) -> String {
    match check.workflow.as_deref().filter(|w| !w.is_empty()) {
        Some(workflow) => format!("{workflow} / {}", check.name),
        None => check.name.clone(),
    }
}

/// The failing checks whose streak has reached `cap`, with their streaks.
fn breached_checks<'a>(
    cap: u32,
    watch: Option<&PullRequestWatch>,
    checks: &'a [CheckDetail],
) -> Vec<(&'a CheckDetail, u32)> {
    failing(checks)
        .into_iter()
        .filter_map(|check| {
            let key = check_streak_key(check);
            let streak = watch
                .and_then(|watch| watch.check_streaks.get(&key))
                .copied()
                .unwrap_or(0);
            (streak >= cap).then_some((check, streak))
        })
        .collect()
}

fn per_check_evidence(number: u64, cap: u32, breached: &[(&CheckDetail, u32)]) -> String {
    let named: Vec<String> = breached
        .iter()
        .map(|(check, streak)| {
            format!(
                "{} failed {streak} resumes in a row{}",
                quoted(&check.name),
                link_of(check.link.as_deref())
            )
        })
        .collect();
    format!(
        "PR #{number}: {}. The cap is {cap} resumes in a row for one check.",
        listed(&named, 0)
    )
}

fn per_pull_request_evidence(
    number: u64,
    cap: u32,
    resumes: u32,
    events: &[PullRequestEvent],
) -> String {
    format!(
        "PR #{number} has caused {resumes} resumes, the most MCAO allows ({cap}). Pending: {}.",
        pending_summary(events)
    )
}

/// The events of a pass in words, for the question.
fn pending_summary(events: &[PullRequestEvent]) -> String {
    let mut parts = Vec::new();
    let mut feedback = 0;
    for event in events {
        match event {
            PullRequestEvent::ChecksFailed { checks, more, .. } => {
                let names: Vec<String> = checks
                    .iter()
                    .map(|check| {
                        format!("{}{}", quoted(&check.name), link_of(check.link.as_deref()))
                    })
                    .collect();
                parts.push(format!("failed checks {}", listed(&names, *more)));
            }
            PullRequestEvent::Conflict { base_branch, .. } => {
                parts.push(format!("a conflict with {}", plain(base_branch)));
            }
            _ => feedback += 1,
        }
    }
    if feedback > 0 {
        parts.push(format!("{feedback} review or comment items"));
    }
    parts.join("; ")
}

/// The first evidence items, joined, and how many more there are: the items past the first
/// [`MAX_CAP_EVIDENCE`], plus `extra` that were not given.
fn listed(items: &[String], extra: usize) -> String {
    let shown = items.len().min(MAX_CAP_EVIDENCE);
    let more = items.len() - shown + extra;
    let mut text = items[..shown].join("; ");
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

/// The checks of the head that failed.
pub(super) fn failing(checks: &[CheckDetail]) -> Vec<&CheckDetail> {
    checks
        .iter()
        .filter(|check| check.state == CheckState::Failed)
        .collect()
}

/// The checks that passed on the head and did not also fail there. Their streaks start over.
fn passed_checks(checks: &[CheckDetail]) -> BTreeSet<String> {
    let failed: BTreeSet<String> = failing(checks)
        .iter()
        .map(|check| check_streak_key(check))
        .collect();
    checks
        .iter()
        .filter(|check| check.state == CheckState::Passed)
        .map(check_streak_key)
        .filter(|key| !failed.contains(key))
        .collect()
}

/// The message with the checks it reports as failing, when it reports CI at all. Queuing it counts one
/// resume in each of their streaks.
fn counting_failures(
    mut message: PullRequestMessage,
    checks: &[CheckDetail],
) -> PullRequestMessage {
    if message.ci_sha.is_some() {
        message.failing_checks = failing(checks)
            .iter()
            .map(|check| check_streak_key(check))
            .collect();
    }
    message
}

/// Remote text as a question shows it: the characters a question refuses are removed.
pub(super) fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !is_disallowed_objective_char(*c))
        .collect()
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", plain(text))
}

fn link_of(link: Option<&str>) -> String {
    link.map_or_else(String::new, |link| format!(" ({})", plain(link)))
}

impl DaemonApi {
    /// The caps the settings name.
    pub(super) fn resume_caps(&self) -> Result<ResumeCaps, StoreError> {
        let settings = self.store.orchestrator_settings()?;
        Ok(ResumeCaps {
            per_check: settings.pr_resume_max_per_check,
            per_pull_request: settings.pr_resume_max_per_pr,
        })
    }

    /// Stops a watch at its cap and asks the user. Nothing is asked when the task no longer waits for
    /// its pull request. A question still open for the task already asks, so no second one is raised.
    /// The id carries the time, so a question closed without an answer is followed by a new one at the
    /// next pass that still meets the cap; the watch never waits with nothing to answer.
    pub(super) fn stop_at_cap(&self, task_id: &str, cap: &Cap, now_ms: u64) {
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        match self.store.stop_pull_request_watch(task_id, cap.reason, now) {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                self.config.diagnostics.warn(
                    LOG,
                    "pull_request_cap_not_recorded",
                    &[("task", task_id)],
                );
                return;
            }
        }
        if self.cap_question_open(task_id) {
            return;
        }
        self.config.diagnostics.info(
            LOG,
            "pull_request_capped",
            &[("task", task_id), ("reason", cap.reason)],
        );
        let id = idempotency::stable_id(
            CAP_QUESTION_KEY,
            &format!("{task_id}\n{}\n{now_ms}", cap.reason),
        );
        // A finished task keeps its state, so Cancel would not be applicable. Only the answers the handler applies are offered.
        let finished = self
            .store
            .get(task_id)
            .is_ok_and(|task| task.state == orchestrator_core::task::TaskState::Succeeded);
        let labels: &[&str] = if finished {
            &[KEEP_GOING, STOP_WATCHING]
        } else {
            &[KEEP_GOING, STOP_WATCHING, CANCEL_TASK]
        };
        let options: Vec<QuestionOption> = labels
            .iter()
            .map(|label| QuestionOption::from((*label).to_owned()))
            .collect();
        if self
            .ask_inner(
                &id,
                Some(task_id),
                None,
                None,
                &cap.question,
                &options,
                None,
                Some(CAP_QUESTION_KEY),
            )
            .is_err()
        {
            self.config.diagnostics.warn(
                LOG,
                "pull_request_question_not_raised",
                &[("task", task_id)],
            );
        }
    }

    fn cap_question_open(&self, task_id: &str) -> bool {
        self.store.open_questions().is_ok_and(|questions| {
            questions.iter().any(|question| {
                question.task_id.as_deref() == Some(task_id)
                    && question.key.as_deref() == Some(CAP_QUESTION_KEY)
            })
        })
    }
}

/// The reason a watch the user stopped carries for the rest of its life.
pub(crate) const USER_STOPPED: &str = "user_stopped";

/// A pull request's watch as the orchestrator and the app read it. A pull request the watch has not
/// read yet is active, with no resumes.
pub(crate) struct WatchView {
    pub(crate) state: WatchState,
    pub(crate) stopped_reason: Option<String>,
    pub(crate) resumes_total: u32,
}

/// The watch of `task_id`'s pull request, as [`WatchView`] shows it.
pub(crate) fn watch_view(store: &SqliteStore, task_id: &str) -> Result<WatchView, StoreError> {
    Ok(match store.pull_request_watch(task_id)? {
        Some(watch) => WatchView {
            state: watch.watch_state,
            stopped_reason: watch.stopped_reason,
            resumes_total: watch.resumes_total,
        },
        None => {
            let settled = store
                .pull_request(task_id)?
                .is_some_and(|pr| pr.state != orchestrator_core::landing::PrState::Open);
            WatchView {
                state: if settled {
                    WatchState::Ended
                } else {
                    WatchState::Active
                },
                stopped_reason: None,
                resumes_total: 0,
            }
        }
    })
}

impl DaemonApi {
    /// `pr.stop_watch`: stops the watch of `task_id`'s open pull request at the user's request, and asks
    /// the agent session that babysits it to stop. The task keeps its state: nothing fails or cancels
    /// it, and no later watch pass reads or resumes it. A cloud publication already claimed can finish;
    /// no new publication can claim the stopped watch. A watch already stopped succeeds again.
    /// Refused when `pr_number` is not the task's open pull request, or when that pull request
    /// already merged or closed, since its watch has ended.
    pub(crate) fn stop_pr_watch_for_user(
        &self,
        task_id: &str,
        pr_number: u64,
        now_ms: u64,
    ) -> Result<(), ActionError> {
        let Some(pr) = self.store.pull_request(task_id)? else {
            return Err(ActionError::Refused(
                "pull_request_not_found",
                "The task has no pull request to stop watching.",
            ));
        };
        if pr.number != pr_number {
            return Err(ActionError::Refused(
                "pull_request_number_mismatch",
                "The pull request number is not the task's open pull request. Its watch is unchanged.",
            ));
        }
        if pr.state != PrState::Open {
            return Err(ActionError::Refused(
                "pull_request_ended",
                "The pull request already merged or closed, so there is no watch to stop.",
            ));
        }
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        {
            let _pause = lock(&self.config.work_pause_gate);
            self.store
                .stop_pull_request_watch_by_user(task_id, USER_STOPPED, now)?;
        }
        // The watch is stopped before its session is asked to stop, so the session's exit cannot queue
        // a resume. The session is asked even when the watch was stopped before, so a session that
        // outlived an earlier stop still ends.
        if matches!(self.store.pull_request_babysit_running(task_id), Ok(true))
            && self.stop_active_babysit_session(task_id)
        {
            self.config
                .diagnostics
                .info(LOG, "pull_request_session_stopped", &[("task", task_id)]);
        }
        Ok(())
    }

    /// Asks the agent session that runs `task_id`, if one runs, to stop. It settles as a user
    /// interrupt: the task waits for the user, and is neither failed nor cancelled. A babysit of
    /// a settled pull request waits for that pull request instead. Returns whether a live session
    /// was asked.
    pub(super) fn stop_active_babysit_session(&self, task_id: &str) -> bool {
        self.executor
            .as_ref()
            .is_some_and(|executor| executor.interrupt_task(task_id).is_ok())
    }

    /// Ends the watch of `task_id`'s pull request once it merged or closed, then stops its babysit
    /// session at once. Any other state leaves the watch alone.
    pub(super) fn end_watch_when_settled(&self, task_id: &str, state: PrState, now_ms: u64) {
        let reason = match state {
            PrState::Merged => "merged",
            PrState::Closed => "closed",
            PrState::Open => return,
        };
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        if self
            .store
            .end_pull_request_watch(task_id, reason, now)
            .is_err()
        {
            self.config
                .diagnostics
                .warn(LOG, "pull_request_not_ended", &[("task", task_id)]);
            return;
        }
        self.stop_babysit_when_settled(task_id);
    }

    /// Stops the babysit session of `task_id`, if one runs, because its pull request settled. The
    /// session parks as awaiting that pull request, so the outcome pass ends the wait. A task whose
    /// worker is not babysitting a pull request keeps running.
    pub(super) fn stop_babysit_when_settled(&self, task_id: &str) {
        match self.store.pull_request_babysit_running(task_id) {
            Ok(true) => {
                if self.stop_active_babysit_session(task_id) {
                    self.config.diagnostics.info(
                        LOG,
                        "pull_request_babysit_stopped",
                        &[("task", task_id)],
                    );
                }
            }
            Ok(false) => {}
            Err(_) => {
                self.config
                    .diagnostics
                    .warn(LOG, "babysit_check_failed", &[("task", task_id)]);
            }
        }
    }
}

impl DaemonApi {
    /// One pass of the pull request watch at `now_ms`: reads the due pull requests of the tasks
    /// that wait for theirs, and queues a message for each that has new events. Returns the number
    /// of pull requests read.
    pub(crate) fn pr_watch_tick(&self, now_ms: u64) -> usize {
        if now_ms < lock(&self.landing.schedule).paused_until_ms {
            return 0;
        }
        let Ok(due) = self.pr_watch_due(now_ms) else {
            self.config.diagnostics.warn(LOG, "watch_list_failed", &[]);
            return 0;
        };
        let mut reads = 0;
        for row in due {
            reads += 1;
            let outcome = self.pr_watch_one(&row, now_ms);
            if let Err(stop) = &outcome {
                self.config.diagnostics.warn(
                    LOG,
                    "watch_read_failed",
                    &[("task", row.task_id.as_str()), ("fault", stop.kind())],
                );
                if let Some(reset_at_ms) = stop.rate_limit_reset_ms() {
                    let until = reset_at_ms
                        .filter(|&ms| ms > now_ms)
                        .unwrap_or(now_ms + BACKOFF_CAP_MS);
                    let mut schedule = lock(&self.landing.schedule);
                    schedule.paused_until_ms = schedule.paused_until_ms.max(until);
                    return reads;
                }
            }
            let mut schedule = lock(&self.landing.schedule);
            trim(&mut schedule.pr_watch_due, now_ms);
            schedule
                .pr_watch_due
                .insert(row.task_id.clone(), now_ms + PR_WATCH_INTERVAL_MS);
        }
        reads
    }

    /// The waiting pull requests of projects on GitHub whose wait has passed, longest-unread first,
    /// at most [`PR_WATCH_READS_PER_TICK`]. Pages through all of the watch set so more than 100 stable
    /// waiting PRs (or archived/local-only projects) never starve later tasks. The set also holds the
    /// pull requests of succeeded tasks, which are tracked and not read: only a task that waits for its
    /// pull request is babysat.
    fn pr_watch_due(&self, now_ms: u64) -> Result<Vec<PullRequestRow>, ()> {
        let waiting = self.store.tasks_awaiting_pull_requests().map_err(|_| ())?;
        let mut due: Vec<(u64, PullRequestRow)> = Vec::new();
        let mut after_changed_ms = 0_i64;
        let mut after_task_id = String::new();
        loop {
            let page = self
                .store
                .pull_requests_awaiting_events_after(
                    after_changed_ms,
                    &after_task_id,
                    WATCH_SET_PAGE,
                )
                .map_err(|_| ())?;
            let full_page = i64::try_from(page.len()).unwrap_or(0) == WATCH_SET_PAGE;
            if let Some(last) = page.last() {
                after_changed_ms = last.changed_ms;
                after_task_id = last.task_id.clone();
            }
            for row in page {
                if !waiting.contains(&row.task_id) || !self.on_github(&row.project_id) {
                    continue;
                }
                let next = lock(&self.landing.schedule)
                    .pr_watch_due
                    .get(&row.task_id)
                    .copied()
                    .unwrap_or(0);
                if now_ms >= next {
                    due.push((next, row));
                }
            }
            if !full_page {
                break;
            }
        }
        due.sort_by_key(|(next, _)| *next);
        due.truncate(PR_WATCH_READS_PER_TICK);
        Ok(due.into_iter().map(|(_, row)| row).collect())
    }

    /// Reads one watched pull request, plans what is new, and records the pass. A pass whose resume
    /// would pass a cap queues nothing, and stops the watch at that cap.
    pub(super) fn pr_watch_one(&self, row: &PullRequestRow, now_ms: u64) -> Result<(), Stop> {
        let task = row.task_id.as_str();
        let repo = self.repo_for_project(&row.project_id).map_err(Stop::Host)?;
        // Validate bound repository before reading events so an origin change never acts on a
        // different repository's PR with the same number.
        if let Some((owner, name)) = self
            .store
            .pull_request_repo(task)
            .map_err(|_| Stop::Local("repo_binding_unreadable"))?
        {
            if !owner.eq_ignore_ascii_case(repo.owner()) || !name.eq_ignore_ascii_case(repo.name())
            {
                return Err(Stop::Local("remote_mismatch"));
            }
        }
        let viewer = self.viewer_login(now_ms)?;
        let view = match self.take_read_view(task, row.number, now_ms) {
            Some(view) => view,
            None => self.github.view(&repo, row.number).map_err(Stop::Host)?,
        };
        if view.state != PrState::Open {
            self.end_watch_when_settled(task, view.state, now_ms);
            return Ok(());
        }
        // Validate head ancestry against the last known head before queuing any events so a
        // force-push/rewrite establishes the `pr-rewritten` hold first.
        if view.head_sha != row.head_sha {
            self.rewritten_pull_request(
                task,
                row.number,
                &row.head_sha,
                &view.head_sha,
                &row.project_id,
            );
        }
        let checks = self.github.checks(&repo, row.number).map_err(Stop::Host)?;
        let feedback = self
            .github
            .feedback_all(&repo, row.number)
            .map_err(Stop::Feedback)?;
        if !feedback.complete {
            self.config.diagnostics.warn(
                LOG,
                "watch_feedback_incomplete",
                &[("task", task), ("number", &row.number.to_string())],
            );
        }
        let windows = self
            .store
            .worker_session_windows(task)
            .map_err(|_| Stop::Local("windows_unreadable"))?;
        let handled = self
            .store
            .handled_item_keys(task)
            .map_err(|_| Stop::Local("handled_unreadable"))?;
        let watch = self
            .store
            .pull_request_watch(task)
            .map_err(|_| Stop::Local("watch_unreadable"))?;
        let caps = self
            .resume_caps()
            .map_err(|_| Stop::Local("caps_unreadable"))?;
        let plan = plan(&Observed {
            view: &view,
            checks: &checks,
            feedback: &feedback,
            viewer: &viewer,
            windows: &windows,
            handled: &handled,
            ci_reported: watch.as_ref().and_then(|w| w.ci_reported_sha.as_deref()),
            conflict_reported: watch
                .as_ref()
                .and_then(|w| w.conflict_reported_sha.as_deref()),
        });
        let message = build_message(task, &view.head_sha, &plan.events);
        let cap = message
            .as_ref()
            .and_then(|_| cap_reached(row.number, caps, watch.as_ref(), &checks, &plan.events));
        let message = if cap.is_some() {
            None
        } else {
            message.map(|message| counting_failures(message, &checks))
        };
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return Ok(());
        };
        let queued = self
            .store
            .record_pull_request_pass(
                task,
                &view.head_sha,
                &plan.absorbed,
                &passed_checks(&checks),
                message.as_ref(),
            )
            .map_err(|_| Stop::Local("pass_not_recorded"))?;
        if let Some(cap) = &cap {
            self.stop_at_cap(task, cap, now_ms);
        }
        if queued {
            self.config.diagnostics.info(
                LOG,
                "events_queued",
                &[("task", task), ("events", &plan.events.len().to_string())],
            );
            self.wake_resumes();
        }
        Ok(())
    }

    /// The login the worker posts as, refreshed periodically so `gh auth switch` is picked up.
    fn viewer_login(&self, now_ms: u64) -> Result<String, Stop> {
        if let Some((login, expires_ms)) = lock(&self.landing.schedule).viewer.clone() {
            if now_ms < expires_ms {
                return Ok(login);
            }
        }
        let login = self.github.viewer_login().map_err(Stop::Host)?;
        lock(&self.landing.schedule).viewer = Some((login.clone(), now_ms + VIEWER_CACHE_TTL_MS));
        Ok(login)
    }
}
