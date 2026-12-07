//! Pull request creation for an imported cloud candidate (DPES-880 S3).
//!
//! Once a cloud candidate's checks have passed, the daemon requests a `delivery.pull_request_create`
//! approval bound to the candidate commit, the way the candidate check is requested. The user grants
//! it through the user-only `approvals.resolve`; no other route approves it. The landing thread then
//! creates the pull request:
//!
//! 1. The request is made only when its deterministic requirements hold: a Jira key, a usable head
//!    branch, and a passing verifier record for the candidate commit that the delivery rule admits. The
//!    task must be a succeeded cloud task that was not discarded, whose envelope grants the pull request
//!    delivery, in a pull request mode. The project's repository must not be MCAO's own upstream.
//! 2. The grant is checked against the candidate, task, run, attempt, base, branch and repository as
//!    they are now. A handoff receipt already `pr_pending`, `pr_opened` or `failed` is settled from the
//!    store alone, before any remote read. A required audit sink is checked next, before any remote read
//!    or claim, so a held delivery reaches no remote and writes no receipt.
//! 3. The handoff receipt is claimed for that binding. The candidate worktree must be clean and at the
//!    approved commit. The remote's endpoint is pinned once: it must be a single URL for fetch and push,
//!    and the forge must say it belongs to the approved repository. The remote base branch must still be
//!    the base the candidate was checked against. A moved base is refused, not rebased.
//! 4. The branch is read before the commit point. The task, the destination and the grant are then read
//!    again, and the store moves the receipt to `pr_pending` in the same transaction that refuses a
//!    discarded task or a grant not approved for exactly that action. Only then is the branch pushed
//!    create-only. The base is read once more, the pull request is opened under the user's `gh` login,
//!    and it is read back. Its facts go onto the receipt in one update.
//!
//! A refusal that the store can settle ends the receipt `failed` with a reason code. A read or write
//! that may succeed later leaves the receipt where it is, so a later pass tries again. An outcome the
//! daemon cannot establish, such as a push or create that may have reached the host, leaves the receipt
//! `pr_pending` for reconciliation. Nothing here merges, deploys or approves.

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::path::Path;
use std::sync::PoisonError;
use std::time::{Duration, Instant};

