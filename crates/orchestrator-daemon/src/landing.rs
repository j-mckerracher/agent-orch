//! The pull request poller and the landing thread (DPES-1105 phase 4c).
//!
//! One thread, "landing", runs a pass every two seconds, and sooner when an approval pokes it.
//! A pass does two things. [`DaemonApi::merge_pending`] runs the merge of every approved
//! `delivery.merge` proposal, outside the idempotency gate (see `api_landing`). Then
//! [`DaemonApi::landing_tick`] polls the pull requests of tasks that deliver by pull request:
//! the user opens each pull request by hand and the daemon only reads it, or the task's worker
//! opened it and `pr_adopt` adopted it, after which the poller follows it through the worker's wait.
//! The poller never opens, closes, comments on, or merges a pull request.
//! [`DaemonApi::feedback_tick`] then reads the review feedback of those pull requests, on its
//! own schedule (see `landing_feedback`).
//!
//! Bounds: at most 20 `GitHub` calls a tick; a tick every 120 seconds while a pull request is
//! watched and every 600 seconds when none is; a failing pull request backs off by doubling up
//! to 15 minutes; a `RateLimited` answer pauses the poller for 15 minutes. A read that fails
//! before the host answered stores nothing. Only the fixed text of a `GitHubError`, the task
//! id and a project code reach a log: never a title, a check name, a URL or host output.
//!
//! The clock is a parameter of both entry points: the thread passes wall time and a test
//! passes any reading and calls them directly.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Condvar, Weak};
use std::thread::{self, JoinHandle};

use crate::health_audit::HealthBeat;

use orchestrator_core::contract::{DeliveryPolicy, TaskKind};
use orchestrator_core::landing::PrState;
use orchestrator_core::orchestrator_action::{Action, ActionKind as ProposalKind};
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_git::github::{GitHubError, PullRequestView, RepoRef};
use orchestrator_store::{
    HealthCause, PullRequestChange, PullRequestRow, PullRequestSeen, StoredCheck, WatcherHealth,
};

use super::*;

const LOG: &str = "landing";
/// How often the loop thread runs a pass.
const TICK: Duration = Duration::from_secs(2);
/// Milliseconds between polls while a pull request is watched.
pub(super) const BUSY_INTERVAL_MS: u64 = 120_000;
/// Milliseconds between polls when none is.
pub(super) const IDLE_INTERVAL_MS: u64 = 600_000;
/// Most `GitHub` calls one poll makes.
pub(super) const MAX_CALLS_PER_TICK: usize = 20;
/// Longest backoff of one failing pull request, and the pause after `RateLimited`.
pub(super) const BACKOFF_CAP_MS: u64 = 15 * 60 * 1000;
/// Fewest milliseconds between two `pulls.refresh` of one task.
pub(super) const REFRESH_MIN_MS: u64 = 10_000;
/// The window, in milliseconds, and the most `pulls.refresh` reads inside it across all tasks.
pub(super) const REFRESH_WINDOW_MS: u64 = 60_000;
pub(super) const REFRESH_GLOBAL_CAP: usize = 20;
/// Milliseconds between two reads that settle a merge whose reply was lost.
pub(super) const SETTLE_INTERVAL_MS: u64 = 120_000;
/// Reads of a still-open pull request after which a lost merge reply is given up.
pub(super) const SETTLE_READS: u8 = 3;
/// Entries a schedule map may hold before stale ones are dropped.
const SCHEDULE_CAP: usize = 1_000;
/// Pending merge proposals read when a pull request moves.
const SUPERSEDE_PAGE: usize = 200;
/// Open pull requests per store page, when the poller lists every one it watches.
const PULL_REQUEST_PAGE: i64 = 500;

#[derive(Default)]
struct Signal {
    stop: bool,
    poke: bool,
}

