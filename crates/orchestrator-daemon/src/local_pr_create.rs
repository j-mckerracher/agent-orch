//! Pull request creation for a local task once the user turns `auto_create_pull_requests` on
//! (DPES-1105).
//!
//! The switch is the user's approval: a local task that succeeded and delivers by pull request is
//! pushed and opened here under the user's `gh` login, with no card. The remote rules are the cloud
//! path's (`api_pr_create.rs`), without its grant and receipts:
//!
//! 1. The branch is the workspace's, the newest attempt's. It is pushed create-only from the worktree's HEAD to
//!    the one origin endpoint, and only when the forge says that endpoint is the project's repository. A remote
//!    branch that holds another commit is refused, never overwritten.
//! 2. The worktree must be clean, and HEAD must differ from the commit the task started from, so no empty branch
//!    is pushed. A passed run that the delivery rule admits must have checked HEAD.
//! 3. A pull request that already names the branch is recorded, never opened a second time, and only when it is
//!    the open pull request of this branch, base and HEAD.
//! 4. The switch, the task and the project are read again at each remote write, so a withdrawal made during a
//!    read stops it. A rate limit pauses every GitHub caller, as the landing poller's does.
//!
//! A refusal that will not change without the user parks the task for [`PERMANENT_RETRY_MS`]. A
//! refusal the host or the network may clear backs off, doubling up to the landing cap. Nothing
//! merges. A pass takes at most [`MAX_ATTEMPTS_PER_PASS`] tasks to the remote, so turning the switch
//! on with a backlog opens its pull requests over several passes rather than in one burst.

use std::path::Path;

use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget};
use orchestrator_core::landing::PrState;
use orchestrator_core::memory::looks_sensitive;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::task::TaskState;
use orchestrator_core::verification_selection::run_admits_delivery;
use orchestrator_git::branch_push::{self, PushError};
use orchestrator_git::commit_trailers::{
    checked_out_branch, delivered_commits, is_ancestor, TrailerError,
};
use orchestrator_git::github::{
    GitHubError, NewPullRequest, PullRequestView, RepoRef, MAX_TITLE_CHARS,
};
use orchestrator_git::Repository;
use orchestrator_store::{StampedCommit, Store, StoreError, TaskRecord};

use super::landing::{lock, Watched, BACKOFF_CAP_MS};
use super::landing_api::is_own_upstream;
use super::pr_create::{head_branch_ok, Refusal};
use super::pr_hold;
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
const TRANSIENT: [&str; 8] = [
    "host_unavailable",
    "unknown",
    "remote_unreachable",
    "internal",
    "rate_limited",
    "audit_sink_unavailable",
    "target_rewritten",
    pr_hold::ADMISSION_DEFERRED,
];

/// The refusal for a failed read of the target. A target the remote does not advertise stays missing until someone
/// restores it, so it is permanent; any other failure may clear.
fn target_read_refusal(error: &orchestrator_git::Error) -> Refusal {
    match error {
        orchestrator_git::Error::RemoteBranchMissing { .. } => "target_missing",
        _ => "remote_unreachable",
    }
}

/// The most characters of the objective a pull request body carries.
pub(super) const MAX_BODY_CHARS: usize = 4_000;

/// The approval the pull request body names: the standing setting, which has no per-task record.
const STANDING_APPROVAL: &str = "Approval: `auto_create_pull_requests` is the standing setting; no per-task approval record exists.";