use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApprovalEvent, ApprovalState, ApproverAllowlist,
    ParameterDigest,
};
use orchestrator_core::authorization::{self, Action, ActionKind, Authorization};
use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget};
use orchestrator_core::landing::PrState;
use orchestrator_core::memory::looks_sensitive;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::records::Workspace;
use orchestrator_core::task::{Attempt, TaskState};
use orchestrator_core::verification_selection::{run_admits_delivery, TESTS_NOT_REQUIRED};
use orchestrator_core::work_item::SourceKind;
use orchestrator_git::branch_prefix::{is_safe_branch_name, MAX_BRANCH_NAME_LEN};
use orchestrator_git::branch_push::{self, PushError};
use orchestrator_git::commit_trailers::{delivered_commits, TrailerError};
use orchestrator_git::github::{NewPullRequest, PullRequestView, RepoRef, MAX_TITLE_CHARS};
use orchestrator_git::pr_evidence::{
    build_evidence_body, program_word, ChangeType, CommitSha, Evidence, ImportStatus, JiraKey,
    NoChecksReason, RepoSlug, RunId, TestProvenance, VerificationOutcome, VerificationRecord,
};
use orchestrator_git::verification::{CommandStatus, VerificationStatus};
use orchestrator_git::Repository;
use orchestrator_store::audit_identity::resolve_local_identity;
use orchestrator_store::siem_export;
use orchestrator_store::{
    HandoffBinding, HandoffClaim, HandoffPullRequest, HandoffReceipt, HandoffState, SqliteStore,
    StampedCommit, Store, StoreError, TaskRecord,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::landing::{lock, Watched};
use super::landing_api::is_own_upstream;
use super::pr_hold;
use super::pr_settle::{issued_target, opened_facts, Issued};
use super::projects_defaults::envelope_for;
use super::DaemonApi;

const LOG: &str = "pr_create";
const PAGE: usize = 100;
/// The verifier's wording for a passing run that selected no commands because the project has no gate.
const NO_GATE_REASON: &str = "no verification gate configured";
/// How long a task waits after a refusal that came from a remote or store read, before it is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(30);
/// How long a task waits after a draft pull request for its candidate commit is seen. A draft that stays a draft is
/// read at this interval, not on every pass.
const DRAFT_RETRY_AFTER: Duration = Duration::from_secs(600);
/// The wait for a draft pull request for the candidate commit. The receipt stays `adopted`, and the draft is recorded
/// for the landing observer, so a later read adopts it once it is ready, or creates a new pull request once it is closed.
const DRAFT_WAIT: Refusal = "draft_pending";
/// A lookup whose answer no longer matches this candidate, because the pull request moved or answers from another page.
/// It is retried, not refused: the answer is not a fact about the candidate.
const LOOKUP_MOVED: Refusal = "lookup_moved";
/// How long a project's remote default branch is reused before it is read again.
const DEFAULT_BRANCH_TTL: Duration = Duration::from_secs(600);
/// Refusals that may succeed on a later pass. They never end a receipt.
const RETRYABLE: [&str; 11] = [
    "remote_unreachable",
    "lookup_failed",
    "claim_refused",
    "internal",
    "host_unavailable",
    "audit_sink_unavailable",
    DRAFT_WAIT,
    LOOKUP_MOVED,
    pr_hold::ADMISSION_DEFERRED,
    pr_hold::WORKTREE_REASSIGNED,
    pr_hold::WORKTREE_UNKNOWN,
];
/// Refusals that are expected states, not faults, so they are never logged.
const QUIET: [&str; 3] = ["approval_moved", "in_flight", "not_eligible"];

/// A stable refusal code. Every value is one of the reason codes a receipt can carry, or a code that
/// names a condition the daemon retries.
pub(super) type Refusal = &'static str;

/// The pull request worker's in-memory state. It is read and written under a short lock, and no remote
/// call runs while the lock is held.
#[derive(Default)]
pub(super) struct PrCreateState {
    /// Tasks whose remote work waits until this instant after a retryable refusal.
    pub(super) retry_at: HashMap<String, Instant>,
    /// The last refusal logged for each task, so a standing refusal is logged once, not every pass.
    reported: HashMap<String, Refusal>,
    /// The remote default branch of each project, with when it was read.
    default_branches: HashMap<(String, String), (Instant, String)>,
    /// The origin endpoint of each project, read once per landing pass.
    endpoints: HashMap<String, String>,
    /// Whether the held-sink diagnostic is logged for the current read-only hold, so a hold logs once and a clear read
    /// clears it.
    sink_held_logged: bool,
    /// Whether the held-sink diagnostic is logged for the current commit-point hold. Only a passing commit clears it.
    sink_commit_held_logged: bool,
}

/// The candidate check an approval was requested for: the commit it names, the base it was checked
/// against, and the run.
struct CandidateCheck {
    commit: String,
    base: String,
    run_id: String,
}

/// The candidate a grant is for, as the stored state says it is now, and the grant that names it.
struct Candidate {
    run_id: String,
    attempt_number: u32,
    attempt_id: String,
    base: String,
    target: String,
    branch: String,
    commit: String,
    path: String,
    approval_id: String,
}

impl DaemonApi {
    /// One pass of the pull request worker on the landing thread: first settles the receipts an
    /// earlier attempt left in flight (`api_pr_settle.rs`), then requests the approval for each
    /// succeeded cloud candidate that lacks one, then runs each granted request. Never inside the
    /// idempotency gate: a push and a host call can take a while.
    /// While a required audit sink is held, the pass settles nothing and reads no host; each eligible candidate is refused before its remote read.
    pub(super) fn pr_create_pending(&self) {
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
        self.pr_create
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .endpoints
            .clear();
        // The sink is checked before each remote read, and the check writes nothing. A refusal is reused for the
        // rest of the pass. A success is not, because the sink can be held during a remote lookup.
        let mut sink_refusal: Option<Refusal> = None;
        let mut check_sink = || -> Result<(), Refusal> {
            if let Some(refusal) = sink_refusal {
                return Err(refusal);
            }
            let result = self.require_audit_sink();
            sink_refusal = result.err();
            result
        };
        let has_settle_work = self
            .store
            .handoff_receipt_page(HandoffState::PrPending, 0)
            .map_or(true, |page| !page.is_empty())
            || self
                .store
                .returned_receipt_page(0)
                .map_or(true, |page| !page.is_empty())
            || self
                .store
                .discarded_unissued_receipts()
                .map_or(true, |page| !page.is_empty());
        if has_settle_work && check_sink().is_ok() {
            self.settle_pull_request_receipts(crate::executor::unix_now_ms());
            self.settle_discarded_receipts();
        }
        // A rate limit the settle pass just hit pauses creation as well: the pause is shared with the pollers.
        if crate::executor::unix_now_ms() < lock(&self.landing.schedule).paused_until_ms {
            return;
        }

        let Ok((actor, allowlist)) = crate::api::local_approval_policy() else {
            self.config
                .diagnostics
                .warn(LOG, "approval_policy_unreadable", &[]);
            return;
        };
        let Ok(tasks) = self.succeeded_cloud_tasks() else {
            self.config
                .diagnostics
                .warn(LOG, "pr_task_list_failed", &[]);
            return;
        };
        for task_id in tasks {
            if self.waiting(&task_id) {
                continue;
            }
            let outcome = self
                .request_pull_request_approval(&task_id, &actor, &allowlist, &mut check_sink)
                .and_then(|()| self.run_granted_pull_requests(&task_id));
            self.note_outcome(&task_id, outcome);
        }
    }

    /// Logs one `audit_sink_unavailable` diagnostic when a required sink starts holding the pass, and clears the mark
    /// when that check passes, so the next hold logs again. The read-only check and the commit-point check keep
    /// separate marks: a read-only pass cannot clear a writability hold it cannot see.
    fn note_sink(&self, sink: Result<(), Refusal>, commit: bool) {
        let report = {
            let mut state = self
                .pr_create
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let logged = if commit {
                &mut state.sink_commit_held_logged
            } else {
                &mut state.sink_held_logged
            };
            match sink {
                Err(reason) if !*logged => {
                    *logged = true;
                    Some(reason)
                }
                Err(_) => None,
                Ok(()) => {
                    *logged = false;
                    None
                }
            }
        };
        if let Some(reason) = report {
            self.config
                .diagnostics
                .warn(LOG, "audit_sink_unavailable", &[("reason", reason)]);
        }
    }

    /// Whether `task_id` is inside its retry window.
    fn waiting(&self, task_id: &str) -> bool {
        self.pr_create
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retry_at
            .get(task_id)
            .is_some_and(|at| *at > Instant::now())
    }

    /// Records one pass's outcome for a task: a retry window after a retryable refusal, and one log line
    /// per new refusal rather than one per pass.
    fn note_outcome(&self, task_id: &str, outcome: Result<(), Refusal>) {
        let report = {
            let mut state = self
                .pr_create
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match outcome {
                Ok(()) => {
                    state.retry_at.remove(task_id);
                    state.reported.remove(task_id);
                    None
                }
                Err(reason) => {
                    if RETRYABLE.contains(&reason) {
                        let wait = if reason == DRAFT_WAIT {
                            DRAFT_RETRY_AFTER
                        } else {
                            RETRY_AFTER
                        };
                        state
                            .retry_at
                            .insert(task_id.to_owned(), Instant::now() + wait);
                    }
                    if QUIET.contains(&reason) || state.reported.get(task_id) == Some(&reason) {
                        None
                    } else {
                        state.reported.insert(task_id.to_owned(), reason);
                        Some(reason)
                    }
                }
            }
        };
        if let Some(reason) = report {
            self.config.diagnostics.warn(
                LOG,
                "pr_refused",
                &[("task_id", task_id), ("reason", reason)],
            );
        }
    }

    fn succeeded_cloud_tasks(&self) -> Result<Vec<String>, StoreError> {
        let mut after = 0;
        let mut ids = Vec::new();
        loop {
            let page = self
                .store
                .cloud_task_page(TaskState::Succeeded, after, PAGE)?;
            let Some(cursor) = page.last().map(|(rowid, _)| *rowid) else {
                return Ok(ids);
            };
            after = cursor;
            ids.extend(page.into_iter().map(|(_, task_id)| task_id));
        }
    }

    /// Settles the handoffs of discarded tasks that never reached a push: a pending receipt, or an adopted one
    /// that never issued, is failed as withdrawn. A returned receipt may have a pull request behind it, so it is
    /// left as it is. One bounded page is read per pass, without loading the tasks.
    fn settle_discarded_receipts(&self) {
        let receipts = match self.store.discarded_unissued_receipts() {
            Ok(receipts) => receipts,
            Err(_) => {
                self.config
                    .diagnostics
                    .warn(LOG, "pr_discard_list_failed", &[]);
                return;
            }
        };
        for receipt in receipts {
            let binding = &receipt.binding;
            if self
                .store
                .advance_handoff_receipt(
                    &binding.task_id,
                    &binding.run_id,
                    binding.attempt,
                    HandoffState::Failed,
                    Some("withdrawn"),
                )
                .is_err()
            {
                self.config.diagnostics.warn(LOG, "pr_withdraw_failed", &[]);
                return;
            }
        }
    }

    /// Requests the pull request approval of the task's candidate for its newest attempt, unless the
    /// exact action is already pending or granted, or the candidate's handoff has settled or is in
    /// flight. A requirement that fails here is refused before anything is asked of the user.
    /// A held `sink` refuses a candidate before its remote default-branch read, after the store-only exits.
    fn request_pull_request_approval(
        &self,
        task_id: &str,
        actor: &Actor,
        allowlist: &ApproverAllowlist,
        check_sink: &mut impl FnMut() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let task = self.store.get(task_id).map_err(|_| "internal")?;
        if !self.may_open_pull_request(&task)? {
            return Ok(());
        }
        let attempt = newest_attempt(&task).ok_or("no_attempt")?;
        let Some(check) = candidate_check(&self.store, task_id, &attempt.id)? else {
            return Ok(());
        };
        let settled = self
            .store
            .handoff_receipt(task_id, &check.run_id, attempt.attempt_number)
            .map_err(|_| "internal")?;
        let open_receipt = match &settled {
            Some(receipt)
                if matches!(
                    receipt.state,
                    HandoffState::PrPending | HandoffState::PrOpened | HandoffState::Failed
                ) =>
            {
                return Ok(());
            }
            Some(receipt) => Some(receipt),
            None => None,
        };
        if self.slot_returned(task_id).map_err(|_| "internal")? {
            return Ok(());
        }
        jira_key(&task)?;
        if let Err(reason) = verification_record(&self.store, &task, &check.commit) {
            if let Some(receipt) = open_receipt {
                self.set_hold(receipt, Some(reason))?;
            }
            return Err(reason);
        }
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
        if !head_branch_ok(&workspace.branch) {
            return Err("unsafe_branch");
        }
        // A candidate whose commits the store does not all record is refused here, before the user is asked to approve
        // and before the remote read below. The pull request opens only after the same check passes again.
        stamped_identity(
            &self.store,
            task_id,
            Path::new(&workspace.path),
            &check.commit,
            &check.base,
        )?;
        // Settled and ineligible candidates have returned above, so only a candidate that would read the remote waits here.
        check_sink()?;
        let (_, target) = self.base_target(&task.contract.project_id, true)?;
        let remote = self
            .repo_for_project(&task.contract.project_id)
            .map_err(|_| "no_remote")?;
        if is_own_upstream(&remote) {
            return Ok(());
        }
        RepoSlug::parse(remote.owner(), remote.name()).map_err(|_| "bad_repository")?;
        let action = bind_repository(
            authorization::pull_request_create(
                task_id,
                &check.run_id,
                &attempt.id,
                &check.base,
                &target,
                &workspace.branch,
                &check.commit,
            ),
            &remote.to_string(),
        );
        let approval = pull_request_approval(&action)?;
        let records = self
            .store
            .approval_records_for_task(task_id)
            .map_err(|_| "internal")?;
        if records.iter().any(|record| {
            record.action == approval
                && matches!(
                    record.state,
                    ApprovalState::Requested | ApprovalState::Approved { .. }
                )
        }) {
            return Ok(());
        }
        // A request for an action requested before gets a new record: the earlier one, superseded or
        // rejected, can never block it, and the generation keeps the identifiers distinct.
        let generation = records
            .iter()
            .filter(|record| record.action == approval)
            .count();
        let encoded = serde_json::to_string(&action).map_err(|_| "internal")?;
        let id = crate::idempotency::stable_id("pr-approval", &format!("{encoded}#{generation}"));
        let parameters = serde_json::to_value(&action).map_err(|_| "internal")?;
        self.store
            .request_approval_with_parameters(&id, &approval, actor, allowlist, &parameters)
            .map(|_| ())
            .map_err(|_| "internal")
    }

    /// Runs every granted pull request approval of the task. A refusal stops the task's pass.
    fn run_granted_pull_requests(&self, task_id: &str) -> Result<(), Refusal> {
        let records = self
            .store
            .approval_records_for_task(task_id)
            .map_err(|_| "internal")?;
        for record in records {
            if record.action.kind() == pull_request_kind()
                && matches!(record.state, ApprovalState::Approved { .. })
            {
                self.create_pull_request(task_id, &record.id)?;
            }
        }
        Ok(())
    }

    /// Whether a pull request may be opened for `task`: a succeeded, undiscarded cloud task in a pull
    /// request mode, whose envelope grants both the pull request delivery and the cloud execution.
    pub(super) fn may_open_pull_request(&self, task: &TaskRecord) -> Result<bool, Refusal> {
        let contract = &task.contract;
        let is_cloud = contract.execution_target == Some(ExecutionTarget::Cloud)
            || self
                .store
                .cloud_placement(&contract.id)
                .map_err(|_| "internal")?
                .is_some();
        if task.state != TaskState::Succeeded
            || !is_cloud
            || contract.delivery != DeliveryPolicy::PullRequest
        {
            return Ok(false);
        }
        if self
            .store
            .task_discarded(&contract.id)
            .map_err(|_| "internal")?
        {
            return Ok(false);
        }
        if self
            .store
            .project_is_archived(&contract.project_id)
            .map_err(|_| "internal")?
        {
            return Ok(false);
        }
        let (mode, _) = self
            .project_landing(&contract.project_id)
            .map_err(|_| "internal")?;
        if mode == ProjectMode::LocalOnly {
            return Ok(false);
        }
        let grant: Authorization =
            envelope_for(&self.store, Some(&contract.project_id), contract.kind)
                .map_err(|_| "internal")?;
        Ok(grant.delivery_grants(DeliveryPolicy::PullRequest)
            && grant.execution_grants(ExecutionTarget::Cloud))
    }

    /// The host gate's verdict for one more local delivery, as a launch takes it. Without an
    /// executor there is no gate to consult.
    pub(super) fn admission_hold(&self) -> Option<Refusal> {
        let executor = self.executor.as_ref()?;
        pr_hold::admission(executor.delivery_admitted())
    }

    /// Keeps the receipt where it is with `hold` as the reason it waits, or clears the hold.
    fn set_hold(&self, receipt: &HandoffReceipt, hold: Option<Refusal>) -> Result<(), Refusal> {
        let binding = &receipt.binding;
        self.store
            .set_handoff_hold(&binding.task_id, &binding.run_id, binding.attempt, hold)
            .map(|_| ())
            .map_err(|_| "internal")
    }

    /// The branch the pull request merges into: the project's configured base, else the remote's
    /// default. Either must be a branch name the pull request can name.
    fn base_branch(&self, project_id: &str) -> Result<String, Refusal> {
        Ok(self.base_target(project_id, false)?.1)
    }

    /// The configured base as it is read now, with the branch the pull request merges into. The commit point
    /// compares the configured base again, so a base set, changed or cleared since this read waits for a new
    /// grant. `pass` reuses the endpoint each project resolved earlier in the same landing pass.
    pub(super) fn base_target(
        &self,
        project_id: &str,
        pass: bool,
    ) -> Result<(Option<String>, String), Refusal> {
        let configured = self
            .store
            .project_defaults(project_id)
            .map_err(|_| "internal")?
            .and_then(|row| row.base_branch);
        let branch = match &configured {
            Some(branch) => branch.clone(),
            None => self.default_branch(project_id, pass)?,
        };
        if !is_safe_branch_name(&branch) {
            return Err("unsafe_base");
        }
        Ok((configured, branch))
    }

    /// The remote's default branch, read at most once per project and endpoint per `DEFAULT_BRANCH_TTL`.
    /// The endpoint is part of the key, so a repointed origin is read again.
    fn default_branch(&self, project_id: &str, pass: bool) -> Result<String, Refusal> {
        let repository = Repository::new(Path::new(project_id)).map_err(|_| "no_repository")?;
        let endpoint = self.endpoint(project_id, &repository, pass)?;
        let key = (project_id.to_owned(), endpoint.clone());
        let cached = self
            .pr_create
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .default_branches
            .get(&key)
            .filter(|(read_at, _)| read_at.elapsed() < DEFAULT_BRANCH_TTL)
            .map(|(_, branch)| branch.clone());
        if let Some(branch) = cached {
            return Ok(branch);
        }
        let branch = branch_push::default_branch(&repository, &endpoint)
            .map_err(|_| "remote_unreachable")?
            .ok_or("no_default_branch")?;
        self.pr_create
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .default_branches
            .insert(key, (Instant::now(), branch.clone()));
        Ok(branch)
    }

    /// The origin endpoint of a project. A landing pass reads it once per project and keeps it for the pass
    /// (`pass`). The commit point reads it fresh, so a repointed origin is still refused there.
    fn endpoint(
        &self,
        project_id: &str,
        repository: &Repository,
        pass: bool,
    ) -> Result<String, Refusal> {
        if pass {
            let known = self
                .pr_create
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .endpoints
                .get(project_id)
                .cloned();
            if let Some(endpoint) = known {
                return Ok(endpoint);
            }
        }
        let endpoint = branch_push::single_endpoint(repository, "origin")
            .map_err(|_| "remote_unreachable")?
            .ok_or("remote_push_url")?;
        if pass {
            self.pr_create
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .endpoints
                .insert(project_id.to_owned(), endpoint.clone());
        }
        Ok(endpoint)
    }

    /// Holds a delivery while a required audit sink is not armed. Reads only: a held delivery reaches no remote and
    /// changes no receipt. The writable probe is `require_audit_sink_commit`.
    pub(super) fn require_audit_sink(&self) -> Result<(), Refusal> {
        let result = siem_export::delivery_sink_ready(&self.store, &self.config.data_dir)
            .map_err(|_| "audit_sink_unavailable");
        self.note_sink(result, false);
        result
    }

    /// Holds a publication while a required audit sink is not armed and writable: a receipt issue, a branch push,
    /// or a pull request write. The writable probe runs here, and only here.
    pub(super) fn require_audit_sink_commit(&self) -> Result<(), Refusal> {
        let result = siem_export::delivery_sink_commit_ready(&self.store, &self.config.data_dir)
            .map_err(|_| "audit_sink_unavailable");
        self.note_sink(result, true);
        result
    }

    /// Opens the pull request a granted approval names, once. See the module documentation.
    pub(super) fn create_pull_request(
        &self,
        task_id: &str,
        approval_id: &str,
    ) -> Result<(), Refusal> {
        let task = self.store.get(task_id).map_err(|_| "internal")?;
        if !self.may_open_pull_request(&task)? {
            return Err("not_eligible");
        }
        let attempt = newest_attempt(&task).ok_or("no_attempt")?;
        let check = candidate_check(&self.store, task_id, &attempt.id)?.ok_or("approval_moved")?;
        // A settled or in-flight handoff is decided from the store alone, before any remote read.
        if let Some(stored) = self
            .store
            .handoff_receipt(task_id, &check.run_id, attempt.attempt_number)
            .map_err(|_| "internal")?
        {
            match stored.state {
                HandoffState::PrOpened | HandoffState::Failed => return Ok(()),
                HandoffState::PrPending => return Err("in_flight"),
                // A returned receipt reconciles against the destination its approval named, not the current
                // settings: a pull request the host shows there is recorded before those settings are read.
                HandoffState::Adopted if stored.version > 2 => {
                    self.require_audit_sink()?;
                    if self.reconcile_returned(&task, &stored, approval_id)? {
                        return Ok(());
                    }
                }
                HandoffState::Pending | HandoffState::Adopted => {}
            }
        }
        self.require_audit_sink()?;
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
        if let Some(refusal) = pr_hold::attended(&workspace) {
            return Err(refusal);
        }
        if !head_branch_ok(&workspace.branch) {
            return Err("unsafe_branch");
        }
        let target = self.base_branch(&task.contract.project_id)?;
        let remote = self
            .repo_for_project(&task.contract.project_id)
            .map_err(|_| "no_remote")?;
        if is_own_upstream(&remote) {
            return Err("own_upstream");
        }
        let expected = bind_repository(
            authorization::pull_request_create(
                task_id,
                &check.run_id,
                &attempt.id,
                &check.base,
                &target,
                &workspace.branch,
                &check.commit,
            ),
            &remote.to_string(),
        );
        self.store
            .check_approval(approval_id, &pull_request_approval(&expected)?)
            .map_err(|error| grant_refusal(&error))?;
        // The verifier gate is read again: a run that failed since the grant holds the pull request.
        if let Err(reason) = verification_record(&self.store, &task, &check.commit) {
            if let Some(stored) = self
                .store
                .handoff_receipt(task_id, &check.run_id, attempt.attempt_number)
                .map_err(|_| "internal")?
                .filter(|r| matches!(r.state, HandoffState::Pending | HandoffState::Adopted))
            {
                self.set_hold(&stored, Some(reason))?;
            }
            return Err(reason);
        }
        let repository =
            Repository::new(Path::new(&task.contract.project_id)).map_err(|_| "no_repository")?;
        let binding = HandoffBinding {
            task_id: task_id.to_owned(),
            run_id: check.run_id.clone(),
            attempt: attempt.attempt_number,
            base_sha: check.base.clone(),
            candidate_sha: check.commit.clone(),
            branch: workspace.branch.clone(),
        };
        let receipt = match self
            .store
            .claim_handoff_receipt(&binding)
            .map_err(|_| "claim_refused")?
        {
            HandoffClaim::Claimed(receipt) | HandoffClaim::Existing(receipt) => receipt,
        };
        match receipt.state {
            HandoffState::PrOpened | HandoffState::Failed => Ok(()),
            HandoffState::PrPending => Err("in_flight"),
            HandoffState::Pending | HandoffState::Adopted => {
                let candidate = Candidate {
                    run_id: check.run_id,
                    attempt_number: attempt.attempt_number,
                    attempt_id: attempt.id.clone(),
                    base: check.base,
                    target,
                    branch: workspace.branch,
                    commit: check.commit,
                    path: workspace.path,
                    approval_id: approval_id.to_owned(),
                };
                self.open_claimed(&task, &receipt, &candidate, &remote, &repository)
            }
        }
    }

    /// Settles a returned receipt against the destination its approval named (see `api_pr_settle`), before
    /// the current settings are read. `Ok(true)`: the pull request the host shows there is recorded.
    /// `Ok(false)`: none is visible and the current settings still name that destination, so the normal path
    /// may create it. Any other outcome is a refusal, and the receipt is failed where that outcome is final.
    fn reconcile_returned(
        &self,
        task: &TaskRecord,
        receipt: &HandoffReceipt,
        approval_id: &str,
    ) -> Result<bool, Refusal> {
        let binding = &receipt.binding;
        let fail = |reason: Refusal| -> Refusal {
            let _ = self.store.advance_handoff_receipt(
                &binding.task_id,
                &binding.run_id,
                binding.attempt,
                HandoffState::Failed,
                Some(reason),
            );
            reason
        };
        let action = match self.issued_action(receipt, task).map_err(|()| "internal")? {
            Issued::Found(action) => action,
            Issued::Missing => return Err(fail("approval_missing")),
            Issued::Ambiguous => return Err(fail("approval_ambiguous")),
        };
        let Some((remote, target)) = issued_target(&action) else {
            return Err(fail("approval_unreadable"));
        };
        let approval = pull_request_approval(&action).map_err(&fail)?;
        self.store
            .check_approval(approval_id, &approval)
            .map_err(|_| fail("approval_moved"))?;
        match self.github.find_by_branch(&remote, &binding.branch) {
            Ok(None) => {}
            Ok(Some(number)) => {
                let view = self
                    .github
                    .view(&remote, number)
                    .map_err(|_| "lookup_failed")?;
                let facts = match opened_facts(&view, &remote, binding, &target) {
                    Ok(facts) => facts,
                    // A refusal of the pull request the host shows waits while a required audit sink cannot take it.
                    Err(reason) => {
                        self.require_audit_sink_commit()?;
                        return Err(fail(reason));
                    }
                };
                self.require_audit_sink_commit()?;
                let granted = Some((approval_id, &approval));
                if !self
                    .store
                    .issue_handoff_pr(
                        &binding.task_id,
                        &binding.run_id,
                        binding.attempt,
                        granted,
                        None,
                    )
                    .map_err(|_| fail("internal"))?
                {
                    return Err(fail("withdrawn"));
                }
                self.store
                    .settle_handoff_pr_opened(
                        &binding.task_id,
                        &binding.run_id,
                        binding.attempt,
                        &facts,
                    )
                    .map_err(|_| "record_failed")?;
                return Ok(true);
            }
            Err(_) => return Err("lookup_failed"),
        }
        // Nothing is visible at the approved destination. The approval covers a create there only while the
        // current settings still name it.
        let current_target = self.base_branch(&task.contract.project_id)?;
        let current_remote = self
            .repo_for_project(&task.contract.project_id)
            .map_err(|_| "no_remote")?;
        if current_remote != remote || current_target != target {
            return Err(fail("approval_moved"));
        }
        Ok(false)
    }

    /// The steps after the claim. A refusal the store can settle ends the receipt `failed`; a read or
    /// write that may succeed later leaves it where it is; after the commit point an outcome the daemon
    /// cannot establish leaves it `pr_pending` for reconciliation.
    fn open_claimed(
        &self,
        task: &TaskRecord,
        receipt: &HandoffReceipt,
        candidate: &Candidate,
        remote: &RepoRef,
        repository: &Repository,
    ) -> Result<(), Refusal> {
        let task_id = task.contract.id.as_str();
        let run = candidate.run_id.as_str();
        let attempt = candidate.attempt_number;
        let fail = |reason: Refusal| -> Refusal {
            if !RETRYABLE.contains(&reason) {
                let _ = self.store.advance_handoff_receipt(
                    task_id,
                    run,
                    attempt,
                    HandoffState::Failed,
                    Some(reason),
                );
            }
            reason
        };

        if self.slot_returned(task_id).map_err(|_| "internal")? {
            return Err(fail("slot_returned"));
        }
        // Check worktree ownership before reading the slot so a reassigned checkout records
        // `worktree_reassigned` instead of permanently failing as `dirty_worktree` or `sha_mismatch`.
        let newest = {
            let _slot = crate::executor::lock(&self.slot_gate);
            self.store
                .newest_workspace_for_path(&candidate.path)
                .map_err(|_| "internal")?
        };
        if let Some(reason) = pr_hold::lease(newest.as_ref(), task_id) {
            self.set_hold(receipt, Some(reason))?;
            return Err(reason);
        }
        let slot = Path::new(&candidate.path);
        match Repository::new(slot).and_then(|tree| tree.guarded_uncommitted_paths(slot)) {
            Ok(paths) if paths.is_empty() => {}
            Ok(_) => return Err(fail("dirty_worktree")),
            Err(_) => return Err(fail("worktree_unreadable")),
        }
        let head = branch_push::head_commit(slot).map_err(|_| fail("worktree_unreadable"))?;
        if head != candidate.commit {
            return Err(fail("sha_mismatch"));
        }
        let identity = stamped_identity(
            &self.store,
            task_id,
            slot,
            &candidate.commit,
            &candidate.base,
        )
        .map_err(&fail)?;
        let endpoint = match branch_push::single_endpoint(repository, "origin") {
            Ok(Some(url)) => url,
            Ok(None) => return Err(fail("remote_push_url")),
            Err(_) => return Err("remote_unreachable"),
        };
        // The forge says which repository the endpoint is. Anything it cannot name, such as a non-GitHub
        // URL, or a different repository, is refused: the push goes only to the approved repository.
        if self.github.endpoint_repo(&endpoint).as_ref() != Some(remote) {
            return Err(fail("remote_mismatch"));
        }
        match branch_push::remote_head(repository, &endpoint, &candidate.target) {
            Ok(Some(head)) if head == candidate.base => {}
            Ok(_) => return Err(fail("base_moved")),
            Err(_) => return Err("remote_unreachable"),
        }
        // A worktree another task now holds, or a host that does not admit this delivery, holds
        // the receipt: nothing is pushed, and the receipt names why. The hold clears on a pass.
        let newest = {
            let _slot = crate::executor::lock(&self.slot_gate);
            self.store
                .newest_workspace_for_path(&candidate.path)
                .map_err(|_| "internal")?
        };
        let hold = pr_hold::lease(newest.as_ref(), task_id).or_else(|| self.admission_hold());
        if let Some(reason) = hold {
            self.set_hold(receipt, Some(reason))?;
            return Err(reason);
        }
        if receipt.hold_reason.is_some() {
            self.set_hold(receipt, None)?;
        }
        if receipt.state == HandoffState::Pending {
            self.store
                .advance_handoff_receipt(task_id, run, attempt, HandoffState::Adopted, None)
                .map_err(|_| "internal")?;
        }

        let jira = jira_key(task).map_err(&fail)?;

        // A pull request for this candidate is adopted, whatever its head branch, so a second one is never opened
        // (DPES-1108). The commit search can lag behind a new pull request, so a fresh receipt also looks at the
        // candidate branch. A pull request is this candidate's when its page is the approved repository's, its head is
        // the candidate commit and its base the candidate's target; only then is its state or draft flag read. A result
        // that no longer matches is retried when the commit search returned it, since it may have moved. On the branch
        // it is another pull request, and this candidate may not open a second one (`pr_exists`).
        let by_commit = self
            .github
            .find_by_head_commit(remote, &candidate.commit, &candidate.target)
            .map_err(|_| "lookup_failed")?;
        // A returned receipt was looked up before the settings were read (see `reconcile_returned`), so only a fresh
        // receipt looks at the branch. A pull request that appears after that look is left to the next pass.
        let (found, from_commit) = match by_commit {
            Some(number) => (Some(number), true),
            None if receipt.version <= 2 => (
                self.github
                    .find_by_branch(remote, &candidate.branch)
                    .map_err(|_| "lookup_failed")?,
                false,
            ),
            None => (None, false),
        };
        let existing_for_commit = match found {
            None => None,
            Some(number) => {
                let view = self
                    .github
                    .view(remote, number)
                    .map_err(|_| "lookup_failed")?;
                // Identity comes first: a closed or merged pull request is an outcome only when it is this candidate's,
                // on the approved repository's page. A renamed repository answers from another page, which says nothing
                // about this candidate, so that result is retried.
                if !view
                    .url
                    .eq_ignore_ascii_case(&format!("https://github.com/{remote}/pull/{number}"))
                {
                    return Err(LOOKUP_MOVED);
                }
                if view.head_sha != candidate.commit || view.base_branch != candidate.target {
                    if from_commit {
                        return Err(LOOKUP_MOVED);
                    }
                    // Another pull request on the candidate branch: this candidate may not open a second one.
                    self.require_audit_sink_commit()?;
                    return Err(fail("pr_exists"));
                }
                match view.state {
                    PrState::Open => {}
                    PrState::Merged => {
                        self.require_audit_sink_commit()?;
                        return Err(fail("pr_merged"));
                    }
                    PrState::Closed => {
                        self.require_audit_sink_commit()?;
                        return Err(fail("pr_closed"));
                    }
                }
                // An open draft is a wait, not a refusal: the host may show it ready, or retargeted, on a later read.
                // Nothing is bound to the task while it waits, because a landing binding is permanent; the pull request
                // is bound once it is adopted.
                if view.draft {
                    return Err(DRAFT_WAIT);
                }
                if !head_branch_ok(&view.head_branch)
                    || !readback_matches(&view, remote, &view.head_branch, candidate)
                {
                    return Err("readback_mismatch");
                }
                Some((number, view))
            }
        };
        if existing_for_commit.is_none() {
            // The branch is read while the receipt can still be retried. A branch at another commit is a
            // refusal; a branch at this commit is a push the create-only lease will not repeat.
            match branch_push::remote_head(repository, &endpoint, &candidate.branch) {
                Ok(None) => {}
                Ok(Some(head)) if head == candidate.commit => {}
                Ok(Some(_)) => return Err(fail("branch_exists")),
                Err(_) => return Err("remote_unreachable"),
            }
        }

        // The task, the destination and the grant are read again here, after the remote reads. The
        // destination and the grant are rebuilt from current state, so a changed target never matches the
        // grant made for the old one. A changed destination or a superseded grant waits for a new grant:
        // the receipt stays adopted and nothing is pushed. Only a discarded task ends the receipt. The
        // store repeats the discard and grant checks inside the transaction that moves the receipt.
        if self.store.task_discarded(task_id).map_err(|_| "internal")? {
            return Err(fail("withdrawn"));
        }
        let current = self.store.get(task_id).map_err(|_| "internal")?;
        let eligible = self.may_open_pull_request(&current);
        // A discard that lands between the two reads is a withdrawal, not a wait.
        if matches!(eligible, Ok(false))
            && self.store.task_discarded(task_id).map_err(|_| "internal")?
        {
            return Err(fail("withdrawn"));
        }
        match eligible {
            Ok(true) => {}
            Ok(false) => return Err("not_eligible"),
            Err(reason) => return Err(reason),
        }
        let (configured, target) = self.base_target(&task.contract.project_id, false)?;
        if target != candidate.target {
            return Err("approval_moved");
        }
        let expected = bind_repository(
            authorization::pull_request_create(
                task_id,
                run,
                &candidate.attempt_id,
                &candidate.base,
                &target,
                &candidate.branch,
                &candidate.commit,
            ),
            &remote.to_string(),
        );
        let approval = pull_request_approval(&expected)?;
        self.store
            .check_approval(&candidate.approval_id, &approval)
            .map_err(|error| grant_refusal(&error))?;
        // The origin is read again before the commit. A repository that changed during the lookups is a
        // drift: the grant for the old one waits for a new grant, and nothing is pushed to the new one.
        match branch_push::single_endpoint(repository, "origin") {
            Ok(Some(url)) if url == endpoint => {}
            Ok(_) => return Err("approval_moved"),
            Err(_) => return Err("remote_unreachable"),
        }
        // Revalidate the verifier, worktree lease, host admission, and audit sink immediately
        // before issuing the receipt and pushing, so changes during remote preflight hold cleanly.
        if let Err(reason) = verification_record(&self.store, &current, &candidate.commit) {
            self.set_hold(receipt, Some(reason))?;
            return Err(reason);
        }
        let newest = {
            let _slot = crate::executor::lock(&self.slot_gate);
            self.store
                .newest_workspace_for_path(&candidate.path)
                .map_err(|_| "internal")?
        };
        if let Some(reason) = pr_hold::lease(newest.as_ref(), task_id).or_else(|| self.admission_hold()) {
            self.set_hold(receipt, Some(reason))?;
            return Err(reason);
        }
        self.require_audit_sink_commit()?;
        // Adoption publishes no body, so only a pull request this pass creates needs the requester and the
        // evidence. They are read after the verifier check above and before the receipt is issued, so a refusal
        // leaves nothing issued or pushed. A key that cannot name the requester never holds the adoption of a
        // pull request already open for the commit.
        let created = if existing_for_commit.is_some() {
            None
        } else {
            let requester_label = requester(
                &self.store,
                &self.config.data_dir,
                self.config.export_user_id.as_deref(),
                &candidate.approval_id,
            )
            .map_err(&fail)?;
            let evidence = evidence(
                &self.store,
                requester_label,
                identity.correlation_id,
                task,
                candidate,
                remote,
                jira,
            )
            .map_err(&fail)?;
            let body = build_evidence_body(&evidence).map_err(|_| fail("evidence_unavailable"))?;
            Some((body, pull_request_title(task, jira)))
        };

        // Known limitation: the receipt does not record the approval that authorized this push. After a
        // destination drift and a replacement grant, a lost create reply leaves two granted approvals for the
        // binding, and the reconcile fails the receipt as `approval_ambiguous`. That outcome is safe: no second
        // pull request is created, and the receipt is terminal and visible. Recording the authorizing approval
        // id on the receipt (a migration) is the fix if it ever occurs.
        let issued = self
            .store
            .issue_handoff_pr(
                task_id,
                run,
                attempt,
                Some((candidate.approval_id.as_str(), &approval)),
                Some((candidate.target.as_str(), configured.as_deref())),
            )
            .map_err(|_| "internal")?;
        if !issued {
            // Refused in the transaction: a discard or an archive committed since the check above ends the receipt,
            // and any other change to the grant waits for a new one.
            if self.store.task_discarded(task_id).map_err(|_| "internal")? {
                return Err(fail("withdrawn"));
            }
            if self.store.task_archived(task_id).map_err(|_| "internal")? {
                return Err(fail("slot_returned"));
            }
            return Err("approval_moved");
        }
        if let Some((number, view)) = existing_for_commit {
            let branch = view.head_branch.clone();
            // Persist the adopted PR number and actual head branch in the landing observer's state
            // BEFORE terminal receipt settlement so a write failure or crash cannot permanently
            // lose a different-branch adoption.
            let watched = Watched {
                task_id: task_id.to_owned(),
                project_id: task.contract.project_id.clone(),
                branch: branch.clone(),
                number: Some(number),
            };
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
            self.store_one(&watched, remote, number, &view, now_ms)
                .map_err(|_| "record_failed")?;
            self.settle_read_back(task_id, candidate, remote, &view, &branch)?;
            return Ok(());
        }

        let Some((body, title)) = created else {
            return Err("internal");
        };

        match branch_push::push_new_branch(
            repository,
            &endpoint,
            &candidate.commit,
            &candidate.branch,
        ) {
            Ok(()) => {}
            Err(PushError::BranchExists) => return Err(fail("branch_exists")),
            Err(PushError::Unknown) => return Err("unknown"),
            Err(PushError::Git(_)) => return Err(fail("push_failed")),
        }
        // The base is read once more after the push. A branch that is pushed cannot be taken back, so a
        // base that moved leaves the receipt pending for reconciliation, and no pull request is opened.
        match branch_push::remote_head(repository, &endpoint, &candidate.target) {
            Ok(Some(head)) if head == candidate.base => {}
            Ok(_) => return Err("base_moved"),
            Err(_) => return Err("unknown"),
        }

        let request = NewPullRequest {
            base: &candidate.target,
            head: &candidate.branch,
            title: &title,
            body: &body,
        };
        match self.github.create_pull_request(remote, &request) {
            Ok(()) => {}
            Err(error) if error.may_have_reached_host() => return Err("unknown"),
            // Refused before the host saw it, and a later pass may succeed. The branch is pushed already, so
            // the receipt stays pending.
            Err(
                orchestrator_git::github::GitHubError::NotAvailable
                | orchestrator_git::github::GitHubError::NotSignedIn
                | orchestrator_git::github::GitHubError::RateLimited,
            ) => return Err("host_unavailable"),
            Err(_) => return Err(fail("create_failed")),
        }

        let number = match self.github.find_by_branch(remote, &candidate.branch) {
            Ok(Some(number)) => number,
            _ => return Err("unknown"),
        };
        let view = self.github.view(remote, number).map_err(|_| "unknown")?;
        self.settle_read_back(task_id, candidate, remote, &view, &candidate.branch)
    }

    /// Settles a pull request read back for `candidate`: open, for `branch` into the candidate's target at its
    /// pushed commit, in `remote`. Used for one this call created and for one already open for the commit.
    fn settle_read_back(
        &self,
        task_id: &str,
        candidate: &Candidate,
        remote: &RepoRef,
        view: &PullRequestView,
        branch: &str,
    ) -> Result<(), Refusal> {
        let run = candidate.run_id.as_str();
        let attempt = candidate.attempt_number;
        if !readback_matches(view, remote, branch, candidate) {
            return Err("readback_mismatch");
        }
        let facts = HandoffPullRequest {
            number: u32::try_from(view.number).map_err(|_| "readback_mismatch")?,
            url: view.url.clone(),
            repository: remote.to_string(),
            base_branch: candidate.target.clone(),
            pushed_sha: candidate.commit.clone(),
        };
        self.store
            .settle_handoff_pr_opened(task_id, run, attempt, &facts)
            .map(|_| ())
            .map_err(|_| "record_failed")
    }
}

/// Whether `view` is an open pull request in `remote` from `branch` into `candidate.target`
/// at `candidate.commit` with the canonical GitHub URL.
fn readback_matches(
    view: &PullRequestView,
    remote: &RepoRef,
    branch: &str,
    candidate: &Candidate,
) -> bool {
    let canonical = format!("https://github.com/{remote}/pull/{}", view.number);
    view.state == PrState::Open
        && !view.draft
        && view.head_branch == branch
        && view.base_branch == candidate.target
        && view.head_sha == candidate.commit
        && view.url.eq_ignore_ascii_case(&canonical)
}

fn pull_request_kind() -> ApprovalActionKind {
    ApprovalActionKind::Delivery(ActionKind::PullRequestCreate)
}

/// The approval record of a pull request action: its kind, the SHA-256 digest of its serialized form,
/// and the candidate and task it binds.
fn pull_request_approval(action: &Action) -> Result<ApprovalAction, Refusal> {
    let encoded = serde_json::to_vec(action).map_err(|_| "internal")?;
    let digest: [u8; 32] = Sha256::digest(&encoded).into();
    ApprovalAction::new(
        pull_request_kind(),
        ParameterDigest::from_sha256(digest),
        &action.candidate_commit,
        &action.task_id,
    )
    .map_err(|_| "internal")
}

/// Binds the repository identity the pull request is for into the approved action.
fn bind_repository(mut action: Action, repository: &str) -> Action {
    action
        .parameters
        .insert("repository".to_owned(), repository.to_owned());
    action
}

/// Whether a workspace branch can be a pull request head: a name the forge accepts within the length the
/// lookup allows.
pub(super) fn head_branch_ok(branch: &str) -> bool {
    branch.len() <= MAX_BRANCH_NAME_LEN && is_safe_branch_name(branch)
}

/// The candidate check of `attempt_id` that the user granted, read from the check's own parameters.
/// A check counts when it is approved, or superseded after a grant. Two different candidates for one
/// attempt are ambiguous, and nothing is requested for them.
fn candidate_check(
    store: &SqliteStore,
    task_id: &str,
    attempt_id: &str,
) -> Result<Option<CandidateCheck>, Refusal> {
    let records = store
        .approval_records_for_task(task_id)
        .map_err(|_| "internal")?;
    let mut checks = Vec::new();
    for record in records {
        let granted = match &record.state {
            ApprovalState::Approved { .. } => true,
            ApprovalState::Superseded { approved_by } => approved_by.is_some(),
            _ => false,
        };
        if record.action.kind() != ApprovalActionKind::CandidateCheck || !granted {
            continue;
        }
        let Some(action) = store
            .approval_parameters(&record.id)
            .map_err(|_| "internal")?
            .and_then(|value| serde_json::from_value::<Action>(value).ok())
        else {
            continue;
        };
        let (Some(run_id), Some(record_attempt), Some(base)) = (
            action.parameters.get("run_id"),
            action.parameters.get("attempt_id"),
            action.parameters.get("base_sha"),
        ) else {
            continue;
        };
        if record_attempt != attempt_id {
            continue;
        }
        checks.push(CandidateCheck {
            commit: action.candidate_commit.clone(),
            base: base.clone(),
            run_id: run_id.clone(),
        });
    }
    let Some(first) = checks.first() else {
        return Ok(None);
    };
    if checks
        .iter()
        .any(|check| check.commit != first.commit || check.run_id != first.run_id)
    {
        return Err("ambiguous_candidate");
    }
    Ok(checks.into_iter().next())
}

fn newest_attempt(task: &TaskRecord) -> Option<&Attempt> {
    task.attempts
        .iter()
        .max_by_key(|attempt| attempt.attempt_number)
}

fn workspace_of(
    store: &SqliteStore,
    task: &TaskRecord,
    attempt: &Attempt,
) -> Result<Option<Workspace>, Refusal> {
    let id = format!(
        "{}-cloud-workspace-{}",
        task.contract.id, attempt.attempt_number
    );
    Ok(store
        .workspaces_for_task(&task.contract.id)
        .map_err(|_| "internal")?
        .into_iter()
        .find(|workspace| workspace.id == id))
}

/// The task's Jira key, checked: the pull request names it, so a reference that is not a key is refused.
fn jira_key(task: &TaskRecord) -> Result<&str, Refusal> {
    let reference = task
        .contract
        .work_item
        .as_ref()
        .filter(|item| item.source.kind == SourceKind::Jira)
        .and_then(|item| item.source.reference.as_deref())
        .ok_or("no_jira_key")?;
    JiraKey::parse(reference).map_err(|_| "no_jira_key")?;
    Ok(reference)
}

/// The pull request title in the organisation's form, `type(scope): KEY - Description`. The description
/// is the task's title as plain text, or a fixed phrase when that text is empty or looks sensitive, and
/// the whole title stays within the length bound.
fn pull_request_title(task: &TaskRecord, jira: &str) -> String {
    let prefix = format!("feat(cloud): {jira} - ");
    let original = task.contract.display_title();
    // Controls become spaces for display, so no two words join. The text is screened as written, with the
    // controls removed (a token split by a control rejoins), and with them as spaces, all before anything is
    // clipped, so no form of a credential reaches the title.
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
        return format!("{prefix}cloud candidate");
    }
    let room = MAX_TITLE_CHARS.saturating_sub(prefix.chars().count());
    let description: String = spaced.chars().take(room).collect();
    format!("{prefix}{}", description.trim_end())
}

