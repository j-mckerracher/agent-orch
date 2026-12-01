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
//! The check reads the host and writes only the store. Nothing is pushed, opened, merged or closed.

use std::path::Path;

use orchestrator_core::landing::PrState;
use orchestrator_git::branch_push;
use orchestrator_git::github::{GitHubError, PullRequestView, RepoRef};
use orchestrator_git::Repository;
use orchestrator_store::{MessageAuthor, PullRequestClaim, Store};

use super::landing::{lock, seen_of, trim, Watched};
use super::landing_api::is_own_upstream;
use super::pr_create::head_branch_ok;
use super::wake_events::wait_note_digest;
use super::DaemonApi;

const LOG: &str = "pr_adopt";
/// Claims one pass checks.
const MAX_CLAIMS_PER_PASS: i64 = 5;
/// The wait before a claim that did not settle is checked again.
const RETRY_MS: u64 = 30_000;
/// How long a claim waits for its pull request to appear on the host before it is refused.
const PENDING_CLAIM_MS: i64 = 10 * 60 * 1000;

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
        let claims = match self.store.claims_to_check(MAX_CLAIMS_PER_PASS) {
            Ok(claims) => claims,
            Err(_) => {
                self.config.diagnostics.warn(LOG, "claims_read_failed", &[]);
                return;
            }
        };
        for claim in claims {
            let key = claim_key(&claim);
            let due = lock(&self.landing.schedule)
                .claim_due
                .get(&key)
                .copied()
                .unwrap_or(0);
            if now_ms < due {
                continue;
            }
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

    /// Refuses a claim and tells its worker why, in one orchestrator message. The message's key is
    /// fixed by the claim, so a second refusal of the same claim queues nothing. A refusal that cannot be
    /// recorded is tried again later.
    fn refuse_claim(&self, claim: &PullRequestClaim, reason: &'static str, now_ms: u64) {
        let key = claim_key(claim);
        let message_key = format!(
            "pr-refused:{}:{}",
            claim.attempt_id,
            wait_note_digest(&claim.url)
        );
        let text = refusal_text(claim, reason);
        if self
            .store
            .queue_task_message(
                &claim.task_id,
                &message_key,
                &text,
                MessageAuthor::Orchestrator,
            )
            .is_err()
        {
            self.check_again(&key, now_ms);
            return;
        }
        match self
            .store
            .refuse_pull_request_claim(&claim.attempt_id, &claim.url, reason)
        {
            Ok(_) => {
                self.wake_resumes();
                self.config.diagnostics.info(
                    LOG,
                    "pull_request_refused",
                    &[("task", &claim.task_id), ("reason", reason)],
                );
            }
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
