//! DPES-882 D3 and the candidate approval gate: the bounded reconciler of cloud runs. An executor tick
//! only decides whether a pass is due, and the pass runs on its own thread. A pass settles each
//! running cloud task it reads: a failed, timed-out or cancelled run fails its task, and a succeeded
//! run is imported. An import fetches and verifies the result, requests the candidate's check
//! approval, and records the candidate in `Verifying`. Nothing is reset or checked until that approval
//! is granted: only a granted candidate is reset into its workspace and checked. The cloud service is
//! reached only through `RunPort`, so tests run on a fake.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use orchestrator_cloud::import::{self, ReviewRef, ReviewStamp};
use orchestrator_cloud::limits::{
    CLOUD_CHECK_CONCURRENCY, CLOUD_IMPORT_CONCURRENCY, CLOUD_RECONCILE_INTERVAL_SECS,
    CLOUD_RECONCILE_PAGE_SIZE, CLOUD_RECONCILE_POLLS_PER_TICK,
};
use orchestrator_cloud::{submit, Client, Error as CloudError};
use orchestrator_core::approval::{
    Actor, ApprovalAction, ApprovalActionKind, ApprovalError, ApprovalState, ApprovalStateKind,
    ApproverAllowlist, ParameterDigest,
};
use orchestrator_core::authorization::{self, Destination};
use orchestrator_core::records::Workspace;
use orchestrator_core::scheduler::StartGate;
use orchestrator_core::task::{Attempt, AttemptState, TaskState};
use orchestrator_diagnostics::Diagnostics;
use orchestrator_engine::candidate_stamp::{review_chain_held, stamp_review_chain, StampError};
use orchestrator_git::commit_trailers::{CandidateTrailers, TrailerError, Writer};
use orchestrator_git::Error as GitError;
use orchestrator_ipc::RpcError;
use orchestrator_store::{SqliteStore, Store, TaskRecord};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{cloud_error, connect, with_scratch, UploadClaim};
use crate::executor::{Checkout, Inner};

/// The cloud service as the reconciler sees it: a run's status, and the import of its result.
/// The production port is the cloud client; tests use a fake.
pub(super) trait RunPort {
    fn status(&self, run_id: &str) -> Result<Value, CloudError>;
    fn import(
        &self,
        run_id: &str,
        repo: &Path,
        stamp: &dyn ReviewStamp,
        candidate_only: bool,
    ) -> Result<(ReviewRef, Option<orchestrator_store::DeliveryClaim>), ImportError>;
}

impl RunPort for Client {
    fn status(&self, run_id: &str) -> Result<Value, CloudError> {
        submit::status(self, run_id)
    }

    fn import(
        &self,
        run_id: &str,
        repo: &Path,
        stamp: &dyn ReviewStamp,
        candidate_only: bool,
    ) -> Result<(ReviewRef, Option<orchestrator_store::DeliveryClaim>), ImportError> {
        with_scratch(|scratch| {
            let fetched = import::fetch(self, run_id, scratch)?;
            let delivery = delivery_for_import(run_id, &fetched.result, candidate_only)?;
            // Verifying and stamping write objects and records, never a ref, so they run outside the review checkout lock.
            let prepared = import::prepare_review_ref(repo, &fetched, stamp)?;
            // Only the ref writes run under the review checkout lock: their revalidation and rollback go with them.
            let _guard = crate::executor::lock(&super::REVIEW_CHECKOUTS);
            let review = import::commit_review_ref(repo, &prepared, stamp)?;
            Ok((review, delivery))
        })
    }
}

/// Why an import did not record a candidate. `Retry` leaves the task Running for a later pass;
/// `Fail` fails the task with its reason.
#[derive(Debug)]
pub(super) enum ImportError {
    Retry,
    Fail(String),
}

impl From<CloudError> for ImportError {
    fn from(error: CloudError) -> Self {
        if transient(&error) {
            return Self::Retry;
        }
        match error {
            // A local failure already names its cause, so that message is the failure reason.
            CloudError::Local(message) => Self::Fail(message),
            other => Self::Fail(format!("{:?}", cloud_error(other))),
        }
    }
}

impl From<RpcError> for ImportError {
    fn from(error: RpcError) -> Self {
        Self::Fail(format!("{error:?}"))
    }
}

/// Import retries a run may take before its task fails. At the pass interval this is about an hour of a persistent
/// interruption, so a short outage never fails a succeeded run (DPES-882).
const CLOUD_IMPORT_RETRY_LIMIT: u32 = 240;

/// A local step's failure, as the reason its task fails with.
fn fail(error: impl std::fmt::Display) -> ImportError {
    ImportError::Fail(error.to_string())
}

/// A failure the same call may pass on: no answer, a refusal the service marks retryable, or no
/// token yet (no control call was sent).
fn transient(error: &CloudError) -> bool {
    matches!(
        error,
        CloudError::NoAnswer
            | CloudError::Credentials(_)
            | CloudError::Http {
                retryable: true,
                ..
            }
    )
}

/// What a status answer decides for a running cloud task.
enum Verdict {
    /// Still running, or a transient failure: the task stays Running and is asked again.
    Keep,
    /// The run succeeded: its result is imported next.
    Import(String),
    /// The run cannot yield a candidate: the task fails with this reason.
    Fail(String),
    /// The user cancelled the run: the task settles as Cancelled, not Failed (DPES-1296).
    Cancel(String),
}

#[derive(Deserialize)]
struct RunStatus<'a> {
    run_id: &'a str,
    state: &'a str,
}