/// The refusal for a grant the store will not confirm. A storage failure may pass on a later pass; a grant
/// that is missing or no longer matches is waiting for a new one.
fn grant_refusal(error: &orchestrator_core::approval::ApprovalError) -> Refusal {
    match error {
        orchestrator_core::approval::ApprovalError::Persistence(_) => "internal",
        _ => "approval_moved",
    }
}

/// The evidence the pull request body is built from: only structured fields, never returned prose.
/// The change type is `Feat` for every cloud candidate; the author corrects it in the body if needed.
fn evidence(
    store: &SqliteStore,
    requester: String,
    correlation_id: String,
    task: &TaskRecord,
    candidate: &Candidate,
    repo: &RepoRef,
    jira: &str,
) -> Result<Evidence, Refusal> {
    Ok(Evidence {
        jira: JiraKey::parse(jira).map_err(|_| "no_jira_key")?,
        task_id: task.contract.id.clone(),
        approval_id: candidate.approval_id.clone(),
        requester,
        correlation_id,
        run: RunId::parse(&candidate.run_id).map_err(|_| "bad_run_id")?,
        attempt: NonZeroU32::new(candidate.attempt_number).ok_or("bad_attempt")?,
        base: CommitSha::parse(&candidate.base).map_err(|_| "bad_base")?,
        candidate: CommitSha::parse(&candidate.commit).map_err(|_| "bad_candidate")?,
        repo: RepoSlug::parse(repo.owner(), repo.name()).map_err(|_| "bad_repository")?,
        change_type: ChangeType::Feat,
        import_status: ImportStatus::Verified,
        tests: TestProvenance::SelfReportedByCloudRun,
        verification: Some(verification_record(store, task, &candidate.commit)?),
        ci_run_ids: Vec::new(),
    })
}

