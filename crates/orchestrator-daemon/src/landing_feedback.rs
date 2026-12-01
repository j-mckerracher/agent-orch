//! The review feedback of the delivered pull requests (DPES-852). A pass reads the comments,
//! reviews and unresolved threads of each open pull request that a task delivered, through the
//! operator's own `gh` (see `orchestrator_git::github::feedback`), and stores what the reviewers
//! wrote for the Review & Decisions view. The pass never writes to the forge.
//!
//! It runs on the landing thread right after [`DaemonApi::landing_tick`]. A pass happens at most
//! every [`FEEDBACK_TICK_MS`] and reads at most [`FEEDBACK_READS_PER_TICK`] pull requests, the
//! longest-unread first. A good read waits `POLL_INTERVAL_MS`; a failed read backs off by doubling
//! (`FeedbackState::apply`). A fault that every pull request shares (no `gh`, no sign-in, a rate
//! limit) is recorded on the rest of the pass without another call, and a rate limit holds the
//! passes until its reset time. Only a fault's fixed kind reaches a log, never host output.
//!
//! The clock is a parameter, as in `landing`: the thread passes wall time and a test passes any
//! reading.

use std::collections::BTreeSet;

use orchestrator_core::landing::PrState;
use orchestrator_core::pr_feedback::{Feedback, FeedbackFault, BACKOFF_CAP_MS};
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_store::PullRequestRow;
use serde_json::{json, Value};

use super::landing::lock;
use super::*;

const LOG: &str = "pr_feedback";
/// Milliseconds between two feedback passes.
pub(super) const FEEDBACK_TICK_MS: u64 = 30_000;
/// Pull requests one pass reads at most.
pub(super) const FEEDBACK_READS_PER_TICK: usize = 5;
/// Rows a pass scans for due pull requests, and rows `pulls.feedback` lists.
const SCAN_LIMIT: usize = 1_000;
/// The fixed text of the fault for a project whose origin is not a GitHub repository.
const NO_GITHUB_ORIGIN: &str = "the project's origin is not a GitHub repository";

impl DaemonApi {
    /// One pass at `now_ms`, when one is due: reads the due pull requests and stores each read.
    /// Returns the number of `GitHub` reads made. A store write holds the serving gate, so a
    /// closed gate ends the pass.
    pub(super) fn feedback_tick(&self, now_ms: u64) -> usize {
        if now_ms < lock(&self.landing.schedule).feedback_next_ms {
            return 0;
        }
        let Ok(due) = self.feedback_due(now_ms) else {
            self.config
                .diagnostics
                .warn(LOG, "feedback_list_failed", &[]);
            return 0;
        };
        lock(&self.landing.schedule).feedback_next_ms = now_ms + FEEDBACK_TICK_MS;
        let mut reads = 0;
        let mut shared: Option<FeedbackFault> = None;
        for row in due {
            let read = match shared.clone() {
                Some(fault) => Err(fault),
                None => {
                    reads += 1;
                    let read = self.feedback_read(&row);
                    if let Err(fault) = &read {
                        self.config.diagnostics.warn(
                            LOG,
                            "feedback_read_failed",
                            &[("task", row.task_id.as_str()), ("fault", fault.kind())],
                        );
                        if is_shared(fault) {
                            self.hold_passes(fault, now_ms);
                            shared = Some(fault.clone());
                        }
                    }
                    read
                }
            };
            self.store_feedback(&row, now_ms, read);
        }
        reads
    }

    /// The open pull requests of projects on GitHub whose wait has passed, longest-unread first,
    /// at most [`FEEDBACK_READS_PER_TICK`]. An archived or local-only project is never read.
    fn feedback_due(&self, now_ms: u64) -> Result<Vec<PullRequestRow>, ()> {
        let archived: BTreeSet<String> = self
            .store
            .archived_project_ids()
            .map_err(|_| ())?
            .into_iter()
            .collect();
        let mut due: Vec<(u64, PullRequestRow)> = Vec::new();
        for row in self
            .store
            .list_pull_requests(None, SCAN_LIMIT)
            .map_err(|_| ())?
        {
            if row.state != PrState::Open
                || archived.contains(&row.project_id)
                || !self.on_github(&row.project_id)
            {
                continue;
            }
            let next = self
                .store
                .pull_request_feedback(&row.task_id)
                .map_err(|_| ())?
                .map_or(0, |state| state.next_poll_at_ms);
            if now_ms >= next {
                due.push((next, row));
            }
        }
        due.sort_by_key(|(next, _)| *next);
        due.truncate(FEEDBACK_READS_PER_TICK);
        Ok(due.into_iter().map(|(_, row)| row).collect())
    }

