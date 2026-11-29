//! Settles the pull request receipts an earlier attempt left in flight (DPES-880 S4).
//!
//! A receipt in `pr_pending` is committed before the push and the create (see `api_pr_create.rs`), so
//! a crash or a lost reply can leave it there with the remote branch pushed, the pull request open, or
//! neither. This pass runs on the landing thread before the executor: on startup, and on each tick. It
//! reads the host and the remote, and it never pushes and never creates. It moves a receipt only to
//! `pr_opened` (the candidate's pull request is on the host), to `failed` (with a reason), or back to
//! `adopted` (nothing reached the host as a pull request, so the executor claims it again). It mirrors
//! `settle_attempt` in `api_landing.rs`.
//!
//! The repository and the target branch are the ones the approval named, read back from the approval's
//! stored parameters, never the project's current settings. Approvals that name the binding but disagree
//! on the destination are refused, not chosen between. A pass reads at most `MAX_READS_PER_PASS` receipts,
//! from a cursor, and a receipt is read only when it is due, so one backlog cannot hold up the landing
//! thread.
//!
//! For each receipt that is due, in order:
//!
//! 1. The pull request on the receipt's branch is found by branch. `find_by_branch` answers in any
//!    state, so a closed pull request on the branch is found too.
//! 2. A pull request found is viewed. At the candidate head, on the receipt's branch, into the approved
//!    base, at its own page, its facts are recorded (`pr_opened`). At another head the receipt fails with
//!    `pr_head_mismatch`; any other difference fails it with `readback_mismatch`. Facts the store cannot
//!    hold, such as a pull request number above its cap, fail it with `pr_facts_refused`.
//! 3. No pull request found: the project's origin must still be the repository the approval named, or
//!    the receipt fails with `repository_moved`. The remote branch is read. At another commit the receipt
//!    fails with `branch_exists`, the refusal the executor gives the same state. Absent, or at the
//!    candidate, nothing reached the host as a pull request. The first sight of such a receipt waits,
//!    because a create that landed may show only later; the wait starts at one minute, doubles with each
//!    return, and is capped. Once it is due, the receipt returns to `adopted` unless it has returned
//!    `MAX_RETURNS` times, in which case it fails with `retry_exhausted`.
//! 4. A failed host read stops the pass when the host is at fault: a rate limit also pauses the pollers,
//!    as the poller does. A failure of one receipt alone, such as a repository the host no longer finds, a
//!    project this machine cannot read, or a branch read that fails, puts that receipt on its own cooldown,
//!    and the pass goes on. A cooldown is kept apart from the visibility wait, so it never counts as one.
//!
//! The returns are counted from the receipt's version: the claim, the adoption and the first issue make
//! three changes, and each later return and issue adds two.

use std::path::Path;
use std::time::Instant;

use orchestrator_core::approval::{ApprovalActionKind, ApprovalState};
use orchestrator_core::authorization::{Action, ActionKind, Destination};
use orchestrator_git::branch_push;
use orchestrator_git::github::{GitHubError, PullRequestView, RepoRef};
use orchestrator_git::Repository;
use orchestrator_store::{
    HandoffBinding, HandoffError, HandoffPullRequest, HandoffReceipt, HandoffState, Store,
    TaskRecord, HANDOFF_PAGE_SIZE,
};

use super::landing::{lock, BACKOFF_CAP_MS};
use super::DaemonApi;

const LOG: &str = "pr_settle";
/// Receipts one pass may read from the host. The rest wait for the next tick, from the cursor.
const MAX_READS_PER_PASS: usize = 8;
/// Returns of one receipt to `adopted` before it fails with `retry_exhausted`.
pub(super) const MAX_RETURNS: u32 = 5;
/// The first wait once a receipt is first seen with nothing on the host. It doubles with each return.
const FIRST_WAIT_MS: u64 = 60_000;
/// How long a receipt waits after a read that failed for it alone. Kept apart from the visibility wait.
const COOLDOWN_MS: u64 = 60_000;

/// What one visit of a receipt leaves for the pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Visit {
    /// Not due yet, or cooling down: nothing was read.
    Skipped,
    /// Settled, or left for a later pass, after its reads.
    Done,
    /// A host or store failure: the pass stops, and the next tick starts from this receipt.
    Stop,
}

/// The pass's clock: the time it started, advanced by the time it has actually taken. A read that takes
/// minutes therefore moves every deadline the pass sets after it, so a receipt never gets a wait that has
/// already passed.
struct PassClock {
    base: u64,
    started: Instant,
}

impl PassClock {
    fn now(&self) -> u64 {
        let elapsed = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.base.saturating_add(elapsed)
    }
}

