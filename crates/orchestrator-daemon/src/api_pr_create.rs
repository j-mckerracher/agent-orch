//! Pull request creation for an imported cloud candidate (DPES-880 S3).
//!
//! Once a cloud candidate's checks have passed, the daemon requests a `delivery.pull_request_create`
//! approval bound to the candidate commit, the way the candidate check is requested. The user grants
//! it through the user-only `approvals.resolve`; no other route approves it. The landing thread then
//! creates the pull request:
//!
//! 1. The request is made only when its deterministic requirements hold: a Jira key, and a passing
//!    verifier record for the candidate commit. The task must be a succeeded cloud task that was not
//!    discarded, whose envelope grants the pull request delivery, in a pull request mode. The
//!    project's repository must not be MCAO's own upstream, which the project never publishes to.
//! 2. The grant is checked against the candidate, task, run, attempt, base, branch and repository as
//!    they are now. A moved commit or any other drift refuses it. A handoff receipt already `pr_pending`,
//!    `pr_opened` or `failed` is settled from the store alone, before any remote read.
//! 3. The handoff receipt is claimed for that binding. The candidate worktree must be clean and at the
//!    approved commit, the remote must push only to its fetch URL, and the remote base branch must
//!    still be the base the candidate was checked against. A moved base is refused, not rebased. The
//!    branch is read once more before the commit point.
//! 4. The approval and the authority are checked again, and an existing pull request on the branch is
//!    refused, before the commit point. The receipt then moves to `pr_pending`, and the branch is
//!    pushed create-only, the pull request is opened under the user's `gh` login, and the pull request
//!    is read back. Its facts go onto the receipt in one update.
//!
//! A refusal before the commit point ends the receipt `failed` with a reason code. An outcome the
//! daemon cannot establish, such as a push or create that may have reached the host, leaves the receipt
//! `pr_pending` for reconciliation. Nothing here merges, deploys or approves.

use std::num::NonZeroU32;
use std::path::Path;

use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApprovalState, ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::authorization::{self, Action, ActionKind, Authorization};
use orchestrator_core::contract::{DeliveryPolicy, ExecutionTarget};
use orchestrator_core::landing::PrState;
use orchestrator_core::project_mode::ProjectMode;
use orchestrator_core::records::Workspace;
use orchestrator_core::task::{Attempt, TaskState};
use orchestrator_core::verification_selection::TESTS_NOT_REQUIRED;
use orchestrator_core::work_item::SourceKind;
use orchestrator_git::branch_push::{self, PushError};
use orchestrator_git::github::{NewPullRequest, RepoRef, MAX_TITLE_CHARS};
use orchestrator_git::pr_evidence::{
    build_evidence_body, program_word, ChangeType, CommitSha, Evidence, ImportStatus, JiraKey,
    NoChecksReason, RepoSlug, RunId, TestProvenance, VerificationOutcome, VerificationRecord,
};
use orchestrator_git::verification::{CommandStatus, VerificationStatus};
use orchestrator_git::Repository;
use orchestrator_store::{
    HandoffBinding, HandoffClaim, HandoffPullRequest, HandoffReceipt, HandoffState, SqliteStore,
    Store, StoreError, TaskRecord,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::landing_api::is_own_upstream;
use super::pr_settle::opened_facts;
use super::projects_defaults::envelope_for;
use super::DaemonApi;

const LOG: &str = "pr_create";
const PAGE: usize = 100;
/// The verifier's wording for a passing run that selected no commands because the project has no gate.
const NO_GATE_REASON: &str = "no verification gate configured";
/// Why a request stopped without a receipt change, and so is not logged as a refusal.
const QUIET: [&str; 3] = ["approval_moved", "in_flight", "not_eligible"];

/// A stable refusal code. Every value is one of the reason codes a receipt can carry, or a code that
/// names a condition the daemon retries.
type Refusal = &'static str;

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
    base: String,
    target: String,
    branch: String,
    commit: String,
    path: String,
    approval_id: String,
    expected: Action,
}

