//! The review feedback the daemon reads for a delivered pull request (DPES-852).
//!
//! Feedback is what the people who review the change wrote: a comment, a review or a thread
//! whose author is not the pull request author. Bots count. The forge adapter drops the
//! author's own items and resolved threads, and caps the remote text before a value of these
//! types is built, so the store and the UI receive only what the reviewers said that still
//! needs an answer.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Most items of one kind one read keeps. A read with more is incomplete, never cut silently.
pub const MAX_ITEMS: usize = 100;
/// Most comments one thread keeps from its first page.
pub const MAX_THREAD_COMMENTS: usize = 20;
/// Longest remote body kept, in characters.
pub const MAX_BODY_CHARS: usize = 1_000;

/// The wait after a good read before the pull request is read again.
pub const POLL_INTERVAL_MS: u64 = 5 * 60 * 1_000;
/// The first wait after a failed read. It doubles with each consecutive failure.
pub const BACKOFF_BASE_MS: u64 = 60 * 1_000;
/// The longest wait after a failed read. Also the wait for a rate limit with no known reset.
pub const BACKOFF_CAP_MS: u64 = 15 * 60 * 1_000;

/// The review states that ask for something from the author or are a summary worth reading.
/// An approval and a dismissed review are not feedback, so they are never built.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    ChangesRequested,
    Commented,
}

/// A reviewer's latest review of the pull request. `reviewer` is `None` for an account GitHub
/// no longer names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub reviewer: Option<String>,
    pub state: ReviewState,
    pub body: String,
    pub url: String,
    pub submitted_at: Option<String>,
}

/// A conversation comment on the pull request, or a comment inside a review thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: Option<String>,
    pub body: String,
    pub url: String,
    pub created_at: String,
}

/// An unresolved review thread on a line of code. The daemon never resolves a thread, and it
/// keeps none that GitHub marks resolved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: String,
    pub path: String,
    pub line: Option<u32>,
    pub is_outdated: bool,
    /// The link to the first comment that the reviewers wrote in the thread.
    pub url: String,
    pub comments: Vec<Comment>,
}

/// One successful read. `complete` is true only when every page of every list was read and
/// no list was cut at [`MAX_ITEMS`]; otherwise the lists are a partial view.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feedback {
    pub reviews: Vec<Review>,
    pub comments: Vec<Comment>,
    pub threads: Vec<Thread>,
    pub complete: bool,
}

/// Why a read failed. The message is fixed text the forge adapter chose, never host output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FeedbackFault {
    /// No `gh` could be started.
    NotInstalled,
    /// `gh` has no sign-in for github.com.
    NotAuthenticated,
    /// The sign-in cannot read this repository or pull request.
    Forbidden,
    /// GitHub's rate limit. `reset_at_ms` is the unix time the quota resets, when it is known.
    RateLimited { reset_at_ms: Option<i64> },
    /// Anything else, with a fixed sanitized message.
    Other { message: String },
}

impl FeedbackFault {
    /// A fixed name for logs. The message is never logged.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::NotInstalled => "not_installed",
            Self::NotAuthenticated => "not_authenticated",
            Self::Forbidden => "forbidden",
            Self::RateLimited { .. } => "rate_limited",
            Self::Other { .. } => "other",
        }
    }
}

/// What the daemon stores for one open pull request: its schedule, the last good read, the
/// latest fault and the keys already seen. A pull request with no state has never been read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedbackState {
    pub fetched_at_ms: Option<u64>,
    pub next_poll_at_ms: u64,
    pub observed_at_ms: Option<u64>,
    pub failures: u32,
    pub fault: Option<FeedbackFault>,
    pub feedback: Feedback,
    /// Keys that the latest good read added. Empty after the first read; kept through a fault
    /// until the next good read, so an alert is not lost while the forge is failing.
    pub new_keys: BTreeSet<String>,
    /// Every key the reviewers have already produced, so each one is alerted once.
    pub seen_keys: BTreeSet<String>,
}