/// What the stored approvals say about one receipt's pull request.
pub(super) enum Issued {
    /// The destination the approvals for this binding name.
    Found(Action),
    /// No approval names this binding.
    Missing,
    /// The approvals name different destinations, and the granted ones do not agree either. Refused, not
    /// chosen between.
    Ambiguous,
}

impl DaemonApi {
    /// One settle pass over the `pr_pending` receipts, from the cursor. See the module documentation.
    /// Never inside the idempotency gate.
    pub(super) fn settle_pull_request_receipts(&self, now_ms: u64) {
        let clock = PassClock {
            base: now_ms,
            started: Instant::now(),
        };
        let (paused_until, after) = {
            let schedule = lock(&self.landing.schedule);
            (schedule.paused_until_ms, schedule.pr_settle_cursor)
        };
        if clock.now() < paused_until {
            return;
        }
        let page = match self
            .store
            .handoff_receipt_page(HandoffState::PrPending, after)
        {
            Ok(page) => page,
            Err(_) => {
                self.config
                    .diagnostics
                    .warn(LOG, "pr_settle_list_failed", &[]);
                return;
            }
        };
        let mut reads = 0;
        let mut cursor = after;
        let mut stopped = false;
        for (rowid, receipt) in &page {
            if reads == MAX_READS_PER_PASS {
                stopped = true;
                break;
            }
            match self.settle_receipt(receipt, &clock) {
                Visit::Skipped => {}
                Visit::Done => reads += 1,
                Visit::Stop => {
                    stopped = true;
                    break;
                }
            }
            cursor = *rowid;
        }
        let at_end = !stopped && page.len() < HANDOFF_PAGE_SIZE;
        lock(&self.landing.schedule).pr_settle_cursor = if at_end { 0 } else { cursor };
    }

    /// Settles one receipt by reading the host and the remote, unless it is not due or is cooling down.
    /// Never pushes or creates.
    fn settle_receipt(&self, receipt: &HandoffReceipt, clock: &PassClock) -> Visit {
        let binding = &receipt.binding;
        let now = clock.now();
        let (cooling, due) = {
            let schedule = lock(&self.landing.schedule);
            (
                schedule
                    .pr_settle_cooldown
                    .get(&key(binding))
                    .is_some_and(|until| now < *until),
                schedule.pr_settle_due.get(&key(binding)).copied(),
            )
        };
        if cooling || due.is_some_and(|due| now < due) {
            return Visit::Skipped;
        }
        let Ok(task) = self.store.get(&binding.task_id) else {
            return Visit::Stop;
        };
        let action = match self.issued_action(receipt, &task) {
            Ok(Issued::Found(action)) => action,
            Ok(Issued::Missing) => return self.fail_receipt(receipt, "approval_missing"),
            Ok(Issued::Ambiguous) => return self.fail_receipt(receipt, "approval_ambiguous"),
            Err(()) => return Visit::Stop,
        };
        let Some((remote, target)) = issued_target(&action) else {
            return self.fail_receipt(receipt, "approval_unreadable");
        };
        match self.github.find_by_branch(&remote, &binding.branch) {
            Ok(Some(number)) => self.settle_found(receipt, &remote, &target, number, clock),
            Ok(None) => self.settle_absent(receipt, &task, &remote, clock, due.is_some()),
            Err(error) => self.host_failure(error, receipt, clock),
        }
    }

    /// The pull request action the receipt's approval named, read back from the stored parameters. Granted
    /// approvals for the binding are preferred, and a granted approval that was later superseded still
    /// counts as granted. Several destinations among the candidates are ambiguous.
    pub(super) fn issued_action(
        &self,
        receipt: &HandoffReceipt,
        task: &TaskRecord,
    ) -> Result<Issued, ()> {
        let binding = &receipt.binding;
        let Some(attempt) = task
            .attempts
            .iter()
            .find(|attempt| attempt.attempt_number == binding.attempt)
        else {
            return Ok(Issued::Missing);
        };
        let mut granted = Vec::new();
        let mut others = Vec::new();
        for approval in self
            .store
            .approval_records_for_task(&binding.task_id)
            .map_err(|_| ())?
        {
            if approval.action.kind() != ApprovalActionKind::Delivery(ActionKind::PullRequestCreate)
            {
                continue;
            }
            let Some(parameters) = self
                .store
                .approval_parameters(&approval.id)
                .map_err(|_| ())?
            else {
                continue;
            };
            let Ok(action) = serde_json::from_value::<Action>(parameters) else {
                continue;
            };
            if !names_binding(&action, binding, &attempt.id) {
                continue;
            }
            let was_granted = matches!(
                approval.state,
                ApprovalState::Approved { .. }
                    | ApprovalState::Superseded {
                        approved_by: Some(_)
                    }
            );
            if was_granted {
                granted.push(action);
            } else {
                others.push(action);
            }
        }
        let mut pool = if granted.is_empty() { others } else { granted };
        if pool.is_empty() {
            return Ok(Issued::Missing);
        }
        let first = pool.swap_remove(0);
        let target = issued_target(&first);
        if pool.iter().all(|action| issued_target(action) == target) {
            Ok(Issued::Found(first))
        } else {
            Ok(Issued::Ambiguous)
        }
    }