fn judge<P: RunPort>(store: &SqliteStore, diag: &Diagnostics, port: &P, task_id: &str) -> Verdict {
    let run_id = match store.cloud_run_id(task_id) {
        Ok(Some(run_id)) => run_id,
        Ok(None) => return Verdict::Fail("the running cloud task has no run id".to_owned()),
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_run_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return Verdict::Keep;
        }
    };
    match port.status(&run_id) {
        Ok(status) => {
            let status = status.get("run").unwrap_or(&status);
            let Ok(run) = RunStatus::deserialize(status) else {
                return Verdict::Keep;
            };
            if run.run_id != run_id {
                return Verdict::Keep;
            }
            match run.state {
                "succeeded" => Verdict::Import(run_id),
                "cancelled" => match store.cloud_cancel_requested(task_id) {
                    Ok(true) => Verdict::Cancel(run_id),
                    Ok(false) => Verdict::Fail(run.failure_reason(&status["failure"])),
                    Err(error) => {
                        diag.error(
                            "cloud",
                            "cloud_run_unreadable",
                            &[("task_id", task_id), ("error", &error.to_string())],
                        );
                        Verdict::Keep
                    }
                },
                "failed" | "timed_out" => Verdict::Fail(run.failure_reason(&status["failure"])),
                _ => Verdict::Keep,
            }
        }
        Err(error) if transient(&error) => {
            diag.warn(
                "cloud",
                "cloud_poll_retry",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            Verdict::Keep
        }
        // A run the service does not know has ended. Any other refusal says nothing about the run, which may
        // still be executing, so the task stays Running until a later poll settles it (DPES-882).
        Err(CloudError::Http { status: 404, .. }) => {
            Verdict::Fail(format!("cloud run {run_id} status returned NotFound"))
        }
        Err(error) => {
            diag.warn(
                "cloud",
                "cloud_poll_refused",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            Verdict::Keep
        }
    }
}

impl RunStatus<'_> {
    fn failure_reason(&self, failure: &Value) -> String {
        let detail = match failure["code"].as_str() {
            Some(code) => format!("{code}: {}", failure["message"].as_str().unwrap_or_default()),
            None => "no failure detail".to_owned(),
        };
        format!("cloud run {} ended {}: {detail}", self.run_id, self.state)
    }
}

/// One pass over the running cloud tasks (DPES-882 D3). It reads at most
/// `CLOUD_RECONCILE_POLLS_PER_TICK` runs, starting after `cursor` and wrapping to the start of the
/// set. The cursor is left at the last task read, so passes reach every task. Returns the
/// succeeded runs to import as `(task id, run id)`; failed runs fail here.
pub(super) fn reconcile_cloud_runs<P: RunPort>(
    store: &SqliteStore,
    diag: &Diagnostics,
    open: impl FnOnce() -> Result<P, RpcError>,
    cursor: &mut i64,
) -> Vec<(String, String)> {
    match store.count_cloud_tasks(TaskState::Running, 1) {
        Ok(0) => return Vec::new(),
        Ok(_) => {}
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_reconcile_unreadable",
                &[("error", &error.to_string())],
            );
            return Vec::new();
        }
    }
    let port = match open() {
        Ok(port) => port,
        Err(error) => {
            diag.warn(
                "cloud",
                "cloud_reconcile_unavailable",
                &[("error", &format!("{error:?}"))],
            );
            return Vec::new();
        }
    };
    let start = *cursor;
    let mut after = start;
    let mut wrapped = false;
    let mut polls = 0;
    let mut ready = Vec::new();
    'read: loop {
        let page = match store.cloud_task_page(TaskState::Running, after, CLOUD_RECONCILE_PAGE_SIZE)
        {
            Ok(page) => page,
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_reconcile_unreadable",
                    &[("error", &error.to_string())],
                );
                break;
            }
        };
        if page.is_empty() {
            // The end of the set: wrap once to its start, unless this pass began there.
            if wrapped || start == 0 {
                break;
            }
            wrapped = true;
            after = 0;
            continue;
        }
        for (rowid, task_id) in page {
            // A wrapped pass stops where it began, so no task is read twice in one pass.
            if (wrapped && rowid > start) || polls == CLOUD_RECONCILE_POLLS_PER_TICK {
                break 'read;
            }
            polls += 1;
            after = rowid;
            *cursor = rowid;
            match judge(store, diag, &port, &task_id) {
                Verdict::Keep => {}
                Verdict::Import(run_id) => ready.push((task_id, run_id)),
                Verdict::Cancel(run_id) => cancel_task(store, diag, &task_id, &run_id),
                Verdict::Fail(reason) => fail_task(store, diag, &task_id, &reason),
            }
        }
    }
    ready
}

/// Settles a running cloud task whose user-requested cancel the cloud confirmed: `Running -> Cancelled` (DPES-1296).
fn cancel_task(store: &SqliteStore, diag: &Diagnostics, task_id: &str, run_id: &str) {
    if let Err(error) = store.cancel_placed_run(task_id, run_id, "cancelled by the user") {
        diag.error(
            "cloud",
            "cloud_cancel_unrecorded",
            &[("task_id", task_id), ("error", &error.to_string())],
        );
    }
}

/// Fails a running cloud task with `reason`, which frees its run slot (DPES-882 D3). The request
/// uuid it ran under is journaled with the failure.
fn fail_task(store: &SqliteStore, diag: &Diagnostics, task_id: &str, reason: &str) {
    let request_uuid = store.cloud_request_uuid(task_id).ok().flatten();
    diag.warn(
        "cloud",
        "cloud_run_failed",
        &[("task_id", task_id), ("error", reason)],
    );
    if let Err(error) = store.fail_cloud_task(task_id, reason, request_uuid.as_deref()) {
        diag.error(
            "cloud",
            "cloud_failure_unrecorded",
            &[("task_id", task_id), ("error", &error.to_string())],
        );
    }
}