impl FeedbackState {
    /// Records one read at `now_ms`. A good read clears the fault and schedules the next read
    /// [`POLL_INTERVAL_MS`] later. The first good read observes the pull request and alerts on
    /// nothing. A failed read keeps the last good view and waits, doubling with each failure up
    /// to [`BACKOFF_CAP_MS`] and never past a rate limit's reset.
    pub fn apply(&mut self, now_ms: u64, read: Result<Feedback, FeedbackFault>) {
        self.fetched_at_ms = Some(now_ms);
        match read {
            Ok(feedback) => {
                let keys = keys_of(&feedback);
                self.new_keys = match self.observed_at_ms {
                    None => BTreeSet::new(),
                    Some(_) => keys.difference(&self.seen_keys).cloned().collect(),
                };
                if self.observed_at_ms.is_none() {
                    self.observed_at_ms = Some(now_ms);
                }
                self.seen_keys.extend(keys);
                self.feedback = feedback;
                self.fault = None;
                self.failures = 0;
                self.next_poll_at_ms = now_ms + POLL_INTERVAL_MS;
            }
            Err(fault) => {
                self.failures = self.failures.saturating_add(1);
                let backoff = backoff_ms(self.failures);
                let wait = match fault {
                    FeedbackFault::RateLimited { reset_at_ms } => {
                        let until_reset = match reset_at_ms {
                            Some(reset) => u64::try_from(reset).unwrap_or(0).saturating_sub(now_ms),
                            None => BACKOFF_CAP_MS,
                        };
                        backoff.max(until_reset)
                    }
                    _ => backoff,
                };
                self.next_poll_at_ms = now_ms + wait;
                self.fault = Some(fault);
            }
        }
    }
}

/// The keys of every item in a read: `review:<id>`, `comment:<id>`, `thread:<id>` and
/// `thread_comment:<id>`. An alert is deduplicated on its key.
pub fn keys_of(feedback: &Feedback) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    keys.extend(
        feedback
            .reviews
            .iter()
            .map(|review| format!("review:{}", review.id)),
    );
    keys.extend(
        feedback
            .comments
            .iter()
            .map(|comment| format!("comment:{}", comment.id)),
    );
    for thread in &feedback.threads {
        keys.insert(format!("thread:{}", thread.id));
        keys.extend(
            thread
                .comments
                .iter()
                .map(|comment| format!("thread_comment:{}", comment.id)),
        );
    }
    keys
}

/// Most failed checks one `ChecksFailed` event names. The rest are counted, so one red head stays
/// one short event (DPES-1108).
pub const MAX_LISTED_CHECKS: usize = 5;

/// A check that failed on the head of a pull request, as the watch reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailedCheck {
    pub name: String,
    pub workflow: Option<String>,
    /// The check's own page, when GitHub gives one.
    pub link: Option<String>,
}

/// One event the watch of a worker's pull request reports (DPES-1108). A check or a conflict is about
/// the head; the others are about one item of the forge, which keeps its key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullRequestEvent {
    /// Every check of `head_sha` has finished and at least one failed. `more` counts the failed
    /// checks beyond `checks`.
    ChecksFailed {
        head_sha: String,
        checks: Vec<FailedCheck>,
        more: usize,
    },
    /// The head does not merge into `base_branch` any more.
    Conflict {
        head_sha: String,
        base_branch: String,
    },
    /// A reviewer's review that asks for a change, or a review with a body.
    Review {
        id: String,
        author: Option<String>,
        state: ReviewState,
        body: String,
        url: String,
    },
    /// A conversation comment on the pull request.
    Comment {
        id: String,
        author: Option<String>,
        body: String,
        url: String,
    },
    /// A comment in an unresolved review thread, with the thread's place in the code.
    ThreadComment {
        id: String,
        thread_id: String,
        path: String,
        line: Option<u32>,
        author: Option<String>,
        body: String,
        url: String,
    },
}

impl PullRequestEvent {
    /// The key of the item this event reports, spelled as [`keys_of`] spells it. A check or a
    /// conflict reports the head rather than an item, so it has none.
    pub fn item_key(&self) -> Option<String> {
        match self {
            Self::Review { id, .. } => Some(format!("review:{id}")),
            Self::Comment { id, .. } => Some(format!("comment:{id}")),
            Self::ThreadComment { id, .. } => Some(format!("thread_comment:{id}")),
            Self::ChecksFailed { .. } | Self::Conflict { .. } => None,
        }
    }
}