/// The requester the approval names, as the pull request body shows it. Only the home's own user, the
/// `local_approval_policy` actor, takes the identity the running audit export carries. The daemon reads that
/// identity once at start, so the body names the id the exporter emits even after the config file changes.
/// Any other user, an agent, or a home with no running export takes the local pseudonym for its own account.
/// The account name stays inside `audit_identity`.
pub(super) fn requester(
    store: &SqliteStore,
    private_dir: &Path,
    export_user_id: Option<&str>,
    approval_id: &str,
) -> Result<String, Refusal> {
    let by = store
        .approval_events(approval_id)
        .map_err(|_| "internal")?
        .into_iter()
        .find_map(|event| match event {
            ApprovalEvent::Requested { by } => Some(by),
            _ => None,
        })
        .ok_or("internal")?;
    // Only the home's own user carries the export identity. Anyone else keeps their own pseudonym.
    let (home_user, _) = crate::api::local_approval_policy().map_err(|_| "internal")?;
    if by == home_user {
        return orchestrator_store::audit_identity::home_requester(private_dir, export_user_id)
            .map_err(|_| "internal");
    }
    let identity = resolve_local_identity(private_dir, by.id()).map_err(|_| "internal")?;
    Ok(identity.user_id)
}

/// The requester and audit id the candidate's commits carry (DPES-741). Every commit the candidate adds must have a
/// record for `task_id`, so a commit a worker wrote with trailers of its own never names a requester. The newest
/// record is the candidate's.
fn stamped_identity(
    store: &SqliteStore,
    task_id: &str,
    slot: &Path,
    commit: &str,
    base: &str,
) -> Result<StampedCommit, Refusal> {
    let commits = delivered_commits(slot, commit, base).map_err(|error| match error {
        TrailerError::TruncatedHistory => "truncated_history",
        _ => "worktree_unreadable",
    })?;
    let newest = commits.last().ok_or("no_task_commits")?;
    let recorded = store.stamped_commits(task_id).map_err(|_| "internal")?;
    if commits.iter().any(|commit| !recorded.contains_key(commit)) {
        return Err("unstamped_candidate");
    }
    Ok(recorded[newest].clone())
}