/// Who requests a cloud candidate's check approval, and who may decide it: the local user, as for
/// delivery approvals (DPES-882).
pub(super) struct CandidateApprovals {
    actor: Actor,
    allowlist: ApproverAllowlist,
}

impl CandidateApprovals {
    pub(super) fn local() -> Result<Self, ApprovalError> {
        let (actor, allowlist) = crate::api::local_approval_policy()?;
        Ok(Self { actor, allowlist })
    }

    /// Requests the check approval of the candidate `review` names for the running attempt, unless an
    /// approval for that exact action already exists.
    fn request(
        &self,
        store: &SqliteStore,
        task_id: &str,
        run_id: &str,
        attempt_id: &str,
        base: &str,
        review: &ReviewRef,
    ) -> Result<(), ImportError> {
        let action = authorization::candidate_check(
            task_id,
            run_id,
            attempt_id,
            base,
            &review.branch,
            &review.sha,
        );
        let approval = approval_action(&action).map_err(fail)?;
        let recorded = store.approval_records_for_task(task_id).map_err(fail)?;
        if recorded.iter().any(|record| record.action == approval) {
            return Ok(());
        }
        let id = crate::idempotency::stable_id(
            "candidate-approval",
            &format!("{task_id}/{attempt_id}/{}", review.sha),
        );
        let parameters = serde_json::to_value(&action).map_err(fail)?;
        store
            .request_approval_with_parameters(
                &id,
                &approval,
                &self.actor,
                &self.allowlist,
                &parameters,
            )
            .map(|_| ())
            .map_err(fail)
    }
}

/// The approval record of `action`: its kind, the SHA-256 digest of its serialized form, and the
/// candidate and task it binds (DPES-882).
fn approval_action(action: &authorization::Action) -> Result<ApprovalAction, String> {
    let encoded = serde_json::to_vec(action).map_err(|error| error.to_string())?;
    let digest: [u8; 32] = Sha256::digest(&encoded).into();
    ApprovalAction::new(
        ApprovalActionKind::CandidateCheck,
        ParameterDigest::from_sha256(digest),
        &action.candidate_commit,
        &action.task_id,
    )
    .map_err(|error| error.to_string())
}

/// The base commit the task is pinned to: the commit its candidate is imported on (DPES-882).
fn pinned_base(task: &TaskRecord) -> Result<String, String> {
    task.assignment
        .as_ref()
        .and_then(|assignment| assignment.base_commit.clone())
        .ok_or_else(|| "the task has no pinned base commit".to_owned())
}

/// Imports the succeeded run `run_id` as the candidate of the running task `task_id` (DPES-882 D3). It fetches and
/// verifies the result, stamps its commits with the task's trailers as the local path does (DPES-741), requests the
/// candidate's check approval, and records the candidate. The task then waits in `Verifying`: nothing is reset or
/// checked until the approval is granted. `requester` is the home's requester, the identity the stamped commits name.
pub(super) fn import_candidate<P: RunPort>(
    store: &SqliteStore,
    port: &P,
    approvals: &CandidateApprovals,
    requester: &str,
    diag: &Diagnostics,
    task_id: &str,
    run_id: &str,
) -> Result<(), ImportError> {
    let task = store.get(task_id).map_err(fail)?;
    if task.state != TaskState::Running {
        return Ok(());
    }
    let base = pinned_base(&task).map_err(ImportError::Fail)?;
    let attempt = task
        .attempts
        .iter()
        .find(|attempt| attempt.state == AttemptState::Running)
        .ok_or_else(|| ImportError::Fail("the running task has no running attempt".to_owned()))?;
    let repair = store.cloud_pr_repair(task_id).map_err(fail)?;
    let stamper = CandidateStamper {
        store,
        diag,
        task_id,
        attempt_id: &attempt.id,
        requester,
        expected_base: &base,
        merge_from: repair
            .as_ref()
            .and_then(|repair| repair.merge_from_sha.as_deref()),
    };
    let (review, delivery) = port.import(
        run_id, Path::new(&task.contract.project_id), &stamper, repair.is_some(),
    )?;
    if let Some(claim) = &delivery {
        if !store.record_delivery_claim(task_id, claim).map_err(fail)? {
            return Err(ImportError::Fail("the cloud delivery does not match its admitted repository".to_owned()));
        }
    }
    if review.base_sha != base {
        return Err(ImportError::Fail(format!(
            "the imported base {} is not the pinned base {base}",
            review.base_sha
        )));
    }
    approvals.request(store, task_id, run_id, &attempt.id, &base, &review)?;
    store
        .record_cloud_candidate(task_id, run_id, &review.sha)
        .map(|_| ())
        .map_err(fail)
}

/// Stamps an imported candidate's commits with the task's trailers through the stamp the local path runs, so the commits
/// resolve to the task by trailer and by record (DPES-741). A result built on another base is refused before anything is
/// written, and the attempt's correlation id is minted only once the base matches.
struct CandidateStamper<'a> {
    store: &'a SqliteStore,
    diag: &'a Diagnostics,
    task_id: &'a str,
    attempt_id: &'a str,
    requester: &'a str,
    expected_base: &'a str,
    merge_from: Option<&'a str>,
}