    /// A pull request is on the branch: the receipt settles by its head, branch, base and page.
    fn settle_found(
        &self,
        receipt: &HandoffReceipt,
        remote: &RepoRef,
        target: &str,
        number: u64,
        clock: &PassClock,
    ) -> Visit {
        let view = match self.github.view(remote, number) {
            Ok(view) => view,
            Err(error) => return self.host_failure(error, receipt, clock),
        };
        match opened_facts(&view, remote, &receipt.binding, target) {
            Ok(facts) => self.record_opened(receipt, &facts),
            Err(reason) => self.fail_receipt(receipt, reason),
        }
    }

    /// No pull request is on the branch. The project's origin must still be the approved repository, and
    /// the remote branch decides: at another commit the receipt fails; absent or at the candidate, nothing
    /// reached the host as a pull request, so the receipt waits and then returns.
    fn settle_absent(
        &self,
        receipt: &HandoffReceipt,
        task: &TaskRecord,
        remote: &RepoRef,
        clock: &PassClock,
        waited: bool,
    ) -> Visit {
        let binding = &receipt.binding;
        let project = task.contract.project_id.as_str();
        let origin = match self.repo_for_project(project) {
            Ok(origin) => origin,
            Err(_) => return self.defer(receipt, clock, "pr_settle_project_unreadable"),
        };
        if origin != *remote {
            return self.fail_receipt(receipt, "repository_moved");
        }
        let Ok(repository) = Repository::new(Path::new(project)) else {
            return self.defer(receipt, clock, "pr_settle_project_unreadable");
        };
        match branch_push::remote_head(&repository, "origin", &binding.branch) {
            Err(_) => self.defer(receipt, clock, "pr_settle_branch_unreadable"),
            Ok(Some(head)) if head != binding.candidate_sha => {
                self.fail_receipt(receipt, "branch_exists")
            }
            Ok(_) => self.return_or_wait(receipt, clock, waited),
        }
    }

    /// The receipt has no pull request and nothing landed. Its first sight waits, since a create that
    /// landed may show only later. Once that wait is over, the receipt returns to `adopted`, unless it has
    /// returned `MAX_RETURNS` times already.
    fn return_or_wait(&self, receipt: &HandoffReceipt, clock: &PassClock, waited: bool) -> Visit {
        let binding = &receipt.binding;
        if !waited {
            let wait = (FIRST_WAIT_MS << returns_of(receipt).min(20)).min(BACKOFF_CAP_MS);
            self.set_due(receipt, clock.now() + wait);
            return Visit::Done;
        }
        if returns_of(receipt) >= MAX_RETURNS {
            return self.fail_receipt(receipt, "retry_exhausted");
        }
        self.forget(receipt);
        match self.store.advance_handoff_receipt(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            HandoffState::Adopted,
            None,
        ) {
            Ok(_) => Visit::Done,
            Err(_) => Visit::Stop,
        }
    }

    /// Records the pull request the receipt opened. The store refuses facts it cannot hold, such as a number
    /// above its cap; that fails this receipt alone, so the pass goes on. Any other store failure stops it.
    fn record_opened(&self, receipt: &HandoffReceipt, facts: &HandoffPullRequest) -> Visit {
        let binding = &receipt.binding;
        match self.store.settle_handoff_pr_opened(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            facts,
        ) {
            Ok(_) => {
                self.forget(receipt);
                Visit::Done
            }
            Err(error) if HandoffError::of(&error) == Some(HandoffError::BadPullRequest) => {
                self.fail_receipt(receipt, "pr_facts_refused")
            }
            Err(_) => Visit::Stop,
        }
    }

    /// Ends the receipt `failed` with `reason`. A failed write stops the pass; the next tick retries.
    fn fail_receipt(&self, receipt: &HandoffReceipt, reason: &'static str) -> Visit {
        let binding = &receipt.binding;
        self.config.diagnostics.warn(
            LOG,
            "pr_receipt_failed",
            &[("task_id", &binding.task_id), ("reason", reason)],
        );
        match self.store.advance_handoff_receipt(
            &binding.task_id,
            &binding.run_id,
            binding.attempt,
            HandoffState::Failed,
            Some(reason),
        ) {
            Ok(_) => {
                self.forget(receipt);
                Visit::Done
            }
            Err(_) => Visit::Stop,
        }
    }

