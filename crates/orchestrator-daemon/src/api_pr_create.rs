//! Pull request creation for an imported cloud candidate (DPES-880 S3).
//!
//! Once a cloud candidate's checks have passed, the daemon requests a `delivery.pull_request_create`
//! approval bound to the candidate commit, the way the candidate check is requested. The user grants
//! it through the user-only `approvals.resolve`; no other route approves it. The landing thread then
//! creates the pull request:
//!
//! 1. The grant is checked against the candidate, task, run, attempt, base and branch as they are now.
//!    A moved commit or any other drift refuses it. The task must be a succeeded cloud task whose
//!    envelope grants the pull request delivery, and the project must be in a pull request mode.
//! 2. The handoff receipt is claimed for that binding. A receipt already `pr_opened` is a no-op, and a
//!    `pr_pending` one belongs to an earlier attempt, which reconciliation settles.
//! 3. The candidate worktree must be clean and at the approved commit, and the remote base branch must
//!    still be the pinned base. A moved base is refused, not rebased.
//! 4. The branch is pushed create-only, the pull request is opened under the user's `gh` login, and the
//!    pull request is read back. Its facts go onto the receipt in one update.
//!
//! A refusal after the claim ends the receipt `failed` with a reason code. An outcome the daemon cannot
//! establish, such as a create that may have reached the host, leaves the receipt `pr_pending`.
//! Nothing here merges, deploys or approves.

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
use orchestrator_core::task::TaskState;
use orchestrator_core::work_item::SourceKind;
use orchestrator_git::branch_push::{self, PushError};
use orchestrator_git::github::{GitHubError, NewPullRequest, RepoRef, MAX_TITLE_CHARS};
use orchestrator_git::pr_evidence::{
    build_evidence_body, ChangeType, CommitSha, Evidence, ImportStatus, JiraKey, NoChecksReason,
    RepoSlug, RunId, TestProvenance, VerificationOutcome, VerificationRecord,
};
use orchestrator_git::verification::{CommandStatus, VerificationStatus};
use orchestrator_git::Repository;
use orchestrator_store::{
    HandoffBinding, HandoffClaim, HandoffPullRequest, HandoffReceipt, HandoffState, SqliteStore,
    Store, StoreError, TaskRecord,
};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::projects_defaults::envelope_for;
use super::DaemonApi;

const LOG: &str = "pr_create";
const PAGE: usize = 100;
/// Why a request stopped without a receipt change, and so is not logged as a refusal.
const QUIET: [&str; 3] = ["approval_moved", "in_flight", "not_eligible"];

/// A stable refusal code. Every value is one of the reason codes a receipt can carry, or a code that
/// names a condition the daemon retries.
type Refusal = &'static str;

/// The candidate a grant is for, as the stored state says it is now.
struct Candidate {
    run_id: String,
    attempt_number: u32,
    base: String,
    target: String,
    branch: String,
    commit: String,
    path: String,
}