impl ReviewStamp for CandidateStamper<'_> {
    fn stamp(&self, repo: &Path, base: &str, tip: &str, branch: &str) -> Result<String, String> {
        if base != self.expected_base {
            return Err(format!(
                "the imported result was built on {base}, not the task's pinned base {}, so MCAO refused it",
                self.expected_base
            ));
        }
        let correlation_id = self
            .store
            .ensure_attempt_correlation_id(self.task_id, self.attempt_id)
            .map_err(|error| {
                self.diag.error(
                    "cloud",
                    "cloud_candidate_correlation_unreadable",
                    &[("task_id", self.task_id), ("error", &error.to_string())],
                );
                STAMP_STORE_REASON.to_owned()
            })?;
        let trailers = CandidateTrailers {
            task_id: self.task_id,
            requester: self.requester,
            correlation_id: &correlation_id,
        };
        let stamped = stamp_review_chain(
            self.store,
            repo,
            base,
            tip,
            branch,
            &trailers,
            Writer::CloudWorker,
        )
        .map_err(|error| {
            self.diag.warn(
                "cloud",
                "cloud_candidate_stamp_refused",
                &[("task_id", self.task_id), ("error", &error.to_string())],
            );
            stamp_reason(&error).to_owned()
        })?;
        let Some(merge_from) = self.merge_from else {
            return Ok(stamped);
        };
        let merge =
            super::cloud_pr_repair::merge_candidate(repo, base, merge_from, &stamped, &trailers)
                .map_err(str::to_owned)?;
        self.store
            .record_stamped_commits(
                self.task_id,
                &[orchestrator_store::StampedCommit {
                    commit: merge.clone(),
                    requester: self.requester.to_owned(),
                    correlation_id,
                }],
            )
            .map_err(|_| STAMP_STORE_REASON.to_owned())?;
        Ok(merge)
    }

    fn revalidate(&self, repo: &Path, base: &str, head: &str, branch: &str) -> Result<(), String> {
        match review_chain_held(self.store, self.task_id, repo, base, head, branch) {
            Ok(false) => Ok(()),
            Ok(true) => Err(HELD_REASON.to_owned()),
            Err(error) => {
                self.diag.warn(
                    "cloud",
                    "cloud_candidate_stamp_refused",
                    &[("task_id", self.task_id), ("error", &error.to_string())],
                );
                Err(stamp_reason(&error).to_owned())
            }
        }
    }
}

/// The attempt's failure reason for a refused stamp of an imported result. Each names the recovery and carries no git
/// output or trailer value; the raw detail goes to diagnostics (DPES-741).
const TRUNCATED_HISTORY_REASON: &str = "This repository's history is shallow or grafted, so MCAO cannot see every commit the imported result adds, and refused it. For a shallow clone, run `git fetch --unshallow`. For grafts, remove their entries from `.git/info/grafts`. Then run the task again.";
const TRAILER_VALUE_REASON: &str = "MCAO refused the requester or audit id it would write into the imported commits. Check the home account's export identity, then run the task again.";
const FOREIGN_TRAILERS_REASON: &str = "A commit in the imported result names trailers MCAO did not write, so MCAO refused it. Run the task again; a worker must not write Task, Requester or Correlation-Id trailers.";
const MISMATCHED_TRAILERS_REASON: &str = "A commit in the imported result names a task, requester or audit id other than this candidate's, so MCAO refused it. Run the task again.";
const TRAILER_CONFIG_REASON: &str = "This repository's Git configuration does not read the trailers MCAO writes, so MCAO refused the imported result. Check the trailer.separators setting, then run the task again.";
const OVERSIZED_REASON: &str = "A commit in the imported result is larger than MCAO reads, so MCAO refused it. Run the task again after the worker shortens that commit's message.";
const MERGE_TAG_REASON: &str = "A merge in the imported result embeds a signed tag over a commit MCAO would rewrite, so MCAO refused it. Run the task again after the worker rebuilds that merge without the tag.";
const TOO_MANY_COMMITS_REASON: &str = "The imported result adds more commits than MCAO stamps in one import, so MCAO refused it. Split the work into smaller tasks, then run them again.";
const CONCURRENT_REF_REASON: &str = "A ref outside this task moved while MCAO stamped the imported result, so MCAO refused it. Run the task again.";
const HELD_REASON: &str = "Another ref already holds the imported result's commits, for example a review branch made for this run, so MCAO refused to stamp them. Delete that ref, then run the task again.";
const STAMP_STORE_REASON: &str = "MCAO could not record the stamped commits of the imported result, so it refused it. Run the task again.";
const STAMP_REASON: &str = "MCAO could not stamp the imported result, so it refused it. Run the task again; the detail is in the diagnostics.";
const SIGNED_COMMIT_REASON: &str = "A commit in the imported result is signed, and MCAO would drop its signature when it stamps the commit, so MCAO refused it. Ask the worker for unsigned commits, then run the task again.";

/// The failure reason for a refused stamp, from its kind alone.
fn stamp_reason(error: &StampError) -> &'static str {
    match error {
        StampError::Trailer(TrailerError::TruncatedHistory) => TRUNCATED_HISTORY_REASON,
        StampError::Trailer(TrailerError::InvalidValue { .. }) => TRAILER_VALUE_REASON,
        StampError::Trailer(TrailerError::ForeignTrailers) => FOREIGN_TRAILERS_REASON,
        StampError::Trailer(TrailerError::MismatchedTrailers) => MISMATCHED_TRAILERS_REASON,
        StampError::Trailer(TrailerError::Unreadable) => TRAILER_CONFIG_REASON,
        StampError::Trailer(TrailerError::Oversized) => OVERSIZED_REASON,
        StampError::Trailer(TrailerError::MergeTagNamesRewrite) => MERGE_TAG_REASON,
        StampError::Trailer(TrailerError::SignedCommit) => SIGNED_COMMIT_REASON,
        StampError::Trailer(TrailerError::TooManyCommits { .. }) => TOO_MANY_COMMITS_REASON,
        StampError::Trailer(TrailerError::ConcurrentRef) => CONCURRENT_REF_REASON,
        StampError::Trailer(
            TrailerError::WrongBranch
            | TrailerError::BranchMoved
            | TrailerError::Git { .. }
            | TrailerError::MalformedCommit,
        ) => STAMP_REASON,
        StampError::HeldElsewhere => HELD_REASON,
        StampError::Store { .. } => STAMP_STORE_REASON,
    }
}

