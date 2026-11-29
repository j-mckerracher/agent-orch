//! Pull request creation for a local task once the user turns `auto_create_pull_requests` on
//! (DPES-1105).
//!
//! The switch is the user's approval: a local task that succeeded and delivers by pull request is
//! pushed and opened here under the user's `gh` login, with no card. The remote rules are the cloud
//! path's (`api_pr_create.rs`), without its grant and receipts:
//!
//! 1. The branch is the workspace's. It is pushed create-only from the worktree's HEAD to the one
//!    origin endpoint, and only when the forge says that endpoint is the project's repository. A
//!    remote branch that holds another commit is refused, never overwritten.
//! 2. The worktree must be clean, and HEAD must differ from the commit the task started from, so no
//!    empty branch is pushed.
//! 3. A pull request that already names the branch is recorded, never opened a second time.
//!
//! A refusal that will not change without the user parks the task for [`PERMANENT_RETRY_MS`]. A
//! refusal the host or the network may clear backs off, doubling up to the landing cap. Nothing
//! merges. A pass takes at most [`MAX_ATTEMPTS_PER_PASS`] tasks to the remote, so turning the switch
//! on with a backlog opens its pull requests over several passes rather than in one burst.

use std::path::Path;

use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget};
use orchestrator_core::memory::looks_sensitive;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::task::TaskState;
use orchestrator_git::branch_push::{self, PushError};
use orchestrator_git::github::{GitHubError, NewPullRequest, RepoRef, MAX_TITLE_CHARS};
use orchestrator_git::Repository;
use orchestrator_store::{Store, TaskRecord};

use super::landing::{lock, Watched, BACKOFF_CAP_MS};
use super::landing_api::is_own_upstream;
use super::pr_create::{head_branch_ok, Refusal};
use super::DaemonApi;

const LOG: &str = "local_pr";
/// Tasks read per store page.
const PAGE: usize = 50;
/// The most tasks one pass takes to the remote.
const MAX_ATTEMPTS_PER_PASS: usize = 3;
/// How long a task waits after a refusal that will not clear without the user.
pub(super) const PERMANENT_RETRY_MS: u64 = 10 * 60 * 1000;
/// The first wait after a refusal that may clear. Each further refusal doubles it.
const TRANSIENT_BASE_MS: u64 = 30_000;
/// The refusals a later pass may clear. Every other refusal is permanent.
const TRANSIENT: [&str; 4] = [
    "host_unavailable",
    "unknown",
    "remote_unreachable",
    "internal",
];
/// The most characters of the objective a pull request body carries.
const MAX_BODY_CHARS: usize = 4_000;

/// When a local task may be tried again, and the refusal it last met.
pub(super) struct LocalAttempt {
    pub(super) retry_at_ms: u64,
    pub(super) failures: u32,
    pub(super) reason: Refusal,
}

impl DaemonApi {
    /// One pass of the local pull request worker on the landing thread. While the switch is off it reads
    /// no git or host state. A remote call is made only by a task outside its retry window.
    pub(super) fn local_pr_create_pending(&self, now_ms: u64) {
        match self.store.orchestrator_settings() {
            Ok(settings) if settings.auto_create_pull_requests => {}
            Ok(_) => return,
            Err(_) => {
                self.config.diagnostics.warn(LOG, "settings_unread", &[]);
                return;
            }
        }
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
        if now_ms < lock(&self.landing.schedule).paused_until_ms {
            return;
        }
        let mut after = 0;
        let mut attempts = 0;
        loop {
            let page = match self.store.local_pull_request_task_page(after, PAGE) {
                Ok(page) => page,
                Err(_) => {
                    self.config.diagnostics.warn(LOG, "task_list_failed", &[]);
                    return;
                }
            };
            let Some(&(last, _)) = page.last() else {
                return;
            };
            after = last;
            for (_, task_id) in &page {
                if self.local_pr_waiting(task_id, now_ms) {
                    continue;
                }
                if attempts == MAX_ATTEMPTS_PER_PASS {
                    return;
                }
                let outcome = match self.local_pr_task(task_id, now_ms) {
                    Ok(None) => continue,
                    Ok(Some(())) => Ok(()),
                    Err(reason) => Err(reason),
                };
                attempts += 1;
                self.note_local_outcome(task_id, outcome, now_ms);
            }
            if page.len() < PAGE {
                return;
            }
        }
    }