/// In-memory schedule: a restart empties it, which only makes the next pass read sooner.
#[derive(Default)]
pub(super) struct Schedule {
    pub(super) cloud_repair_next_ms: u64,
    pub(super) cloud_repair_in_flight: bool,
    pub(super) cloud_repair_cursor: String,
    pub(super) cloud_repair_message_cursor: i64,
    /// No poll before this time.
    pub(super) next_poll_ms: u64,
    /// No poll at all before this time (a `RateLimited` answer).
    pub(super) paused_until_ms: u64,
    /// The last state journaled for the watcher, and when (see `journal_watcher_state`).
    pub(super) watcher: HealthBeat<WatcherHealth>,
    /// No feedback pass before this time (see `landing_feedback`).
    pub(super) feedback_next_ms: u64,
    /// No poll of this task before this time.
    pub(super) next_due: BTreeMap<String, u64>,
    /// Consecutive failed reads per task.
    pub(super) failures: BTreeMap<String, u32>,
    /// When `pulls.refresh` last read each task.
    pub(super) refreshed: BTreeMap<String, u64>,
    /// When each `pulls.refresh` read of the last minute was made, any task.
    pub(super) refresh_times: Vec<u64>,
    /// Projects already named in a log line this run.
    pub(super) announced: BTreeSet<String>,
    /// No settle read of this merge attempt before this time.
    pub(super) settle_due: BTreeMap<String, u64>,
    /// Reads that found a lost-reply merge still open, per proposal.
    pub(super) unknown_reads: BTreeMap<String, u8>,
    /// When each pending pull request receipt may next be read, by `task/run/attempt` (`api_pr_settle`).
    pub(super) pr_settle_due: BTreeMap<String, u64>,
    /// Where the next settle pass resumes among the `pr_pending` receipts; 0 starts over.
    pub(super) pr_settle_cursor: i64,
    /// When each pull request receipt may next be read after a failure of its own (`api_pr_settle`).
    pub(super) pr_settle_cooldown: BTreeMap<String, u64>,
    /// Where the next settle pass of returned receipts resumes, by rowid; 0 starts over (`api_pr_settle`).
    pub(super) returned_settle_cursor: i64,
    /// No check of this claim (`pr_adopt`, keyed by attempt and URL) before this time.
    pub(super) claim_due: BTreeMap<String, u64>,
    /// When each returned receipt may next be read, keyed as `pr_settle_due` is (`api_pr_settle`).
    pub(super) returned_due: BTreeMap<String, u64>,
    /// No watch read of this waiting pull request's task before this time (`pr_watch`).
    pub(super) pr_watch_due: BTreeMap<String, u64>,
    /// The login the worker posts as and when the cache entry expires (`pr_watch`).
    pub(super) viewer: Option<(String, u64)>,
    /// The pull request views the landing poll read, by task, for the watch pass that follows it.
    read_views: BTreeMap<String, ReadView>,
    /// No revert pass before this time (see `landing_reverts`).
    pub(super) reverts_next_ms: u64,
    /// When each (project, base branch) pair's next revert scan may run (see `landing_reverts`).
    pub(super) reverts_due: BTreeMap<(String, String), u64>,
}

/// A pull request view the landing poll read, kept for the watch pass that reads the same pull request
/// next (DPES-1295). A view serves one watch pass, and only while it is recent.
struct ReadView {
    number: u64,
    observed_ms: u64,
    view: PullRequestView,
}

/// How long a view the landing poll read serves the watch pass that follows it.
const READ_VIEW_REUSE_MS: u64 = 30_000;

/// The landing thread's handle, signal and schedule, kept by the API.
#[derive(Default)]
pub(super) struct LandingState {
    thread: Mutex<Option<JoinHandle<()>>>,
    signal: Arc<(Mutex<Signal>, Condvar)>,
    pub(super) schedule: Mutex<Schedule>,
}

/// What one poll did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PollReport {
    /// Pull requests read.
    pub polled: usize,
    /// Reads that created or changed a row.
    pub changed: usize,
    /// Tasks whose pull request was not found yet.
    pub not_found: usize,
    /// Reads that failed.
    pub failed: usize,
    /// `GitHub` calls made.
    pub calls: usize,
}

/// A task whose pull request the poller follows.
pub(super) struct Watched {
    pub(super) task_id: String,
    pub(super) project_id: String,
    pub(super) branch: String,
    /// The number of the stored pull request, if one was found.
    pub(super) number: Option<u64>,
}