/// What the approvals of a `Verifying` cloud candidate decide (DPES-882).
enum Decision {
    /// No approval is granted, and none is rejected yet.
    Waiting,
    /// The approval `id` is granted: the candidate may be reset and checked.
    Granted(String),
    /// Every approval the candidate had was rejected.
    Rejected,
}

/// The decision on the candidate of `task_id`. A superseded approval no longer counts.
fn decide(store: &SqliteStore, task_id: &str) -> Result<Decision, String> {
    let current: Vec<_> = store
        .approval_records_for_task(task_id)
        .map_err(|error| error.to_string())?
        .into_iter()
        .filter(|record| {
            record.action.kind() == ApprovalActionKind::CandidateCheck
                && record.state.kind() != ApprovalStateKind::Superseded
        })
        .collect();
    if let Some(granted) = current
        .iter()
        .find(|record| matches!(record.state, ApprovalState::Approved { .. }))
    {
        return Ok(Decision::Granted(granted.id.clone()));
    }
    let open = current.is_empty()
        || current
            .iter()
            .any(|record| matches!(record.state, ApprovalState::Requested));
    Ok(if open {
        Decision::Waiting
    } else {
        Decision::Rejected
    })
}

/// Discards a candidate whose approvals were all rejected: its task is cancelled, and it holds no
/// workspace (DPES-882).
fn discard(store: &SqliteStore, diag: &Diagnostics, task_id: &str) {
    diag.warn("cloud", "cloud_candidate_rejected", &[("task_id", task_id)]);
    if let Err(error) = store.cancel_verifying_task(task_id) {
        diag.error(
            "cloud",
            "cloud_candidate_discard_failed",
            &[("task_id", task_id), ("error", &error.to_string())],
        );
    }
}

/// One pass's look at the `Verifying` cloud candidates (DPES-882 approval gate). It reads at most
/// `CLOUD_RECONCILE_POLLS_PER_TICK` candidates after `cursor`, wrapping to the start of the set, and
/// returns the granted ones as `(task id, approval id)`. A rejected candidate is discarded.
pub(super) fn decide_candidates(
    store: &SqliteStore,
    diag: &Diagnostics,
    cursor: &mut i64,
) -> Vec<(String, String)> {
    let page = match store.cloud_task_page(
        TaskState::Verifying,
        *cursor,
        CLOUD_RECONCILE_POLLS_PER_TICK,
    ) {
        Ok(page) => page,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_candidate_unreadable",
                &[("error", &error.to_string())],
            );
            return Vec::new();
        }
    };
    if page.is_empty() {
        // The end of the set: the next pass starts again from its beginning.
        *cursor = 0;
        return Vec::new();
    }
    let mut granted = Vec::new();
    for (rowid, task_id) in page {
        *cursor = rowid;
        match decide(store, &task_id) {
            Ok(Decision::Granted(approval_id)) => granted.push((task_id, approval_id)),
            Ok(Decision::Rejected) => discard(store, diag, &task_id),
            Ok(Decision::Waiting) => {}
            Err(error) => diag.error(
                "cloud",
                "cloud_candidate_unreadable",
                &[("task_id", &task_id), ("error", &error)],
            ),
        }
    }
    granted
}

/// Prepares the granted candidate `task_id` for its checks (DPES-882 approval gate). The approval must
/// still match the task's current run, its candidate attempt, its pinned base and the commit it was
/// granted for. A changed binding runs nothing. Then the candidate's workspace is provisioned if it does
/// not exist, and reset to the granted commit. Returns the candidate attempt's id with that commit, or `None`
/// when the task is no longer a candidate awaiting its checks.
pub(super) fn prepare_candidate(
    store: &SqliteStore,
    task_id: &str,
    approval_id: &str,
    cancel: &AtomicBool,
    provision: impl FnOnce(&TaskRecord, &str, &Option<Option<String>>) -> Result<Checkout, GitError>,
) -> Result<Option<(String, String)>, String> {
    let task = store.get(task_id).map_err(|error| error.to_string())?;
    if task.state != TaskState::Verifying {
        return Ok(None);
    }
    let Some(attempt) = task
        .attempts
        .iter()
        .find(|attempt| attempt.state == AttemptState::CandidateReady)
    else {
        return Ok(None);
    };
    let run_id = store
        .cloud_run_id(task_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("cloud task {task_id} has no run"))?;
    let base = pinned_base(&task)?;
    let recorded = store
        .approval_parameters(approval_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("approval {approval_id} has no readable action"))?;
    let granted: authorization::Action =
        serde_json::from_value(recorded).map_err(|error| error.to_string())?;
    let Destination::LocalBranch { branch } = &granted.destination else {
        return Err(format!("approval {approval_id} names no review branch"));
    };
    let expected = authorization::candidate_check(
        task_id,
        &run_id,
        &attempt.id,
        &base,
        branch,
        &granted.candidate_commit,
    );
    store
        .check_approval(approval_id, &approval_action(&expected)?)
        .map_err(|error| {
            format!("approval {approval_id} does not grant this candidate: {error}")
        })?;
    let workspace = candidate_workspace(store, &task, attempt, &base, provision)?;
    // A cancellation that landed while the workspace was provisioned stops the reset (DPES-882).
    if cancel.load(Ordering::Acquire) {
        return Ok(None);
    }
    orchestrator_git::reset_slot_to(
        Path::new(&workspace.path),
        &workspace.branch,
        &expected.candidate_commit,
    )
    .map_err(|error| error.to_string())?;
    Ok(Some((
        attempt.id.clone(),
        expected.candidate_commit.clone(),
    )))
}

