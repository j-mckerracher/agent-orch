//! Adopting the pull request a worker reports it opened (DPES-1108).
//!
//! A `pr-opened` line makes a `claimed` row (migration 0108). On the landing thread, each claim of a
//! task that waits for its pull request is checked against the forge, the way the local and cloud
//! paths check the pull requests MCAO opens: the reported branch's open pull request, into the
//! project's base, at the worktree's HEAD, from this project's repository and not from a fork, at
//! the URL the worker gave. A claim that passes is adopted, and its pull request is watched like one
//! MCAO opened. A claim that fails is refused, and the worker is told why in one message. A claim whose
//! pull request is not on the host yet is checked again, and refused once it has waited
//! [`PENDING_CLAIM_MS`].
//!
//! The adopted pull request then ends the worker's wait when it settles. A merge ends the wait in
//! success, and its branch is deleted once its head is still the merged one. A close ends the wait in
//! failure, and a question asks the user whether to keep the work, retry it or discard it. A head
//! that does not build on the one MCAO last saw raises a question, and the worker does not resume
//! until it is answered.
//!
//! The check reads the host and writes only the store. Nothing is pushed, opened, merged or closed.

use std::path::Path;

use orchestrator_core::landing::PrState;
use orchestrator_core::question::QuestionOption;
use orchestrator_core::task::TaskState;
use orchestrator_git::Repository;
use orchestrator_git::branch_push::{self, delete_merged_branch, is_ancestor};
use orchestrator_git::github::{GitHubError, PullRequestView, RepoRef};
use orchestrator_store::{DecisionQuestion, PullRequestClaim, PullRequestRow, Store};

use super::DaemonApi;
use super::idempotency;
use super::landing::{Watched, lock, seen_of, trim};
use super::landing_api::is_own_upstream;
use super::pr_create::head_branch_ok;
use super::pr_watch::{CANCEL_TASK, CAP_QUESTION_KEY, Cap, KEEP_GOING, STOP_WATCHING, plain};
use super::wake_events::wait_note_digest;

const LOG: &str = "pr_adopt";
/// Claims one pass checks against the forge.
const MAX_CLAIMS_PER_PASS: usize = 5;
/// The wait before a claim that did not settle is checked again.
const RETRY_MS: u64 = 30_000;
/// How long a claim waits for its pull request to appear on the host before it is refused.
const PENDING_CLAIM_MS: i64 = 10 * 60 * 1000;
/// Adopted pull requests whose outcome is ended in one pass.
const MAX_OUTCOMES_PER_PASS: i64 = 10;

/// What one check of a claim found.
enum Check {
    /// The pull request is adopted, and the landing poller watches it.
    Adopted,
    /// The host has no such pull request yet, or the claim no longer waits. Checked again later.
    Pending,
    /// The pull request is not the one the claim names, for the reason given.
    Refused(&'static str),
}

impl DaemonApi {
    /// One pass of claim adoption on the landing thread: checks the claims that are due, at most
    /// [`MAX_CLAIMS_PER_PASS`] of them. A rate limit pauses the landing poller, as every GitHub caller's does.
    pub(super) fn adopt_pull_requests(&self, now_ms: u64) {
        self.end_waiting_pull_requests();
        if now_ms < lock(&self.landing.schedule).paused_until_ms {
            return;
        }
        let mut checked = 0_usize;
        let mut after_created_ms = 0_i64;
        let mut after_url = String::new();
        const PAGE: i64 = 25;
        while checked < MAX_CLAIMS_PER_PASS {
            let claims = match self
                .store
                .claims_to_check_after(after_created_ms, &after_url, PAGE)
            {
                Ok(claims) => claims,
                Err(_) => {
                    self.config.diagnostics.warn(LOG, "claims_read_failed", &[]);
                    return;
                }
            };
            let full_page = i64::try_from(claims.len()).unwrap_or(0) == PAGE;
            if let Some(last) = claims.last() {
                after_created_ms = last.created_ms;
                after_url = last.url.clone();
            }
            for claim in claims {
                if checked >= MAX_CLAIMS_PER_PASS {
                    break;
                }
                let key = claim_key(&claim);
                let due = lock(&self.landing.schedule)
                    .claim_due
                    .get(&key)
                    .copied()
                    .unwrap_or(0);
                if now_ms < due {
                    continue;
                }
                checked += 1;
                match self.check_claim(&claim, now_ms) {
                    Ok(Check::Adopted) => {}
                    Ok(Check::Refused(reason)) => self.refuse_claim(&claim, reason, now_ms),
                    Ok(Check::Pending) if claim_age_ms(&claim, now_ms) > PENDING_CLAIM_MS => {
                        self.refuse_claim(&claim, "not_found", now_ms)
                    }
                    Ok(Check::Pending) => self.check_again(&key, now_ms),
                    Err(GitHubError::RateLimited) => {
                        self.pause(now_ms);
                        return;
                    }
                    Err(error) => {
                        self.config.diagnostics.warn(
                            LOG,
                            "claim_check_failed",
                            &[("task", &claim.task_id), ("error", &error.to_string())],
                        );
                        self.check_again(&key, now_ms);
                    }
                }
            }
            if !full_page {
                break;
            }
        }
    }