/// The verifier's record of the candidate commit, from the newest run that checked it. The run must
/// have passed, and the delivery rule must admit it: a run with commands always does, and a run with
/// none does only as a docs-only run the task cites. Its command outcomes sit under the envelope's
/// `details`.
fn verification_record(
    store: &SqliteStore,
    task: &TaskRecord,
    commit: &str,
) -> Result<VerificationRecord, Refusal> {
    let task_id = task.contract.id.as_str();
    let runs = store
        .verification_results_for_task(task_id)
        .map_err(|_| "internal")?;
    let (run, envelope) = runs
        .into_iter()
        .rev()
        .find(|(run, _)| run.commit == commit)
        .ok_or("no_verification")?;
    if run.status != "passed" {
        return Err("verification_failed");
    }
    let details = envelope.get("details").ok_or("bad_verification")?;
    let commands = details
        .get("commands")
        .and_then(Value::as_array)
        .ok_or("bad_verification")?;
    if !run_admits_delivery(task_id, task.assignment.as_ref(), details) {
        return Err("not_admitted");
    }
    let outcomes = commands
        .iter()
        .map(verification_outcome)
        .collect::<Result<Vec<_>, _>>()?;
    let no_checks_reason = if outcomes.is_empty() {
        Some(no_checks_reason(details).ok_or("bad_verification")?)
    } else {
        None
    };
    Ok(VerificationRecord {
        commit: CommitSha::parse(commit).map_err(|_| "bad_candidate")?,
        overall: VerificationStatus::Passed,
        outcomes,
        no_checks_reason,
    })
}