/// When a local task may be tried again, and the refusal it last met (`None` once it is parked as not eligible).
pub(super) struct LocalAttempt {
    pub(super) retry_at_ms: u64,
    pub(super) failures: u32,
    pub(super) reason: Option<Refusal>,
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
                    // Not this worker's, or LocalOnly: nothing was read on the host. The task waits out the long
                    // window, so a backlog of them is not read on every pass.
                    Ok(None) => {
                        self.park(task_id, now_ms);
                        continue;
                    }
                    Ok(Some(())) => Ok(()),
                    Err(reason) => Err(reason),
                };
                attempts += 1;
                self.note_local_outcome(task_id, outcome, now_ms);
                // A rate limit paused every GitHub caller: this pass stops here, and the next one waits for the pause.
                if now_ms < lock(&self.landing.schedule).paused_until_ms {
                    return;
                }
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
                    reason: Some(reason),
                },
            );
            previous.and_then(|(_, last)| last) != Some(reason)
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
        // The newest attempt's workspace: each attempt adds one, and the identifiers do not sort by attempt.
        let workspace = self
            .store
            .latest_workspace_for_task(task_id)
            .map_err(|_| "internal")?
            .ok_or("no_workspace")?;
        if workspace.is_in_place() {
            return Err("no_workspace");
        }
        if !head_branch_ok(&workspace.branch) {
            return Err("unsafe_branch");
        }
        self.require_audit_sink()?;
        // The host gate counts this delivery as the work it admits, as it counts a launch.
        if let Some(refusal) = self.admission_hold() {
            return Err(refusal);
        }
        let (_, target) = self.base_target(project, true)?;
        let remote = match self.repo_for_project(project) {
            Ok(remote) => remote,
            Err(GitHubError::NotFound) => return Err("no_remote"),
            Err(error) => return Err(self.host_refusal(error, now_ms)),
        };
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
        // The candidate is the task's branch only: a worktree that has checked out another branch is refused.
        let branch_ref = format!("refs/heads/{}", workspace.branch);
        let on_branch = checked_out_branch(slot).map_err(|_| "worktree_unreadable")?;
        if on_branch.as_deref() != Some(branch_ref.as_str()) {
            return Err("unexpected_branch");
        }
        if head == workspace.base_commit {
            return Err("no_changes");
        }
        self.verified(task, &head)?;

        let watched = Watched {
            task_id: task_id.to_owned(),
            project_id: project.to_owned(),
            branch: workspace.branch.clone(),
            number: None,
        };
        // A worker that owns its pull request may have opened it for this commit under another branch, or
        // before it reported. That pull request is adopted, so a second one is never opened (DPES-1108).
        if let Some(number) = self
            .github
            .find_by_head_commit(&remote, &head, &target)
            .map_err(|error| self.host_refusal(error, now_ms))?
        {
            return self.record_head_match(&watched, &remote, number, &target, &head, now_ms);
        }
        let existing = self
            .github
            .find_by_branch(&remote, &workspace.branch)
            .map_err(|error| self.host_refusal(error, now_ms))?;
        if let Some(number) = existing {
            return self.record_local(&watched, &remote, number, &target, &head, now_ms);
        }
        // The target's tip is fetched through the endpoint the push goes to, not the mutable remote name, so the
        // history checked is the one the pull request is opened against. Every commit this pull request adds must
        // be one MCAO recorded for this task. The check reads the head this attempt verified and will push, not the
        // worktree's tip, so a commit that moved in after verification cannot pass. The body takes its requester and
        // audit id from the newest of those commits.
        let upstream = branch_push::fetch_branch(&repository, &endpoint, &target)
            .map_err(|error| target_read_refusal(&error))?;
        let identity = self.task_identity(task_id, slot, &head, &upstream)?;
        self.still_wanted(task_id, project)?;
        // Recheck host admission immediately before pushing, in case load rose during remote preflight.
        if let Some(refusal) = self.admission_hold() {
            return Err(refusal);
        }
        self.require_audit_sink_commit()?;
        match branch_push::push_new_branch(&repository, &endpoint, &head, &workspace.branch) {
            Ok(()) => {}
            Err(PushError::BranchExists) => {
                // The branch holds another commit, so a pull request for this one is never opened. A pull
                // request that already names the branch is recorded; anything else is refused.
                return match self.github.find_by_branch(&remote, &workspace.branch) {
                    Ok(Some(number)) => {
                        self.record_local(&watched, &remote, number, &target, &head, now_ms)
                    }
                    Ok(None) => Err("branch_exists"),
                    Err(error) => Err(self.host_refusal(error, now_ms)),
                };
            }
            Err(PushError::Unknown) => return Err("unknown"),
            Err(PushError::Git(_)) => return Err("push_failed"),
        }

        let title = local_title(&task);
        let body = local_body(
            task_id,
            &task.contract.objective,
            &identity.requester,
            &identity.correlation_id,
        );
        let request = NewPullRequest {
            base: &target,
            head: &workspace.branch,
            title: &title,
            body: &body,
        };
        // The target and the task branch are read again after the push, right before the pull request opens. A target
        // that no longer holds the commit read first was rewritten, and a branch that no longer names the checked head
        // would put commits this check never saw into the pull request.
        let current = branch_push::fetch_branch(&repository, &endpoint, &target)
            .map_err(|error| target_read_refusal(&error))?;
        if !is_ancestor(slot, &upstream, &current).map_err(|_| "worktree_unreadable")? {
            return Err("target_rewritten");
        }
        // Only the advertised commit is compared; a fetch would download a moved branch's history on this thread.
        let pushed = branch_push::remote_head(&repository, &endpoint, &workspace.branch)
            .map_err(|_| "remote_unreachable")?;
        if pushed.as_deref() != Some(head.as_str()) {
            return Err("branch_moved");
        }
        self.still_wanted(task_id, project)?;
        self.require_audit_sink_commit()?;
        match self.github.create_pull_request(&remote, &request) {
            Ok(()) => {}
            Err(error) if error.may_have_reached_host() => return Err("unknown"),
            Err(error @ GitHubError::RateLimited) => return Err(self.host_refusal(error, now_ms)),
            Err(GitHubError::NotAvailable | GitHubError::NotSignedIn) => {
                return Err("host_unavailable")
            }
            Err(_) => return Err("create_failed"),
        }
        // Read back by branch. A host that does not list the new pull request yet is tried again, and the
        // next pass finds it here instead of opening a second one.
        match self.github.find_by_branch(&remote, &workspace.branch) {
            Ok(Some(number)) => {
                self.record_local(&watched, &remote, number, &target, &head, now_ms)
            }
            Ok(None) => Err("unknown"),
            Err(error) => Err(self.host_refusal(error, now_ms)),
        }
    }

    /// Records the pull request a worker opened for `head`, whatever branch it was opened from. The branch
    /// stored is the pull request's own head, so the watch follows what the host shows (DPES-1108).
    fn record_head_match(
        &self,
        watched: &Watched,
        remote: &RepoRef,
        number: u64,
        target: &str,
        head: &str,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        let view = self
            .github
            .view(remote, number)
            .map_err(|error| self.host_refusal(error, now_ms))?;
        if !head_branch_ok(&view.head_branch)
            || !names_candidate(&view, remote, &view.head_branch, target, head)
        {
            return Err("pull_request_mismatch");
        }
        let adopted = Watched {
            task_id: watched.task_id.clone(),
            project_id: watched.project_id.clone(),
            branch: view.head_branch.clone(),
            number: watched.number,
        };
        self.require_audit_sink_commit()?;
        self.store_one(&adopted, remote, number, &view, now_ms)
            .map(|_| ())
            .map_err(|_| "record_failed")
    }

    /// Reads one pull request by number and stores what the host says of it, when it is the pull request this
    /// candidate publishes: open, for `branch` into `target` at `head`, in `remote`.
    fn record_local(
        &self,
        watched: &Watched,
        remote: &RepoRef,
        number: u64,
        target: &str,
        head: &str,
        now_ms: u64,
    ) -> Result<(), Refusal> {
        let view = self
            .github
            .view(remote, number)
            .map_err(|error| self.host_refusal(error, now_ms))?;
        if !names_candidate(&view, remote, &watched.branch, target, head) {
            return Err("pull_request_mismatch");
        }
        self.require_audit_sink_commit()?;
        self.store_one(watched, remote, number, &view, now_ms)
            .map(|_| ())
            .map_err(|_| "record_failed")
    }

    /// The requester and audit id of the pull request for `head`: the record MCAO kept for its newest commit. Every
    /// commit the pull request adds must have such a record for `task_id`, so a commit the agent wrote with trailers
    /// of its own never names a requester (DPES-741).
    fn task_identity(
        &self,
        task_id: &str,
        slot: &Path,
        head: &str,
        upstream: &str,
    ) -> Result<StampedCommit, Refusal> {
        let commits = delivered_commits(slot, head, upstream).map_err(|error| match error {
            TrailerError::TruncatedHistory => "truncated_history",
            _ => "worktree_unreadable",
        })?;
        let newest = commits.last().ok_or("no_task_commits")?;
        let recorded = self
            .store
            .stamped_commits(task_id)
            .map_err(|_| "internal")?;
        if commits.iter().any(|commit| !recorded.contains_key(commit)) {
            return Err("unstamped_candidate");
        }
        Ok(recorded[newest].clone())
    }

    /// The refusal unless a passed run that the delivery rule admits checked `head`. Delivery cites such a run as
    /// its evidence: a run with commands proves its result, and a run with none stands only as a docs-only one.
    fn verified(&self, task: &TaskRecord, head: &str) -> Result<(), Refusal> {
        let task_id = task.contract.id.as_str();
        let runs = self
            .store
            .verification_results_for_task(task_id)
            .map_err(|_| "internal")?;
        let on_head: Vec<_> = runs.iter().filter(|(run, _)| run.commit == head).collect();
        if on_head.is_empty() {
            return Err("no_verification");
        }
        let admitted = on_head.iter().any(|(run, envelope)| {
            run.status == "passed"
                && run_admits_delivery(task_id, task.assignment.as_ref(), &envelope["details"])
        });
        if admitted {
            Ok(())
        } else {
            Err("not_verified")
        }
    }

    /// Whether the user still wants this task published: the switch is on, and the task and its project are
    /// neither discarded nor archived. Read again before each remote write, so a withdrawal made during a read
    /// stops the write.
    fn still_wanted(&self, task_id: &str, project: &str) -> Result<(), Refusal> {
        let on = self
            .store
            .orchestrator_settings()
            .map_err(|_| "internal")?
            .auto_create_pull_requests;
        let withdrawn = self.store.task_discarded(task_id).map_err(|_| "internal")?
            || self
                .store
                .project_is_archived(project)
                .map_err(|_| "internal")?
            || self.slot_returned(task_id).map_err(|_| "internal")?;
        let state = match self.store.get(task_id) {
            Ok(task) => task.state,
            Err(StoreError::NotFound(_)) => return Err("withdrawn"),
            Err(_) => return Err("internal"),
        };
        if on && !withdrawn && state == TaskState::Succeeded {
            Ok(())
        } else {
            Err("withdrawn")
        }
    }

    /// Maps a failed host call to its refusal. A rate limit also pauses the landing poller, so every GitHub
    /// caller waits out the same window.
    fn host_refusal(&self, error: GitHubError, now_ms: u64) -> Refusal {
        match error {
            GitHubError::RateLimited => {
                self.pause(now_ms);
                "rate_limited"
            }
            _ => "host_unavailable",
        }
    }

    /// Parks a task this worker does not publish (discarded, archived or returned, or in a local-only project)
    /// for the long retry window, so a backlog of them is not read on every pass.
    fn park(&self, task_id: &str, now_ms: u64) {
        lock(&self.local_pr).insert(
            task_id.to_owned(),
            LocalAttempt {
                retry_at_ms: now_ms.saturating_add(PERMANENT_RETRY_MS),
                failures: 0,
                reason: None,
            },
        );
    }
}