    /// Whether `task_id` is inside its retry window.
    fn local_pr_waiting(&self, task_id: &str, now_ms: u64) -> bool {
        lock(&self.local_pr)
            .get(task_id)
            .is_some_and(|attempt| attempt.retry_at_ms > now_ms)
    }

    /// Records one pass's outcome for a task: cleared on success, parked for a long wait when the refusal is
    /// permanent, backed off when it may clear. A refusal is logged when it differs from the last one.
    fn note_local_outcome(&self, task_id: &str, outcome: Result<(), Refusal>, now_ms: u64) {
        let Err(reason) = outcome else {
            lock(&self.local_pr).remove(task_id);
            return;
        };
        let changed = {
            let mut state = lock(&self.local_pr);
            let previous = state
                .get(task_id)
                .map(|attempt| (attempt.failures, attempt.reason));
            let failures = previous
                .map_or(0, |(failures, _)| failures)
                .saturating_add(1);
            let wait = if TRANSIENT.contains(&reason) {
                (TRANSIENT_BASE_MS << failures.saturating_sub(1).min(10)).min(BACKOFF_CAP_MS)
            } else {
                PERMANENT_RETRY_MS
            };
            state.insert(
                task_id.to_owned(),
                LocalAttempt {
                    retry_at_ms: now_ms.saturating_add(wait),
                    failures,
                    reason,
                },
            );
            previous.map(|(_, last)| last) != Some(reason)
        };
        if changed {
            self.config.diagnostics.warn(
                LOG,
                "refused",
                &[("task_id", task_id), ("reason", reason)],
            );
        }
    }

    /// Opens or records the pull request of one local task. `Ok(None)`: the task is not this worker's, or its
    /// project is local-only, and nothing was read on the host or pushed.
    fn local_pr_task(&self, task_id: &str, now_ms: u64) -> Result<Option<()>, Refusal> {
        let task = self.store.get(task_id).map_err(|_| "internal")?;
        let contract = &task.contract;
        let ours = task.state == TaskState::Succeeded
            && contract.delivery == DeliveryPolicy::PullRequest
            && contract.execution_target != Some(ExecutionTarget::Cloud);
        let gone = self.store.task_discarded(task_id).map_err(|_| "internal")?
            || self
                .store
                .project_is_archived(&contract.project_id)
                .map_err(|_| "internal")?
            || self.slot_returned(task_id).map_err(|_| "internal")?;
        if !ours || gone {
            return Ok(None);
        }
        let (mode, _) = self
            .project_landing(&contract.project_id)
            .map_err(|_| "internal")?;
        if mode == ProjectMode::LocalOnly {
            return Ok(None);
        }
        self.publish_local_pr(&task, now_ms).map(Some)
    }