/// The workspace of the candidate attempt: the one an earlier check of the attempt provisioned, or a new
/// one on the pinned base (DPES-882). Provisioning waits for the approval, so a candidate awaiting its
/// decision holds no treehouse slot.
fn candidate_workspace(
    store: &SqliteStore,
    task: &TaskRecord,
    attempt: &Attempt,
    base: &str,
    provision: impl FnOnce(&TaskRecord, &str, &Option<Option<String>>) -> Result<Checkout, GitError>,
) -> Result<Workspace, String> {
    let workspace_id = format!(
        "{}-cloud-workspace-{}",
        task.contract.id, attempt.attempt_number
    );
    let existing = store
        .workspaces_for_task(&task.contract.id)
        .map_err(|error| error.to_string())?
        .into_iter()
        .find(|workspace| workspace.id == workspace_id);
    if let Some(workspace) = existing {
        return Ok(workspace);
    }
    let checkout = provision(task, &workspace_id, &Some(Some(base.to_owned())))
        .map_err(|error| error.to_string())?;
    let workspace = Workspace {
        id: workspace_id,
        task_id: task.contract.id.clone(),
        path: checkout.path.display().to_string(),
        branch: checkout.branch,
        base_commit: checkout.base_commit,
    };
    store
        .add_workspace(&workspace)
        .map_err(|error| error.to_string())?;
    Ok(workspace)
}

/// Settles one import outcome: a retried import leaves its task Running, and a failed one fails it
/// (DPES-882 D3).
pub(super) fn settle_import(
    store: &SqliteStore,
    diag: &Diagnostics,
    task_id: &str,
    outcome: Result<(), ImportError>,
) {
    match outcome {
        Ok(()) => {}
        Err(ImportError::Retry) => {
            diag.warn("cloud", "cloud_import_retry", &[("task_id", task_id)]);
        }
        Err(ImportError::Fail(reason)) => fail_task(store, diag, task_id, &reason),
    }
}

fn delivery_for_import(
    run_id: &str,
    result: &Value,
    candidate_only: bool,
) -> Result<Option<orchestrator_store::DeliveryClaim>, ImportError> {
    if candidate_only {
        let lawful = result.get("delivery").is_some_and(|report| {
            report["outcome"] == "not_attempted"
                && report["reason"] == "candidate_only"
                && ["branch", "pushed_sha", "pr_url", "remote_message"].iter().all(|key| report[*key].is_null())
        });
        return if lawful {
            Ok(None)
        } else {
            Err(ImportError::Fail("the cloud repair did not report a candidate-only return".to_owned()))
        };
    }
    Ok(delivery_claim(run_id, result))
}

fn opened_pr(url: &str) -> Option<(String, u64)> {
    let url = url.strip_prefix("https://github.com/")?;
    let (repository, number) = url.split_once("/pull/")?;
    let (owner, name) = repository.split_once('/')?;
    let repository = orchestrator_git::github::RepoRef::parse(owner, name)?;
    let id = number.parse::<u64>().ok()?;
    ((1..=999_999).contains(&id) && number.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| (repository.to_string(), id))
}

/// The commit a finished run's result says it pushed to its branch, or `None` when the result names no push
/// (DPES-1292). Only the exact `chore/mcao-{run_id}` branch (within the store's 200-char bound) and a full
/// commit id are taken. Anything else is left unchecked.
fn delivery_claim(run_id: &str, result: &Value) -> Option<orchestrator_store::DeliveryClaim> {
    let delivery = result.get("delivery")?;
    let opened_pr = match delivery.get("outcome")?.as_str()? {
        "pushed_pr_failed" => None,
        "pr_opened" => delivery["pr_url"].as_str().and_then(opened_pr),
        _ => return None,
    };
    let branch = delivery.get("branch")?.as_str()?;
    let expected = format!("chore/mcao-{run_id}");
    let sha = delivery.get("pushed_sha")?.as_str()?;
    let full_sha = sha.len() == 40
        && sha
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    (branch == expected && branch.len() <= 200 && full_sha).then(|| {
        orchestrator_store::DeliveryClaim {
            branch: branch.to_owned(),
            pushed_sha: sha.to_owned(),
            opened_pr,
        }
    })
}
/// Reads the head of a branch on origin for the delivery check (DPES-1292). Production reads the remote with the owner's
/// own git sign-in. Tests answer from a fake.
pub(crate) trait DeliveryRemote {
    fn head(&self, root: &Path, branch: &str) -> Result<Option<String>, String>;
}

/// The owner's `origin`, read with `git ls-remote`.
pub(crate) struct OriginRemote;

impl DeliveryRemote for OriginRemote {
    fn head(&self, root: &Path, branch: &str) -> Result<Option<String>, String> {
        let repository =
            orchestrator_git::Repository::new(root).map_err(|error| error.to_string())?;
        orchestrator_git::branch_push::remote_head(&repository, "origin", branch)
            .map_err(|error| error.to_string())
    }
}

/// Delivery checks one pass settles, and the failed reads a check takes before it settles as unreadable (DPES-1292).
/// At the pass interval, the attempts bound is about ten minutes.
const DELIVERY_CHECKS_PER_PASS: usize = 8;
const DELIVERY_CHECK_ATTEMPTS: u32 = 40;