    /// A failed host read. A rate limit pauses every poller and stops the pass. A repository or pull request
    /// the host does not find is this receipt's alone: it waits on its own cooldown, and the pass goes on.
    /// Any other failure is the host's, so the pass stops.
    fn host_failure(
        &self,
        error: GitHubError,
        receipt: &HandoffReceipt,
        clock: &PassClock,
    ) -> Visit {
        match error {
            GitHubError::RateLimited => {
                self.pause(clock.now());
                Visit::Stop
            }
            GitHubError::NotFound => {
                self.cool_down(receipt, clock.now() + COOLDOWN_MS);
                Visit::Done
            }
            _ => Visit::Stop,
        }
    }

    /// A read that failed for this receipt alone: logged, and the receipt waits on its own cooldown. Its
    /// visibility wait is not touched, so when the cooldown ends it is first seen as before.
    fn defer(&self, receipt: &HandoffReceipt, clock: &PassClock, event: &'static str) -> Visit {
        self.config
            .diagnostics
            .warn(LOG, event, &[("task_id", &receipt.binding.task_id)]);
        self.cool_down(receipt, clock.now() + COOLDOWN_MS);
        Visit::Done
    }

    /// Sets when a receipt may next be read after its visibility wait.
    fn set_due(&self, receipt: &HandoffReceipt, due: u64) {
        lock(&self.landing.schedule)
            .pr_settle_due
            .insert(key(&receipt.binding), due);
    }

    /// Sets when a receipt may next be read after a failure of its own. It is not a visibility wait.
    fn cool_down(&self, receipt: &HandoffReceipt, until: u64) {
        lock(&self.landing.schedule)
            .pr_settle_cooldown
            .insert(key(&receipt.binding), until);
    }

    /// Drops a receipt from the schedule once it is settled. Entries are never evicted before that: a wait
    /// that is over is the state a returned receipt waits in.
    fn forget(&self, receipt: &HandoffReceipt) {
        let mut schedule = lock(&self.landing.schedule);
        schedule.pr_settle_due.remove(&key(&receipt.binding));
        schedule.pr_settle_cooldown.remove(&key(&receipt.binding));
    }
}

/// What `view` must show to be the pull request a receipt opened: the candidate as its head, the receipt's
/// branch, the approved base, and its own page. Any state: the receipt records what was opened, and a later
/// close does not change that. The executor records a pull request found during a retry with it too.
pub(super) fn opened_facts(
    view: &PullRequestView,
    remote: &RepoRef,
    binding: &HandoffBinding,
    target: &str,
) -> Result<HandoffPullRequest, &'static str> {
    if view.head_sha != binding.candidate_sha {
        return Err("pr_head_mismatch");
    }
    let page = format!("https://github.com/{remote}/pull/{}", view.number);
    if view.head_branch != binding.branch
        || view.base_branch != target
        || !view.url.eq_ignore_ascii_case(&page)
    {
        return Err("readback_mismatch");
    }
    Ok(HandoffPullRequest {
        number: u32::try_from(view.number).map_err(|_| "readback_mismatch")?,
        url: view.url.clone(),
        repository: remote.to_string(),
        base_branch: target.to_owned(),
        pushed_sha: binding.candidate_sha.clone(),
    })
}

/// Whether an action is the one a receipt's binding was issued under: the same run, attempt, base commit,
/// branch and candidate.
fn names_binding(action: &Action, binding: &HandoffBinding, attempt_id: &str) -> bool {
    action.candidate_commit == binding.candidate_sha
        && action.parameters.get("run_id").map(String::as_str) == Some(binding.run_id.as_str())
        && action.parameters.get("attempt_id").map(String::as_str) == Some(attempt_id)
        && action.parameters.get("base_sha").map(String::as_str) == Some(binding.base_sha.as_str())
        && action.parameters.get("branch").map(String::as_str) == Some(binding.branch.as_str())
}

/// The repository and target branch an issued action names: the repository it was bound to, and the base
/// branch it merges into.
pub(super) fn issued_target(action: &Action) -> Option<(RepoRef, String)> {
    let repository = action.parameters.get("repository")?;
    let (owner, name) = repository.split_once('/')?;
    let remote = RepoRef::parse(owner, name)?;
    match &action.destination {
        Destination::PullRequest { target_branch, .. } => Some((remote, target_branch.clone())),
        _ => None,
    }
}

/// How many times a receipt has gone back to `adopted`. The claim, the adoption and the first issue make
/// three changes; each later return and issue adds two.
fn returns_of(receipt: &HandoffReceipt) -> u32 {
    receipt.version.saturating_sub(3) / 2
}

/// The schedule key of a receipt: its row.
fn key(binding: &HandoffBinding) -> String {
    format!("{}/{}/{}", binding.task_id, binding.run_id, binding.attempt)
}