    /// Checks one claim against the host and the worktree. Adopts it when every rule holds.
    fn check_claim(&self, claim: &PullRequestClaim, now_ms: u64) -> Result<Check, GitHubError> {
        if !head_branch_ok(&claim.head_branch) {
            return Ok(Check::Refused("unsafe_branch"));
        }
        let task = self
            .store
            .get(&claim.task_id)
            .map_err(|_| GitHubError::Failed("store"))?;
        let project = task.contract.project_id.clone();
        let workspace = match self.store.latest_workspace_for_task(&claim.task_id) {
            Ok(Some(workspace)) if !workspace.is_in_place() => workspace,
            Ok(_) => return Ok(Check::Refused("no_workspace")),
            Err(_) => return Err(GitHubError::Failed("store")),
        };
        let head = branch_push::head_commit(Path::new(&workspace.path))
            .map_err(|_| GitHubError::Failed("worktree"))?;
        let target = self
            .base_target(&project, true)
            .map_err(|_| GitHubError::Failed("base"))?
            .1;
        let remote = match self.repo_for_project(&project) {
            Ok(remote) => remote,
            Err(GitHubError::NotFound) => return Ok(Check::Refused("no_remote")),
            Err(error) => return Err(error),
        };
        if is_own_upstream(&remote) {
            return Ok(Check::Refused("own_upstream"));
        }
        let repository = match Repository::new(Path::new(&project)) {
            Ok(repository) => repository,
            Err(_) => return Ok(Check::Refused("no_repository")),
        };
        match branch_push::single_endpoint(&repository, "origin") {
            Ok(Some(endpoint))
                if self.github.endpoint_repo(&endpoint).as_ref() == Some(&remote) => {}
            Ok(_) => return Ok(Check::Refused("remote_mismatch")),
            Err(_) => return Err(GitHubError::Failed("remote")),
        }
        let Some(number) = self.github.find_by_branch(&remote, &claim.head_branch)? else {
            return Ok(Check::Pending);
        };
        let view = self.github.view(&remote, number)?;
        if let Some(reason) = mismatch(&view, &remote, claim, &target, &head) {
            return Ok(Check::Refused(reason));
        }
        let stored = self
            .store
            .pull_request(&claim.task_id)
            .map_err(|_| GitHubError::Failed("store"))?;
        if stored.is_some_and(|row| row.state == PrState::Open && row.number != number) {
            return Ok(Check::Refused("another_pull_request"));
        }
        let watched = Watched {
            task_id: claim.task_id.clone(),
            project_id: project,
            branch: claim.head_branch.clone(),
            number: Some(number),
        };
        let seen = seen_of(&watched, number, &view);
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        match self.store.adopt_pull_request_claim(claim, &seen, now) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(Check::Pending),
            Err(_) => return Err(GitHubError::Failed("store")),
        }
        // The repository the pull request was read from stays its repository, as the poller binds it.
        self.store
            .bind_pull_request_repo(&claim.task_id, remote.owner(), remote.name())
            .map_err(|_| GitHubError::Failed("store"))?;
        self.config.diagnostics.info(
            LOG,
            "pull_request_adopted",
            &[("task", &claim.task_id), ("number", &number.to_string())],
        );
        Ok(Check::Adopted)
    }

    /// Follows an adopted pull request after a read of it, against the row the read replaced: a head
    /// that does not build on the last one raises a question, and a settled pull request ends the wait.
    pub(super) fn follow_adopted_pull_request(&self, previous: &PullRequestRow) {
        let Ok(Some(current)) = self.store.pull_request(&previous.task_id) else {
            return;
        };
        if current.state != PrState::Open {
            self.end_adopted_pull_request(&current);
        } else if current.head_sha != previous.head_sha {
            self.rewritten_pull_request(
                &current.task_id,
                current.number,
                &previous.head_sha,
                &current.head_sha,
                &current.project_id,
            );
        }
    }