impl DaemonApi {
    /// One pass of the pull request worker on the landing thread: first settles the receipts an
    /// earlier attempt left in flight (`api_pr_settle.rs`), then requests the approval for each
    /// succeeded cloud candidate that lacks one, then runs each granted request. Never inside the
    /// idempotency gate: a push and a host call can take a while.
    pub(super) fn pr_create_pending(&self) {
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
        self.settle_pull_request_receipts(crate::executor::unix_now_ms());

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
            if let Err(reason) = self.request_pull_request_approval(&task_id, &actor, &allowlist) {
                if !QUIET.contains(&reason) {
                    self.config.diagnostics.warn(
                        LOG,
                        "pr_approval_not_requested",
                        &[("task_id", &task_id), ("reason", reason)],
                    );
                }
            }
            self.run_granted_pull_requests(&task_id);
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

    /// Requests the pull request approval of the task's candidate for its newest attempt, unless the
    /// exact action is already recorded or the candidate's handoff has settled or is in flight. A
    /// requirement that fails here is refused before anything is asked of the user.
    fn request_pull_request_approval(
        &self,
        task_id: &str,
        actor: &Actor,
        allowlist: &ApproverAllowlist,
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
        if let Some(receipt) = settled {
            if matches!(
                receipt.state,
                HandoffState::PrPending | HandoffState::PrOpened | HandoffState::Failed
            ) {
                return Ok(());
            }
        }
        jira_reference(&task)?;
        verification_record(&self.store, task_id, &check.commit)?;
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
        let target = self.base_branch(&task.contract.project_id)?;
        let remote = self
            .repo_for_project(&task.contract.project_id)
            .map_err(|_| "no_remote")?;
        if is_own_upstream(&remote) {
            return Ok(());
        }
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
        if records.iter().any(|record| record.action == approval) {
            return Ok(());
        }
        let encoded = serde_json::to_string(&action).map_err(|_| "internal")?;
        let id = crate::idempotency::stable_id("pr-approval", &encoded);
        let parameters = serde_json::to_value(&action).map_err(|_| "internal")?;
        self.store
            .request_approval_with_parameters(&id, &approval, actor, allowlist, &parameters)
            .map(|_| ())
            .map_err(|_| "internal")
    }

    fn run_granted_pull_requests(&self, task_id: &str) {
        let Ok(records) = self.store.approval_records_for_task(task_id) else {
            return;
        };
        for record in records {
            if record.action.kind() != pull_request_kind()
                || !matches!(record.state, ApprovalState::Approved { .. })
            {
                continue;
            }
            if let Err(reason) = self.create_pull_request(task_id, &record.id) {
                if !QUIET.contains(&reason) {
                    self.config.diagnostics.warn(
                        LOG,
                        "pr_create_refused",
                        &[("task_id", task_id), ("reason", reason)],
                    );
                }
            }
        }
    }

    /// Whether a pull request may be opened for `task`: a succeeded, undiscarded cloud task in a pull
    /// request mode, whose envelope grants both the pull request delivery and the cloud execution.
    fn may_open_pull_request(&self, task: &TaskRecord) -> Result<bool, Refusal> {
        let contract = &task.contract;
        if task.state != TaskState::Succeeded
            || contract.execution_target != Some(ExecutionTarget::Cloud)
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

    /// The branch a project's pull requests merge into: its configured base, else the remote default.
    fn base_branch(&self, project_id: &str) -> Result<String, Refusal> {
        let configured = self
            .store
            .project_defaults(project_id)
            .map_err(|_| "internal")?
            .and_then(|row| row.base_branch);
        if let Some(branch) = configured {
            return Ok(branch);
        }
        let repository = Repository::new(Path::new(project_id)).map_err(|_| "no_repository")?;
        branch_push::default_branch(&repository, "origin")
            .map_err(|_| "remote_unreachable")?
            .ok_or("no_default_branch")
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
                HandoffState::Pending | HandoffState::Adopted => {}
            }
        }
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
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
            .map_err(|_| "approval_moved")?;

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
                    base: check.base,
                    target,
                    branch: workspace.branch,
                    commit: check.commit,
                    path: workspace.path,
                    approval_id: approval_id.to_owned(),
                    expected,
                };
                self.open_claimed(&task, &receipt, &candidate, &remote, &repository)
            }
        }
    }

    /// The steps after the claim. A refusal before the commit point ends the receipt `failed`; after it
    /// an outcome the daemon cannot establish leaves the receipt `pr_pending` for reconciliation.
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
            let _ = self.store.advance_handoff_receipt(
                task_id,
                run,
                attempt,
                HandoffState::Failed,
                Some(reason),
            );
            reason
        };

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
        match branch_push::push_url_is_fetch_url(repository, "origin") {
            Ok(true) => {}
            Ok(false) => return Err(fail("remote_push_url")),
            Err(_) => return Err("remote_unreachable"),
        }
        match branch_push::remote_head(repository, "origin", &candidate.target) {
            Ok(Some(head)) if head == candidate.base => {}
            Ok(_) => return Err(fail("base_moved")),
            Err(_) => return Err("remote_unreachable"),
        }
        if receipt.state == HandoffState::Pending {
            self.store
                .advance_handoff_receipt(task_id, run, attempt, HandoffState::Adopted, None)
                .map_err(|_| "internal")?;
        }

        let evidence = evidence(&self.store, task, candidate, remote).map_err(&fail)?;
        let body = build_evidence_body(&evidence).map_err(|_| fail("evidence_unavailable"))?;
        let title = pull_request_title(task);

        let current = self.store.get(task_id).map_err(|_| "internal")?;
        if !self.may_open_pull_request(&current)? {
            return Err("not_eligible");
        }
        self.store
            .check_approval(
                &candidate.approval_id,
                &pull_request_approval(&candidate.expected)?,
            )
            .map_err(|_| "approval_moved")?;
        match self.github.find_by_branch(remote, &candidate.branch) {
            Ok(None) => {}
            // A create whose reply was lost may already have opened the candidate's pull request. That one
            // is recorded here; any other pull request on the branch is refused.
            Ok(Some(number)) => {
                let view = self
                    .github
                    .view(remote, number)
                    .map_err(|_| "lookup_failed")?;
                let facts = opened_facts(&view, remote, &receipt.binding, &candidate.target)
                    .map_err(|_| fail("pr_exists"))?;
                if !self
                    .store
                    .issue_handoff_pr(task_id, run, attempt)
                    .map_err(|_| "internal")?
                {
                    return Err("in_flight");
                }
                self.store
                    .settle_handoff_pr_opened(task_id, run, attempt, &facts)
                    .map_err(|_| "record_failed")?;
                return Ok(());
            }
            Err(_) => return Err("lookup_failed"),
        }
        // The branch is read while the receipt can still retry. A branch at another commit is a
        // refusal, and a branch at this commit is a push the lease will not repeat.
        match branch_push::remote_head(repository, "origin", &candidate.branch) {
            Ok(None) => {}
            Ok(Some(head)) if head == candidate.commit => {}
            Ok(Some(_)) => return Err(fail("branch_exists")),
            Err(_) => return Err("remote_unreachable"),
        }

        if !self
            .store
            .issue_handoff_pr(task_id, run, attempt)
            .map_err(|_| "internal")?
        {
            return Err("in_flight");
        }
        match branch_push::push_new_branch(
            repository,
            "origin",
            &candidate.commit,
            &candidate.branch,
        ) {
            Ok(()) => {}
            Err(PushError::BranchExists) => return Err(fail("branch_exists")),
            Err(PushError::Unknown) => return Err("unknown"),
            Err(PushError::Git(_)) => return Err(fail("push_failed")),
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
            Err(_) => return Err(fail("create_failed")),
        }

        let number = match self.github.find_by_branch(remote, &candidate.branch) {
            Ok(Some(number)) => number,
            _ => return Err("unknown"),
        };
        let view = self.github.view(remote, number).map_err(|_| "unknown")?;
        // Settling a pull request this call created: the repository name must match the one bound.
        let canonical = format!("https://github.com/{remote}/pull/{}", view.number);
        if view.state != PrState::Open
            || view.head_branch != candidate.branch
            || view.base_branch != candidate.target
            || view.head_sha != candidate.commit
            || !view.url.eq_ignore_ascii_case(&canonical)
        {
            return Err("readback_mismatch");
        }
        let facts = HandoffPullRequest {
            number: u32::try_from(view.number).map_err(|_| "readback_mismatch")?,
            url: view.url,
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

fn pull_request_title(task: &TaskRecord) -> String {
    let title: String = task
        .contract
        .display_title()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_TITLE_CHARS)
        .collect();
    if title.is_empty() {
        task.contract.id.clone()
    } else {
        title
    }
}