impl DaemonApi {
    /// One pass of the pull request worker on the landing thread: requests the approval for each
    /// succeeded cloud candidate that lacks one, then runs each granted request. Never inside the
    /// idempotency gate: a push and a host call can take a while.
    pub(super) fn pr_create_pending(&self) {
        let Some(_serving) = crate::executor::serving(&self.stop_gate) else {
            return;
        };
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

    /// Requests the pull request approval of the task's granted candidate, unless one for that
    /// candidate exists already.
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
        let Some(candidate) = granted_candidate(&self.store, task_id)? else {
            return Ok(());
        };
        let records = self
            .store
            .approval_records_for_task(task_id)
            .map_err(|_| "internal")?;
        let requested = records.iter().any(|record| {
            record.action.kind() == pull_request_kind()
                && record.action.candidate_commit().as_str() == candidate
        });
        if requested {
            return Ok(());
        }
        let run_id = self
            .store
            .cloud_run_id(task_id)
            .map_err(|_| "internal")?
            .ok_or("no_run")?;
        let attempt = newest_attempt(&task).ok_or("no_attempt")?;
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
        let base = pinned_base(&task)?;
        let target = self.base_branch(&task.contract.project_id)?;
        let action = authorization::pull_request_create(
            task_id,
            &run_id,
            &attempt.id,
            &base,
            &target,
            &workspace.branch,
            &candidate,
        );
        let approval = pull_request_approval(&action)?;
        let id = crate::idempotency::stable_id(
            "pr-approval",
            &format!("{task_id}/{}/{candidate}", attempt.id),
        );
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

    /// Whether a pull request may be opened for `task`: a succeeded cloud task in a pull request mode,
    /// whose envelope grants both the pull request delivery and the cloud execution.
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
        let run_id = self
            .store
            .cloud_run_id(task_id)
            .map_err(|_| "internal")?
            .ok_or("no_run")?;
        let attempt = newest_attempt(&task).ok_or("no_attempt")?;
        let workspace = workspace_of(&self.store, &task, attempt)?.ok_or("no_workspace")?;
        let base = pinned_base(&task)?;
        let target = self.base_branch(&task.contract.project_id)?;
        let recorded: Action = self
            .store
            .approval_parameters(approval_id)
            .map_err(|_| "internal")?
            .and_then(|value| serde_json::from_value(value).ok())
            .ok_or("bad_approval")?;
        let commit = recorded.candidate_commit;
        let expected = authorization::pull_request_create(
            task_id,
            &run_id,
            &attempt.id,
            &base,
            &target,
            &workspace.branch,
            &commit,
        );
        self.store
            .check_approval(approval_id, &pull_request_approval(&expected)?)
            .map_err(|_| "approval_moved")?;

        let project = task.contract.project_id.clone();
        let remote = self.repo_for_project(&project).map_err(|_| "no_remote")?;
        let repository = Repository::new(Path::new(&project)).map_err(|_| "no_repository")?;
        let candidate = Candidate {
            run_id,
            attempt_number: attempt.attempt_number,
            base,
            target,
            branch: workspace.branch,
            commit,
            path: workspace.path,
        };
        let binding = HandoffBinding {
            task_id: task_id.to_owned(),
            run_id: candidate.run_id.clone(),
            attempt: candidate.attempt_number,
            base_sha: candidate.base.clone(),
            candidate_sha: candidate.commit.clone(),
            branch: candidate.branch.clone(),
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
                self.open_claimed(&task, &receipt, &candidate, &remote, &repository)
            }
        }
    }

    /// The steps after the claim. Every refusal here ends the receipt `failed`, except an outcome the
    /// daemon cannot establish, which leaves it `pr_pending` for reconciliation.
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
        let dirty = Repository::new(slot).and_then(|tree| tree.uncommitted_paths(slot));
        match dirty {
            Ok(paths) if paths.is_empty() => {}
            Ok(_) => return Err(fail("dirty_worktree")),
            Err(_) => return Err(fail("worktree_unreadable")),
        }
        let head = branch_push::head_commit(slot).map_err(|_| fail("worktree_unreadable"))?;
        if head != candidate.commit {
            return Err(fail("sha_mismatch"));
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

        let evidence = evidence(&self.store, task, candidate, remote).map_err(fail)?;
        let body = build_evidence_body(&evidence).map_err(|_| fail("evidence_unavailable"))?;
        let title = pull_request_title(task);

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
            Err(PushError::ReadBackMismatch) => return Err(fail("push_unverified")),
            Err(PushError::Git(_)) => return Err(fail("push_failed")),
        }
        match self.github.find_by_branch(remote, &candidate.branch) {
            Ok(None) => {}
            Ok(Some(_)) => return Err(fail("pr_exists")),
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
            Err(GitHubError::Failed(_)) | Err(_) => return Err(fail("create_failed")),
        }

        let number = match self.github.find_by_branch(remote, &candidate.branch) {
            Ok(Some(number)) => number,
            _ => return Err("unknown"),
        };
        let view = self.github.view(remote, number).map_err(|_| "unknown")?;
        if view.state != PrState::Open
            || view.head_branch != candidate.branch
            || view.base_branch != candidate.target
            || view.head_sha != candidate.commit
            || !view.same_repository
        {
            return Err(fail("readback_mismatch"));
        }
        let facts = HandoffPullRequest {
            number: u32::try_from(view.number).map_err(|_| fail("readback_mismatch"))?,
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

/// The commit the granted candidate check names, if the candidate has been granted.
fn granted_candidate(store: &SqliteStore, task_id: &str) -> Result<Option<String>, Refusal> {
    let records = store
        .approval_records_for_task(task_id)
        .map_err(|_| "internal")?;
    Ok(records
        .iter()
        .find(|record| {
            record.action.kind() == ApprovalActionKind::CandidateCheck
                && matches!(record.state, ApprovalState::Approved { .. })
        })
        .map(|record| record.action.candidate_commit().as_str().to_owned()))
}

fn newest_attempt(task: &TaskRecord) -> Option<&orchestrator_core::task::Attempt> {
    task.attempts
        .iter()
        .max_by_key(|attempt| attempt.attempt_number)
}

fn workspace_of(
    store: &SqliteStore,
    task: &TaskRecord,
    attempt: &orchestrator_core::task::Attempt,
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

/// The base commit the task is pinned to, which its candidate is imported on.
fn pinned_base(task: &TaskRecord) -> Result<String, Refusal> {
    task.assignment
        .as_ref()
        .and_then(|assignment| assignment.base_commit.clone())
        .ok_or("no_base")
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

/// The evidence the pull request body is built from: only structured fields, never returned prose.
/// The change type is `Feat` for every cloud candidate; the author corrects it in the body if needed.
fn evidence(
    store: &SqliteStore,
    task: &TaskRecord,
    candidate: &Candidate,
    repo: &RepoRef,
) -> Result<Evidence, Refusal> {
    let reference = task
        .contract
        .work_item
        .as_ref()
        .filter(|item| item.source.kind == SourceKind::Jira)
        .and_then(|item| item.source.reference.as_deref())
        .ok_or("no_jira_key")?;
    Ok(Evidence {
        jira: JiraKey::parse(reference).map_err(|_| "no_jira_key")?,
        run: RunId::parse(&candidate.run_id).map_err(|_| "bad_run_id")?,
        attempt: NonZeroU32::new(candidate.attempt_number).ok_or("bad_attempt")?,
        base: CommitSha::parse(&candidate.base).map_err(|_| "bad_base")?,
        candidate: CommitSha::parse(&candidate.commit).map_err(|_| "bad_candidate")?,
        repo: RepoSlug::parse(repo.owner(), repo.name()).map_err(|_| "bad_repository")?,
        change_type: ChangeType::Feat,
        import_status: ImportStatus::Verified,
        tests: TestProvenance::SelfReportedByCloudRun,
        verification: verification_record(store, &task.contract.id, &candidate.commit)?,
        ci_run_ids: Vec::new(),
    })
}

/// The verifier's record of the candidate commit, from the newest run that checked it.
fn verification_record(
    store: &SqliteStore,
    task_id: &str,
    commit: &str,
) -> Result<Option<VerificationRecord>, Refusal> {
    let runs = store
        .verification_results_for_task(task_id)
        .map_err(|_| "internal")?;
    let Some((run, details)) = runs.into_iter().rev().find(|(run, _)| run.commit == commit) else {
        return Ok(None);
    };
    let overall = match run.status.as_str() {
        "passed" => VerificationStatus::Passed,
        "failed" => VerificationStatus::Failed,
        "rejected" => VerificationStatus::Rejected,
        _ => return Err("bad_verification"),
    };
    let commands = details
        .get("commands")
        .and_then(Value::as_array)
        .ok_or("bad_verification")?;
    let outcomes = commands
        .iter()
        .map(verification_outcome)
        .collect::<Result<Vec<_>, _>>()?;
    let no_checks_reason = outcomes
        .is_empty()
        .then_some(NoChecksReason::NoVerificationGateConfigured);
    Ok(Some(VerificationRecord {
        commit: CommitSha::parse(commit).map_err(|_| "bad_candidate")?,
        overall,
        outcomes,
        no_checks_reason,
    }))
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
            .ok_or("bad_verification")?
            .to_owned(),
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