    /// Ends the adopted pull requests whose outcome was read while their task waited for a question.
    /// Their wait is still open, and the question never let the outcome end it.
    pub(super) fn end_waiting_pull_requests(&self) {
        let Ok(rows) = self
            .store
            .pull_requests_awaiting_outcome(MAX_OUTCOMES_PER_PASS)
        else {
            self.config
                .diagnostics
                .warn(LOG, "outcomes_read_failed", &[]);
            return;
        };
        for row in rows {
            self.end_adopted_pull_request(&row);
        }
    }

    /// Acts on the outcome of an adopted pull request. A task that runs again is left to its park: a
    /// merge that lands while its worker runs is recorded as `pr_merged_by_worker`, and the wait ends
    /// once the worker parks. A babysit session of the pull request stops at once. A merge ends the
    /// wait in success; a close ends it in failure.
    pub(super) fn end_adopted_pull_request(&self, row: &PullRequestRow) {
        if row.state == PrState::Open {
            return;
        }
        let running = self
            .store
            .get(&row.task_id)
            .is_ok_and(|task| task.state == TaskState::Running);
        if running {
            if row.state == PrState::Merged {
                self.config.diagnostics.warn(
                    LOG,
                    "pr_merged_by_worker",
                    &[("task", &row.task_id), ("number", &row.number.to_string())],
                );
            }
            self.stop_babysit_when_settled(&row.task_id);
            return;
        }
        match row.state {
            PrState::Merged => self.merged_pull_request(row),
            PrState::Closed => self.closed_pull_request(&row.task_id, row.number),
            PrState::Open => {}
        }
    }