/// Settles the pending delivery checks. Each reads the branch's head on origin and compares it with the commit the
/// result named. A matching head is `verified`. A missing branch, or a head at another commit, is `not_found`. A read
/// that fails stays pending until its attempts run out, and then the check is `unreadable`.
pub(super) fn check_pending_deliveries(
    store: &SqliteStore,
    remote: &dyn DeliveryRemote,
    diag: &Diagnostics,
) {
    let pending = match store.pending_delivery_checks(DELIVERY_CHECKS_PER_PASS) {
        Ok(pending) => pending,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_delivery_unreadable",
                &[("error", error.to_string().as_str())],
            );
            return;
        }
    };
    for check in pending {
        let attempts = check.attempts + 1;
        let (outcome, attempts) = match remote.head(Path::new(&check.root_path), &check.branch) {
            Ok(Some(head)) if head == check.pushed_sha => {
                (orchestrator_store::DeliveryCheck::Verified, 0)
            }
            Ok(_) => (orchestrator_store::DeliveryCheck::NotFound, 0),
            Err(_) if attempts >= DELIVERY_CHECK_ATTEMPTS => {
                (orchestrator_store::DeliveryCheck::Unreadable, attempts)
            }
            Err(_) => (orchestrator_store::DeliveryCheck::Pending, attempts),
        };
        if let Err(error) = store.settle_delivery_check(&check.task_id, outcome, attempts) {
            diag.error(
                "cloud",
                "cloud_delivery_unreadable",
                &[
                    ("task_id", check.task_id.as_str()),
                    ("error", error.to_string().as_str()),
                ],
            );
            continue;
        }
        if outcome != orchestrator_store::DeliveryCheck::Pending {
            diag.info(
                "cloud",
                "cloud_delivery_checked",
                &[
                    ("task_id", check.task_id.as_str()),
                    ("check", outcome.as_str()),
                ],
            );
        }
    }
}

impl Inner {
    /// Starts a reconcile pass when one is due and none is running (DPES-882 D3). The executor tick calls
    /// this, so it only checks the interval and claims the pass. Polls and imports run on their own
    /// threads.
    pub(crate) fn reconcile_cloud_tasks(self: &Arc<Self>) {
        let state = &self.cloud_reconcile;
        let interval = Duration::from_secs(CLOUD_RECONCILE_INTERVAL_SECS);
        let mut last = state
            .last_started
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(started) = *last {
            if started.elapsed() < interval {
                return;
            }
        }
        if state
            .polling
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        let flag = PassFlag(Arc::clone(self));
        let spawned = thread::Builder::new()
            .name("cloud-reconcile".to_owned())
            .spawn(move || {
                let flag = flag;
                flag.0.run_cloud_pass();
            });
        if let Err(error) = spawned {
            self.config.diagnostics.error(
                "cloud",
                "cloud_reconcile_unstarted",
                &[("error", &error.to_string())],
            );
        }
    }

    /// One pass, on the pass thread: starts the checks of each granted candidate a free check slot allows, then
    /// polls the running cloud tasks and starts an import for each succeeded run a free import slot allows. Local
    /// decisions go first, so a slow poll cannot delay them (DPES-882).
    fn run_cloud_pass(self: &Arc<Self>) {
        self.start_delivery_checks();
        let mut verifying = self
            .cloud_reconcile
            .verifying
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let granted = decide_candidates(&self.store, &self.config.diagnostics, &mut verifying);
        drop(verifying);
        let mut checks = self
            .cloud_reconcile
            .check_queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        enqueue(&mut checks, granted);
        start_in_order(&mut checks, |(task_id, approval_id)| {
            self.start_candidate_check(task_id.clone(), approval_id.clone())
        });
        drop(checks);
        let mut cursor = self
            .cloud_reconcile
            .cursor
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let ready = reconcile_cloud_runs(
            &self.store,
            &self.config.diagnostics,
            || connect(&self.config.cloud),
            &mut cursor,
        );
        drop(cursor);
        let mut imports = self
            .cloud_reconcile
            .import_queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        enqueue(&mut imports, ready);
        start_in_order(&mut imports, |(task_id, run_id)| {
            self.start_cloud_import(task_id.clone(), run_id.clone())
        });
        drop(imports);
    }