enum CloudFirstBranch {
    Local,
    Unverified,
    Verified(orchestrator_store::DeliveryRecord),
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// The text the log may carry for a refused host call.
fn error_text(error: GitHubError) -> String {
    error.to_string()
}

impl DaemonApi {
    /// Spawns the thread "landing": a pass, then two seconds of sleep, until stopped or poked.
    /// It holds only a weak reference, so a dropped API ends it. Called once by `main` after
    /// the API is in an `Arc`; the API never starts it for itself, so a test that builds one
    /// never has a poller behind it.
    pub(crate) fn start_landing(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        let signal = self.landing.signal.clone();
        let spawned = thread::Builder::new()
            .name("landing".into())
            .spawn(move || loop {
                let Some(api) = weak.upgrade() else {
                    return;
                };
                // No guard held here: only the phases that act take one (see `landing_tick`).
                if crate::executor::serving(&api.stop_gate).is_some() {
                    let now_ms = crate::executor::unix_now_ms();
                    let passed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        api.merge_pending(now_ms);
                        api.pr_create_pending();
                        api.local_pr_create_pending(now_ms);
                        api.adopt_pull_requests(now_ms);
                        api.landing_tick(now_ms);
                        api.feedback_tick(now_ms);
                        api.revert_tick(now_ms);
                        api.pr_watch_tick(now_ms);
                        api.cloud_pr_repair_tick(now_ms);
                    }));
                    if passed.is_err() {
                        api.config
                            .diagnostics
                            .error(LOG, "landing_pass_panicked", &[]);
                    }
                }
                drop(api);
                let (flag, wake) = &*signal;
                let (mut state, _) = wake
                    .wait_timeout_while(lock(flag), TICK, |state| !state.stop && !state.poke)
                    .unwrap_or_else(|error| error.into_inner());
                if state.stop {
                    return;
                }
                state.poke = false;
            });
        match spawned {
            Ok(thread) => *lock(&self.landing.thread) = Some(thread),
            Err(_) => self
                .config
                .diagnostics
                .error(LOG, "landing_thread_not_started", &[]),
        }
    }

    /// Stops the landing thread and waits for it. Nothing happens when none runs.
    pub(super) fn stop_landing(&self) {
        let Some(thread) = lock(&self.landing.thread).take() else {
            return;
        };
        let (flag, wake) = &*self.landing.signal;
        lock(flag).stop = true;
        wake.notify_all();
        if thread.join().is_err() {
            self.config
                .diagnostics
                .warn(LOG, "landing_thread_panicked", &[]);
            return;
        }
        // The thread joined cleanly, so it writes nothing more: the stop row is the watcher's last word.
        // A panic or crash stops without a row, which is correct: nothing is fabricated.
        if let Err(error) = self
            .store
            .record_watcher_health(WatcherHealth::Stopped, HealthCause::Changed)
        {
            self.config.diagnostics.warn(
                LOG,
                "cannot_record_watcher_health",
                &[("error", &error.to_string())],
            );
        }
    }

    /// Asks the landing thread to run a pass now: an approved merge is waiting.
    pub(super) fn poke_landing(&self) {
        let (flag, wake) = &*self.landing.signal;
        lock(flag).poke = true;
        wake.notify_all();
    }

    /// Journals the PR watcher's state when it changed or a heartbeat is due. Every tick calls it,
    /// so it reads the schedule and never the network. A closed stop gate skips it, since that
    /// also ends the tick.
    fn journal_watcher_state(&self, now_ms: u64) {
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
        let (state, cause) = {
            let mut schedule = lock(&self.landing.schedule);
            let state = if now_ms < schedule.paused_until_ms {
                WatcherHealth::RateLimited
            } else {
                WatcherHealth::Polling
            };
            (state, schedule.watcher.observe(state, now_ms))
        };
        let Some(cause) = cause else {
            return;
        };
        if let Err(error) = self.store.record_watcher_health(state, cause) {
            self.config.diagnostics.warn(
                LOG,
                "cannot_record_watcher_health",
                &[("error", &error.to_string())],
            );
        }
    }

    /// One poll at `now_ms`, when one is due. Reads the pull request of each watched task,
    /// stores what changed and supersedes the merge cards that no longer match. Never starts an
    /// agent, never writes to a remote. The reads hold no stop gate, so a poll in flight never
    /// makes an idle shutdown refuse; each store write holds a read guard and a closed gate
    /// ends the tick.
    pub(super) fn landing_tick(&self, now_ms: u64) -> PollReport {
        let mut report = PollReport::default();
        self.journal_watcher_state(now_ms);
        {
            let schedule = lock(&self.landing.schedule);
            if now_ms < schedule.next_poll_ms || now_ms < schedule.paused_until_ms {
                return report;
            }
        }
        let (watched, any_open) = match self.watched_tasks(now_ms) {
            Ok(found) => found,
            Err(()) => {
                self.config.diagnostics.warn(LOG, "poll_list_failed", &[]);
                return report;
            }
        };
        // A task waiting out a backoff still counts as watched: it is not an idle poller.
        lock(&self.landing.schedule).next_poll_ms = now_ms
            + if any_open {
                BUSY_INTERVAL_MS
            } else {
                IDLE_INTERVAL_MS
            };
        let mut repos: HashMap<String, Option<RepoRef>> = HashMap::new();
        for task in watched {
            // A task not yet found costs two calls (find, then view): never past the bound.
            if report.calls + 2 > MAX_CALLS_PER_TICK {
                break;
            }
            let repo = match repos.get(&task.project_id) {
                Some(repo) => repo.clone(),
                None => {
                    report.calls += 1;
                    let found = self.repo_for_project(&task.project_id);
                    let repo = match found {
                        Ok(repo) => Some(repo),
                        Err(GitHubError::RateLimited) => {
                            self.pause(now_ms);
                            return report;
                        }
                        Err(error) => {
                            self.announce_skipped(&task.project_id, error);
                            None
                        }
                    };
                    repos.insert(task.project_id.clone(), repo.clone());
                    repo
                }
            };
            let Some(repo) = repo else {
                continue;
            };
            let observed = match self.read_one(&task, &repo, &mut report.calls) {
                Ok(Some((number, view))) => {
                    let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
                        return report;
                    };
                    self.store_one(&task, &repo, number, &view, now_ms)
                        .map(Some)
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            match observed {
                Ok(Some(change)) => {
                    report.polled += 1;
                    if matches!(
                        change,
                        PullRequestChange::Created | PullRequestChange::Changed
                    ) {
                        report.changed += 1;
                    }
                    self.polled_ok(&task.task_id, now_ms);
                }
                Ok(None) => {
                    report.not_found += 1;
                    self.polled_ok(&task.task_id, now_ms);
                }
                Err(GitHubError::RateLimited) => {
                    report.failed += 1;
                    self.pause(now_ms);
                    return report;
                }
                Err(error) => {
                    report.failed += 1;
                    self.poll_failed(&task.task_id, error, now_ms);
                }
            }
        }
        report
    }

    /// The tasks to read this tick: delivery by pull request, in a project that is not archived and not
    /// `local-only`, whose backoff has passed, the longest-unread first so no task starves behind others.
    /// An implement task that is succeeded, waiting, or running is read while its stored pull request is
    /// open. One with no stored pull request is read by its pushed branch until a pull request is found,
    /// unless its pull request already settled. Archived and discarded tasks are not read. At most 20 of
    /// them. The flag says whether any task is watched at all, due or not.
    fn watched_tasks(&self, now_ms: u64) -> Result<(Vec<Watched>, bool), ()> {
        let tasks = self.store.list().map_err(|_| ())?;
        let archived: BTreeSet<String> = self
            .store
            .archived_project_ids()
            .map_err(|_| ())?
            .into_iter()
            .collect();
        let inactive = self
            .store
            .archived_or_discarded_task_ids()
            .map_err(|_| ())?;
        let settled = self
            .store
            .settled_pull_request_task_ids()
            .map_err(|_| ())?;
        let open = self.open_pull_requests()?;
        let mut modes: HashMap<String, bool> = HashMap::new();
        let mut watched: Vec<(u64, Watched)> = Vec::new();
        let mut any_open = false;
        for task in tasks {
            let project_id = &task.contract.project_id;
            let watchable = matches!(
                task.state,
                TaskState::Succeeded | TaskState::Waiting | TaskState::Running
            );
            if !watchable
                || task.contract.kind != TaskKind::Implement
                || task.contract.delivery != DeliveryPolicy::PullRequest
                || archived.contains(project_id)
                || inactive.contains(&task.contract.id)
            {
                continue;
            }
            let row = open.get(&task.contract.id);
            if row.is_none() && settled.contains(&task.contract.id) {
                // The task's pull request settled (merged or closed), so there is nothing to read.
                continue;
            }
            let aims_at_a_pull_request = match modes.get(project_id) {
                Some(answer) => *answer,
                None => {
                    let answer = self
                        .project_landing(project_id)
                        .is_ok_and(|(mode, _)| mode != ProjectMode::LocalOnly);
                    modes.insert(project_id.clone(), answer);
                    answer
                }
            };
            if !aims_at_a_pull_request {
                continue;
            }
            any_open = true;
            let due = lock(&self.landing.schedule)
                .next_due
                .get(&task.contract.id)
                .copied()
                .unwrap_or(0);
            if now_ms < due {
                continue;
            }
            let branch = match row {
                Some(row) => row.branch.clone(),
                None => match self.cloud_first_branch(&task.contract.id).map_err(|_| ())? {
                    CloudFirstBranch::Verified(delivery) => delivery.branch,
                    CloudFirstBranch::Unverified => continue,
                    CloudFirstBranch::Local => {
                        match self.store.workspaces_for_task(&task.contract.id) {
                            Ok(spaces) => match spaces.last() {
                                Some(space) if !space.is_in_place() => space.branch.clone(),
                                _ => continue,
                            },
                            Err(_) => continue,
                        }
                    }
                },
            };
            watched.push((
                due,
                Watched {
                    task_id: task.contract.id.clone(),
                    project_id: project_id.clone(),
                    branch,
                    number: row.map(|row| row.number),
                },
            ));
        }
        watched.sort_by_key(|(due, _)| *due);
        watched.truncate(MAX_CALLS_PER_TICK);
        Ok((
            watched.into_iter().map(|(_, task)| task).collect(),
            any_open,
        ))
    }

    /// Every open pull request, by task. Paged through the store, so no count caps what is watched.
    fn open_pull_requests(&self) -> Result<BTreeMap<String, PullRequestRow>, ()> {
        let mut rows: BTreeMap<String, PullRequestRow> = BTreeMap::new();
        let mut after = (0_i64, String::new());
        loop {
            let page = self
                .store
                .list_open_pull_requests_after(after.0, &after.1, PULL_REQUEST_PAGE)
                .map_err(|_| ())?;
            let full = i64::try_from(page.len()).is_ok_and(|len| len == PULL_REQUEST_PAGE);
            if let Some(last) = page.last() {
                after = (last.changed_ms, last.task_id.clone());
            }
            rows.extend(page.into_iter().map(|row| (row.task_id.clone(), row)));
            if !full {
                return Ok(rows);
            }
        }
    }

    /// The GitHub repository a project's `origin` names. A project whose root is not a Git work
    /// tree is not on GitHub for this purpose.
    pub(super) fn repo_for_project(&self, project_id: &str) -> Result<RepoRef, GitHubError> {
        let repository =
            Repository::new(Path::new(project_id)).map_err(|_| GitHubError::NotFound)?;
        self.github.repo_of(&repository)
    }

    /// Reads one task's pull request once and stores what changed, for a caller that already
    /// holds the stop gate. See [`Self::read_one`] and [`Self::store_one`].
    pub(super) fn observe_one(
        &self,
        task: &Watched,
        repo: &RepoRef,
        now_ms: u64,
        calls: &mut usize,
    ) -> Result<Option<PullRequestChange>, GitHubError> {
        match self.read_one(task, repo, calls)? {
            Some((number, view)) => self.store_one(task, repo, number, &view, now_ms).map(Some),
            None => Ok(None),
        }
    }

    /// Reads one task's pull request from the host and stores nothing. Finds the pull request
    /// by the task's branch when none is stored. `Ok(None)`: no pull request yet, which is no
    /// error, because the user may not have opened it. Counts each `GitHub` call in `calls`.
    fn read_one(
        &self,
        task: &Watched,
        repo: &RepoRef,
        calls: &mut usize,
    ) -> Result<Option<(u64, PullRequestView)>, GitHubError> {
        let initial_cloud = if task.number.is_none() {
            match self.cloud_first_branch(&task.task_id)? {
                CloudFirstBranch::Local => None,
                CloudFirstBranch::Unverified => return Ok(None),
                CloudFirstBranch::Verified(delivery) => {
                    let Some(base) = crate::executor::worker_environment::pull_request_base_for(
                        &self.store, &task.project_id,
                    ) else {
                        return Ok(None);
                    };
                    if !self.store.delivery_repository(&task.task_id)
                        .map_err(|_| GitHubError::Failed("store"))?
                        .is_some_and(|origin| origin.eq_ignore_ascii_case(&repo.to_string()))
                    {
                        return Ok(None);
                    }
                    Some((delivery, base))
                }
            }
        } else {
            None
        };
        let number = match (task.number, initial_cloud.as_ref()) {
            (Some(number), _) => number,
            (None, Some((delivery, base))) => match delivery.pr_number {
                Some(number) => number,
                None => {
                    *calls += 1;
                    let Some(number) = self.github.find_by_branch_at_base(repo, &delivery.branch, base)? else {
                        return Ok(None);
                    };
                    number
                }
            },
            (None, None) => {
                *calls += 1;
                let Some(number) = self.github.find_by_branch(repo, &task.branch)? else {
                    return Ok(None);
                };
                number
            }
        };
        *calls += 1;
        let view = self.github.view(repo, number)?;
        if initial_cloud.is_some_and(|(delivery, base)| {
            !view.same_repository || view.number != number || view.base_branch != base
                || view.head_branch != delivery.branch
        }) {
            return Ok(None);
        }
        Ok(Some((number, view)))
    }

    fn cloud_first_branch(&self, task_id: &str) -> Result<CloudFirstBranch, GitHubError> {
        let store_error = |_| GitHubError::Failed("store");
        let placement = self.store.cloud_placement(task_id).map_err(store_error)?;
        if !placement.is_some_and(|placement| placement.is_cloud_first()) {
            return Ok(CloudFirstBranch::Local);
        }
        let delivery = self.store.delivery_record(task_id).map_err(store_error)?;
        Ok(match delivery {
            Some(delivery) if delivery.check == orchestrator_store::DeliveryCheck::Verified => {
                CloudFirstBranch::Verified(delivery)
            }
            _ => CloudFirstBranch::Unverified,
        })
    }

    /// Stores what a read found, ends the watch of a pull request that merged or closed, and supersedes
    /// the merge cards it outdates.
    pub(super) fn store_one(
        &self,
        task: &Watched,
        repo: &RepoRef,
        number: u64,
        view: &PullRequestView,
        now_ms: u64,
    ) -> Result<PullRequestChange, GitHubError> {
        let seen = seen_of(task, number, view);
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        let previous = self.store.pull_request(&task.task_id).ok().flatten();
        // A pull request stays in the repository it was first read from, whoever opened it.
        if previous.is_some() {
            let bound = self
                .store
                .pull_request_repo(&task.task_id)
                .map_err(|_| GitHubError::Failed("store"))?;
            if let Some((owner, name)) = bound {
                if !owner.eq_ignore_ascii_case(repo.owner())
                    || !name.eq_ignore_ascii_case(repo.name())
                {
                    return Err(GitHubError::Failed("remote_mismatch"));
                }
            }
        }
        if previous.is_none() && view.state == PrState::Open {
            if let CloudFirstBranch::Verified(delivery) = self.cloud_first_branch(&task.task_id)? {
                if delivery.pushed_sha != view.head_sha
                    && !orchestrator_git::branch_push::is_ancestor(
                        Path::new(&task.project_id), &delivery.pushed_sha, &view.head_sha,
                    ).unwrap_or(false)
                {
                    let question_id = super::idempotency::stable_id(
                        "cloud-pr-advanced", &format!("{}:{}", task.task_id, view.head_sha),
                    );
                    self.ask_inner(
                        &question_id,
                        Some(&task.task_id),
                        None,
                        None,
                        &format!("PR #{number} moved before the cloud delivery could be verified. Check the new head before allowing repairs."),
                        &[orchestrator_core::question::QuestionOption::from("Keep watching".to_owned())],
                        None,
                        Some("pr-rewritten"),
                    ).map_err(|_| GitHubError::Failed("store"))?;
                }
            }
        }
        if let (PrState::Merged, Some(merge_sha)) = (view.state, view.merge_sha.as_deref()) {
            // Stored before the merge: a failed write fails this read, so the pull request stays
            // open and the next read sees the merge again.
            self.store
                .record_pull_request_merge_sha(&task.project_id, number, merge_sha)
                .map_err(|_| GitHubError::Failed("store"))?;
        }

        // A rewritten head of a pull request that is not adopted must be checked before observing it, because the
        // observation replaces the stored head the watch compares with (DPES-1295).
        if let Some(row) = previous.as_ref().filter(|row| {
            !row.adopted && view.state == PrState::Open && row.head_sha != view.head_sha
        }) {
            self.rewritten_pull_request(
                &task.task_id,
                number,
                &row.head_sha,
                &view.head_sha,
                &row.project_id,
            );
        }

        let change = self
            .store
            .observe_pull_request(&seen, now)
            .map_err(|_| GitHubError::Failed("store"))?;
        let ended = match view.state {
            PrState::Merged => Some("merged"),
            PrState::Closed => Some("closed"),
            _ => None,
        };
        if let Some(reason) = ended {
            self.store
                .end_pull_request_watch(&task.task_id, reason, now)
                .map_err(|_| GitHubError::Failed("store"))?;
            self.stop_babysit_when_settled(&task.task_id);
        }
        // merges nowhere else.
        self.store
            .bind_pull_request_repo(&task.task_id, repo.owner(), repo.name())
            .map_err(|_| GitHubError::Failed("store"))?;
        if matches!(
            change,
            PullRequestChange::Created | PullRequestChange::Changed
        ) {
            self.supersede_stale_merges(&task.task_id, number, view);
        }
        if let Some(previous) = previous.filter(|row| row.adopted) {
            self.follow_adopted_pull_request(&previous);
        }
        self.remember_read_view(&task.task_id, number, view, now_ms);
        Ok(change)
    }

    /// Moves the pending `delivery.merge` cards of this pull request that are bound to another
    /// head, or to a pull request that is no longer open, to `superseded`. Their digests bound
    /// a commit the user is no longer being shown.
    fn supersede_stale_merges(&self, task_id: &str, number: u64, view: &PullRequestView) {
        let Ok(pending) = self.store.pending_action_proposals(SUPERSEDE_PAGE) else {
            self.config
                .diagnostics
                .warn(LOG, "supersede_read_failed", &[]);
            return;
        };
        let subject = format!("delivery.merge:{task_id}:{number}");
        for proposal in pending {
            if proposal.kind != ProposalKind::DeliveryMerge || proposal.subject != subject {
                continue;
            }
            let bound = match serde_json::from_str::<Action>(&proposal.params_json) {
                Ok(Action::DeliveryMerge(merge)) => merge.head_sha,
                _ => continue,
            };
            if view.state == PrState::Open && bound == view.head_sha {
                continue;
            }
            if self
                .store
                .supersede_pending_action_proposal(&proposal.id)
                .is_err()
            {
                self.config.diagnostics.warn(LOG, "supersede_failed", &[]);
            }
        }
    }

    fn polled_ok(&self, task_id: &str, now_ms: u64) {
        let mut schedule = lock(&self.landing.schedule);
        schedule.failures.remove(task_id);
        schedule
            .next_due
            .insert(task_id.to_owned(), now_ms + BUSY_INTERVAL_MS);
        trim(&mut schedule.next_due, now_ms);
    }

    /// Keeps the view the poll read of `task_id`'s pull request, so the watch pass of the same tick does not
    /// read it again (DPES-1295). Views older than [`READ_VIEW_REUSE_MS`] are dropped.
    fn remember_read_view(&self, task_id: &str, number: u64, view: &PullRequestView, now_ms: u64) {
        let mut schedule = lock(&self.landing.schedule);
        schedule
            .read_views
            .retain(|_, read| now_ms.saturating_sub(read.observed_ms) <= READ_VIEW_REUSE_MS);
        schedule.read_views.insert(
            task_id.to_owned(),
            ReadView {
                number,
                observed_ms: now_ms,
                view: view.clone(),
            },
        );
    }

    /// Takes the view the poll read of `task_id`'s pull request `number`, when it is recent. A view serves one
    /// watch pass.
    pub(super) fn take_read_view(
        &self,
        task_id: &str,
        number: u64,
        now_ms: u64,
    ) -> Option<PullRequestView> {
        let read = lock(&self.landing.schedule).read_views.remove(task_id)?;
        (read.number == number && now_ms.saturating_sub(read.observed_ms) <= READ_VIEW_REUSE_MS)
            .then_some(read.view)
    }

    /// Doubles the wait before this task is read again, up to 15 minutes. A read that failed
    /// before the host answered writes nothing; one that may have reached it is counted in the
    /// store.
    fn poll_failed(&self, task_id: &str, error: GitHubError, now_ms: u64) {
        {
            let mut schedule = lock(&self.landing.schedule);
            let failures = schedule.failures.entry(task_id.to_owned()).or_insert(0);
            *failures = failures.saturating_add(1);
            let doubled = BUSY_INTERVAL_MS << (*failures).min(10);
            let wait = doubled.min(BACKOFF_CAP_MS);
            schedule.next_due.insert(task_id.to_owned(), now_ms + wait);
            trim(&mut schedule.next_due, now_ms);
        }
        if error.may_have_reached_host() {
            // Only a counter; a task with no stored row has nothing to count.
            let _ = self.store.record_pull_request_poll_failure(task_id);
        }
        self.config.diagnostics.warn(
            LOG,
            "pr_poll_failed",
            &[("task", task_id), ("error", &error_text(error))],
        );
    }

    pub(super) fn pause(&self, now_ms: u64) {
        lock(&self.landing.schedule).paused_until_ms = now_ms + BACKOFF_CAP_MS;
        self.config.diagnostics.warn(LOG, "poller_paused", &[]);
    }

    /// Names a project the poller cannot read, once per run. The project code only.
    fn announce_skipped(&self, project_id: &str, error: GitHubError) {
        let first = lock(&self.landing.schedule)
            .announced
            .insert(project_id.to_owned());
        if first {
            self.config.diagnostics.warn(
                LOG,
                "pr_project_skipped",
                &[
                    ("project", &project_code(project_id)),
                    ("error", &error_text(error)),
                ],
            );
        }
    }
}

/// Drops the entries of a schedule map that are already due, once it is large.
pub(super) fn trim(map: &mut BTreeMap<String, u64>, now_ms: u64) {
    if map.len() > SCHEDULE_CAP {
        map.retain(|_, due| *due > now_ms);
    }
}

/// The row the store keeps for a read. Remote text is cleaned and capped by the store. The branch is
/// the watch's: the task's own for a pull request MCAO opened, the worker's reported head for an
/// adopted one.
pub(super) fn seen_of(task: &Watched, number: u64, view: &PullRequestView) -> PullRequestSeen {
    PullRequestSeen {
        task_id: task.task_id.clone(),
        project_id: task.project_id.clone(),
        number,
        branch: task.branch.clone(),
        base_branch: view.base_branch.clone(),
        state: view.state,
        head_sha: view.head_sha.clone(),
        mergeable: view.mergeable,
        checks: view
            .checks
            .iter()
            .map(|check| StoredCheck {
                name: check.name.clone(),
                state: check.state,
            })
            .collect(),
        title: view.title.clone(),
        merged_at: view.merged_at.clone(),
        closed_at: view.closed_at.clone(),
    }
}