    /// Ends a waiting task in success, returns its workspaces to the pool, and deletes the worker's
    /// branch when it still points at the merged head. Nothing is done unless the wait ends.
    fn merged_pull_request(&self, row: &PullRequestRow) {
        // STRATEGY.md:31-39: never mark a task with a configured verification policy Succeeded
        // when an unprotected PR merges with no passing checks recorded.
        let needs_checks = self.store.get(&row.task_id).is_ok_and(|task| {
            !matches!(
                task.contract.verification,
                orchestrator_core::contract::VerificationPolicy::None
            )
        });
        if needs_checks
            && (row.required_total == 0
                || row.required_passed < row.required_total
                || row.required_failed > 0)
        {
            let reason = format!(
                "PR #{} merged without passing required verification checks (total={}, passed={}, failed={})",
                row.number, row.required_total, row.required_passed, row.required_failed
            );
            if matches!(
                self.store.fail_pull_request_wait(&row.task_id, &reason),
                Ok(true)
            ) {
                self.config.diagnostics.warn(
                    LOG,
                    "pull_request_merged_unverified",
                    &[("task", &row.task_id), ("number", &row.number.to_string())],
                );
            }
            return;
        }
        match self.store.merge_pull_request_wait(&row.task_id) {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                self.config.diagnostics.warn(
                    LOG,
                    "pull_request_merge_not_recorded",
                    &[("task", &row.task_id)],
                );
                return;
            }
        }
        self.config.diagnostics.info(
            LOG,
            "pull_request_merged",
            &[("task", &row.task_id), ("number", &row.number.to_string())],
        );
        let owns_branch = match self.store.workspaces_for_task(&row.task_id) {
            Ok(workspaces) => {
                let owned = workspaces
                    .iter()
                    .any(|workspace| !workspace.is_in_place() && workspace.branch == row.branch);
                if let Some(executor) = &self.executor {
                    executor.release_workspaces(&workspaces);
                }
                owned
            }
            Err(_) => {
                self.config.diagnostics.warn(
                    LOG,
                    "workspaces_unread_after_merge",
                    &[("task", &row.task_id)],
                );
                false
            }
        };
        if !owns_branch {
            return;
        }
        match delete_merged_branch(Path::new(&row.project_id), &row.branch, &row.head_sha) {
            Ok(true) => self.config.diagnostics.info(
                LOG,
                "merged_branch_deleted",
                &[("task", &row.task_id)],
            ),
            Ok(false) => {}
            Err(error) => self.config.diagnostics.warn(
                LOG,
                "merged_branch_not_deleted",
                &[("task", &row.task_id), ("error", &error.to_string())],
            ),
        }
    }

    /// Ends a waiting task in failure, with the reason the pull request was closed, and asks the user
    /// what to do with the work. The question's key and id are fixed by the pull request, so a second
    /// read raises nothing.
    fn closed_pull_request(&self, task_id: &str, number: u64) {
        let reason = format!("PR #{number} was closed without merging");
        let can_retry = self.task_can_retry_after_failure(task_id);
        let question = if can_retry {
            format!(
                "PR #{number} was closed without merging, so the task failed and its worktree is kept. \
                 Keep the work, retry the task (its worker opens a new pull request), or discard it?"
            )
        } else {
            format!(
                "PR #{number} was closed without merging, so the task failed and its worktree is kept. \
                 Keep the work or discard it?"
            )
        };
        let labels: &[&str] = if can_retry {
            &["Keep", "Retry", "Discard"]
        } else {
            &["Keep", "Discard"]
        };
        let options: Vec<QuestionOption> = labels
            .iter()
            .map(|label| QuestionOption::from((*label).to_owned()))
            .collect();
        let id = idempotency::stable_id("pr-closed", &format!("{task_id}:{number}"));
        match self
            .store
            .close_pull_request_wait(task_id, &reason, &id, &question, &options)
        {
            Ok(true) => {}
            Ok(false) => return,
            Err(_) => {
                self.config.diagnostics.warn(
                    LOG,
                    "pull_request_close_not_recorded",
                    &[("task", task_id)],
                );
                return;
            }
        }
        self.config.diagnostics.info(
            LOG,
            "pull_request_closed",
            &[("task", task_id), ("number", &number.to_string())],
        );
    }

    /// Whether `retry_task_inner` would accept a retry once `task_id` moves to `Failed`.
    fn task_can_retry_after_failure(&self, task_id: &str) -> bool {
        let Ok(task) = self.store.get(task_id) else {
            return false;
        };
        if self
            .store
            .project_is_archived(&task.contract.project_id)
            .unwrap_or(true)
        {
            return false;
        }
        let follow_ups = self.store.follow_up_attempts(task_id).unwrap_or(0) as usize;
        u32::try_from(task.attempts.len().saturating_sub(follow_ups))
            .is_ok_and(|attempts| attempts <= task.contract.max_retries)
    }

    /// Raises the question for a head that does not build on the one MCAO last saw. The pull request
    /// stays watched, and the question holds the worker's next resume until it is answered.
    pub(super) fn rewritten_pull_request(
        &self,
        task_id: &str,
        number: u64,
        previous: &str,
        head: &str,
        project_id: &str,
    ) {
        match is_ancestor(Path::new(project_id), previous, head) {
            Ok(true) => return,
            Ok(false) => {}
            Err(_) => {
                // The remote head may contain commits not yet fetched locally (e.g. a GitHub web
                // edit or update-branch merge). Do not mislabel an unreadable relationship as a
                // confirmed rewrite; log it and avoid opening a false rewrite hold.
                self.config.diagnostics.warn(
                    LOG,
                    "pull_request_ancestry_unknown",
                    &[("task", task_id), ("number", &number.to_string())],
                );
                return;
            }
        }
        self.config.diagnostics.warn(
            LOG,
            "pull_request_rewritten",
            &[("task", task_id), ("number", &number.to_string())],
        );
        let question = format!(
            "The head of PR #{number} moved to a commit that does not build on {}, the one MCAO last \
             saw. The branch was rewritten or replaced. MCAO keeps watching the pull request, and the \
             worker does not resume until you answer.",
            &previous[..previous.len().min(12)]
        );
        let options = vec![QuestionOption::from("Keep watching".to_owned())];
        let id = idempotency::stable_id("pr-rewritten", &format!("{task_id}:{head}"));
        if self
            .ask_inner(
                &id,
                Some(task_id),
                None,
                None,
                &question,
                &options,
                None,
                Some("pr-rewritten"),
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

    /// Acts on the answer to a pull request question. `Retry` retries a task whose pull request closed,
    /// and `Discard` discards its work. `Keep` and `Keep watching` change nothing. The answers to a cap
    /// question go to `capped_pull_request_answered`. A refused action is logged, and the answer stands.
    pub(super) fn pull_request_answered(&self, question: &DecisionQuestion, answer: &str) {
        let Some(task_id) = question.task_id.as_deref() else {
            return;
        };
        if question.key.as_deref() == Some(CAP_QUESTION_KEY) {
            self.capped_pull_request_answered(task_id, answer);
            return;
        }
        if question.key.as_deref() != Some("pr-closed") {
            return;
        }
        let outcome = match answer.trim() {
            "Retry" => self.retry_task_inner(task_id).map(|_| ()),
            "Discard" => self.discard_task_locked(task_id).map(|_| ()),
            _ => return,
        };
        if outcome.is_err() {
            self.config.diagnostics.warn(
                LOG,
                "pull_request_answer_not_applied",
                &[("task", task_id)],
            );
        }
    }

    /// Acts on the answer to a watch that stopped at a cap. `Keep going` starts the caps over and queues
    /// the pending events now, with the reply the answer queued, so the worker resumes once with both.
    /// `Stop and leave the PR to me` fails the wait and keeps the worktree. `Cancel` cancels the task.
    /// A refused action is logged, and the answer stands.
    fn capped_pull_request_answered(&self, task_id: &str, answer: &str) {
        let applied = match answer.trim() {
            KEEP_GOING => self.keep_watching(task_id),
            STOP_WATCHING => self.stop_watching(task_id),
            CANCEL_TASK => self.cancel_task_inner(task_id).is_ok(),
            _ => return,
        };
        if !applied {
            self.config.diagnostics.warn(
                LOG,
                "pull_request_answer_not_applied",
                &[("task", task_id)],
            );
        }
    }

    /// Starts the caps of a stopped watch over, and runs one pass of it at once when an adopted
    /// pull request exists. Works for pre-adoption refusal caps too (no `pull_requests` row yet).
    /// Resets caps (clearing `stopped_reason`) only after any immediate event pass has queued its
    /// message, or directly when no adopted row exists, so the executor cannot resume the task
    /// while GitHub is being read.
    fn keep_watching(&self, task_id: &str) -> bool {
        let now_ms = self.holds_now_ms();
        let row = match self.store.pull_request(task_id) {
            Ok(row) => row,
            Err(_) => return false,
        };
        if self.store.reset_pull_request_caps(task_id, now_ms).is_err() {
            return false;
        }
        let Some(row) = row else {
            return true;
        };
        let now_ms = u64::try_from(now_ms).unwrap_or(0);
        self.pr_watch_one(&row, now_ms).is_ok()
    }

    /// Ends the wait of a stopped watch in failure. The worktree is kept, as for a closed pull
    /// request. Works even when the cap was hit on a refused claim before any PR was adopted.
    fn stop_watching(&self, task_id: &str) -> bool {
        let row = match self.store.pull_request(task_id) {
            Ok(row) => row,
            Err(_) => return false,
        };
        let reason = match row {
            Some(row) => format!(
                "MCAO stopped watching PR #{} at its resume cap, and left the PR to you",
                row.number
            ),
            None => {
                "MCAO stopped watching the pull request at its resume cap, and left the PR to you"
                    .to_owned()
            }
        };
        let finished = self
            .store
            .get(task_id)
            .is_ok_and(|task| task.state == orchestrator_core::task::TaskState::Succeeded);
        if finished {
            // A finished task keeps its state, so stopping its watch only ends the watch.
            let now = i64::try_from(crate::executor::unix_now_ms()).unwrap_or(i64::MAX);
            return matches!(
                self.store
                    .stop_pull_request_watch_by_user(task_id, "user_stopped", now),
                Ok(true)
            );
        }
        matches!(
            self.store.fail_pull_request_wait(task_id, &reason),
            Ok(true)
        )
    }

    /// The cap a refusal would pass. A task whose watch has caused as many resumes as the per-pull-request
    /// cap allows gets no more refusals: its claim waits, and the question asks the user.
    fn refusal_cap(&self, claim: &PullRequestClaim, reason: &'static str) -> Option<Cap> {
        let caps = self.resume_caps().ok()?;
        let resumes = self
            .store
            .pull_request_watch(&claim.task_id)
            .ok()?
            .map_or(0, |watch| watch.resumes_total);
        if resumes < caps.per_pull_request {
            return None;
        }
        let evidence = format!(
            "The pull request you reported ({}) for branch {} was refused. This task has caused \
             {resumes} resumes, the most MCAO allows ({}). Refused because {}.",
            plain(&claim.url),
            plain(&claim.head_branch),
            caps.per_pull_request,
            explain(reason)
        );
        Some(Cap::new("per_pull_request_cap", &evidence))
    }

    /// Refuses a claim and tells its worker why, in one orchestrator message. The message's key takes
    /// the refusal's time, since a worker that fixes a claim and reports it again may be refused again,
    /// and a message key is never reused, delivered or not. A refusal that cannot be recorded is tried
    /// again later. A refusal past the per-pull-request cap is held, and the claim is checked again later.
    fn refuse_claim(&self, claim: &PullRequestClaim, reason: &'static str, now_ms: u64) {
        let key = claim_key(claim);
        if let Some(cap) = self.refusal_cap(claim, reason) {
            self.stop_at_cap(&claim.task_id, &cap, now_ms);
            self.check_again(&key, now_ms);
            return;
        }
        let message_key = format!(
            "pr-refused:{}",
            wait_note_digest(&format!("{}\n{}\n{now_ms}", claim.attempt_id, claim.url))
        );
        let text = refusal_text(claim, reason);
        match self.store.refuse_pull_request_claim_with_message(
            &claim.attempt_id,
            &claim.url,
            reason,
            &message_key,
            &text,
        ) {
            Ok(true) => {
                self.wake_resumes();
                self.config.diagnostics.info(
                    LOG,
                    "pull_request_refused",
                    &[("task", &claim.task_id), ("reason", reason)],
                );
            }
            Ok(false) => {}
            Err(_) => self.check_again(&key, now_ms),
        }
    }

    /// Holds a claim back for [`RETRY_MS`] before the next check.
    fn check_again(&self, key: &str, now_ms: u64) {
        let mut schedule = lock(&self.landing.schedule);
        schedule.claim_due.insert(key.to_owned(), now_ms + RETRY_MS);
        trim(&mut schedule.claim_due, now_ms);
    }
}

/// The schedule key of a claim: one attempt and one URL.
fn claim_key(claim: &PullRequestClaim) -> String {
    format!("{}\n{}", claim.attempt_id, claim.url)
}

/// How long a claim has waited, in milliseconds.
fn claim_age_ms(claim: &PullRequestClaim, now_ms: u64) -> i64 {
    i64::try_from(now_ms)
        .unwrap_or(i64::MAX)
        .saturating_sub(claim.created_ms)
}

/// The reason a read pull request is not the one a claim names, or `None` when it is: open, of the
/// reported branch, into `target`, at `head`, in `remote` itself and not a fork, at the URL the claim
/// gave and the host gives.
fn mismatch(
    view: &PullRequestView,
    remote: &RepoRef,
    claim: &PullRequestClaim,
    target: &str,
    head: &str,
) -> Option<&'static str> {
    let canonical = format!("https://github.com/{remote}/pull/{}", view.number);
    if view.state != PrState::Open {
        Some("not_open")
    } else if !view.same_repository {
        Some("from_fork")
    } else if view.head_branch != claim.head_branch {
        Some("branch_mismatch")
    } else if view.base_branch != target {
        Some("base_mismatch")
    } else if view.head_sha != head {
        Some("head_mismatch")
    } else if !(view.url.eq_ignore_ascii_case(&canonical)
        && claim.url.eq_ignore_ascii_case(&canonical))
    {
        Some("url_mismatch")
    } else {
        None
    }
}