    /// Runs pending delivery checks on a dedicated single-flight background thread so slow/unreachable
    /// origins never stall candidate approvals or cloud-run reconciliation.
    fn start_delivery_checks(self: &Arc<Self>) {
        if self
            .cloud_reconcile
            .delivery_checking
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        let inner = Arc::clone(self);
        if thread::Builder::new()
            .name("cloud-delivery-check".to_owned())
            .spawn(move || {
                struct Reset(Arc<Inner>);
                impl Drop for Reset {
                    fn drop(&mut self) {
                        self.0
                            .cloud_reconcile
                            .delivery_checking
                            .store(false, Ordering::Release);
                    }
                }
                let _reset = Reset(Arc::clone(&inner));
                check_pending_deliveries(&inner.store, &OriginRemote, &inner.config.diagnostics);
            })
            .is_err()
        {
            self.cloud_reconcile
                .delivery_checking
                .store(false, Ordering::Release);
        }
    }
    /// the task. Returns whether it started: a run not started stays queued (DPES-882).
    fn start_cloud_import(self: &Arc<Self>, task_id: String, run_id: String) -> bool {
        let imports = &self.cloud_reconcile.imports;
        if imports.lock().unwrap_or_else(PoisonError::into_inner).len() >= CLOUD_IMPORT_CONCURRENCY
        {
            return false;
        }
        let Some(claim) = UploadClaim::take(imports, &task_id) else {
            return false;
        };
        let inner = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("cloud-import".to_owned())
            .spawn(move || {
                let claim = claim;
                let outcome = inner.run_cloud_import(&task_id, &run_id);
                // The import slot is free before the outcome is settled, so settling never holds it.
                drop(claim);
                let outcome = inner.bounded_import(&task_id, outcome);
                settle_import(&inner.store, &inner.config.diagnostics, &task_id, outcome);
            });
        match spawned {
            Ok(_) => true,
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_import_unstarted",
                    &[("error", &error.to_string())],
                );
                false
            }
        }
    }

    /// The import on its own thread: connects, then imports the run into the task (DPES-882 D3). A
    /// failed connect reads no answer, so the task is retried on a later pass.
    fn run_cloud_import(self: &Arc<Self>, task_id: &str, run_id: &str) -> Result<(), ImportError> {
        let port = connect(&self.config.cloud).map_err(|error| {
            self.config.diagnostics.warn(
                "cloud",
                "cloud_import_unconnected",
                &[("task_id", task_id), ("error", &format!("{error:?}"))],
            );
            ImportError::Retry
        })?;
        let approvals = CandidateApprovals::local().map_err(fail)?;
        let requester = orchestrator_store::audit_identity::home_requester(
            &self.config.data_dir,
            self.config.export_user_id.as_deref(),
        )
        .map_err(|error| {
            self.config.diagnostics.warn(
                "cloud",
                "cloud_import_unidentified",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            ImportError::Retry
        })?;
        import_candidate(
            &self.store,
            &port,
            &approvals,
            &requester,
            &self.config.diagnostics,
            task_id,
            run_id,
        )
    }

    /// Counts the consecutive import retries of `task_id`, and fails the import once it has retried
    /// `CLOUD_IMPORT_RETRY_LIMIT` times in a row. A success clears the count (DPES-882).
    fn bounded_import(
        &self,
        task_id: &str,
        outcome: Result<(), ImportError>,
    ) -> Result<(), ImportError> {
        let mut retries = self
            .cloud_reconcile
            .import_retries
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        bound_import_retry(&mut retries, task_id, outcome)
    }

    /// Starts the checks of the granted candidate `task_id`, if a check slot is free (DPES-882). The worker
    /// prepares the candidate under its approval, then runs the checks. Returns whether it started: a candidate
    /// not started stays queued, and `Verifying` with its approval granted, until a later pass starts it.
    /// A closed load gate (DPES-1105) holds the check until it opens, and the candidate stays queued meanwhile.
    fn start_candidate_check(self: &Arc<Self>, task_id: String, approval_id: String) -> bool {
        // Like a local start, a check waits while the machine is over its load limits.
        if self.config.load.start_gate(Instant::now()) != StartGate::Open {
            return false;
        }
        let checks = &self.cloud_reconcile.checks;
        if checks.lock().unwrap_or_else(PoisonError::into_inner).len() >= CLOUD_CHECK_CONCURRENCY {
            return false;
        }
        let Some(claim) = UploadClaim::take(checks, &task_id) else {
            return false;
        };
        let inner = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("cloud-check".to_owned())
            .spawn(move || {
                let claim = claim;
                let Some(slot) = inner.claim_candidate_verification(&task_id) else {
                    drop(claim);
                    return;
                };
                let prepared = prepare_candidate(
                    &inner.store,
                    &task_id,
                    &approval_id,
                    &slot.cancel,
                    |task, workspace_id, pinned_base| {
                        inner.provision_checkout(task, workspace_id, pinned_base)
                    },
                );
                // The checks run under this same claim, so the cancellation it registered is the one they observe.
                match prepared {
                    Ok(Some((attempt_id, commit))) => {
                        inner.verify_claimed(slot, &task_id, &attempt_id, Some(commit.as_str()));
                    }
                    Ok(None) => drop(slot),
                    Err(reason) => {
                        drop(slot);
                        inner.config.diagnostics.error(
                            "cloud",
                            "cloud_candidate_unprepared",
                            &[("task_id", &task_id), ("error", &reason)],
                        );
                    }
                }
                drop(claim);
            });
        match spawned {
            Ok(_) => true,
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_check_unstarted",
                    &[("error", &error.to_string())],
                );
                false
            }
        }
    }
}

/// Queues the entries not waiting already, behind those waiting. An entry is identified by its task id (DPES-882).
fn enqueue(queue: &mut VecDeque<(String, String)>, found: Vec<(String, String)>) {
    for entry in found {
        if !queue.iter().any(|(queued, _)| *queued == entry.0) {
            queue.push_back(entry);
        }
    }
}

/// Starts the waiting entries in queue order while `start` accepts them, and keeps each refused entry in its
/// place. A refused entry does not stop the entries behind it from starting (DPES-882).
fn start_in_order(
    queue: &mut VecDeque<(String, String)>,
    mut start: impl FnMut(&(String, String)) -> bool,
) {
    let waiting = std::mem::take(queue);
    for entry in waiting {
        if !start(&entry) {
            queue.push_back(entry);
        }
    }
}

/// Applies the consecutive-retry budget to one import `outcome` for `task_id` (DPES-882).
fn bound_import_retry(
    retries: &mut BTreeMap<String, u32>,
    task_id: &str,
    outcome: Result<(), ImportError>,
) -> Result<(), ImportError> {
    match outcome {
        Err(ImportError::Retry) => {
            let count = retries.entry(task_id.to_owned()).or_insert(0);
            *count += 1;
            if *count >= CLOUD_IMPORT_RETRY_LIMIT {
                retries.remove(task_id);
                return Err(ImportError::Fail(format!(
                    "the import kept failing after {CLOUD_IMPORT_RETRY_LIMIT} retries"
                )));
            }
            Err(ImportError::Retry)
        }
        other => {
            retries.remove(task_id);
            other
        }
    }
}

/// Clears the pass flag when its pass ends, or when the pass never starts (DPES-882 D3).
struct PassFlag(Arc<Inner>);

impl Drop for PassFlag {
    fn drop(&mut self) {
        self.0
            .cloud_reconcile
            .polling
            .store(false, Ordering::Release);
    }
}

#[cfg(test)]
#[path = "api_cloud_reconcile_tests.rs"]
mod tests;