/// The Jira key the pull request names. Without one there is no evidence to open the pull request
/// with, so it is refused before anything is requested.
fn jira_reference(task: &TaskRecord) -> Result<&str, Refusal> {
    task.contract
        .work_item
        .as_ref()
        .filter(|item| item.source.kind == SourceKind::Jira)
        .and_then(|item| item.source.reference.as_deref())
        .ok_or("no_jira_key")
}

/// The evidence the pull request body is built from: only structured fields, never returned prose.
/// The change type is `Feat` for every cloud candidate; the author corrects it in the body if needed.
fn evidence(
    store: &SqliteStore,
    task: &TaskRecord,
    candidate: &Candidate,
    repo: &RepoRef,
) -> Result<Evidence, Refusal> {
    Ok(Evidence {
        jira: JiraKey::parse(jira_reference(task)?).map_err(|_| "no_jira_key")?,
        run: RunId::parse(&candidate.run_id).map_err(|_| "bad_run_id")?,
        attempt: NonZeroU32::new(candidate.attempt_number).ok_or("bad_attempt")?,
        base: CommitSha::parse(&candidate.base).map_err(|_| "bad_base")?,
        candidate: CommitSha::parse(&candidate.commit).map_err(|_| "bad_candidate")?,
        repo: RepoSlug::parse(repo.owner(), repo.name()).map_err(|_| "bad_repository")?,
        change_type: ChangeType::Feat,
        import_status: ImportStatus::Verified,
        tests: TestProvenance::SelfReportedByCloudRun,
        verification: Some(verification_record(
            store,
            &task.contract.id,
            &candidate.commit,
        )?),
        ci_run_ids: Vec::new(),
    })
}

/// The verifier's record of the candidate commit, from the newest run that checked it. The run must
/// have passed. Its command outcomes sit under the envelope's `details`. A passing run with no
/// commands is accepted only with a reason the verifier recorded as an exemption.
fn verification_record(
    store: &SqliteStore,
    task_id: &str,
    commit: &str,
) -> Result<VerificationRecord, Refusal> {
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