/// The wait after `failures` consecutive failed reads: [`BACKOFF_BASE_MS`] doubled per failure,
/// capped at [`BACKOFF_CAP_MS`].
pub fn backoff_ms(failures: u32) -> u64 {
    let doublings = failures.saturating_sub(1).min(20);
    BACKOFF_BASE_MS
        .saturating_mul(1_u64 << doublings)
        .min(BACKOFF_CAP_MS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(id: &str) -> Comment {
        Comment {
            id: id.to_owned(),
            author: Some("bob".to_owned()),
            body: "Please split this.".to_owned(),
            url: format!("https://github.com/o/r/pull/7#issuecomment-{id}"),
            created_at: "2026-11-25T09:00:00Z".to_owned(),
        }
    }

    fn read_with(ids: &[&str]) -> Feedback {
        Feedback {
            comments: ids.iter().map(|id| comment(id)).collect(),
            complete: true,
            ..Feedback::default()
        }
    }

    #[test]
    fn first_read_observes_the_pull_request_and_alerts_on_nothing() {
        let mut state = FeedbackState::default();
        state.apply(1_000, Ok(read_with(&["IC_1", "IC_2"])));
        assert_eq!(state.observed_at_ms, Some(1_000));
        assert!(
            state.new_keys.is_empty(),
            "the first read is not an alert storm"
        );
        assert_eq!(state.seen_keys.len(), 2);
        assert_eq!(state.next_poll_at_ms, 1_000 + POLL_INTERVAL_MS);
    }

    #[test]
    fn a_later_read_alerts_each_new_key_once() {
        let mut state = FeedbackState::default();
        state.apply(1_000, Ok(read_with(&["IC_1"])));
        state.apply(2_000, Ok(read_with(&["IC_1", "IC_2"])));
        assert_eq!(state.new_keys, BTreeSet::from(["comment:IC_2".to_owned()]));
        state.apply(3_000, Ok(read_with(&["IC_1", "IC_2"])));
        assert!(
            state.new_keys.is_empty(),
            "a key already seen is not alerted again"
        );
    }

    #[test]
    fn a_failed_read_keeps_the_last_view_and_backs_off_by_doubling() {
        let mut state = FeedbackState::default();
        state.apply(1_000, Ok(read_with(&["IC_1"])));
        state.apply(2_000, Err(FeedbackFault::NotAuthenticated));
        assert_eq!(state.fault, Some(FeedbackFault::NotAuthenticated));
        assert_eq!(
            state.feedback.comments.len(),
            1,
            "the last good view is kept"
        );
        assert_eq!(state.next_poll_at_ms, 2_000 + BACKOFF_BASE_MS);
        state.apply(3_000, Err(FeedbackFault::NotAuthenticated));
        assert_eq!(state.next_poll_at_ms, 3_000 + 2 * BACKOFF_BASE_MS);
        assert_eq!(state.failures, 2);
    }

    #[test]
    fn a_rate_limit_waits_for_its_reset_and_a_good_read_clears_the_fault() {
        let mut state = FeedbackState::default();
        let now: u64 = 1_000_000;
        let reset: i64 = 1_000_000 + 2 * 60 * 60 * 1_000;
        state.apply(
            now,
            Err(FeedbackFault::RateLimited {
                reset_at_ms: Some(reset),
            }),
        );
        assert_eq!(state.next_poll_at_ms, u64::try_from(reset).unwrap());
        state.apply(u64::try_from(reset).unwrap(), Ok(read_with(&[])));
        assert_eq!(state.fault, None);
        assert_eq!(state.failures, 0);
    }

    #[test]
    fn a_rate_limit_with_no_known_reset_waits_the_cap() {
        let mut state = FeedbackState::default();
        state.apply(1_000, Err(FeedbackFault::RateLimited { reset_at_ms: None }));
        assert_eq!(state.next_poll_at_ms, 1_000 + BACKOFF_CAP_MS);
    }

    #[test]
    fn backoff_doubles_and_stops_at_the_cap() {
        assert_eq!(backoff_ms(1), BACKOFF_BASE_MS);
        assert_eq!(backoff_ms(2), 2 * BACKOFF_BASE_MS);
        assert_eq!(backoff_ms(50), BACKOFF_CAP_MS);
    }

    #[test]
    fn keys_cover_every_kind_of_item() {
        let thread = Thread {
            id: "PRRT_1".to_owned(),
            path: "src/lib.rs".to_owned(),
            line: Some(4),
            is_outdated: false,
            url: "https://github.com/o/r/pull/7#discussion_r1".to_owned(),
            comments: vec![comment("PRRC_1")],
        };
        let feedback = Feedback {
            threads: vec![thread],
            ..read_with(&["IC_1"])
        };
        let keys = keys_of(&feedback);
        assert_eq!(
            keys,
            BTreeSet::from([
                "comment:IC_1".to_owned(),
                "thread:PRRT_1".to_owned(),
                "thread_comment:PRRC_1".to_owned(),
            ])
        );
    }
}