/// The message a refused claim sends its worker. The URL and the branch are the worker's own words,
/// quoted as data.
fn refusal_text(claim: &PullRequestClaim, reason: &str) -> String {
    format!(
        "MCAO could not adopt the pull request you reported ({}) for branch {}: {}. Fix that, then \
         report the pull request again with a pr-opened status line.",
        claim.url,
        claim.head_branch,
        explain(reason)
    )
}

fn explain(reason: &str) -> &'static str {
    match reason {
        "not_open" => "it is not open",
        "from_fork" => "its head is in a fork, not in this repository",
        "branch_mismatch" => "its head branch is not the branch you named",
        "base_mismatch" => "it does not target the project's base branch",
        "head_mismatch" => {
            "its head commit is not your worktree's HEAD; commit and push your work first"
        }
        "url_mismatch" => "its URL is not the pull request's own page in this repository",
        "remote_mismatch" => "the origin remote is not this project's repository",
        "own_upstream" => "this project is MCAO's own upstream repository",
        "no_remote" => "the project has no GitHub repository",
        "no_repository" => "the project is not a Git work tree",
        "no_workspace" => "the task has no workspace",
        "unsafe_branch" => "the branch name is not a safe Git branch name",
        "another_pull_request" => "the task already has another open pull request",
        "not_found" => "no pull request for that branch was found on the host",
        _ => "the pull request does not match this task",
    }
}