    /// One read of the pull request of `row`, from the repository its project's origin names.
    fn feedback_read(&self, row: &PullRequestRow) -> Result<Feedback, FeedbackFault> {
        let repo = self
            .repo_for_project(&row.project_id)
            .map_err(|_| FeedbackFault::Other {
                message: NO_GITHUB_ORIGIN.to_owned(),
            })?;
        self.github.feedback(&repo, row.number)
    }

    /// Applies a read to the stored state of `row`'s pull request and writes the state back.
    fn store_feedback(
        &self,
        row: &PullRequestRow,
        now_ms: u64,
        read: Result<Feedback, FeedbackFault>,
    ) {
        let mut state = match self.store.pull_request_feedback(&row.task_id) {
            Ok(state) => state.unwrap_or_default(),
            Err(_) => {
                self.config.diagnostics.warn(
                    LOG,
                    "feedback_state_unreadable",
                    &[("task", row.task_id.as_str())],
                );
                return;
            }
        };
        state.apply(now_ms, read);
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
        if self
            .store
            .record_pull_request_feedback(&row.task_id, &state)
            .is_err()
        {
            self.config.diagnostics.warn(
                LOG,
                "feedback_store_failed",
                &[("task", row.task_id.as_str())],
            );
        }
    }

    /// Holds the passes for a fault every pull request shares. A rate limit holds them until its
    /// reset time, or for the longest wait when the reset is unknown. The other faults keep the
    /// pass interval; each pull request still backs off on its own.
    fn hold_passes(&self, fault: &FeedbackFault, now_ms: u64) {
        let until = match fault {
            FeedbackFault::RateLimited {
                reset_at_ms: Some(reset),
            } => u64::try_from(*reset).unwrap_or(now_ms + BACKOFF_CAP_MS),
            FeedbackFault::RateLimited { reset_at_ms: None } => now_ms + BACKOFF_CAP_MS,
            _ => return,
        };
        lock(&self.landing.schedule).feedback_next_ms = until;
    }

    /// Whether a project reads the forge: it is not local-only.
    pub(super) fn on_github(&self, project_id: &str) -> bool {
        self.project_landing(project_id)
            .is_ok_and(|(mode, _)| mode != ProjectMode::LocalOnly)
    }

    /// `pulls.feedback`: the stored review feedback of each open pull request of a project on
    /// GitHub that has been read at least once. A read; needs `landing`.
    pub(super) fn pulls_feedback(&self, _params: Value) -> Result<Value, RpcError> {
        let mut items = Vec::new();
        for row in self
            .store
            .list_pull_requests(None, SCAN_LIMIT)
            .map_err(map_store_error)?
        {
            if row.state != PrState::Open || !self.on_github(&row.project_id) {
                continue;
            }
            let Some(state) = self
                .store
                .pull_request_feedback(&row.task_id)
                .map_err(map_store_error)?
            else {
                continue;
            };
            let url = self
                .store
                .pull_request_repo(&row.task_id)
                .map_err(map_store_error)?
                .map(|(owner, name)| {
                    format!("https://github.com/{owner}/{name}/pull/{}", row.number)
                });
            items.push(json!({
                "task_id": row.task_id,
                "project_id": row.project_id,
                "number": row.number,
                "url": url,
                "fetched_at_ms": state.fetched_at_ms,
                "next_poll_at_ms": state.next_poll_at_ms,
                "observed_at_ms": state.observed_at_ms,
                "fault": state.fault,
                "feedback": state.feedback,
                "new_keys": state.new_keys,
            }));
        }
        Ok(json!({ "items": items }))
    }
}

/// The faults the whole account shares: one read proves them for every pull request.
fn is_shared(fault: &FeedbackFault) -> bool {
    matches!(
        fault,
        FeedbackFault::NotInstalled
            | FeedbackFault::NotAuthenticated
            | FeedbackFault::RateLimited { .. }
    )
}