/// Whether `view` is the open pull request of `branch` into `target` at `head`, in `remote`. One that names
/// another branch, base, commit or repository is not the candidate's, so it is never recorded as its.
fn names_candidate(
    view: &PullRequestView,
    remote: &RepoRef,
    branch: &str,
    target: &str,
    head: &str,
) -> bool {
    let canonical = format!("https://github.com/{remote}/pull/{}", view.number);
    view.state == PrState::Open
        && view.head_branch == branch
        && view.base_branch == target
        && view.head_sha == head
        && view.url.eq_ignore_ascii_case(&canonical)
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

/// The pull request body: the objective as plain text unless it looks sensitive, then the footer: the task,
/// the requester, the standing approval and the audit correlation id.
/// The report is left out: it is untrusted agent output. The complete objective and its plain text are both
/// screened before the length bound applies, so a credential cut at the bound cannot pass.
pub(super) fn local_body(
    task_id: &str,
    objective: &str,
    requester: &str,
    correlation_id: &str,
) -> String {
    let footer = format!(
        "Opened by MCAO for task {task_id}.\n\n\
         Requester: `{requester}`\n\n\
         {STANDING_APPROVAL}\n\n\
         Correlation-Id: `{correlation_id}`"
    );
    let plain: String = objective
        .chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect();
    if plain.trim().is_empty() || looks_sensitive(objective) || looks_sensitive(&plain) {
        return footer;
    }
    let kept: String = plain.chars().take(MAX_BODY_CHARS).collect();
    // The trusted footer comes first, so an unclosed HTML comment in the objective cannot hide it. The objective keeps its
    // Markdown exactly as written.
    format!("{footer}\n\n{}", kept.trim_end())
}
