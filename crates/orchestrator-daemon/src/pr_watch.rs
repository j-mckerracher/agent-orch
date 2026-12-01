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

use std::collections::BTreeSet;

use orchestrator_core::brief::render_pull_request_events;
use orchestrator_core::landing::{CheckState, PrState};
use orchestrator_core::pr_feedback::{
    FailedCheck, Feedback, FeedbackFault, PullRequestEvent, MAX_LISTED_CHECKS,
};
use orchestrator_git::github::{CheckDetail, GitHubError, PullRequestView};
use orchestrator_store::{PullRequestMessage, PullRequestRow, SessionWindow};
use sha2::{Digest, Sha256};

use super::landing::{lock, trim, BACKOFF_CAP_MS};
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
enum Stop {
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

impl DaemonApi {
    /// One pass of the pull request watch at `now_ms`: reads the due pull requests of the tasks
    /// that wait for theirs, and queues a message for each that has new events. Returns the number
    /// of pull requests read.
    pub(super) fn pr_watch_tick(&self, now_ms: u64) -> usize {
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
    /// at most [`PR_WATCH_READS_PER_TICK`]. Pages through all waiting pull requests so more than
    /// 100 stable waiting PRs (or archived/local-only projects) never starve later tasks.
    fn pr_watch_due(&self, now_ms: u64) -> Result<Vec<PullRequestRow>, ()> {
        let archived: BTreeSet<String> = self
            .store
            .archived_project_ids()
            .map_err(|_| ())?
            .into_iter()
            .collect();
        let mut due: Vec<(u64, PullRequestRow)> = Vec::new();
        let mut offset: i64 = 0;
        loop {
            let page = self
                .store
                .pull_requests_awaiting_events_page(WATCH_SET_PAGE, offset)
                .map_err(|_| ())?;
            let count = page.len();
            for row in page {
                if archived.contains(&row.project_id) || !self.on_github(&row.project_id) {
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
            if i64::try_from(count).unwrap_or(0) < WATCH_SET_PAGE {
                break;
            }
            offset += WATCH_SET_PAGE;
        }
        due.sort_by_key(|(next, _)| *next);
        due.truncate(PR_WATCH_READS_PER_TICK);
        Ok(due.into_iter().map(|(_, row)| row).collect())
    }

    /// Reads one watched pull request, plans what is new, and records the pass.
    fn pr_watch_one(&self, row: &PullRequestRow, now_ms: u64) -> Result<(), Stop> {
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
        let view = self.github.view(&repo, row.number).map_err(Stop::Host)?;
        if view.state != PrState::Open {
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
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return Ok(());
        };
        let queued = self
            .store
            .record_pull_request_pass(task, &view.head_sha, &plan.absorbed, message.as_ref())
            .map_err(|_| Stop::Local("pass_not_recorded"))?;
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