    /// Pushes the workspace branch and opens, or records, the pull request of a task that `local_pr_task`
    /// found is this worker's.
    fn publish_local_pr(&self, task: &TaskRecord, now_ms: u64) -> Result<(), Refusal> {
        let task_id = task.contract.id.as_str();
        let project = task.contract.project_id.as_str();
        let workspace = self
            .store
            .workspaces_for_task(task_id)
            .map_err(|_| "internal")?
            .pop()
            .ok_or("no_workspace")?;
        if workspace.is_in_place() {
            return Err("no_workspace");
        }
        if !head_branch_ok(&workspace.branch) {
            return Err("unsafe_branch");
        }
        let (_, target) = self.base_target(project, true)?;
        let remote = self.repo_for_project(project).map_err(repo_refusal)?;
        if is_own_upstream(&remote) {
            return Err("own_upstream");
        }
        let repository = Repository::new(Path::new(project)).map_err(|_| "no_repository")?;
        let endpoint = match branch_push::single_endpoint(&repository, "origin") {
            Ok(Some(url)) => url,
            Ok(None) => return Err("remote_push_url"),
            Err(_) => return Err("remote_unreachable"),
        };
        // The forge names the repository the endpoint belongs to. A different one, or none, is refused.
        if self.github.endpoint_repo(&endpoint).as_ref() != Some(&remote) {
            return Err("remote_mismatch");
        }
        let slot = Path::new(&workspace.path);
        match Repository::new(slot).and_then(|tree| tree.guarded_uncommitted_paths(slot)) {
            Ok(paths) if paths.is_empty() => {}
            Ok(_) => return Err("dirty_worktree"),
            Err(_) => return Err("worktree_unreadable"),
        }
        let head = branch_push::head_commit(slot).map_err(|_| "worktree_unreadable")?;
        if head == workspace.base_commit {
            return Err("no_changes");
        }

        let watched = Watched {
            task_id: task_id.to_owned(),
            project_id: project.to_owned(),
            branch: workspace.branch.clone(),
            number: None,
        };
        let existing = self
            .github
            .find_by_branch(&remote, &workspace.branch)
            .map_err(|_| "host_unavailable")?;
        if let Some(number) = existing {
            return self.record_local(&watched, &remote, number, now_ms);
        }
        match branch_push::push_new_branch(&repository, &endpoint, &head, &workspace.branch) {
            Ok(()) => {}
            Err(PushError::BranchExists) => {
                // The branch holds another commit, so a pull request for this one is never opened. A pull
                // request that already names the branch is recorded; anything else is refused.
                return match self.github.find_by_branch(&remote, &workspace.branch) {
                    Ok(Some(number)) => self.record_local(&watched, &remote, number, now_ms),
                    Ok(None) => Err("branch_exists"),
                    Err(_) => Err("host_unavailable"),
                };
            }
            Err(PushError::Unknown) => return Err("unknown"),
            Err(PushError::Git(_)) => return Err("push_failed"),
        }

        let title = local_title(&task);
        let body = local_body(&task);
        let request = NewPullRequest {
            base: &target,
            head: &workspace.branch,
            title: &title,
            body: &body,
        };
        match self.github.create_pull_request(&remote, &request) {
            Ok(()) => {}
            Err(error) if error.may_have_reached_host() => return Err("unknown"),
            Err(
                GitHubError::NotAvailable | GitHubError::NotSignedIn | GitHubError::RateLimited,
            ) => return Err("host_unavailable"),
            Err(_) => return Err("create_failed"),
        }
        // Read back by branch. A host that does not list the new pull request yet is tried again, and the
        // next pass finds it here instead of opening a second one.
        match self.github.find_by_branch(&remote, &workspace.branch) {
            Ok(Some(number)) => self.record_local(&watched, &remote, number, now_ms),
            Ok(None) => Err("unknown"),
            Err(_) => Err("host_unavailable"),
        }
    }

    /// Reads one pull request by number and stores what the host says of it.
    fn record_local(
        &self,
        watched: &Watched,
        remote: &RepoRef,
        number: u64,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        let view = self
            .github
            .view(remote, number)
            .map_err(|_| "host_unavailable")?;
        self.store_one(watched, remote, number, &view, now_ms)
            .map(|_| ())
            .map_err(|_| "record_failed")
    }
}

/// The refusal for a project whose repository cannot be read. A project that is not on GitHub is permanent;
/// a host or network failure may clear.
fn repo_refusal(error: GitHubError) -> Refusal {
    match error {
        GitHubError::NotFound => "no_remote",
        _ => "host_unavailable",
    }
}

/// The pull request title: the task's title as plain text, or a fixed phrase when that text is empty or looks
/// sensitive. Screened as written, with controls removed (a token split by a control rejoins), and with them as
/// spaces, all before the length bound applies.
fn local_title(task: &TaskRecord) -> String {
    let original = task.contract.display_title();
    let spaced: String = original
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let joined: String = original
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let spaced = spaced.trim();
    let sensitive = [original, spaced, joined.as_str()]
        .iter()
        .any(|text| looks_sensitive(text));
    if spaced.is_empty() || sensitive {
        return format!("MCAO task {}", task.contract.id);
    }
    spaced
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// The pull request body: the task's objective as plain text unless it looks sensitive, then a line naming the
/// task. The report is left out: it is untrusted agent output.
fn local_body(task: &TaskRecord) -> String {
    let footer = format!("Opened by MCAO for task {}.", task.contract.id);
    let objective: String = task
        .contract
        .objective
        .chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .take(MAX_BODY_CHARS)
        .collect();
    if objective.trim().is_empty() || looks_sensitive(&objective) {
        return footer;
    }
    format!("{}\n\n{footer}", objective.trim_end())
}