/// Why a passing run ran no commands, as the verifier recorded it. Any other reason is not an
/// exemption, so it maps to nothing and the run is refused.
fn no_checks_reason(details: &Value) -> Option<NoChecksReason> {
    match details
        .pointer("/selection/reason")
        .and_then(Value::as_str)?
    {
        TESTS_NOT_REQUIRED => Some(NoChecksReason::TestsNotRequired),
        NO_GATE_REASON => Some(NoChecksReason::NoVerificationGateConfigured),
        _ => None,
    }
}

fn verification_outcome(command: &Value) -> Result<VerificationOutcome, Refusal> {
    let status = match command
        .get("status")
        .and_then(Value::as_str)
        .ok_or("bad_verification")?
    {
        "Passed" => CommandStatus::Passed,
        "Failed" => CommandStatus::Failed,
        "TimedOut" => CommandStatus::TimedOut,
        "Untrusted" => CommandStatus::Untrusted,
        "InvalidTimeout" => CommandStatus::InvalidTimeout,
        "Skipped" => CommandStatus::Skipped,
        "SpawnFailed" => CommandStatus::SpawnFailed,
        _ => return Err("bad_verification"),
    };
    Ok(VerificationOutcome {
        program: command
            .get("program")
            .and_then(Value::as_str)
            .and_then(program_word)
            .ok_or("bad_verification")?,
        status,
        exit_status: command
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|code| i32::try_from(code).ok()),
        duration_ms: command
            .get("duration_ms")
            .and_then(Value::as_u64)
            .ok_or("bad_verification")?,
    })
}
