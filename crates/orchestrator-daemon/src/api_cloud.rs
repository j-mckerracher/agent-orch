//! DPES-881: the motif-mcao-cloud client over IPC. Every `cloud.*` method is user-only
//! (`USER_ONLY_METHODS`), so only the desktop's approver session reaches these handlers. The
//! control origin, the invoker, and the storage bucket come from the daemon's own configuration
//! (`CloudConfig`), never from a call: the bearer is minted for the configured origin and sent
//! nowhere else, and signed storage URLs must name the configured bucket. Archives and bundles go into an owner-only
//! scratch directory; an unresolved submission keeps a private replay snapshot until its outcome settles.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::JoinHandle;
use std::time::Duration;

use orchestrator_cloud::auth::{GcloudLoginError, GcloudLoginMode};
use orchestrator_cloud::{auth, import, source, submit, Client, Error as CloudError};
use orchestrator_git::{
    is_safe_branch_name, release_review_worktree, reopen_review_worktree, slot_git_command,
    Released, ReviewGuard, Treehouse,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::cloud_source::{choose_source, github_source_of, GithubSource, SourceChoice};
use super::projects_defaults::envelope_for;
use super::*;
use crate::executor::{unix_now_ms, CloudConfig, CloudRunSettingsError, ExecutorConfig, Inner};
use orchestrator_cloud::dependencies::{
    prepare_for_commit, DependencyBundle, PrepareSettings, SystemRunner,
};
use orchestrator_cloud::limits::{
    CLOUD_DISPATCH_PAGE_SIZE, CLOUD_REQUEST_SWEEP_PAGE, CLOUD_RUNTIME_SECONDS,
    CLOUD_SUBMIT_ATTEMPTS, CLOUD_SUBMIT_BACKOFF_SECS, CLOUD_SUBMIT_CONCURRENCY,
};
use orchestrator_cloud::toolchain::{needs_dependency_bundle, profile_for_paths};
use orchestrator_core::execution_guard::{self, CloudProtocol, CloudRefusal, DispatchGate};
use orchestrator_store::{SqliteStore, StoreError, TaskRecord};
use std::collections::HashMap;
use std::time::Instant;

use orchestrator_core::contract::TaskKind;
use orchestrator_core::load_gate::{LoadHold, LoadMeter};
use orchestrator_core::overflow::{
    overflow_candidates, Deferral, MachineHold, OverflowAfter, OverflowCause, OverflowPass,
    OverflowSettings, TaskFacts,
};
use orchestrator_core::scheduler::{RejectionReason, TaskRejection};
use orchestrator_git::Repository;
use orchestrator_store::{CloudPlacement, PlacementRevert};

use crate::base_resolver::base_refspec;

#[path = "api_cloud_reconcile.rs"]
mod reconcile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportParams {
    repo: PathBuf,
    commit: String,
    task_file: PathBuf,
    out_dir: PathBuf,
}

/// The `cloud.submit` params (DPES-882 decision 008). The task names the run. Every other submit value is derived
/// from the task and the daemon's configuration: an omitted value takes the derived one, and a present value must
/// equal it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SubmitParams {
    task_id: String,
    request_uuid: Option<String>,
    assignment_id: Option<String>,
    repo: Option<PathBuf>,
    commit: Option<String>,
    task_file: Option<PathBuf>,
    target: Option<String>,
    harness: Option<String>,
    model: Option<String>,
    thinking: Option<String>,
    toolchain_profile: Option<String>,
    max_runtime_seconds: Option<u64>,
    workflow_correlation: Option<String>,
    origin_repository: Option<String>,
}

impl SubmitParams {
    /// Whether the submit names no value but its task and, optionally, its request id: the daemon derives every other
    /// value (DPES-882 decision 008).
    fn names_only_the_task(&self) -> bool {
        self.assignment_id.is_none()
            && self.repo.is_none()
            && self.commit.is_none()
            && self.task_file.is_none()
            && self.target.is_none()
            && self.harness.is_none()
            && self.model.is_none()
            && self.thinking.is_none()
            && self.toolchain_profile.is_none()
            && self.max_runtime_seconds.is_none()
            && self.workflow_correlation.is_none()
            && self.origin_repository.is_none()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunParams {
    run_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogsParams {
    run_id: String,
    cursor: Option<String>,
    limit: Option<u32>,
    max_pages: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchParams {
    run_id: String,
    out_dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportParams {
    run_id: String,
    repo: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewReleaseParams {
    repo: PathBuf,
    branch: String,
}

impl DaemonApi {
    /// Exports `commit` and the task file into `out_dir`. The commit must be a full lowercase
    /// SHA-1: the cloud crate refuses any other form before it reads the repository.
    pub(super) fn cloud_source_export(&self, params: Value) -> Result<Value, RpcError> {
        let params: ExportParams = parse_params(params)?;
        // Refused like every cloud.* call when unset, though it sends nothing.
        cloud_origin(&self.config.cloud)?;
        fs::create_dir_all(&params.out_dir).map_err(|error| internal("cloud", &error))?;
        let exported = source::export(
            &params.repo,
            &params.commit,
            &params.task_file,
            &params.out_dir,
        )
        .map_err(cloud_error)?;
        Ok(export_json(&exported))
    }

    /// Deterministically checks whether this machine's Google Cloud sign-in can mint an identity token.
    pub(super) fn cloud_check_sign_in(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        self.cloud_check_sign_in_with(verify_cloud_sign_in)
    }

    /// Opens gcloud sign-in for the credential source this daemon uses, then verifies it.
    pub(super) fn cloud_login(&self, params: Value) -> Result<Value, RpcError> {
        require_empty_params(&params)?;
        self.cloud_login_with(
            std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS").is_some(),
            auth::gcloud_login,
            verify_cloud_sign_in,
        )
    }

    pub(super) fn cloud_login_with(
        &self,
        explicit_adc_override: bool,
        launch: impl FnOnce(GcloudLoginMode) -> Result<(), GcloudLoginError>,
        verify: impl FnOnce(&CloudConfig) -> Result<(), CloudError>,
    ) -> Result<Value, RpcError> {
        let cloud = &self.config.cloud;
        cloud_origin(cloud)?;
        let mode = if cloud.invoker.is_none() {
            GcloudLoginMode::Cli
        } else if explicit_adc_override {
            return Err(RpcError::InvalidParamsDetail(
                "cloud_login_explicit_adc".to_owned(),
            ));
        } else {
            GcloudLoginMode::ApplicationDefault
        };
        let _login = match self.cloud_login_gate.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(RpcError::Conflict),
            Err(TryLockError::Poisoned(_)) => return Err(RpcError::Internal),
        };
        launch(mode).map_err(|error| {
            let code = match error {
                GcloudLoginError::Unavailable => "cloud_login_unavailable",
                GcloudLoginError::TimedOut => "cloud_login_timed_out",
                GcloudLoginError::Failed => "cloud_login_failed",
            };
            RpcError::InvalidParamsDetail(code.to_owned())
        })?;
        self.cloud_check_sign_in_unlocked(verify)
    }

    pub(super) fn cloud_check_sign_in_with(
        &self,
        verify: impl FnOnce(&CloudConfig) -> Result<(), CloudError>,
    ) -> Result<Value, RpcError> {
        let _login = match self.cloud_login_gate.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(RpcError::Conflict),
            Err(TryLockError::Poisoned(_)) => return Err(RpcError::Internal),
        };
        self.cloud_check_sign_in_unlocked(verify)
    }

    fn cloud_check_sign_in_unlocked(
        &self,
        verify: impl FnOnce(&CloudConfig) -> Result<(), CloudError>,
    ) -> Result<Value, RpcError> {
        let check = if self.config.cloud.origin.is_none() {
            CloudSignInCheck::not_configured()
        } else {
            match verify(&self.config.cloud) {
                Ok(()) => {
                    if self.config.cloud_dispatch_hold.verified_sign_in() {
                        if let Some(executor) = self.executor.as_ref() {
                            executor.wake();
                        }
                    }
                    CloudSignInCheck::signed_in()
                }
                Err(CloudError::Credentials(detail)) => {
                    self.config.cloud_dispatch_hold.record(SIGN_IN_REQUIRED);
                    CloudSignInCheck::sign_in_required(
                        &self.config.cloud,
                        detail,
                        std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS").is_some(),
                    )
                }
                Err(_) => CloudSignInCheck::unreachable(),
            }
        };
        serde_json::to_value(check).map_err(|_| RpcError::Internal)
    }

    /// Starts a cloud run for a queued cloud task (DPES-882 decision 008). The call names the task, and the daemon
    /// derives every other submit value. The daemon owns the request id: a call that names none gets the id its
    /// task holds, so a retry after a lost answer or a restart replays the run it made.
    pub(super) fn cloud_submit(&self, params: Value) -> Result<Value, RpcError> {
        let params: SubmitParams = parse_params(params)?;
        self.submit_cloud_run_for_task(&params)
    }

    pub(super) fn cloud_status(&self, params: Value) -> Result<Value, RpcError> {
        let params: RunParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        let client = connect(&self.config.cloud)?;
        submit::status(&client, &params.run_id).map_err(cloud_error)
    }

    /// Reads log pages from `cursor`. `max_pages` follows `next_cursor`; the default is one page.
    pub(super) fn cloud_logs(&self, params: Value) -> Result<Value, RpcError> {
        let params: LogsParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        let client = connect(&self.config.cloud)?;
        submit::logs(
            &client,
            &params.run_id,
            params.cursor.as_deref(),
            params.limit.unwrap_or(100),
            params.max_pages.unwrap_or(1),
        )
        .map_err(cloud_error)
    }

    pub(super) fn cloud_cancel(&self, params: Value) -> Result<Value, RpcError> {
        let params: RunParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        let client = connect(&self.config.cloud)?;
        submit::cancel(&client, &params.run_id).map_err(cloud_error)
    }

    /// Downloads and verifies a finished run's result into `out_dir`, which is created if absent.
    pub(super) fn cloud_fetch(&self, params: Value) -> Result<Value, RpcError> {
        let params: FetchParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        let client = connect_for_transfer(&self.config.cloud)?;
        let fetched =
            import::fetch(&client, &params.run_id, &params.out_dir).map_err(cloud_error)?;
        Ok(fetched_json(&fetched))
    }

    /// Fetches a finished run's result into a scratch directory, then creates its local review
    /// branch in the registered project `repo`. Create-only: a branch at another commit is refused.
    pub(super) fn cloud_result_import(&self, params: Value) -> Result<Value, RpcError> {
        let params: ImportParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        ensure_transfer_configured(&self.config.cloud)?;
        self.registered_repository(&params.repo)?;
        let client = connect(&self.config.cloud)?;
        with_scratch(|scratch| {
            let fetched = import::fetch(&client, &params.run_id, scratch).map_err(cloud_error)?;
            // Checked again after the fetch, so a project archived meanwhile gains no ref.
            let repository = self.registered_repository(&params.repo)?;
            // Verified and stamped before the lock: nothing here writes a ref.
            let prepared =
                import::prepare_review_ref(repository.path(), &fetched, &import::Unstamped)
                    .map_err(cloud_error)?;
            // Only the ref writes run under the review checkout lock, like every other creation of a review branch.
            let _guard = crate::executor::lock(&REVIEW_CHECKOUTS);
            let review =
                import::commit_review_ref(repository.path(), &prepared, &import::Unstamped)
                    .map_err(cloud_error)?;
            Ok(json!({
                "branch": review.branch,
                "sha": review.sha,
                "base_sha": review.base_sha,
            }))
        })
    }

    /// Imports a finished run's result as its review branch in the registered project `repo`, then
    /// checks the branch out in a treehouse slot. Only a succeeded run is checked out, and a repeat
    /// call returns the slot that already holds the branch.
    pub(super) fn cloud_review_checkout(&self, params: Value) -> Result<Value, RpcError> {
        let params: ImportParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        ensure_transfer_configured(&self.config.cloud)?;
        self.registered_repository(&params.repo)?;
        let client = connect(&self.config.cloud)?;
        with_scratch(|scratch| {
            let fetched = import::fetch(&client, &params.run_id, scratch).map_err(cloud_error)?;
            let repository = self.registered_repository(&params.repo)?;
            self.checkout_review(&repository, &fetched)
        })
    }

    /// Returns the slot that holds a review branch to the pool. A dirty slot is never forced: it
    /// stays leased, and the answer says so with `"status": "dirty"`. Nothing is sent, so no cloud
    /// configuration is needed.
    pub(super) fn cloud_review_release(&self, params: Value) -> Result<Value, RpcError> {
        let params: ReviewReleaseParams = parse_params(params)?;
        if !is_review_branch(&params.branch) {
            return Err(RpcError::InvalidParamsDetail(NOT_REVIEW_BRANCH.to_owned()));
        }
        let repository = self.project_repository(&params.repo)?;
        let _guard = crate::executor::lock(&REVIEW_CHECKOUTS);
        let _slot = crate::executor::lock(&self.slot_gate);
        let (root, treehouse) = self.review_pool()?;
        let Some(slot) = leased_review_slot(&treehouse, &root, &repository, &params.branch)? else {
            return Ok(json!({"branch": params.branch, "status": "not_leased"}));
        };
        let review_guard = ReviewGuard::for_repository(&repository).map_err(review_error)?;
        let status =
            match release_review_worktree(&treehouse, &root, &slot, &params.branch, &review_guard)
                .map_err(review_error)?
            {
                Released::Returned => {
                    // The return is the last use, so idle time counts from here, not the lease.
                    let path = slot.display().to_string();
                    let project = repository.path().display().to_string();
                    let now = unix_now_ms();
                    self.store
                        .record_worktree_use(&path, &project, now)
                        .map_err(|error| internal("cloud", &error))?;
                    self.store
                        .mark_worktree_released(&path, now)
                        .map_err(|error| internal("cloud", &error))?;
                    "returned"
                }
                Released::Dirty => "dirty",
            };
        Ok(json!({
            "branch": params.branch,
            "status": status,
            "path": slot.display().to_string(),
        }))
    }

    /// Creates the review branch for a fetched result, then checks it out in a pool slot. A run
    /// that did not succeed is refused before any ref is written.
    fn checkout_review(
        &self,
        repository: &Repository,
        fetched: &import::FetchedResult,
    ) -> Result<Value, RpcError> {
        if fetched.result.get("outcome").and_then(Value::as_str) != Some("succeeded") {
            return Err(RpcError::InvalidParamsDetail(RUN_NOT_SUCCEEDED.to_owned()));
        }
        let prepared = import::prepare_review_ref(repository.path(), fetched, &import::Unstamped)
            .map_err(cloud_error)?;
        let _guard = crate::executor::lock(&REVIEW_CHECKOUTS);
        let review_guard = ReviewGuard::for_repository(repository).map_err(review_error)?;
        let review = import::commit_review_ref(repository.path(), &prepared, &import::Unstamped)
            .map_err(cloud_error)?;
        let slot = self.lease_review_slot(repository, &review, &review_guard)?;
        Ok(json!({
            "branch": review.branch,
            "sha": review.sha,
            "base_sha": review.base_sha,
            "path": slot.display().to_string(),
        }))
    }

    /// The slot that holds `review`, or a new lease when none does. A slot that already holds the
    /// branch is returned only while it is still at the reviewed commit. A branch checked out in any
    /// other work tree is refused, so git never moves it.
    fn lease_review_slot(
        &self,
        repository: &Repository,
        review: &import::ReviewRef,
        review_guard: &ReviewGuard,
    ) -> Result<PathBuf, RpcError> {
        // Under the slot gate, as task leases are: retention checks and cleans idle slots under it.
        let _slot = crate::executor::lock(&self.slot_gate);
        let (root, treehouse) = self.review_pool()?;
        let slot = match leased_review_slot(&treehouse, &root, repository, &review.branch)? {
            Some(slot) => {
                if !slot_holds_review(&slot, review)? {
                    return Err(RpcError::InvalidParamsDetail(REVIEW_SLOT_MOVED.to_owned()));
                }
                slot
            }
            None => {
                let in_use = repository
                    .branch_checked_out(&review.branch)
                    .map_err(|error| internal("cloud", &error))?;
                if in_use {
                    return Err(RpcError::InvalidParamsDetail(
                        REVIEW_BRANCH_IN_USE.to_owned(),
                    ));
                }
                let worktree = reopen_review_worktree(
                    repository,
                    &review.branch,
                    &review.base_sha,
                    &root,
                    &treehouse,
                    &review.branch,
                    review_guard,
                )
                .map_err(review_error)?;
                worktree.path().to_path_buf()
            }
        };
        // Counted as a use, so retention sees the slot as busy and idles it from this lease.
        let project = repository.path().display().to_string();
        self.store
            .record_worktree_use(&slot.display().to_string(), &project, unix_now_ms())
            .map_err(|error| internal("cloud", &error))?;
        Ok(slot)
    }

    /// The canonical worktrees root and the treehouse that leases review slots under it.
    fn review_pool(&self) -> Result<(PathBuf, Treehouse), RpcError> {
        fs::create_dir_all(&self.config.worktrees_root)
            .map_err(|error| internal("cloud", &error))?;
        let root = fs::canonicalize(&self.config.worktrees_root)
            .map_err(|error| internal("cloud", &error))?;
        let treehouse = Treehouse::new(&self.config.treehouse_program, &self.config.data_dir)
            .map_err(|error| internal("cloud", &error))?;
        Ok((root, treehouse))
    }

    /// The repository at `path`, when it is a project the user registered. An archived project still
    /// counts, so its review leases stay returnable.
    fn project_repository(&self, path: &Path) -> Result<Repository, RpcError> {
        let repository = Repository::new(path).map_err(|_| not_registered())?;
        let root = repository.path().display().to_string();
        if matches!(self.store.get_project(&root), Ok(project) if project.root_path == root) {
            Ok(repository)
        } else {
            Err(not_registered())
        }
    }

    /// The repository at `path`, when it is a registered project that is not archived. This runs
    /// before anything is fetched or written, so a refusal leaves nothing behind.
    fn registered_repository(&self, path: &Path) -> Result<Repository, RpcError> {
        let repository = self.project_repository(path)?;
        let root = repository.path().display().to_string();
        // Checked only for a registered project: the store answers an unknown id with an error.
        let archived = self
            .store
            .project_is_archived(&root)
            .map_err(|error| internal("cloud", &error))?;
        if archived {
            return Err(not_registered());
        }
        Ok(repository)
    }
}

/// The client for one call. With no configured origin the call is refused before any credential is read. Only an
/// invoker reads the application default credentials; without one the client mints its token from the caller's gcloud
/// sign-in.
pub(super) fn connect(cloud: &CloudConfig) -> Result<Client, RpcError> {
    let origin = cloud_origin(cloud)?;
    let adc = cloud
        .invoker
        .as_ref()
        .map(|_| auth::default_adc_path())
        .transpose()
        .map_err(cloud_error)?;
    let invoker = cloud.invoker.as_deref().zip(adc.as_deref());
    Client::new(origin, invoker, cloud.bucket.as_deref()).map_err(cloud_error)
}

/// The control origin that every `cloud.*` call needs. An unset origin refuses the call before anything is read or
/// sent.
fn cloud_origin(cloud: &CloudConfig) -> Result<&str, RpcError> {
    cloud.origin.as_deref().ok_or_else(not_configured)
}

/// The code for a daemon with no cloud origin, or a transfer with no storage bucket. It is the whole detail, so a client
/// keys on the code and never on a sentence.
const NOT_CONFIGURED: &str = "cloud_not_configured";

/// The code for a caller whose Google sign-in is missing or expired. The fix is a sign-in on this machine, so the code
/// is the whole detail.
const SIGN_IN_REQUIRED: &str = "cloud_sign_in_required";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudSignInStatus {
    NotConfigured,
    SignedIn,
    SignInRequired,
    Unreachable,
}

impl CloudSignInStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotConfigured => "not_configured",
            Self::SignedIn => "signed_in",
            Self::SignInRequired => "sign_in_required",
            Self::Unreachable => "unreachable",
        }
    }
}

#[derive(Serialize)]
struct CloudSignInCheck {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

impl CloudSignInCheck {
    fn not_configured() -> Self {
        Self {
            status: CloudSignInStatus::NotConfigured.as_str(),
            command: None,
            detail: None,
        }
    }

    fn signed_in() -> Self {
        Self {
            status: CloudSignInStatus::SignedIn.as_str(),
            command: None,
            detail: None,
        }
    }

    fn sign_in_required(cloud: &CloudConfig, detail: String, explicit_adc_override: bool) -> Self {
        let command = sign_in_command(cloud, &detail, explicit_adc_override);
        Self {
            status: CloudSignInStatus::SignInRequired.as_str(),
            command,
            detail: Some(detail),
        }
    }

    fn unreachable() -> Self {
        Self {
            status: CloudSignInStatus::Unreachable.as_str(),
            command: None,
            detail: None,
        }
    }
}

fn sign_in_command(
    cloud: &CloudConfig,
    detail: &str,
    explicit_adc_override: bool,
) -> Option<&'static str> {
    if detail.contains("gcloud was not found") || detail.contains("service account key files") {
        return None;
    }
    if cloud.invoker.is_some() {
        if explicit_adc_override {
            None
        } else {
            Some("gcloud auth application-default login")
        }
    } else {
        Some("gcloud auth login")
    }
}

fn verify_cloud_sign_in(cloud: &CloudConfig) -> Result<(), CloudError> {
    let origin = cloud
        .origin
        .as_deref()
        .ok_or_else(|| CloudError::Refused(NOT_CONFIGURED.to_owned()))?;
    let adc = cloud
        .invoker
        .as_ref()
        .map(|_| auth::default_adc_path())
        .transpose()?;
    let invoker = cloud.invoker.as_deref().zip(adc.as_deref());
    let client = Client::new(origin, invoker, cloud.bucket.as_deref())?;
    client.verify_sign_in()
}

pub(super) fn not_configured() -> RpcError {
    RpcError::InvalidParamsDetail(NOT_CONFIGURED.to_owned())
}

/// The code for a repository that is not a registered, unarchived project. It is checked before
/// anything is fetched or written.
const NOT_REGISTERED: &str = "project_not_registered";

fn not_registered() -> RpcError {
    RpcError::InvalidParamsDetail(NOT_REGISTERED.to_owned())
}

/// The code for a checkout of a run that did not succeed. Such a run has no code to review.
const RUN_NOT_SUCCEEDED: &str = "run_not_succeeded";
/// The code for a review branch that another work tree has checked out. It is refused, never moved.
const REVIEW_BRANCH_IN_USE: &str = "review_branch_in_use";
/// The code for a slot that holds its review branch at another commit. It is refused, never moved.
const REVIEW_SLOT_MOVED: &str = "review_slot_moved";
/// The code for a release that names something other than a review branch.
const NOT_REVIEW_BRANCH: &str = "not_review_branch";
/// Serializes review checkouts and releases, so two calls for one branch cannot both lease a slot.
static REVIEW_CHECKOUTS: Mutex<()> = Mutex::new(());

/// The code for a review that a shared attributes file would make unsafe to check out.
const ATTRIBUTES_NOT_NEUTRALISED: &str = "attributes_not_neutralised";

/// Maps a failure of a review step: a refusal the user can act on travels as its code, anything
/// else is internal and its cause goes to diagnostics.
fn review_error(error: orchestrator_git::Error) -> RpcError {
    match error {
        orchestrator_git::Error::AttributesNotNeutralised { .. } => {
            RpcError::InvalidParamsDetail(ATTRIBUTES_NOT_NEUTRALISED.to_owned())
        }
        other => internal("cloud", &other),
    }
}

/// Refuses a call that moves an archive when the origin or bucket is unset, before anything is sent.
fn ensure_transfer_configured(cloud: &CloudConfig) -> Result<(), RpcError> {
    cloud_origin(cloud)?;
    if cloud.bucket.is_none() {
        return Err(not_configured());
    }
    Ok(())
}

/// The client for a call that moves an archive. Without a storage bucket the service would create the run and then
/// refuse its upload, so this refuses, under the same code, before anything is sent.
pub(super) fn connect_for_transfer(cloud: &CloudConfig) -> Result<Client, RpcError> {
    ensure_transfer_configured(cloud)?;
    connect(cloud)
}

/// A submit replay whose run is past upload but was never started: its create answered, its start did not.
const START_NOT_ACCEPTED: &str = "start_not_accepted";

/// Submit refusals that the same `request_uuid` can never get past: the id is past its window, an
/// earlier upload under it already landed, or its run was not started.
const NEW_REQUEST_ID_CODES: [&str; 3] =
    ["idempotency_expired", "upload_unknown", START_NOT_ACCEPTED];

/// Whether a refused submit may have left a run under the stored request id, so only the cloud's settlement can say
/// what happened: an upload that answered unknown, or a create that answered while its start did not (`cloud_error`
/// maps the same two cases). Such a submit is not retried under a new id.
fn awaits_settlement(error: &CloudError) -> bool {
    match error {
        CloudError::Http {
            status: 200..=299,
            retryable: false,
            ..
        } => true,
        CloudError::Http {
            code,
            retryable: false,
            ..
        } => code == "upload_unknown" || code == START_NOT_ACCEPTED,
        _ => false,
    }
}

/// Maps a cloud failure to the IPC failure. A refusal and a service's typed code are safe to show,
/// so they travel as the detail. Anything unexpected is `Internal`, and its cause goes to
/// diagnostics. A submit whose answer was lost is `Internal` as well: retry it with the same
/// `request_uuid`. A submit that the same `request_uuid` can never complete travels as one of
/// [`NEW_REQUEST_ID_CODES`], whatever the service's status, flagged so a client mints a new one.
pub(super) fn cloud_error(error: CloudError) -> RpcError {
    match &error {
        CloudError::Refused(detail) => RpcError::InvalidParamsDetail(detail.clone()),
        CloudError::Http {
            code,
            retryable: false,
            ..
        } if NEW_REQUEST_ID_CODES.contains(&code.as_str()) => {
            RpcError::InvalidParamsNewRequestId(code.clone())
        }
        CloudError::Http {
            status: 200..=299,
            retryable: false,
            ..
        } => {
            record_internal_cause("cloud", &error);
            RpcError::InvalidParamsNewRequestId(START_NOT_ACCEPTED.to_owned())
        }
        CloudError::Http {
            status: 401 | 403, ..
        } => RpcError::Forbidden,
        CloudError::Http { status: 404, .. } => RpcError::NotFound,
        CloudError::Http { status: 409, .. } => RpcError::Conflict,
        CloudError::Http {
            status: 400..=499,
            code,
            retryable: false,
            ..
        } => RpcError::InvalidParamsDetail(code.clone()),
        CloudError::Credentials(_) => RpcError::InvalidParamsDetail(SIGN_IN_REQUIRED.to_owned()),
        _ => internal("cloud", &error),
    }
}

/// The IPC answer to a refused cloud request. Only a capacity refusal is transient
/// (`CapacityExhausted`); a grant refusal is `Forbidden`; a request the protocol does not take, or a
/// submit the service will not accept, is a permanent `InvalidParamsDetail`.
pub(super) fn cloud_refusal(refusal: CloudRefusal) -> RpcError {
    match refusal {
        CloudRefusal::Unauthorized => RpcError::Forbidden,
        CloudRefusal::QueueFull { .. }
        | CloudRefusal::ConcurrencyFull { .. }
        | CloudRefusal::UploadInFlight => RpcError::CapacityExhausted,
        CloudRefusal::SourceTooLarge { .. } => {
            RpcError::InvalidParamsDetail("the source is larger than the cloud accepts".to_owned())
        }
        CloudRefusal::BatchTooLarge { .. } => RpcError::InvalidParamsDetail(
            "the batch adds more cloud tasks than the queue can hold".to_owned(),
        ),
        CloudRefusal::InvalidRequest {
            field: "execution_target",
        } => RpcError::InvalidParamsDetail("the task is not targeted at cloud".to_owned()),
        CloudRefusal::InvalidRequest { field } => RpcError::InvalidParamsDetail(format!(
            "the cloud protocol does not accept this {field}"
        )),
        CloudRefusal::MissingSetting { setting } => {
            RpcError::InvalidParamsDetail(format!("the daemon does not configure {setting}"))
        }
        CloudRefusal::InvalidSetting { setting } => {
            RpcError::InvalidParamsDetail(format!("the daemon's {setting} is invalid"))
        }
        CloudRefusal::OriginRepository { reason } => {
            RpcError::InvalidParamsDetail(reason.to_owned())
        }
        CloudRefusal::SubmitAttemptsExhausted { attempts } => RpcError::InvalidParamsDetail(
            format!("the cloud did not accept the submit in {attempts} attempts"),
        ),
        CloudRefusal::SubmitRejected { .. } => {
            RpcError::InvalidParamsDetail("the cloud refused the submit".to_owned())
        }
        CloudRefusal::BundleRefused { detail } => RpcError::InvalidParamsDetail(detail),
        CloudRefusal::AwaitingSettlement => {
            RpcError::InvalidParamsDetail(execution_guard::AWAITING_SETTLEMENT.to_owned())
        }
        CloudRefusal::GithubNotConnected => {
            RpcError::InvalidParamsDetail("github_not_connected".to_owned())
        }
        CloudRefusal::GithubAuthorizationExpired => {
            RpcError::InvalidParamsDetail("github_authorization_expired".to_owned())
        }
        CloudRefusal::GithubSourceOff => {
            RpcError::InvalidParamsDetail("github_source_off".to_owned())
        }
        CloudRefusal::GithubUnreachable => {
            RpcError::InvalidParamsDetail("github_unreachable".to_owned())
        }
        CloudRefusal::ReviewOnlyGitHubReference => RpcError::InvalidParamsDetail(
            "GitHub reference runs for ordinary cloud tasks can open pull requests. Use an already permitted source bundle or run the task locally for review.".to_owned(),
        ),
        CloudRefusal::RepairBackendUnavailable => {
            RpcError::InvalidParamsDetail("cloud_repair_backend_unavailable".to_owned())
        }
        CloudRefusal::RepairPaused => RpcError::InvalidParamsDetail("cloud_repair_paused".to_owned()),
        CloudRefusal::SignInRequired => RpcError::InvalidParamsDetail(SIGN_IN_REQUIRED.to_owned()),
    }
}

impl DaemonApi {
    /// The guard a cloud task passes before anything is written for it (DPES-882), in the approved
    /// order: protocol, then authority, then one free slot in the queue. Refusals are returned, not stored.
    pub(super) fn cloud_admission(
        &self,
        project_id: &str,
        kind: TaskKind,
        agent: &str,
        selection: Option<&ModelSelection>,
    ) -> Result<(), RpcError> {
        self.cloud_permission(project_id, kind, agent, selection)?;
        self.cloud_queue_room(1)
    }

    /// Protocol, then authority: the refusals no capacity cures (DPES-882). A replacement runs this
    /// for each cloud task it makes, before its batch is written; the queue room is checked in the store.
    pub(super) fn cloud_permission(
        &self,
        project_id: &str,
        kind: TaskKind,
        agent: &str,
        selection: Option<&ModelSelection>,
    ) -> Result<(), RpcError> {
        let protocol = CloudProtocol {
            harnesses: &orchestrator_core::contract::CLOUD_HARNESSES,
            models: &orchestrator_core::contract::CLOUD_MODELS,
            thinking: &orchestrator_core::contract::CLOUD_THINKING_LEVELS,
        };
        execution_guard::admission_contract(
            agent,
            selection.and_then(|selection| selection.model.as_deref()),
            selection.and_then(|selection| selection.effort.as_deref()),
            &protocol,
        )
        .map_err(cloud_refusal)?;
        self.cloud_grant(project_id, kind)
    }

    /// Authority: the grant the task's project and kind earn from its current defaults (DPES-882 decision 001).
    pub(super) fn cloud_grant(&self, project_id: &str, kind: TaskKind) -> Result<(), RpcError> {
        let granted = envelope_for(&self.store, Some(project_id), kind)
            .map_err(map_store_error)?
            .execution_grants(ExecutionTarget::Cloud);
        execution_guard::admission_authority(granted).map_err(cloud_refusal)
    }

    /// Capacity: room in the queue for `incoming` more cloud tasks under the effective bound (DPES-882).
    pub(super) fn cloud_queue_room(&self, incoming: usize) -> Result<(), RpcError> {
        let limit = self.config.cloud_caps.max_queued;
        let queued = self
            .store
            .count_cloud_tasks(TaskState::Queued, limit)
            .map_err(map_store_error)?;
        execution_guard::admission_capacity(queued, incoming, limit).map_err(cloud_refusal)
    }

    /// A user's cancel of a running placed task (DPES-1296). Its run is cancelled in the cloud, and the reconciler settles
    /// the task as Cancelled. Returns false when the task is not a placed running task with a run.
    pub(super) fn cancel_placed_task(&self, task_id: &str) -> Result<bool, RpcError> {
        self.cancel_placed_task_with(task_id, || connect(&self.config.cloud))
    }

    /// [`Self::cancel_placed_task`] over any canceller. `connect` runs only once the task has a run to cancel
    /// (DPES-1296).
    pub(super) fn cancel_placed_task_with<C: RunCancel>(
        &self,
        task_id: &str,
        connect: impl FnOnce() -> Result<C, RpcError>,
    ) -> Result<bool, RpcError> {
        let Some(run_id) = self
            .store
            .request_placed_run_cancel(task_id)
            .map_err(map_store_error)?
        else {
            return Ok(false);
        };
        let canceller = connect()?;
        cancel_run_with(&canceller, &run_id)?;
        Ok(true)
    }

    /// Capacity for one more run: a run slot must be free, and uploads in flight count as taken, as the
    /// dispatcher counts them (DPES-882 dispatch step 2).
    fn cloud_run_room(&self) -> Result<(), RpcError> {
        let limit = self.config.cloud_caps.max_concurrent;
        let running = self
            .store
            .count_cloud_tasks(TaskState::Running, limit)
            .map_err(map_store_error)?;
        let taken = running + uploads_in_flight(&self.config.cloud_uploads);
        execution_guard::run_slot(taken, limit).map_err(cloud_refusal)
    }

    /// The uploads lock a commit that cancels `tasks` holds from its claim check to the commit (DPES-882). A cloud
    /// task that is created or queued refuses the commit while an upload holds its claim. Holding the lock keeps any
    /// claim from being taken until the commit is done, and a claim taken after it re-reads the task and finds it
    /// cancelled. Local tasks take no lock.
    pub(super) fn cloud_cancel_guard<'a, 't>(
        &'a self,
        tasks: impl IntoIterator<Item = &'t TaskRecord>,
    ) -> Result<Option<MutexGuard<'a, BTreeSet<String>>>, RpcError> {
        let active: Vec<&str> = tasks
            .into_iter()
            .filter(|task| matches!(task.state, TaskState::Created | TaskState::Queued))
            .map(|task| task.contract.id.as_str())
            .collect();
        if active.is_empty() {
            return Ok(None);
        }
        let uploads = self
            .config
            .cloud_uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if active.iter().any(|id| uploads.contains(*id)) {
            return Err(cloud_refusal(CloudRefusal::UploadInFlight));
        }
        for task_id in active {
            if self
                .store
                .cloud_request_uuid(task_id)
                .map_err(map_store_error)?
                .is_some()
                && self
                    .store
                    .cloud_outcome_unknown(task_id)
                    .map_err(map_store_error)?
            {
                return Err(cloud_refusal(CloudRefusal::AwaitingSettlement));
            }
        }
        Ok(Some(uploads))
    }

    /// Whether new dispatch is held for `settings`: the manual pause, or the automatic low-battery pause (DPES-1273).
    pub(super) fn dispatch_held(
        &self,
        settings: &orchestrator_store::OrchestratorSettings,
    ) -> bool {
        self.executor
            .as_ref()
            .map_or(settings.work_paused, |executor| {
                executor.dispatch_hold_for(settings).is_some()
            })
    }

    /// Starts a cloud run for the queued cloud task `request.task_id` (DPES-882 decision 008), the one daemon path
    /// that starts a run a caller names. Its guards run in the dispatcher's order, the task's own checks first.
    /// Nothing is exported or uploaded before the grant, the replay and id checks, the run room and the derived
    /// values have passed.
    pub(super) fn submit_cloud_run_for_task(
        &self,
        request: &SubmitParams,
    ) -> Result<Value, RpcError> {
        self.submit_cloud_run_for_task_with(request, || connect(&self.config.cloud))
    }

    /// [`Self::submit_cloud_run_for_task`] over any uploader. `connect` runs once the grant, slot and settings have
    /// passed, so the GitHub source can be read before the export.
    pub(super) fn submit_cloud_run_for_task_with<U: Uploader>(
        &self,
        request: &SubmitParams,
        connect: impl FnOnce() -> Result<U, RpcError>,
    ) -> Result<Value, RpcError> {
        self.submit_cloud_run_with_prepare(request, connect, prepare_dependencies)
    }

    pub(super) fn submit_cloud_run_with_prepare<U: Uploader>(
        &self,
        request: &SubmitParams,
        connect: impl FnOnce() -> Result<U, RpcError>,
        prepare: impl FnOnce(
            &Derived,
            &[String],
            &Path,
        ) -> Result<Option<DependencyBundle>, LaunchFailure>,
    ) -> Result<Value, RpcError> {
        if let Some(receipt) = self.replayed_task_only_receipt(request)? {
            return Ok(receipt);
        }
        ensure_transfer_configured(&self.config.cloud)?;
        check_request_uuid(request.request_uuid.as_deref()).map_err(cloud_refusal)?;
        let task_id = request.task_id.as_str();
        let supplied = request.request_uuid.as_deref();
        let task = self.task_for_submit(task_id)?;
        if task.contract.execution_target != Some(ExecutionTarget::Cloud) {
            return Err(cloud_refusal(CloudRefusal::InvalidRequest {
                field: "execution_target",
            }));
        }
        self.cloud_grant(&task.contract.project_id, task.contract.kind)?;
        let placement = self
            .store
            .cloud_placement(task_id)
            .map_err(map_store_error)?;
        let receipt = self.replay_or_refuse(&task, supplied)?;
        let saved = if receipt.is_some() {
            None
        } else {
            match stored_replay(&self.store, &self.config.data_dir, task_id)
                .map_err(LaunchFailure::into_rpc)?
            {
                Some(saved) => Some(saved),
                None => placed_orphan_replay(&self.store, &self.config.data_dir, task_id)
                    .map_err(LaunchFailure::into_rpc)?,
            }
        };
        let derived = if let Some(saved) = saved {
            check_replay_supplied(request, &saved).map_err(cloud_refusal)?;
            check_saved_repair(&self.store, task_id, &saved.request)
                .map_err(LaunchFailure::into_rpc)?;
            None
        } else {
            let derived = derive_submit(&self.store, &self.config, &task, placement.as_ref())
                .map_err(LaunchFailure::into_rpc)?;
            check_supplied(request, &derived).map_err(cloud_refusal)?;
            Some(derived)
        };
        if let Some(receipt) = receipt {
            return Ok(receipt);
        }
        // The fast refusal, in the protocol's order. The claim below decides the room again, under the lock.
        self.cloud_run_room()?;
        // Held until this call returns, on every path. The run room, upload bound, and dispatch hold are decided
        // together under the pause and uploads locks so a concurrent pause stops new cloud runs while replays still succeed.
        let _claim = {
            let _pause = self
                .config
                .work_pause_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let settings = self
                .store
                .orchestrator_settings()
                .map_err(map_store_error)?;
            if self.dispatch_held(&settings)
                || self
                    .store
                    .task_in_suspended_workstream(task_id)
                    .map_err(map_store_error)?
            {
                return Err(RpcError::Conflict);
            }
            UploadClaim::take_upload(
                &self.config.cloud_uploads,
                &self.store,
                self.config.cloud_caps.max_concurrent,
                task_id,
            )
            .map_err(LaunchFailure::into_rpc)?
        };
        // A worker may have started the run between the first check and the claim: decide on the record now.
        let task = self.task_for_submit(task_id)?;
        if let Some(receipt) = self.replay_or_refuse(&task, supplied)? {
            return Ok(receipt);
        }
        let candidate = supplied.map_or_else(submit::new_request_id, str::to_owned);
        let caps = self.config.cloud_caps;
        let mut admission_refused = false;
        let started = with_scratch(|scratch| {
            let uploader = connect()?;
            let replay = match stored_replay(&self.store, &self.config.data_dir, task_id)? {
                Some(saved) => Some(saved),
                None => placed_orphan_replay(&self.store, &self.config.data_dir, task_id)?,
            };
            let mut upload = if let Some(replay) = replay {
                if supplied.is_some_and(|sent| Some(sent) != replay.request.request_uuid.as_deref())
                {
                    admission_refused = true;
                    return Err(LaunchFailure::Refused(CloudRefusal::InvalidRequest {
                        field: "request_uuid",
                    }));
                }
                check_replay_supplied(request, &replay).map_err(LaunchFailure::Refused)?;
                check_saved_repair(&self.store, task_id, &replay.request)?;
                replay.request
            } else {
                let derived = derived.ok_or(LaunchFailure::Fault(RpcError::Conflict))?;
                let (source, dependencies) = run_source(
                    &uploader,
                    scratch,
                    &derived,
                    placement.is_some(),
                    caps.source_max_bytes,
                    &self.config.diagnostics,
                    prepare,
                )?;
                let repo = derived.repo.clone();
                let upload = run_request(derived, source, candidate.clone(), dependencies);
                save_replay(&self.config.data_dir, &repo, &upload, None)
                    .map_err(|error| internal("cloud-replay", &error))?
            };
            let request_uuid = upload
                .request_uuid
                .as_deref()
                .ok_or(LaunchFailure::Fault(RpcError::Internal))?;
            let stored = match self.store.ensure_cloud_request(task_id, request_uuid) {
                Ok(stored) => stored,
                Err(error)
                    if matches!(error, StoreError::AlreadyExists(_))
                        || WaitError::of(&error) == Some(WaitError::QuestionOpen) =>
                {
                    admission_refused = true;
                    if self
                        .store
                        .cloud_request_uuid(task_id)
                        .map_err(map_store_error)?
                        .is_none()
                    {
                        remove_replay(&self.config.data_dir, task_id)
                            .map_err(|error| internal("cloud-replay", &error))?;
                    }
                    return Err(if matches!(error, StoreError::AlreadyExists(_)) {
                        LaunchFailure::Refused(CloudRefusal::InvalidRequest {
                            field: "request_uuid",
                        })
                    } else {
                        LaunchFailure::Fault(RpcError::Conflict)
                    });
                }
                Err(error) => return Err(LaunchFailure::Fault(map_store_error(error))),
            };
            if stored != request_uuid || supplied.is_some_and(|sent| sent != stored) {
                admission_refused = true;
                return Err(LaunchFailure::Refused(CloudRefusal::InvalidRequest {
                    field: "request_uuid",
                }));
            }
            check_saved_repair(&self.store, task_id, &upload)?;
            submit_with_retries(
                &self.store,
                &self.config.data_dir,
                task_id,
                &mut upload,
                &uploader,
            )
        })
        .and_then(|answer| {
            let run_id = run_id_of(&answer)?;
            self.config.cloud_dispatch_hold.clear_after_success();
            start_submitted_run(&self.store, &self.config, task_id, run_id)
                .map_err(|error| LaunchFailure::Fault(map_store_error(error)))?;
            // An expired id was rotated during the submit; the reply names the stored id, so a replay matches it.
            let stored = self
                .store
                .cloud_request_uuid(task_id)
                .map_err(|error| LaunchFailure::Fault(map_store_error(error)))?
                .ok_or(LaunchFailure::Fault(RpcError::Internal))?;
            // The status a replay reports too: the recorded state. The service's view is `cloud.status`.
            Ok(run_receipt(
                run_id,
                &stored,
                &receipt_status(TaskState::Running),
            ))
        });
        started.map_err(|failure| {
            if admission_refused {
                return failure.into_rpc();
            }
            let failure = match preserve_unknown_outcome(&self.store, task_id, failure) {
                Ok(failure) => failure,
                Err(error) => return error,
            };
            if !matches!(&failure, LaunchFailure::Refused(refusal) if refusal.retryable()) {
                record_run_failure(&self.store, &self.config.diagnostics, task_id, &failure);
            }
            failure.into_rpc()
        })
    }

    /// The task a submit names. A task that does not exist, or an id no task can have, is refused under its field,
    /// as the protocol refuses a value it does not accept (DPES-882 decision 008).
    fn task_for_submit(&self, task_id: &str) -> Result<TaskRecord, RpcError> {
        match self.store.get(task_id) {
            Ok(task) => Ok(task),
            Err(
                StoreError::NotFound(_)
                | StoreError::RecordNotFound { .. }
                | StoreError::InvalidTaskId(_),
            ) => Err(cloud_refusal(CloudRefusal::InvalidRequest {
                field: "task_id",
            })),
            Err(error) => Err(map_store_error(error)),
        }
    }

    /// A task-only submit whose task already holds a run answers with that run's receipt (DPES-881). It needs no
    /// transfer setting and reads no repository, so it is answered before those checks. The task's target and the
    /// grant still apply, and so does the caller's `request_uuid`. `None` sends the submit on to the full checks.
    fn replayed_task_only_receipt(
        &self,
        request: &SubmitParams,
    ) -> Result<Option<Value>, RpcError> {
        if !request.names_only_the_task() {
            return Ok(None);
        }
        let task_id = request.task_id.as_str();
        let Ok(task) = self.store.get(task_id) else {
            return Ok(None);
        };
        let has_run = matches!(self.store.cloud_run_id(task_id), Ok(Some(_)));
        if task.contract.execution_target != Some(ExecutionTarget::Cloud) || !has_run {
            return Ok(None);
        }
        self.cloud_grant(&task.contract.project_id, task.contract.kind)?;
        self.replay_or_refuse(&task, request.request_uuid.as_deref())
    }

    /// The checks a submit makes before any upload (DPES-882 decision 008). A task whose run exists answers with that
    /// run's receipt when the caller's `request_uuid` is the id the run was made under; any other id, or none, is
    /// refused, since it would not replay. A task with no run must be queued to take one, and a caller's id that
    /// differs from the id the task already holds is refused. `None` says the submit may upload.
    fn replay_or_refuse(
        &self,
        task: &TaskRecord,
        supplied: Option<&str>,
    ) -> Result<Option<Value>, RpcError> {
        let task_id = task.contract.id.as_str();
        let refused = |field: &'static str| cloud_refusal(CloudRefusal::InvalidRequest { field });
        // One read of the task's state and its request row, so the status, the uuid and the run agree (DPES-881).
        let (state, stored, run_id) = self
            .store
            .cloud_submit_snapshot(task_id)
            .map_err(map_store_error)?
            .ok_or_else(|| refused("task_id"))?;
        match (run_id, stored, supplied) {
            // The daemon owns the id (DPES-882 decision 008): a caller that names none gets the id its task holds.
            (Some(run_id), Some(stored), sent)
                if sent.is_none_or(|sent| sent == stored.as_str()) =>
            {
                Ok(Some(run_receipt(&run_id, &stored, &receipt_status(state))))
            }
            (Some(_), _, _) => Err(refused("request_uuid")),
            (None, _, _) if state != TaskState::Queued => Err(refused("task_id")),
            (None, Some(stored), Some(sent)) if sent != stored.as_str() => {
                Err(refused("request_uuid"))
            }
            // No run yet: a caller that names no id resumes under the stored one, which `ensure_cloud_request` keeps.
            (None, _, _) => Ok(None),
        }
    }
}

impl Inner {
    /// Starts an upload worker for each queued cloud task that the free run slots and the upload bound
    /// allow (DPES-882). The tick only claims tasks: the grant, the export and every submit attempt, with
    /// its backoff, run on the worker.
    pub(crate) fn dispatch_cloud_tasks(&self) {
        dispatch_cloud_queue(
            &self.store,
            &self.config,
            &|settings| self.dispatch_hold_for(settings).is_some(),
            &spawn_cloud_worker,
        );
    }

    /// Whether a queued cloud task would start with the battery pause lifted: no dependency, open question or suspended
    /// workstream holds it back, by the rule `dispatch_cloud_queue` applies per task (DPES-1273). Reads the store only,
    /// and counts an unreadable store as work, so the idle check keeps the daemon up.
    pub(crate) fn cloud_work_startable(&self) -> bool {
        let Ok(mut held) = self.store.tasks_with_open_questions() else {
            return true;
        };
        let Ok(suspended) = self.store.tasks_in_suspended_workstreams() else {
            return true;
        };
        held.extend(suspended);
        let Ok(settings) = self.store.orchestrator_settings() else {
            return true;
        };
        let mut after = 0;
        loop {
            let Ok(page) =
                self.store
                    .cloud_task_page(TaskState::Queued, after, CLOUD_DISPATCH_PAGE_SIZE)
            else {
                return true;
            };
            let Some(&(last, _)) = page.last() else {
                return false;
            };
            for (_, task_id) in &page {
                if !matches!(
                    held_back(&self.store, task_id, &held, settings.cloud_overflow_enabled),
                    Ok(true)
                ) {
                    return true;
                }
            }
            after = last;
        }
    }

    /// Claims eligible proposals for the cloud before the local scheduler can launch them.
    pub(crate) fn place_cloud_first(
        &self,
        questions: &BTreeSet<String>,
        suspended: &BTreeSet<String>,
        forced_local: &BTreeSet<String>,
    ) -> BTreeSet<String> {
        let mut placed = BTreeSet::new();
        if !self
            .store
            .orchestrator_settings()
            .is_ok_and(|settings| settings.cloud_first)
            || self.config.cloud_run.is_err()
            || ensure_transfer_configured(&self.config.cloud).is_err()
            || self.config.cloud_dispatch_hold.code() == Some(SIGN_IN_REQUIRED)
        {
            return placed;
        }
        let mut room = self.overflow_room();
        if room == 0 {
            return placed;
        }
        let candidates = match self.store.cloud_first_candidates() {
            Ok(candidates) => candidates,
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_first_unreadable",
                    &[("error", &error.to_string())],
                );
                return placed;
            }
        };
        for task_id in candidates {
            if questions.contains(&task_id)
                || suspended.contains(&task_id)
                || forced_local.contains(&task_id)
            {
                continue;
            }
            let Ok(task) = self.store.get(&task_id) else {
                continue;
            };
            if !matches!(dependencies_ready(&self.store, &task), Ok(true)) {
                continue;
            }
            let project_id = task.contract.project_id.as_str();
            let Ok(project) = self.store.get_project(project_id) else {
                continue;
            };
            if project.is_in_place()
                || !matches!(self.store.project_is_archived(project_id), Ok(false))
            {
                continue;
            }
            let Some(base) = task
                .assignment
                .and_then(|assignment| assignment.base_commit)
            else {
                continue;
            };
            let root = Path::new(&project.root_path);
            if origin_repository_of(root).is_err() {
                self.refuse_overflow(&task_id, "origin_repository");
                continue;
            }
            match commit_on_origin(root, &base) {
                Ok(true) => {}
                Ok(false) => {
                    self.refuse_overflow(&task_id, "base_not_pushed");
                    continue;
                }
                Err(_) => continue,
            }
            match self
                .store
                .place_on_cloud(&task_id, &CloudPlacement::cloud_first(base))
            {
                Ok(true) => {
                    placed.insert(task_id);
                    room -= 1;
                    if room == 0 {
                        break;
                    }
                }
                Ok(false) => {}
                Err(error) => {
                    self.config.diagnostics.error(
                        "cloud",
                        "cloud_first_placement_failed",
                        &[("task_id", &task_id), ("error", &error.to_string())],
                    );
                }
            }
        }
        placed
    }

    /// One overflow pass (DPES-1296), run after the local launches and before cloud dispatch. It advances the dwell
    /// clocks, places the held tasks the cloud can take, and takes back placed tasks once the machine is clear.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn overflow_pass(
        &self,
        now: Instant,
        tasks: &[TaskRecord],
        admission: &[(String, MachineHold)],
        rejections: &[TaskRejection],
        forced: &BTreeSet<String>,
        gate_open: bool,
        github: &dyn Fn() -> Result<GithubSource, CloudRefusal>,
    ) {
        let diag = &self.config.diagnostics;
        let settings = match self.store.orchestrator_settings() {
            Ok(settings) => settings,
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_overflow_unreadable",
                    &[("error", error.to_string().as_str())],
                );
                return;
            }
        };
        let load: Vec<(String, MachineHold)> = rejections
            .iter()
            .filter_map(|rejection| match rejection.reason {
                RejectionReason::LoadGateClosed(hold) => {
                    Some((rejection.task_id.clone(), load_hold(hold)))
                }
                _ => None,
            })
            .collect();
        let others: Vec<TaskRejection> = rejections
            .iter()
            .filter(|rejection| !matches!(rejection.reason, RejectionReason::LoadGateClosed(_)))
            .cloned()
            .collect();
        let ineligible = if admission.is_empty() && load.is_empty() {
            BTreeSet::new()
        } else {
            match self.store.overflow_ineligible_tasks() {
                Ok(ids) => ids,
                Err(error) => {
                    diag.error(
                        "cloud",
                        "cloud_overflow_unreadable",
                        &[("error", error.to_string().as_str())],
                    );
                    return;
                }
            }
        };
        let by_id: HashMap<&str, &TaskRecord> = tasks
            .iter()
            .map(|task| (task.contract.id.as_str(), task))
            .collect();
        let mut consent = HashMap::new();
        let mut sources: HashMap<&str, &'static str> = HashMap::new();
        let mut deferred = Vec::with_capacity(admission.len() + load.len());
        let holds = admission
            .iter()
            .map(|(id, hold)| (id.as_str(), *hold, "admission"))
            .chain(load.iter().map(|(id, hold)| (id.as_str(), *hold, "load")));
        for (task_id, hold, source) in holds {
            let Some(task) = by_id.get(task_id) else {
                continue;
            };
            let facts = self.overflow_facts(task, forced, &ineligible, &mut consent);
            sources.insert(task_id, source);
            deferred.push(Deferral {
                task_id,
                hold,
                facts,
            });
        }
        let room = if self.config.cloud_run.is_ok()
            && ensure_transfer_configured(&self.config.cloud).is_ok()
        {
            self.overflow_room()
        } else {
            0
        };
        let overflow_after = OverflowAfter::new(Duration::from_secs(u64::from(
            settings.cloud_overflow_after_seconds,
        )))
        .unwrap_or_default();
        let candidates = {
            let mut clocks = self.overflow.lock().unwrap_or_else(PoisonError::into_inner);
            overflow_candidates(
                &mut clocks,
                OverflowPass {
                    now,
                    deferred: &deferred,
                    rejections: &others,
                    settings: OverflowSettings {
                        daemon_enabled: settings.cloud_overflow_enabled,
                        overflow_after,
                    },
                    room,
                },
            )
        };
        if !settings.cloud_overflow_enabled {
            self.clear_all_placement_waits();
        }
        for candidate in &candidates {
            let Some(task) = by_id.get(candidate.task_id) else {
                continue;
            };
            let source = sources.get(candidate.task_id).copied().unwrap_or("unknown");
            self.place_overflowed(task, candidate.hold, candidate.held_for, source, github);
        }
        // A pass with no machine hold means the machine would start the task now: a placed task that has no cloud request
        // yet goes back to the local queue, so only a run that exists finishes in the cloud (DPES-1296, D7).
        if gate_open && admission.is_empty() {
            self.take_back_placed();
        }
    }
    /// Places one held task on the cloud after its checks pass. A check that fails for good keeps the task local.
    fn place_overflowed(
        &self,
        task: &TaskRecord,
        hold: MachineHold,
        held_for: Duration,
        source: &str,
        github: &dyn Fn() -> Result<GithubSource, CloudRefusal>,
    ) {
        let diag = &self.config.diagnostics;
        let task_id = task.contract.id.as_str();
        match self.overflow_check(&task.contract.project_id, github) {
            OverflowCheck::Refused(code) => self.refuse_overflow(task_id, code),
            OverflowCheck::Waiting(reason) => self.wait_for_github(task_id, reason),
            OverflowCheck::GithubOff => {
                let _ = self.store.set_placement_wait(task_id, None);
            }
            OverflowCheck::Unreadable(error) => diag.error(
                "cloud",
                "cloud_overflow_unreadable",
                &[("task_id", task_id), ("error", error.as_str())],
            ),
            OverflowCheck::Eligible(base_commit) => {
                let reason = json!({
                    "source": source,
                    "reason_code": hold.cause.as_str(),
                    "observed": hold.observed,
                    "limit": hold.limit,
                    "held_ms": u64::try_from(held_for.as_millis()).unwrap_or(u64::MAX),
                })
                .to_string();
                let placement = CloudPlacement {
                    base_commit,
                    reason_json: reason,
                };
                match self.store.place_on_cloud(task_id, &placement) {
                    Ok(true) => diag.info(
                        "cloud",
                        "cloud_overflow_placed",
                        &[("task_id", task_id), ("reason_code", hold.cause.as_str())],
                    ),
                    Ok(false) => {}
                    Err(error) => diag.error(
                        "cloud",
                        "cloud_overflow_unreadable",
                        &[("task_id", task_id), ("error", error.to_string().as_str())],
                    ),
                }
            }
        }
    }

    /// Keeps a task local for good, journaled with the check that refused it (DPES-1296).
    fn refuse_overflow(&self, task_id: &str, refusal: &'static str) {
        let diag = &self.config.diagnostics;
        match self.store.mark_overflow_ineligible(task_id, refusal) {
            Ok(true) => diag.warn(
                "cloud",
                "cloud_overflow_refused",
                &[("task_id", task_id), ("refusal", refusal)],
            ),
            Ok(false) => {}
            Err(error) => diag.error(
                "cloud",
                "cloud_overflow_unreadable",
                &[("task_id", task_id), ("error", error.to_string().as_str())],
            ),
        }
    }

    /// Records the GitHub connection a queued task waits for, once, so the desktop can ask for it (DPES-1292).
    fn wait_for_github(&self, task_id: &str, reason: &'static str) {
        let diag = &self.config.diagnostics;
        match self.store.set_placement_wait(task_id, Some(reason)) {
            Ok(true) => diag.info(
                "cloud",
                "cloud_overflow_waiting",
                &[("task_id", task_id), ("reason", reason)],
            ),
            Ok(false) => {}
            Err(error) => diag.error(
                "cloud",
                "cloud_overflow_unreadable",
                &[("task_id", task_id), ("error", error.to_string().as_str())],
            ),
        }
    }

    /// Clears every queued placement wait when overflow is disabled.
    fn clear_all_placement_waits(&self) {
        let _ = self.store.clear_placement_waits();
    }
    /// Whether the project's repository can take a placement: origin is a GitHub repository, and the base branch names a
    /// commit that origin holds (DPES-1296). A read that fails is retried on a later pass.
    fn overflow_check(
        &self,
        project_id: &str,
        github: &dyn Fn() -> Result<GithubSource, CloudRefusal>,
    ) -> OverflowCheck {
        let project = match self.store.get_project(project_id) {
            Ok(project) => project,
            Err(error) => return OverflowCheck::Unreadable(error.to_string()),
        };
        let root = Path::new(&project.root_path);
        if origin_repository_of(root).is_err() {
            return OverflowCheck::Refused("origin_repository");
        }
        match github() {
            Ok(GithubSource::Connected) => {}
            Ok(GithubSource::Disconnected) => {
                return OverflowCheck::Waiting("github_not_connected")
            }
            Ok(GithubSource::Off) => return OverflowCheck::GithubOff,
            Err(_) => {
                return OverflowCheck::Unreadable("the GitHub source could not be read".to_owned())
            }
        }
        let base_branch = match self.store.project_defaults(project_id) {
            Ok(defaults) => defaults.and_then(|row| row.base_branch),
            Err(error) => return OverflowCheck::Unreadable(error.to_string()),
        };
        let Ok(refspec) = base_refspec(base_branch.as_deref()) else {
            return OverflowCheck::Refused("base_unresolved");
        };
        let Ok(base_commit) =
            Repository::new(root).and_then(|repository| repository.resolve_base_ref(&refspec))
        else {
            return OverflowCheck::Refused("base_unresolved");
        };
        match commit_on_origin(root, &base_commit) {
            Ok(true) => OverflowCheck::Eligible(base_commit),
            Ok(false) => OverflowCheck::Refused("base_not_pushed"),
            Err(reason) => OverflowCheck::Unreadable(reason.to_owned()),
        }
    }

    /// The owner's GitHub source, read from the non-blocking cache (DPES-1292). When the cache is stale or cold,
    /// triggers an async background refresh so `schedule_pass` never blocks on credential/HTTP timeouts.
    pub(crate) fn github_source(self: &Arc<Self>) -> Result<GithubSource, CloudRefusal> {
        let (cached, needs_refresh) = self.cloud_reconcile.github_source.read_cached();
        if needs_refresh {
            let inner = Arc::clone(self);
            if std::thread::Builder::new()
                .name("cloud-github-source".to_owned())
                .spawn(move || {
                    let result = connect(&inner.config.cloud)
                        .map_err(|_| CloudRefusal::GithubUnreachable)
                        .and_then(|client| github_source_of(client.github_status()));
                    inner.cloud_reconcile.github_source.finish_refresh(result);
                    inner.request_pass();
                })
                .is_err()
            {
                self.cloud_reconcile
                    .github_source
                    .finish_refresh(Err(CloudRefusal::GithubUnreachable));
            }
        }
        cached.ok_or(CloudRefusal::GithubUnreachable)
    }
    /// Returns every placed queued task with no cloud request row to the local queue, a bounded page at a time. A task
    /// a worker holds a claim on is in flight, so its submit owns it (DPES-1296).
    fn take_back_placed(&self) {
        let diag = &self.config.diagnostics;
        let mut after = 0;
        loop {
            let page = match self
                .store
                .unrequested_placed_page(after, CLOUD_DISPATCH_PAGE_SIZE)
            {
                Ok(page) => page,
                Err(error) => {
                    diag.error(
                        "cloud",
                        "cloud_overflow_unreadable",
                        &[("error", error.to_string().as_str())],
                    );
                    return;
                }
            };
            let Some(&(last, _)) = page.last() else {
                return;
            };
            for (_, task_id) in &page {
                let claimed = self
                    .config
                    .cloud_uploads
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(task_id);
                if claimed {
                    continue;
                }
                if let Err(error) = self
                    .store
                    .unplace_from_cloud(task_id, &PlacementRevert::PressureCleared)
                {
                    diag.error(
                        "cloud",
                        "cloud_overflow_unreadable",
                        &[("task_id", task_id), ("error", error.to_string().as_str())],
                    );
                }
            }
            after = last;
        }
    }

    /// The run room a placement may use: the same arithmetic the cloud dispatch uses for its claims (DPES-1296).
    fn overflow_room(&self) -> usize {
        let caps = self.config.cloud_caps;
        let run_room = match self
            .store
            .count_cloud_tasks(TaskState::Running, caps.max_concurrent)
        {
            Ok(running) => upload_budget(
                caps.max_concurrent,
                running,
                uploads_in_flight(&self.config.cloud_uploads),
            ),
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_dispatch_unreadable",
                    &[("error", error.to_string().as_str())],
                );
                return 0;
            }
        };
        let queue_room = match self
            .store
            .count_cloud_tasks(TaskState::Queued, caps.max_queued)
        {
            Ok(queued) => caps.max_queued.saturating_sub(queued),
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_dispatch_unreadable",
                    &[("error", error.to_string().as_str())],
                );
                return 0;
            }
        };
        run_room.min(queue_room)
    }

    /// The facts that keep a held task local whatever its hold (DPES-1296). Project consent and the cloud grant are read
    /// once per project per pass.
    fn overflow_facts(
        &self,
        task: &TaskRecord,
        forced: &BTreeSet<String>,
        ineligible: &BTreeSet<String>,
        consent: &mut HashMap<String, bool>,
    ) -> TaskFacts {
        let allowed = *consent
            .entry(task.contract.project_id.clone())
            .or_insert_with(|| self.project_allows_overflow(&task.contract.project_id));
        let has_consent = task.contract.cloud_overflow.is_some();
        TaskFacts {
            forced_local: forced.contains(&task.contract.id),
            overflow_ineligible: ineligible.contains(&task.contract.id),
            waiting: task.state == TaskState::Waiting,
            investigate: task.contract.kind == TaskKind::Investigate,
            local_only: !allowed || !has_consent,
        }
    }

    /// Whether the project consents to overflow and holds the cloud grant for the work overflow runs. An unreadable
    /// setting keeps the project local.
    fn project_allows_overflow(&self, project_id: &str) -> bool {
        let diag = &self.config.diagnostics;
        match self.store.cloud_overflow(project_id) {
            Ok(true) => {}
            Ok(false) => return false,
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_overflow_unreadable",
                    &[
                        ("project_id", project_id),
                        ("error", error.to_string().as_str()),
                    ],
                );
                return false;
            }
        }
        match envelope_for(&self.store, Some(project_id), TaskKind::Implement) {
            Ok(envelope) => envelope.execution_grants(ExecutionTarget::Cloud),
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_overflow_unreadable",
                    &[
                        ("project_id", project_id),
                        ("error", format!("{error:?}").as_str()),
                    ],
                );
                false
            }
        }
    }
}

/// The thread a cloud worker runs on. Its name is what an operator sees in a thread dump.
pub(super) fn spawn_cloud_worker(
    work: Box<dyn FnOnce() + Send>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("cloud-submit".to_owned())
        .spawn(work)
}

/// One dispatch pass over the queued cloud tasks, starting their workers through `spawn` (DPES-882).
pub(super) fn dispatch_cloud_queue(
    store: &Arc<SqliteStore>,
    config: &ExecutorConfig,
    dispatch_held: &dyn Fn(&orchestrator_store::OrchestratorSettings) -> bool,
    spawn: &dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>,
) {
    let caps = config.cloud_caps;
    let diag = &config.diagnostics;
    if let Err(error) = cleanup_replays(store, config) {
        diag.warn(
            "cloud",
            "cloud_replay_cleanup_failed",
            &[("error", &error.to_string())],
        );
    }
    // A finished task is never queued again, so its request row is released: one bounded page per tick (DPES-881).
    if let Err(error) = store.release_finished_cloud_requests(CLOUD_REQUEST_SWEEP_PAGE) {
        diag.error(
            "cloud",
            "cloud_request_release_failed",
            &[("error", &error.to_string())],
        );
    }
    let running = match store.count_cloud_tasks(TaskState::Running, caps.max_concurrent) {
        Ok(running) => running,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_dispatch_unreadable",
                &[("error", &error.to_string())],
            );
            return;
        }
    };
    let budget = upload_budget(
        caps.max_concurrent,
        running,
        uploads_in_flight(&config.cloud_uploads),
    );
    if budget == 0 || config.cloud_dispatch_hold.is_backing_off() {
        return;
    }
    // Read once per pass, as the scheduler reads them: the store has no per-task question or
    // workstream read to use per candidate.
    let held = match store.tasks_with_open_questions().and_then(|mut held| {
        held.extend(store.tasks_in_suspended_workstreams()?);
        Ok(held)
    }) {
        Ok(held) => held,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_dispatch_unreadable",
                &[("error", &error.to_string())],
            );
            return;
        }
    };
    let overflow_enabled = match store.orchestrator_settings() {
        Ok(settings) => settings.cloud_overflow_enabled,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_dispatch_unreadable",
                &[("error", &error.to_string())],
            );
            return;
        }
    };
    let mut started = 0;
    let mut after = 0;
    loop {
        let page = match store.cloud_task_page(TaskState::Queued, after, CLOUD_DISPATCH_PAGE_SIZE) {
            Ok(page) => page,
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_dispatch_unreadable",
                    &[("error", &error.to_string())],
                );
                return;
            }
        };
        let Some(&(last, _)) = page.last() else {
            return;
        };
        for (_, task_id) in page {
            if started == budget {
                return;
            }
            // A task the scheduler holds back (a dependency not succeeded, an open question or a
            // suspended workstream) stays queued, and the pass goes on past it.
            if config.cloud_dispatch_hold.repair_is_backing_off()
                && store
                    .cloud_pr_repair(&task_id)
                    .is_ok_and(|repair| repair.is_some())
            {
                continue;
            }
            let outcome = match held_back(store, &task_id, &held, overflow_enabled) {
                Ok(true) => continue,
                Ok(false) => start_cloud_upload(store, config, &task_id, spawn, dispatch_held),
                Err(error) => Err(LaunchFailure::from(error)),
            };
            match outcome {
                // The worker is detached: the claim it holds, not its handle, is what the next tick reads.
                Ok(Some(_worker)) => started += 1,
                // A worker that did not start means the spawn is failing: the tick stops here, so it cannot
                // page through the queue making claims it drops.
                Ok(None) => return,
                // A claim already holds this task, so its outcome is for a later tick to read.
                Err(LaunchFailure::Refused(CloudRefusal::UploadInFlight)) => {}
                // A retryable refusal waits for a later pass: the run room, the upload bound, or the launch the
                // reconciler lifts (DPES-882 Part B). Any other refusal is one this task cannot outlive: it fails,
                // journaled with its reason. The pass ends either way, so a long queue costs one refusal per pass,
                // never a walk of every task.
                Err(failure @ LaunchFailure::Refused(_)) => {
                    if !matches!(&failure, LaunchFailure::Refused(refusal) if refusal.retryable()) {
                        record_run_failure(store, diag, &task_id, &failure);
                    }
                    return;
                }
                Err(LaunchFailure::Fault(error)) => {
                    diag.error(
                        "cloud",
                        "cloud_dispatch_unreadable",
                        &[("error", &format!("{error:?}"))],
                    );
                    return;
                }
            }
        }
        after = last;
    }
}

/// Whether the scheduler would hold the queued cloud task `task_id` back (DPES-882): a dependency has not succeeded,
/// or the task is in `held` (an open question or a suspended workstream). A dependency the store does not hold
/// counts as not succeeded. While the overflow switch is off, a placed task with no cloud request waits too, so a
/// placement made before the switch went off starts no run after it (DPES-1296).
fn held_back(
    store: &SqliteStore,
    task_id: &str,
    held: &BTreeSet<String>,
    overflow_enabled: bool,
) -> Result<bool, RpcError> {
    let task = store.get(task_id).map_err(map_store_error)?;
    if held.contains(task_id) || (!overflow_enabled && unrequested_placement(store, task_id)?) {
        return Ok(true);
    }
    dependencies_ready(store, &task).map(|ready| !ready)
}

fn dependencies_ready(store: &SqliteStore, task: &TaskRecord) -> Result<bool, RpcError> {
    for dependency in &task.contract.dependencies {
        match store.get(dependency) {
            Ok(record) if record.state == TaskState::Succeeded => {}
            Ok(_) | Err(StoreError::NotFound(_)) | Err(StoreError::InvalidTaskId(_)) => {
                return Ok(false)
            }
            Err(error) => return Err(map_store_error(error)),
        }
    }
    Ok(true)
}

/// Whether a load-based placement has no cloud request row yet.
fn unrequested_placement(store: &SqliteStore, task_id: &str) -> Result<bool, RpcError> {
    match store.cloud_placement(task_id).map_err(map_store_error)? {
        Some(placement) if !placement.is_cloud_first() => {}
        _ => return Ok(false),
    }
    Ok(store
        .cloud_request_uuid(task_id)
        .map_err(map_store_error)?
        .is_none())
}

/// Starts the worker that submits `task_id`, unless the run room or a claim refuses it (DPES-882). The worker's
/// handle is returned so a caller can wait for it; the dispatcher drops it, which detaches the worker. A worker that
/// cannot start drops its claim with the closure, so nothing stays held.
pub(super) fn start_cloud_upload(
    store: &Arc<SqliteStore>,
    config: &ExecutorConfig,
    task_id: &str,
    spawn: &dyn Fn(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>,
    dispatch_held: &dyn Fn(&orchestrator_store::OrchestratorSettings) -> bool,
) -> Result<Option<JoinHandle<()>>, LaunchFailure> {
    let claim = {
        let _pause = config
            .work_pause_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match store.orchestrator_settings() {
            Ok(settings) if dispatch_held(&settings) => return Ok(None),
            Ok(_) => {}
            Err(error) => return Err(LaunchFailure::Fault(map_store_error(error))),
        }
        // Read again under the gate: the workstream may have been suspended since the pass read
        // its holds. Like a pause, this ends the tick; the next pass skips the task.
        match store.task_in_suspended_workstream(task_id) {
            Ok(true) => return Ok(None),
            Ok(false) => {}
            Err(error) => return Err(LaunchFailure::Fault(map_store_error(error))),
        }
        UploadClaim::take_upload(
            &config.cloud_uploads,
            store,
            config.cloud_caps.max_concurrent,
            task_id,
        )?
    };
    let worker_store = Arc::clone(store);
    let worker_config = config.clone();
    let work = Box::new(move || {
        // Takes the whole claim into the worker, so it is released when the worker returns.
        let claim = claim;
        submit_cloud_run(&worker_store, &worker_config, &claim.task_id);
    });
    match spawn(work) {
        Ok(worker) => Ok(Some(worker)),
        Err(error) => {
            config.diagnostics.error(
                "cloud",
                "cloud_worker_unstarted",
                &[("error", &error.to_string())],
            );
            Ok(None)
        }
    }
}

/// Where a launch uploads, and how it waits between submit attempts: the cloud client and the thread in
/// production, a recording fake in tests (DPES-882).
pub(super) trait Uploader {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError>;
    /// The owner's GitHub grant as the controller reports it (DPES-1292).
    fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError>;

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

impl Uploader for Client {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError> {
        submit::submit(self, request)
    }

    fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
        Client::github_status(self)
    }
}

/// Cancels a run in the cloud. The production canceller is the cloud client; a test records the call (DPES-1296).
pub(super) trait RunCancel {
    fn cancel(&self, run_id: &str) -> Result<Value, CloudError>;
}

impl RunCancel for Client {
    fn cancel(&self, run_id: &str) -> Result<Value, CloudError> {
        submit::cancel(self, run_id)
    }
}

/// Asks `canceller` to cancel `run_id`, mapping its refusal to the IPC answer.
pub(super) fn cancel_run_with<C: RunCancel>(canceller: &C, run_id: &str) -> Result<(), RpcError> {
    canceller.cancel(run_id).map(|_| ()).map_err(cloud_error)
}

/// The machine hold a closed load gate names: the meter that closed it, with its mean and limit (DPES-1296).
fn load_hold(hold: LoadHold) -> MachineHold {
    let cause = match hold.meter {
        LoadMeter::Cpu => OverflowCause::CpuOverThreshold,
        LoadMeter::Memory => OverflowCause::MemoryOverThreshold,
        LoadMeter::Disk => OverflowCause::DiskOverThreshold,
    };
    MachineHold {
        cause,
        observed: f64::from(hold.mean_percent),
        limit: f64::from(hold.limit_percent),
    }
}

/// What a placement check found for a held task's project (DPES-1296).
enum OverflowCheck {
    /// The pushed base commit the cloud clones.
    Eligible(String),
    /// A fact about the repository that keeps the task local for good.
    Refused(&'static str),
    /// A read that failed: the task is checked again on a later pass.
    Unreadable(String),
    /// The owner has no GitHub grant. The task waits for a connection, and a later pass checks again.
    Waiting(&'static str),
    /// The controller has GitHub switched off, so overflow does not place the task.
    GithubOff,
}

/// Whether `commit` is reachable from a remote-tracking ref of `origin`, so it is pushed as far as this checkout last
/// fetched (DPES-1296). The cloud's own `commit_not_found` refusal stays the authority.
fn commit_on_origin(root: &Path, commit: &str) -> Result<bool, &'static str> {
    let mut command = std::process::Command::new("git");
    command.arg("-C").arg(root).args([
        "for-each-ref",
        "--count=1",
        "--format=%(refname)",
        "--contains",
        commit,
        "refs/remotes/origin/",
    ]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command
        .output()
        .map_err(|_| "the project repository could not be read")?;
    if !output.status.success() {
        return Err("the base commit could not be checked on origin");
    }
    Ok(!output.stdout.is_empty())
}

/// The wire code of a refusal, as the store journals it when it reverts a placement (DPES-1296).
fn refusal_code(refusal: &CloudRefusal) -> &'static str {
    match refusal {
        CloudRefusal::Unauthorized => "unauthorized",
        CloudRefusal::QueueFull { .. } => "queue_full",
        CloudRefusal::BatchTooLarge { .. } => "batch_too_large",
        CloudRefusal::ConcurrencyFull { .. } => "concurrency_full",
        CloudRefusal::UploadInFlight => "upload_in_flight",
        CloudRefusal::SourceTooLarge { .. } => "source_too_large",
        CloudRefusal::InvalidRequest { .. } => "invalid_request",
        CloudRefusal::MissingSetting { .. } => "missing_setting",
        CloudRefusal::InvalidSetting { .. } => "invalid_setting",
        CloudRefusal::OriginRepository { .. } => "origin_repository",
        CloudRefusal::SubmitAttemptsExhausted { .. } => "submit_attempts_exhausted",
        CloudRefusal::SubmitRejected { .. } => "submit_rejected",
        CloudRefusal::BundleRefused { .. } => "bundle_refused",
        CloudRefusal::AwaitingSettlement => "awaiting_settlement",
        CloudRefusal::GithubNotConnected => "github_not_connected",
        CloudRefusal::GithubAuthorizationExpired => "github_authorization_expired",
        CloudRefusal::GithubSourceOff => "github_source_off",
        CloudRefusal::GithubUnreachable => "github_unreachable",
        CloudRefusal::ReviewOnlyGitHubReference => "review_only_github_reference",
        CloudRefusal::RepairBackendUnavailable => "cloud_repair_backend_unavailable",
        CloudRefusal::RepairPaused => "cloud_repair_paused",
        CloudRefusal::SignInRequired => SIGN_IN_REQUIRED,
    }
}

fn repair_wait_reason(refusal: &CloudRefusal) -> Option<&'static str> {
    match refusal {
        CloudRefusal::GithubNotConnected | CloudRefusal::GithubAuthorizationExpired => {
            Some("Connect GitHub to resume the cloud repair")
        }
        CloudRefusal::GithubSourceOff | CloudRefusal::RepairBackendUnavailable => {
            Some("The cloud service does not offer audited PR repairs")
        }
        CloudRefusal::RepairPaused => Some("Turn on Cloud First and autonomous actions to resume"),
        CloudRefusal::GithubUnreachable => Some("The cloud service or GitHub could not be reached"),
        CloudRefusal::SignInRequired => Some("Sign in to the cloud service to resume the repair"),
        _ => None,
    }
}

/// The wait code of a refusal that waits for the owner's GitHub connection, or `None` for any other refusal.
fn github_wait_code(refusal: &CloudRefusal) -> Option<&'static str> {
    match refusal {
        CloudRefusal::GithubNotConnected => Some("github_not_connected"),
        CloudRefusal::GithubAuthorizationExpired => Some("github_authorization_expired"),
        _ => None,
    }
}

/// Reverts a placed task that the cloud refused before any run existed, so it stays queued and local (DPES-1296).
/// Returns false when nothing was reverted, and the caller then fails the task like any other launch failure.
fn revert_refused_overflow(
    store: &SqliteStore,
    diag: &orchestrator_diagnostics::Diagnostics,
    task_id: &str,
    refusal: &CloudRefusal,
) -> bool {
    if matches!(refusal, CloudRefusal::AwaitingSettlement) {
        return false;
    }
    let code = refusal_code(refusal);
    let reverted = match github_wait_code(refusal) {
        Some(reason) => store.revert_placement_waiting_for_github(task_id, reason),
        None => store.revert_refused_placement(task_id, code),
    };
    match reverted {
        Ok(true) => {
            diag.warn(
                "cloud",
                "cloud_overflow_reverted",
                &[("task_id", task_id), ("refusal", code)],
            );
            true
        }
        Ok(false) => false,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_overflow_unreadable",
                &[("task_id", task_id), ("error", error.to_string().as_str())],
            );
            false
        }
    }
}

/// A task's claim, held by its worker until the worker returns. Dropping it releases the claim, so a worker that
/// never starts releases it too (DPES-882). An upload claim is taken through `take_upload`, which holds the run room
/// and the bound.
pub(super) struct UploadClaim {
    uploads: Arc<Mutex<BTreeSet<String>>>,
    task_id: String,
}

impl UploadClaim {
    /// Claims `task_id` for an upload, or refuses. The run room and the upload bound are decided together under the
    /// uploads lock, and the store's running count is read under it too: a run the store has started and a claim not
    /// yet released are each counted, so two paths cannot both take the last free run slot (DPES-882). A refused take
    /// holds nothing.
    pub(super) fn take_upload(
        uploads: &Arc<Mutex<BTreeSet<String>>>,
        store: &SqliteStore,
        max_concurrent: usize,
        task_id: &str,
    ) -> Result<Self, LaunchFailure> {
        let mut held = uploads.lock().unwrap_or_else(PoisonError::into_inner);
        let running = store
            .count_cloud_tasks(TaskState::Running, max_concurrent)
            .map_err(|error| LaunchFailure::Fault(map_store_error(error)))?;
        execution_guard::run_slot(running + held.len(), max_concurrent)
            .map_err(LaunchFailure::Refused)?;
        execution_guard::upload_slot(held.contains(task_id), held.len(), CLOUD_SUBMIT_CONCURRENCY)
            .map_err(LaunchFailure::Refused)?;
        held.insert(task_id.to_owned());
        Ok(Self {
            uploads: Arc::clone(uploads),
            task_id: task_id.to_owned(),
        })
    }

    /// Claims `task_id` in `claims` for a worker, or returns `None` when another worker holds it
    /// (DPES-882). Dropping the claim releases it.
    pub(super) fn take(claims: &Arc<Mutex<BTreeSet<String>>>, task_id: &str) -> Option<Self> {
        let mut held = claims.lock().unwrap_or_else(PoisonError::into_inner);
        if !held.insert(task_id.to_owned()) {
            return None;
        }
        Some(Self {
            uploads: Arc::clone(claims),
            task_id: task_id.to_owned(),
        })
    }
}

impl Drop for UploadClaim {
    fn drop(&mut self) {
        self.uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.task_id);
    }
}

/// The upload slots a dispatch pass may fill: the free run slots, with uploads in flight counted as taken,
/// capped by the uploads still allowed in flight (DPES-882).
fn upload_budget(max_concurrent: usize, running: usize, in_flight: usize) -> usize {
    max_concurrent
        .saturating_sub(running + in_flight)
        .min(CLOUD_SUBMIT_CONCURRENCY.saturating_sub(in_flight))
}

/// Uploads in flight: the claims their holders have not released.
fn uploads_in_flight(uploads: &Mutex<BTreeSet<String>>) -> usize {
    uploads.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Why a launch did not start a run: a refusal the task fails with, or a fault that is not one.
#[derive(Debug)]
pub(super) enum LaunchFailure {
    Refused(CloudRefusal),
    Fault(RpcError),
}

impl From<RpcError> for LaunchFailure {
    fn from(error: RpcError) -> Self {
        Self::Fault(error)
    }
}

impl LaunchFailure {
    /// The reason the task's failure event journals.
    fn reason(&self) -> String {
        match self {
            Self::Refused(CloudRefusal::AwaitingSettlement) => {
                execution_guard::AWAITING_SETTLEMENT.to_owned()
            }
            Self::Refused(refusal) => format!("{refusal:?}"),
            Self::Fault(error) => format!("{error:?}"),
        }
    }

    /// The IPC answer to a failure: a refusal as its typed answer, a fault as itself.
    fn into_rpc(self) -> RpcError {
        match self {
            Self::Refused(refusal) => cloud_refusal(refusal),
            Self::Fault(error) => error,
        }
    }
}

/// Dispatches one queued cloud task (DPES-882), the dispatcher's path to a run. Order: the grant
/// is re-checked (revoked: cancelled, nothing uploaded); a run slot must be free (none free: the task
/// stays queued); then the launch, which starts the run or fails the task with its typed reason.
pub(crate) fn submit_cloud_run(store: &SqliteStore, config: &ExecutorConfig, task_id: &str) {
    submit_cloud_run_with(store, config, task_id, || connect(&config.cloud));
}

/// [`submit_cloud_run`] over any uploader. `connect` runs once the grant, slot and settings have passed, so the GitHub
/// source can be read before the export.
pub(super) fn submit_cloud_run_with<U: Uploader>(
    store: &SqliteStore,
    config: &ExecutorConfig,
    task_id: &str,
    connect: impl FnOnce() -> Result<U, RpcError>,
) {
    let diag = &config.diagnostics;
    let caps = config.cloud_caps;
    let task = match store.get(task_id) {
        Ok(task) => task,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_task_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return;
        }
    };

    // A task another path has started or cancelled since it was queued, or one not targeted at cloud, is not this
    // worker's to submit. Nothing is exported or uploaded for it. A placed task is targeted at cloud by its placement.
    let placement = match store.cloud_placement(task_id) {
        Ok(placement) => placement,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_task_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return;
        }
    };
    if task.state != TaskState::Queued
        || (placement.is_none() && task.contract.execution_target != Some(ExecutionTarget::Cloud))
    {
        return;
    }

    let granted = match envelope_for(
        store,
        Some(task.contract.project_id.as_str()),
        task.contract.kind,
    ) {
        Ok(envelope) => envelope.execution_grants(ExecutionTarget::Cloud),
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_grant_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return;
        }
    };
    let running = match store.count_cloud_tasks(TaskState::Running, caps.max_concurrent) {
        Ok(running) => running,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_dispatch_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return;
        }
    };
    match execution_guard::dispatch_gate(granted, running, caps.max_concurrent) {
        DispatchGate::Revoked => {
            match store.cloud_request_uuid(task_id) {
                Ok(Some(_)) if !matches!(store.cloud_outcome_unknown(task_id), Ok(false)) => return,
                Err(error) => {
                    diag.error(
                        "cloud",
                        "cloud_request_unreadable",
                        &[("task_id", task_id), ("error", &error.to_string())],
                    );
                    return;
                }
                _ => {}
            }
            // A placed task returns to the local queue: the cloud may no longer run it (DPES-1296).
            let outcome = if placement.is_some() {
                store
                    .unplace_from_cloud(task_id, &PlacementRevert::PressureCleared)
                    .map(|_| ())
            } else {
                let reason = format!("{:?}", CloudRefusal::Unauthorized);
                store.cancel_cloud_task(task_id, &reason).map(|_| ())
            };
            if let Err(error) = outcome {
                diag.error(
                    "cloud",
                    "cloud_cancel_failed",
                    &[("task_id", task_id), ("error", &error.to_string())],
                );
            }
            return;
        }
        DispatchGate::Wait(_) => return,
        DispatchGate::Proceed => {}
    }
    let cloud_first = placement
        .as_ref()
        .is_some_and(CloudPlacement::is_cloud_first);
    let sign_in_revision = config.cloud_dispatch_hold.sign_in_revision();
    let repair = match store.cloud_pr_repair(task_id) {
        Ok(repair) => repair,
        Err(error) => {
            diag.error(
                "cloud",
                "cloud_repair_unreadable",
                &[("task_id", task_id), ("error", &error.to_string())],
            );
            return;
        }
    };
    let launched = match launch(store, config, task_id, &task, placement.as_ref(), connect) {
        Err(failure) => match preserve_unknown_outcome(store, task_id, failure) {
            Ok(failure) => Err(failure),
            Err(error) => {
                diag.error(
                    "cloud",
                    "cloud_task_unreadable",
                    &[("task_id", task_id), ("error", &format!("{error:?}"))],
                );
                return;
            }
        },
        answer => answer,
    };
    let failure = match launched {
        Ok(None) => {
            config.cloud_dispatch_hold.clear();
            return;
        }
        Ok(Some(run_id)) => {
            config.cloud_dispatch_hold.clear_after_success();
            match start_submitted_run(store, config, task_id, &run_id) {
                Ok(_) => {
                    if let Some(repair) = &repair {
                        config.cloud_dispatch_hold.clear_repair();
                        if let Err(error) =
                            store.set_cloud_pr_repair_admission_hold(&repair.parent_id, None)
                        {
                            diag.warn(
                                "cloud",
                                "cloud_repair_hold_unrecorded",
                                &[("task_id", task_id), ("error", &error.to_string())],
                            );
                        }
                    }
                    return;
                }
                Err(error) => match preserve_unknown_outcome(
                    store,
                    task_id,
                    LaunchFailure::Fault(map_store_error(error)),
                ) {
                    Ok(failure) => failure,
                    Err(error) => {
                        diag.error(
                            "cloud",
                            "cloud_task_unreadable",
                            &[("task_id", task_id), ("error", &format!("{error:?}"))],
                        );
                        return;
                    }
                },
            }
        }
        Err(LaunchFailure::Refused(refusal))
            if repair.is_some() && repair_wait_reason(&refusal).is_some() =>
        {
            if let (Some(repair), Some(reason)) = (&repair, repair_wait_reason(&refusal)) {
                let code = refusal_code(&refusal);
                config.cloud_dispatch_hold.record_repair(code);
                if let Err(error) =
                    store.set_cloud_pr_repair_admission_hold(&repair.parent_id, Some(reason))
                {
                    diag.warn(
                        "cloud",
                        "cloud_repair_hold_unrecorded",
                        &[("task_id", task_id), ("error", &error.to_string())],
                    );
                }
                diag.info(
                    "cloud",
                    "cloud_repair_waiting",
                    &[("task_id", task_id), ("reason", code)],
                );
            }
            return;
        }
        Err(LaunchFailure::Refused(refusal)) if refusal.retryable() && !cloud_first => {
            if matches!(
                refusal,
                CloudRefusal::SignInRequired | CloudRefusal::GithubUnreachable
            ) {
                let code = refusal_code(&refusal);
                if matches!(&refusal, CloudRefusal::SignInRequired) {
                    config
                        .cloud_dispatch_hold
                        .record_sign_in_required_if_revision(sign_in_revision);
                } else {
                    config.cloud_dispatch_hold.record(code);
                }
                diag.warn(
                    "cloud",
                    "cloud_dispatch_deferred",
                    &[("task_id", task_id), ("reason", code)],
                );
            }
            return;
        }
        Err(failure) => failure,
    };
    if cloud_first {
        let fallback = match &failure {
            LaunchFailure::Refused(CloudRefusal::AwaitingSettlement) => Ok(false),
            LaunchFailure::Refused(refusal) => {
                store.revert_refused_placement(task_id, refusal_code(refusal))
            }
            LaunchFailure::Fault(_) => {
                store.revert_refused_placement(task_id, "cloud_preparation_failed")
            }
        };
        if matches!(fallback, Ok(true)) {
            return;
        }
        if matches!(&failure, LaunchFailure::Refused(refusal) if refusal.retryable()) {
            return;
        }
    } else if let LaunchFailure::Refused(refusal) = &failure {
        if placement.is_some() && revert_refused_overflow(store, diag, task_id, refusal) {
            return;
        }
    }
    record_run_failure(store, &config.diagnostics, task_id, &failure);
}

/// Launches the task's run (DPES-882 guard order, after the grant and the run slot): the transfer config, the run
/// settings, the origin repository, the source choice and its export, then the submit under the retry rules. Nothing is
/// uploaded unless every earlier step passes. Returns the run id the service issued.
pub(super) fn launch<U: Uploader>(
    store: &SqliteStore,
    config: &ExecutorConfig,
    task_id: &str,
    task: &TaskRecord,
    placement: Option<&CloudPlacement>,
    connect: impl FnOnce() -> Result<U, RpcError>,
) -> Result<Option<String>, LaunchFailure> {
    ensure_transfer_configured(&config.cloud)?;
    with_scratch(|scratch| {
        let uploader = connect()?;
        let replay = match stored_replay(store, &config.data_dir, task_id)? {
            Some(saved) => Some(saved),
            None => placed_orphan_replay(store, &config.data_dir, task_id)?,
        };
        let mut request = if let Some(replay) = replay {
            check_saved_repair(store, task_id, &replay.request)?;
            replay.request
        } else {
            let derived = derive_submit(store, config, task, placement)?;
            if placement.is_some_and(CloudPlacement::is_cloud_first)
                && !store
                    .record_delivery_repository(task_id, &derived.origin_repository)
                    .map_err(map_store_error)?
            {
                return Err(LaunchFailure::Fault(RpcError::InvalidParamsDetail(
                    "the Cloud First task's origin changed after dispatch was prepared".to_owned(),
                )));
            }
            let (source, dependencies) = run_source(
                &uploader,
                scratch,
                &derived,
                placement.is_some(),
                config.cloud_caps.source_max_bytes,
                &config.diagnostics,
                prepare_dependencies,
            )?;
            let repo = derived.repo.clone();
            let request = run_request(derived, source, submit::new_request_id(), dependencies);
            let generation = store
                .cloud_placement_generation(task_id)
                .map_err(map_store_error)?;
            save_replay(&config.data_dir, &repo, &request, generation)
                .map_err(|error| internal("cloud-replay", &error))?
        };
        let request_uuid = request
            .request_uuid
            .as_deref()
            .ok_or(LaunchFailure::Fault(RpcError::Internal))?;
        let stored = match store.ensure_cloud_request(task_id, request_uuid) {
            Ok(uuid) => uuid,
            Err(error) if WaitError::of(&error) == Some(WaitError::QuestionOpen) => {
                if store
                    .cloud_request_uuid(task_id)
                    .map_err(map_store_error)?
                    .is_none()
                {
                    remove_replay(&config.data_dir, task_id)
                        .map_err(|error| internal("cloud-replay", &error))?;
                }
                return Ok(None);
            }
            Err(error) => return Err(LaunchFailure::Fault(map_store_error(error))),
        };
        if stored != request_uuid {
            return Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement));
        }
        check_saved_repair(store, task_id, &request)?;
        let receipt =
            submit_with_retries(store, &config.data_dir, task_id, &mut request, &uploader)?;
        Ok(Some(run_id_of(&receipt)?.to_owned()))
    })
}

/// Chooses the run's source and exports it into `scratch` (DPES-1292). The owner's GitHub source is read fresh for the
/// choice. A reference exports task text and may prepare a separate dependency object for an explicit run when the
/// operator permits it. A bundle source exports the repository and prepares dependencies as before.
fn run_source<U: Uploader>(
    uploader: &U,
    scratch: &Path,
    derived: &Derived,
    placed: bool,
    source_max_bytes: u64,
    diag: &orchestrator_diagnostics::Diagnostics,
    prepare: impl FnOnce(&Derived, &[String], &Path) -> Result<Option<DependencyBundle>, LaunchFailure>,
) -> Result<(submit::SubmitSource, Option<DependencyBundle>), LaunchFailure> {
    let status = uploader.github_status();
    let repair = matches!(
        derived.publication,
        submit::ReferencePublication::CandidateOnly { .. }
    );
    if repair
        && matches!(&status, Ok(orchestrator_cloud::github::GrantStatus::Connected(grant)) if !grant.candidate_repairs)
    {
        return Err(LaunchFailure::Refused(
            CloudRefusal::RepairBackendUnavailable,
        ));
    }
    let github = github_source_of(status).map_err(LaunchFailure::Refused)?;
    let choice = match choose_source(placed || repair, github).map_err(LaunchFailure::Refused)? {
        SourceChoice::Reference if !placed && !repair => {
            match commit_on_origin(&derived.repo, &derived.commit) {
                Ok(true) => SourceChoice::Reference,
                Ok(false) => SourceChoice::Upload,
                Err(_) => SourceChoice::Upload,
            }
        }
        choice => choice,
    };
    let agent_context =
        super::skills::collect_agent_context(&derived.objective).map_err(|error| {
            LaunchFailure::Refused(CloudRefusal::BundleRefused {
                detail: error.public_detail().to_string(),
            })
        })?;
    if agent_context
        .as_deref()
        .is_some_and(|context| !source::agent_context_is_safe(context))
    {
        return Err(LaunchFailure::Refused(CloudRefusal::BundleRefused {
            detail: "Agent context failed security validation".to_string(),
        }));
    }

    match choice {
        // Do not substitute a repository upload for an authorized GitHub reference.
        SourceChoice::Reference if !repair && derived.delivery != DeliveryPolicy::PullRequest => {
            Err(LaunchFailure::Refused(
                CloudRefusal::ReviewOnlyGitHubReference,
            ))
        }
        SourceChoice::Reference => {
            let tree = match derived.tree.as_deref() {
                Some(tree) => tree.to_vec(),
                None => source::commit_paths(&derived.repo, &derived.commit)
                    .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?,
            };
            let task_file = write_task_file(&derived.objective, scratch)?;
            let export = source::export_reference_with_context(
                &derived.origin_repository,
                &derived.commit,
                &task_file,
                scratch,
                agent_context.as_deref(),
            )
            .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?;
            let source = submit::SubmitSource::Reference {
                repository: derived.origin_repository.clone(),
                export,
                publication: derived.publication.clone(),
            };
            let dependencies = if !placed && !repair && derived.reference_dependencies {
                prepare(derived, &tree, scratch)?
            } else {
                if needs_dependency_bundle(tree.iter().map(String::as_str)) {
                    diag.warn(
                        "cloud",
                        "cloud_bundle_not_sent",
                        &[("reason", "reference_source")],
                    );
                }
                None
            };
            Ok((source, dependencies))
        }
        SourceChoice::Upload => {
            let exported =
                export_run(derived, scratch, source_max_bytes, agent_context.as_deref())?;
            let tree = match derived.tree.as_deref() {
                Some(tree) => tree.to_vec(),
                None => source::commit_paths(&derived.repo, &derived.commit)
                    .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?,
            };
            let dependencies = prepare(derived, &tree, scratch)?;
            Ok((submit::SubmitSource::Bundle(exported), dependencies))
        }
    }
}

/// The values one cloud run is submitted with, derived from its task, the task's project and the daemon's run
/// settings (DPES-882 decision 008). Deriving reads and never writes: nothing is exported or uploaded here.
pub(super) struct Derived {
    /// The project's root: the repository the source is exported from.
    repo: PathBuf,
    /// The task's pinned base commit.
    commit: String,
    /// The files the commit holds, populated during derive when the profile is derived from the tree
    /// and lazily after claim when an explicit profile is configured.
    tree: Option<Vec<String>>,
    objective: String,
    target: String,
    harness: String,
    model: String,
    thinking: String,
    toolchain_profile: String,
    max_runtime_seconds: u64,
    task_id: String,
    workflow_correlation: String,
    origin_repository: String,
    publication: submit::ReferencePublication,
    delivery: DeliveryPolicy,
    reference_dependencies: bool,
    managed_assignment: submit::ManagedAssignment,
    /// The home requester an attributed run names, or none when attribution is off (DPES-741).
    requester: Option<String>,
}

/// Derives the submit values of `task` (DPES-882 decision 008). Launch and `cloud.submit` both derive them here,
/// before any export. The refusals, and their order, are launch's.
fn derive_submit(
    store: &SqliteStore,
    config: &ExecutorConfig,
    task: &TaskRecord,
    placement: Option<&CloudPlacement>,
) -> Result<Derived, LaunchFailure> {
    let repair = authorized_repair(store, &task.contract.id)?;
    let settings = config.cloud_run.as_ref().map_err(|error| {
        LaunchFailure::Refused(match error {
            CloudRunSettingsError::Missing(setting) => CloudRefusal::MissingSetting { setting },
            CloudRunSettingsError::Invalid(setting) => CloudRefusal::InvalidSetting { setting },
        })
    })?;
    let project = store
        .get_project(&task.contract.project_id)
        .map_err(|error| LaunchFailure::Fault(map_store_error(error)))?;
    let origin_repository = origin_repository_of(Path::new(&project.root_path))
        .map_err(|reason| LaunchFailure::Refused(CloudRefusal::OriginRepository { reason }))?;
    let contract = &task.contract;
    // A placed task runs from the base commit its placement pinned; any other task from its assignment (DPES-1296).
    let commit = match placement {
        Some(placement) => placement.base_commit.clone(),
        None => task
            .assignment
            .as_ref()
            .and_then(|assignment| assignment.base_commit.clone())
            .ok_or_else(|| {
                LaunchFailure::Fault(RpcError::InvalidParamsDetail(
                    "the task has no pinned base commit".to_owned(),
                ))
            })?,
    };
    // A placed task runs the agent, model and thinking level its consent names (DPES-1296).
    let (harness, model, thinking) = match placement {
        Some(placed) => {
            let Some(consent) = CloudPlacement::consent(
                Some(&placed.reason_json),
                contract.cloud_overflow.as_ref(),
            ) else {
                return Err(LaunchFailure::Fault(RpcError::InvalidParamsDetail(
                    "the placed task has no cloud consent".to_owned(),
                )));
            };
            (consent.agent, Some(consent.model), Some(consent.thinking))
        }
        None => (
            contract.agent.clone(),
            contract
                .model_selection
                .as_ref()
                .and_then(|selection| selection.model.clone()),
            contract
                .model_selection
                .as_ref()
                .and_then(|selection| selection.effort.clone()),
        ),
    };
    let mut managed_assignment = derive_managed_assignment(store, &contract.project_id);
    let publication = match repair {
        Some(repair) => {
            if !origin_repository.eq_ignore_ascii_case(&repair.repository)
                || commit != repair.head_sha
            {
                return Err(LaunchFailure::Fault(RpcError::InvalidParamsDetail(
                    "the original pull request no longer authorizes this cloud repair".to_owned(),
                )));
            }
            managed_assignment.target_branch = repair.base_branch;
            managed_assignment.delivery_mode = "no-mistakes".to_owned();
            managed_assignment.helper_allowance.clear();
            submit::ReferencePublication::CandidateOnly {
                merge_from_sha: repair.merge_from_sha,
            }
        }
        None => submit::ReferencePublication::NewPullRequest,
    };
    let (Some(model), Some(thinking)) = (model, thinking) else {
        return Err(LaunchFailure::Fault(RpcError::InvalidParamsDetail(
            "the cloud run needs a model and a thinking level".to_owned(),
        )));
    };
    let requester = if settings.attribution {
        Some(attributed_requester(config)?)
    } else {
        None
    };
    let (tree, toolchain_profile) = match settings.toolchain_profile.as_deref() {
        Some(explicit) => (None, explicit.to_owned()),
        None => {
            let paths = source::commit_paths(Path::new(&project.root_path), &commit)
                .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?;
            let profile = toolchain_profile_for(None, &paths);
            (Some(paths), profile)
        }
    };
    Ok(Derived {
        repo: PathBuf::from(&project.root_path),
        commit,
        tree,
        objective: contract.objective.clone(),
        target: settings.target.clone(),
        harness,
        model,
        thinking,
        toolchain_profile,
        max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
        task_id: contract.id.clone(),
        workflow_correlation: contract.id.clone(),
        origin_repository,
        publication,
        delivery: contract.delivery,
        reference_dependencies: config.cloud_reference_dependencies,
        managed_assignment,
        requester,
    })
}

fn derive_managed_assignment(store: &SqliteStore, project_id: &str) -> submit::ManagedAssignment {
    let base_branch = store
        .project_defaults(project_id)
        .ok()
        .flatten()
        .and_then(|row| row.base_branch);
    submit::ManagedAssignment {
        target_branch: normalize_target_branch(base_branch.as_deref()),
        delivery_mode: "direct-PR".to_owned(),
        helper_allowance: vec!["read-only-checks".to_owned()],
    }
}

fn normalize_target_branch(base_branch: Option<&str>) -> String {
    let trimmed = base_branch.map(str::trim).unwrap_or_default();
    let stripped = trimmed
        .strip_prefix("refs/heads/")
        .or_else(|| trimmed.strip_prefix("refs/remotes/origin/"))
        .or_else(|| trimmed.strip_prefix("origin/"))
        .unwrap_or(trimmed);
    if submit::is_target_branch(stripped) {
        stripped.to_owned()
    } else {
        crate::base_resolver::DEFAULT_CLOUD_TARGET_BRANCH.to_owned()
    }
}

/// The toolchain profile a run is submitted with (DPES-1032). An explicit daemon setting wins for every task.
/// Otherwise the commit's tree decides.
pub(super) fn toolchain_profile_for(explicit: Option<&str>, tree: &[String]) -> String {
    match explicit {
        Some(profile) => profile.to_owned(),
        None => profile_for_paths(tree.iter().map(String::as_str)).to_owned(),
    }
}

/// The home requester an attributed run names: the identity the imported commits are stamped with, read by the daemon and
/// never taken from a caller (DPES-741). An identity the trailers would refuse fails the launch before any upload.
fn attributed_requester(config: &ExecutorConfig) -> Result<String, LaunchFailure> {
    let requester = orchestrator_store::audit_identity::home_requester(
        &config.data_dir,
        config.export_user_id.as_deref(),
    )
    .map_err(|error| {
        config.diagnostics.error(
            "cloud",
            "cloud_requester_unnamed",
            &[("error", &error.to_string())],
        );
        LaunchFailure::Fault(RpcError::Internal)
    })?;
    if !orchestrator_git::commit_trailers::valid_requester(&requester) {
        config
            .diagnostics
            .error("cloud", "cloud_requester_invalid", &[]);
        return Err(LaunchFailure::Fault(RpcError::Internal));
    }
    Ok(requester)
}

/// Starts the run a submit made. An attributed run also binds its attempt's correlation id to the request id the create
/// named to the worker (DPES-741).
fn start_submitted_run(
    store: &SqliteStore,
    config: &ExecutorConfig,
    task_id: &str,
    run_id: &str,
) -> Result<(), StoreError> {
    let attributed = config
        .cloud_run
        .as_ref()
        .is_ok_and(|settings| settings.attribution);
    let started = if attributed {
        store.start_attributed_cloud_run(task_id, run_id)
    } else {
        store.start_cloud_run(task_id, run_id)
    };
    started.map(|_| {
        if let Err(error) = remove_replay(&config.data_dir, task_id) {
            config.diagnostics.warn(
                "cloud",
                "cloud_replay_cleanup_failed",
                &[("error", &error.to_string())],
            );
        }
    })
}

/// Refuses the first field the caller sent that differs from the derived value, naming it (DPES-882 decision 008).
/// An omitted field takes the derived value and needs no check. A present `task_file` is always refused: the
/// daemon's copy sits in its own scratch directory, which no caller can name.
fn check_supplied(supplied: &SubmitParams, derived: &Derived) -> Result<(), CloudRefusal> {
    fn agrees<T: PartialEq>(supplied: &Option<T>, derived: &T) -> bool {
        supplied.as_ref().is_none_or(|value| value == derived)
    }
    let checks = [
        ("repo", agrees(&supplied.repo, &derived.repo)),
        ("commit", agrees(&supplied.commit, &derived.commit)),
        ("task_file", supplied.task_file.is_none()),
        ("target", agrees(&supplied.target, &derived.target)),
        ("harness", agrees(&supplied.harness, &derived.harness)),
        ("model", agrees(&supplied.model, &derived.model)),
        ("thinking", agrees(&supplied.thinking, &derived.thinking)),
        (
            "toolchain_profile",
            agrees(&supplied.toolchain_profile, &derived.toolchain_profile),
        ),
        (
            "max_runtime_seconds",
            agrees(&supplied.max_runtime_seconds, &derived.max_runtime_seconds),
        ),
        (
            "workflow_correlation",
            agrees(
                &supplied.workflow_correlation,
                &derived.workflow_correlation,
            ),
        ),
        (
            "origin_repository",
            agrees(&supplied.origin_repository, &derived.origin_repository),
        ),
        // No caller assignment id is accepted yet (DPES-882 decision 015): a present one is refused by name.
        ("assignment_id", supplied.assignment_id.is_none()),
    ];
    match checks.into_iter().find(|(_, agree)| !agree) {
        Some((field, _)) => Err(CloudRefusal::InvalidRequest { field }),
        None => Ok(()),
    }
}

/// Exports the derived commit with the task's objective into `scratch`, then checks the archive's size (DPES-882
/// dispatch step 4). The source stays in `scratch` until the upload returns.
fn export_run(
    derived: &Derived,
    scratch: &Path,
    source_max_bytes: u64,
    agent_context: Option<&[u8]>,
) -> Result<source::SourceExport, LaunchFailure> {
    let task_file = write_task_file(&derived.objective, scratch)?;
    let exported = source::export_with_context(
        &derived.repo,
        &derived.commit,
        &task_file,
        scratch,
        agent_context,
    )
    .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?;
    execution_guard::source_size(exported.archive_size, source_max_bytes)
        .map_err(LaunchFailure::Refused)?;
    Ok(exported)
}

fn authorized_repair(
    store: &SqliteStore,
    task_id: &str,
) -> Result<Option<orchestrator_store::CloudPrRepair>, LaunchFailure> {
    let repair = store.cloud_pr_repair(task_id).map_err(map_store_error)?;
    if let Some(repair) = &repair {
        match store
            .cloud_pr_repair_dispatch(repair)
            .map_err(map_store_error)?
        {
            orchestrator_store::CloudPrRepairDispatch::Ready => {}
            orchestrator_store::CloudPrRepairDispatch::Paused => {
                return Err(LaunchFailure::Refused(CloudRefusal::RepairPaused))
            }
            orchestrator_store::CloudPrRepairDispatch::TargetChanged => {
                return Err(repair_target_changed())
            }
        }
    }
    Ok(repair)
}

fn repair_target_changed() -> LaunchFailure {
    LaunchFailure::Fault(RpcError::InvalidParamsDetail(
        "the original pull request no longer authorizes this cloud repair".to_owned(),
    ))
}

pub(super) fn check_saved_repair(
    store: &SqliteStore,
    task_id: &str,
    request: &submit::SubmitRequest,
) -> Result<(), LaunchFailure> {
    let repair = authorized_repair(store, task_id)?;
    let publication = match &request.source {
        submit::SubmitSource::Reference {
            repository,
            export,
            publication: submit::ReferencePublication::CandidateOnly { merge_from_sha },
        } => Some((repository, export, merge_from_sha)),
        _ => None,
    };
    match (repair, publication) {
        (None, None) => Ok(()),
        (Some(repair), Some((repository, export, merge_from_sha))) => {
            let assignment = request.managed_assignment.as_ref();
            if repository.eq_ignore_ascii_case(&repair.repository)
                && request
                    .origin_repository
                    .eq_ignore_ascii_case(&repair.repository)
                && export.base_sha == repair.head_sha
                && *merge_from_sha == repair.merge_from_sha
                && assignment.is_some_and(|assignment| {
                    assignment.target_branch == repair.base_branch
                        && assignment.delivery_mode == "no-mistakes"
                        && assignment.helper_allowance.is_empty()
                })
            {
                Ok(())
            } else {
                Err(repair_target_changed())
            }
        }
        _ => Err(repair_target_changed()),
    }
}

const REPLAY_ROOT: &str = "cloud-submit-replay";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplaySnapshot {
    repo: PathBuf,
    request: submit::SubmitRequest,
    create_body: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    placement_generation: Option<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayEnvelope {
    version: u8,
    digest: String,
    snapshot: ReplaySnapshot,
}

fn check_replay_supplied(
    supplied: &SubmitParams,
    saved: &ReplaySnapshot,
) -> Result<(), CloudRefusal> {
    let request = &saved.request;
    let export = match &request.source {
        submit::SubmitSource::Bundle(export) | submit::SubmitSource::Reference { export, .. } => {
            export
        }
    };
    fn agrees<T: PartialEq>(supplied: &Option<T>, original: &T) -> bool {
        supplied.as_ref().is_none_or(|value| value == original)
    }
    let checks = [
        ("repo", agrees(&supplied.repo, &saved.repo)),
        ("commit", agrees(&supplied.commit, &export.base_sha)),
        ("task_file", supplied.task_file.is_none()),
        ("target", agrees(&supplied.target, &request.target)),
        ("harness", agrees(&supplied.harness, &request.harness)),
        ("model", agrees(&supplied.model, &request.model)),
        ("thinking", agrees(&supplied.thinking, &request.thinking)),
        (
            "toolchain_profile",
            agrees(&supplied.toolchain_profile, &request.toolchain_profile),
        ),
        (
            "max_runtime_seconds",
            agrees(&supplied.max_runtime_seconds, &request.max_runtime_seconds),
        ),
        (
            "workflow_correlation",
            agrees(
                &supplied.workflow_correlation,
                &request.workflow_correlation,
            ),
        ),
        (
            "origin_repository",
            agrees(&supplied.origin_repository, &request.origin_repository),
        ),
        ("assignment_id", supplied.assignment_id.is_none()),
    ];
    match checks.into_iter().find(|(_, agrees)| !agrees) {
        Some((field, _)) => Err(CloudRefusal::InvalidRequest { field }),
        None => Ok(()),
    }
}

fn replay_dir(data_dir: &Path, task_id: &str) -> PathBuf {
    data_dir.join(REPLAY_ROOT).join(task_id)
}

fn stored_replay(
    store: &SqliteStore,
    data_dir: &Path,
    task_id: &str,
) -> Result<Option<ReplaySnapshot>, LaunchFailure> {
    let Some(uuid) = store.cloud_request_uuid(task_id).map_err(map_store_error)? else {
        return Ok(None);
    };
    match fs::symlink_metadata(replay_dir(data_dir, task_id)) {
        Ok(_) => load_replay(data_dir, task_id, &uuid)
            .map(Some)
            .map_err(|_| LaunchFailure::Refused(CloudRefusal::AwaitingSettlement)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement))
        }
        Err(error) => Err(LaunchFailure::Fault(internal("cloud-replay", &error))),
    }
}

fn orphan_replay(data_dir: &Path, task_id: &str) -> Result<Option<ReplaySnapshot>, LaunchFailure> {
    let dir = replay_dir(data_dir, task_id);
    match fs::symlink_metadata(&dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(LaunchFailure::Fault(internal("cloud-replay", &error))),
        Ok(_) => {}
    }
    let file = fs::File::open(dir.join("request.json"))
        .map_err(|_| LaunchFailure::Refused(CloudRefusal::AwaitingSettlement))?;
    let envelope: ReplayEnvelope =
        serde_json::from_reader(file).map_err(|error| internal("cloud-replay", &error))?;
    let uuid = envelope
        .snapshot
        .request
        .request_uuid
        .as_deref()
        .ok_or(LaunchFailure::Fault(RpcError::Internal))?;
    if !is_request_uuid(uuid) {
        return Err(LaunchFailure::Fault(RpcError::Internal));
    }
    load_replay(data_dir, task_id, uuid)
        .map(Some)
        .map_err(|_| LaunchFailure::Refused(CloudRefusal::AwaitingSettlement))
}

fn placed_orphan_replay(
    store: &SqliteStore,
    data_dir: &Path,
    task_id: &str,
) -> Result<Option<ReplaySnapshot>, LaunchFailure> {
    let Some(saved) = orphan_replay(data_dir, task_id)? else {
        return Ok(None);
    };
    let current = store
        .cloud_placement_generation(task_id)
        .map_err(map_store_error)?;
    // Reversion deletes the request row, so only the placement event distinguishes its stale snapshot from a crash.
    if saved.placement_generation != current {
        return Ok(None);
    }
    Ok(Some(saved))
}

fn replay_export_mut(request: &mut submit::SubmitRequest) -> &mut source::SourceExport {
    match &mut request.source {
        submit::SubmitSource::Bundle(export) | submit::SubmitSource::Reference { export, .. } => {
            export
        }
    }
}

fn replay_file_digest(path: &Path) -> io::Result<(u64, String)> {
    let mut file = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 32768];
    let mut size = 0u64;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok((size, format!("{:x}", hash.finalize())));
        }
        size += count as u64;
        hash.update(&buffer[..count]);
    }
}

fn replay_file_matches(path: &Path, size: u64, hash: &str) -> io::Result<()> {
    let (actual_size, actual_hash) = replay_file_digest(path)?;
    if actual_size != size || actual_hash != hash {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cloud replay artifact changed",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn sync_replay_dir(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_replay_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

fn write_replay_manifest(dir: &Path, name: &str, snapshot: &ReplaySnapshot) -> io::Result<()> {
    let bytes = serde_json::to_vec(snapshot)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    orchestrator_private_fs::restrict_to_owner(file.path())?;
    serde_json::to_writer(
        &mut file,
        &json!({"version": 1, "digest": format!("{:x}", Sha256::digest(&bytes)), "snapshot": snapshot}),
    )?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(dir.join(name)).map_err(|error| error.error)?;
    sync_replay_dir(dir)
}

pub(super) fn save_replay(
    data_dir: &Path,
    repo: &Path,
    request: &submit::SubmitRequest,
    placement_generation: Option<i64>,
) -> io::Result<submit::SubmitRequest> {
    let root = data_dir.join(REPLAY_ROOT);
    orchestrator_private_fs::create_private_dir(&root)?;
    sync_replay_dir(data_dir)?;
    let staged = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(&root)?;
    orchestrator_private_fs::restrict_to_owner(staged.path())?;
    let mut snapshot = request.clone();
    let export = replay_export_mut(&mut snapshot);
    fs::copy(&export.archive_path, staged.path().join("source.tar"))?;
    let source_path = staged.path().join("source.tar");
    orchestrator_private_fs::restrict_to_owner(&source_path)?;
    replay_file_matches(&source_path, export.archive_size, &export.archive_sha256)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&source_path)?
        .sync_all()?;
    export.archive_path = PathBuf::from("source.tar");
    if let Some(bundle) = &mut snapshot.dependencies {
        let path = staged.path().join("dependencies.tar");
        fs::copy(&bundle.archive, &path)?;
        orchestrator_private_fs::restrict_to_owner(&path)?;
        replay_file_matches(&path, bundle.size_bytes, &bundle.sha256)?;
        fs::OpenOptions::new().write(true).open(&path)?.sync_all()?;
        bundle.archive = PathBuf::from("dependencies.tar");
    }
    let create_body = submit::create_body(&snapshot).map_err(io::Error::other)?;
    let snapshot = ReplaySnapshot {
        repo: repo.to_owned(),
        request: snapshot,
        create_body,
        placement_generation,
    };
    write_replay_manifest(staged.path(), "request.json", &snapshot)?;
    let final_dir = replay_dir(data_dir, &snapshot.request.task_id);
    // A replay row is never sent until its snapshot is published and the row is committed.
    remove_replay(data_dir, &snapshot.request.task_id)?;
    fs::rename(staged.path(), &final_dir)?;
    sync_replay_dir(&root)?;
    Ok(load_replay(
        data_dir,
        &snapshot.request.task_id,
        snapshot.request.request_uuid.as_deref().unwrap_or_default(),
    )?
    .request)
}

fn load_replay(data_dir: &Path, task_id: &str, request_uuid: &str) -> io::Result<ReplaySnapshot> {
    match load_replay_manifest(data_dir, task_id, request_uuid, "request.json") {
        Ok(snapshot) => Ok(snapshot),
        Err(first) => {
            load_replay_manifest(data_dir, task_id, request_uuid, "next.json").map_err(|_| first)
        }
    }
}

fn load_replay_manifest(
    data_dir: &Path,
    task_id: &str,
    request_uuid: &str,
    name: &str,
) -> io::Result<ReplaySnapshot> {
    let dir = replay_dir(data_dir, task_id);
    let envelope: ReplayEnvelope = serde_json::from_reader(fs::File::open(dir.join(name))?)?;
    let bytes = serde_json::to_vec(&envelope.snapshot)?;
    if envelope.version != 1 || envelope.digest != format!("{:x}", Sha256::digest(&bytes)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cloud replay record changed",
        ));
    }
    let mut snapshot = envelope.snapshot;
    let request = &mut snapshot.request;
    if request.task_id != task_id || request.request_uuid.as_deref() != Some(request_uuid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cloud replay identity changed",
        ));
    }
    if submit::create_body(request).map_err(io::Error::other)? != snapshot.create_body {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cloud create body changed",
        ));
    }
    let export = replay_export_mut(request);
    if export.archive_path != Path::new("source.tar") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid cloud replay source path",
        ));
    }
    export.archive_path = dir.join("source.tar");
    replay_file_matches(
        &export.archive_path,
        export.archive_size,
        &export.archive_sha256,
    )?;
    if let Some(bundle) = &mut request.dependencies {
        if bundle.archive != Path::new("dependencies.tar") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid cloud replay dependency path",
            ));
        }
        bundle.archive = dir.join("dependencies.tar");
        replay_file_matches(&bundle.archive, bundle.size_bytes, &bundle.sha256)?;
    }
    Ok(snapshot)
}

pub(super) fn update_replay_uuid(
    data_dir: &Path,
    task_id: &str,
    expired: &str,
    fresh: &str,
) -> io::Result<()> {
    let mut snapshot = load_replay(data_dir, task_id, expired)?;
    snapshot.request.request_uuid = Some(fresh.to_owned());
    snapshot.create_body = submit::create_body(&snapshot.request).map_err(io::Error::other)?;
    replay_export_mut(&mut snapshot.request).archive_path = PathBuf::from("source.tar");
    if let Some(bundle) = &mut snapshot.request.dependencies {
        bundle.archive = PathBuf::from("dependencies.tar");
    }
    write_replay_manifest(&replay_dir(data_dir, task_id), "next.json", &snapshot)
}

fn finish_replay_rotation(data_dir: &Path, task_id: &str, uuid: &str) -> io::Result<()> {
    let dir = replay_dir(data_dir, task_id);
    let next = dir.join("next.json");
    match fs::symlink_metadata(&next) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    if load_replay_manifest(data_dir, task_id, uuid, "request.json").is_ok() {
        fs::remove_file(next)?;
    } else {
        load_replay_manifest(data_dir, task_id, uuid, "next.json")?;
        let staged = fs::read(&next)?;
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        orchestrator_private_fs::restrict_to_owner(file.path())?;
        file.write_all(&staged)?;
        file.as_file().sync_all()?;
        file.persist(dir.join("request.json"))
            .map_err(|error| error.error)?;
        sync_replay_dir(&dir)?;
        fs::remove_file(next)?;
    }
    sync_replay_dir(&dir)
}

fn remove_replay(data_dir: &Path, task_id: &str) -> io::Result<()> {
    match fs::remove_dir_all(replay_dir(data_dir, task_id)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn cleanup_replays(store: &SqliteStore, config: &ExecutorConfig) -> io::Result<()> {
    let held = config
        .cloud_uploads
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let root = config.data_dir.join(REPLAY_ROOT);
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with(".stage-") {
            if held.is_empty() {
                fs::remove_dir_all(entry.path())?;
            }
            continue;
        }
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
            || held.contains(&name)
        {
            continue;
        }
        let snapshot = store
            .cloud_submit_snapshot(&name)
            .map_err(io::Error::other)?;
        let removable = match snapshot {
            None | Some((_, _, Some(_))) => true,
            Some((state, None, _)) => state != TaskState::Queued,
            Some((state, Some(_), None)) if state == TaskState::Cancelled => !store
                .cloud_outcome_unknown(&name)
                .map_err(io::Error::other)?,
            _ => false,
        };
        if removable {
            remove_replay(&config.data_dir, &name)?;
        }
    }
    Ok(())
}

/// Writes the task text a run starts with into `scratch`, the file the archive export names.
fn write_task_file(objective: &str, scratch: &Path) -> Result<PathBuf, LaunchFailure> {
    let task_file = scratch.join("task.txt");
    fs::write(&task_file, objective.as_bytes()).map_err(|error| internal("cloud", &error))?;
    Ok(task_file)
}

/// Prepares the dependency bundle the commit's lockfiles need, in `scratch` (DPES-1032). A refusal is the launch's
/// refusal, and a step that cannot run is a fault. A commit with no lockfile gets no bundle, and no prepare process runs.
fn prepare_dependencies(
    derived: &Derived,
    tree: &[String],
    scratch: &Path,
) -> Result<Option<DependencyBundle>, LaunchFailure> {
    prepare_for_commit(
        &SystemRunner,
        &derived.repo,
        &derived.commit,
        tree,
        PrepareSettings::from_env,
        scratch,
    )
    .map_err(|error| match error {
        CloudError::Refused(detail) => {
            LaunchFailure::Refused(CloudRefusal::BundleRefused { detail })
        }
        other => LaunchFailure::Fault(cloud_error(other)),
    })
}

/// The request for an exported run: every submit value is the derived one, and the request id is the stored one. The
/// dependency bundle is the one prepared for the commit, when there is one.
fn run_request(
    derived: Derived,
    source: submit::SubmitSource,
    request_uuid: String,
    dependencies: Option<DependencyBundle>,
) -> submit::SubmitRequest {
    submit::SubmitRequest {
        source,
        target: derived.target,
        harness: derived.harness,
        model: derived.model,
        thinking: derived.thinking,
        toolchain_profile: derived.toolchain_profile,
        max_runtime_seconds: derived.max_runtime_seconds,
        task_id: derived.task_id,
        workflow_correlation: derived.workflow_correlation,
        origin_repository: derived.origin_repository,
        managed_assignment: Some(derived.managed_assignment),
        assignment_id: None,
        request_uuid: Some(request_uuid),
        requester: derived.requester,
        dependencies,
    }
}

/// Submits `request` under the retry rules, counting each attempt durably on `task_id` (DPES-882 decision 002-3).
/// Before each send the task's record marks its outcome unknown, and a definitive refusal puts back the value it
/// replaced (DPES-881), so an expired id is rotated only when no earlier send can have started a run.
fn submit_with_retries<U: Uploader>(
    store: &SqliteStore,
    data_dir: &Path,
    task_id: &str,
    request: &mut submit::SubmitRequest,
    uploader: &U,
) -> Result<Value, LaunchFailure> {
    let uuid = request
        .request_uuid
        .as_deref()
        .ok_or(LaunchFailure::Fault(RpcError::Internal))?;
    finish_replay_rotation(data_dir, task_id, uuid)
        .map_err(|error| internal("cloud-replay", &error))?;
    let repair_request = request.clone();
    let unknown_before = std::cell::Cell::new(false);
    let answer = submit_attempts(
        request,
        || store.begin_cloud_attempt(task_id).map_err(map_store_error),
        || {
            check_saved_repair(store, task_id, &repair_request)?;
            mark_outcome_unknown(store, task_id, &unknown_before)
        },
        |sent| uploader.upload(sent),
        |outcome| settle_outcome(store, task_id, unknown_before.get(), outcome),
        |expired, fresh| {
            if store
                .cloud_outcome_unknown(task_id)
                .map_err(map_store_error)?
            {
                return Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement));
            }
            // Either UUID must recover after a crash between the filesystem and SQLite commits.
            update_replay_uuid(data_dir, task_id, expired, fresh)
                .map_err(|error| internal("cloud-replay", &error))?;
            let rotated = rotate_request_uuid(store, task_id, expired, fresh)?;
            finish_replay_rotation(data_dir, task_id, &rotated)
                .map_err(|error| internal("cloud-replay", &error))?;
            Ok(rotated)
        },
        |pause| uploader.pause(pause),
    );
    // A stored unknown outcome means an earlier send may have started a run, so neither exhausted attempts nor a
    // later permanent refusal proves no run exists: report awaiting settlement so the UI and CLI warn the user.
    if matches!(
        &answer,
        Err(LaunchFailure::Refused(
            CloudRefusal::SubmitAttemptsExhausted { .. }
                | CloudRefusal::SubmitRejected { .. }
                | CloudRefusal::GithubNotConnected
                | CloudRefusal::GithubAuthorizationExpired
                | CloudRefusal::GithubSourceOff
        ))
    ) && store
        .cloud_outcome_unknown(task_id)
        .map_err(map_store_error)?
    {
        return Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement));
    }
    answer
}

/// Marks the record before a send, so its outcome counts as unknown until it settles. The write must succeed,
/// or the send does not go out. The value it replaces is kept in `unknown_before` for `settle_outcome`.
fn mark_outcome_unknown(
    store: &SqliteStore,
    task_id: &str,
    unknown_before: &std::cell::Cell<bool>,
) -> Result<(), LaunchFailure> {
    let before = store
        .cloud_outcome_unknown(task_id)
        .map_err(map_store_error)?;
    unknown_before.set(before);
    store
        .set_cloud_outcome_unknown(task_id, true)
        .map_err(map_store_error)?;
    Ok(())
}

/// Settles the record after a send. A definitive refusal started no run, so the record returns to its prior value.
/// Any other outcome leaves it set, since a run may exist under the id until one is recorded.
fn settle_outcome(
    store: &SqliteStore,
    task_id: &str,
    unknown_before: bool,
    outcome: &Result<Value, CloudError>,
) -> Result<(), LaunchFailure> {
    match outcome {
        Err(error) if refusal_starts_no_run(error) => {
            store
                .set_cloud_outcome_unknown(task_id, unknown_before)
                .map_err(map_store_error)?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Whether a refusal proves that its send started no run. Only the service's typed refusals do; an answer that
/// never came, a retryable refusal, and a refusal that awaits settlement all leave the outcome unknown.
fn refusal_starts_no_run(error: &CloudError) -> bool {
    matches!(
        error,
        CloudError::Http {
            retryable: false,
            ..
        }
    ) && !awaits_settlement(error)
}

/// The run id a submit's receipt names.
fn run_id_of(receipt: &Value) -> Result<&str, LaunchFailure> {
    receipt["run_id"]
        .as_str()
        .ok_or(LaunchFailure::Fault(RpcError::Internal))
}

fn preserve_unknown_outcome(
    store: &SqliteStore,
    task_id: &str,
    failure: LaunchFailure,
) -> Result<LaunchFailure, RpcError> {
    if matches!(&failure, LaunchFailure::Refused(refusal) if refusal.retryable()) {
        return Ok(failure);
    }
    if store
        .cloud_request_uuid(task_id)
        .map_err(map_store_error)?
        .is_some()
        && store
            .cloud_outcome_unknown(task_id)
            .map_err(map_store_error)?
    {
        Ok(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement))
    } else {
        Ok(failure)
    }
}

/// Journals a launch failure and its request id, including when a prior outcome remains unknown.
fn record_run_failure(
    store: &SqliteStore,
    diag: &orchestrator_diagnostics::Diagnostics,
    task_id: &str,
    failure: &LaunchFailure,
) {
    let reason = failure.reason();
    let event = if matches!(
        failure,
        LaunchFailure::Refused(CloudRefusal::AwaitingSettlement)
    ) {
        "cloud_run_awaiting_settlement"
    } else {
        "cloud_run_not_started"
    };
    diag.warn(
        "cloud",
        event,
        &[("task_id", task_id), ("error", reason.as_str())],
    );
    // The request uuid, when a submit minted one, is already on the row: the failure records it too.
    let request_uuid = store.cloud_request_uuid(task_id).ok().flatten();
    if let Err(error) = store.fail_cloud_task(task_id, &reason, request_uuid.as_deref()) {
        diag.error(
            "cloud",
            "cloud_failure_unrecorded",
            &[("task_id", task_id), ("error", &error.to_string())],
        );
    }
}

/// The status every receipt reports: the task's state, lowercased. A receipt answers from the daemon's own record,
/// and the service's view of the run comes from `cloud.status`.
fn receipt_status(state: TaskState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|value| value.as_str().map(str::to_lowercase))
        .unwrap_or_default()
}

/// The receipt a submit answers with: the same keys whether the run was made now or replayed (DPES-882 decision 008).
fn run_receipt(run_id: &str, request_uuid: &str, status: &str) -> Value {
    json!({"run_id": run_id, "request_uuid": request_uuid, "status": status})
}

/// A request id the cloud accepts: a canonical RFC 4122 version 7 UUID. It is stored on the task, so a malformed
/// one is refused before any row is written.
fn check_request_uuid(request_uuid: Option<&str>) -> Result<(), CloudRefusal> {
    match request_uuid {
        Some(id) if !is_request_uuid(id) => Err(CloudRefusal::InvalidRequest {
            field: "request_uuid",
        }),
        _ => Ok(()),
    }
}

fn is_request_uuid(text: &str) -> bool {
    Uuid::parse_str(text)
        .is_ok_and(|id| id.get_version_num() == 7 && id.hyphenated().to_string() == text)
}

/// Submits `request` under the retry rules of DPES-882 decision 002-3. `begin` records each attempt in the
/// store and returns the count so far, so the bound holds across a restart: past `CLOUD_SUBMIT_ATTEMPTS`
/// the launch is refused without sending. `mark` runs before each send and must succeed, or nothing is sent,
/// and `settle` runs after it and may refuse the launch (DPES-881). A lost answer, or a refusal the service
/// marks retryable, is retried with the same request id and source, after a backoff that doubles from
/// `CLOUD_SUBMIT_BACKOFF_SECS`. An expired id is replaced by what `rotate` returns, unless `rotate` refuses it:
/// while an earlier send's outcome is unknown, the launch ends as `AwaitingSettlement`. A refusal whose outcome
/// awaits settlement ends the launch the same way; any other refusal is permanent.
pub(super) fn submit_attempts(
    request: &mut submit::SubmitRequest,
    mut begin: impl FnMut() -> Result<u32, RpcError>,
    mut mark: impl FnMut() -> Result<(), LaunchFailure>,
    mut send: impl FnMut(&submit::SubmitRequest) -> Result<Value, CloudError>,
    mut settle: impl FnMut(&Result<Value, CloudError>) -> Result<(), LaunchFailure>,
    mut rotate: impl FnMut(&str, &str) -> Result<String, LaunchFailure>,
    mut pause: impl FnMut(Duration),
) -> Result<Value, LaunchFailure> {
    let mut backoff = Duration::from_secs(CLOUD_SUBMIT_BACKOFF_SECS);
    loop {
        let count = begin()?;
        if count > CLOUD_SUBMIT_ATTEMPTS {
            return Err(LaunchFailure::Refused(
                CloudRefusal::SubmitAttemptsExhausted {
                    attempts: CLOUD_SUBMIT_ATTEMPTS,
                },
            ));
        }
        mark()?;
        let outcome = send(request);
        settle(&outcome)?;
        match outcome {
            Ok(receipt) => return Ok(receipt),
            Err(CloudError::Http { code, .. }) if code == submit::IDEMPOTENCY_EXPIRED => {
                let expired = request.request_uuid.clone().unwrap_or_default();
                let fresh = submit::new_request_id();
                request.request_uuid = Some(rotate(&expired, &fresh)?);
            }
            Err(
                CloudError::NoAnswer
                | CloudError::Http {
                    retryable: true, ..
                },
            ) => {
                // Back off only when another attempt is still allowed.
                if count < CLOUD_SUBMIT_ATTEMPTS {
                    pause(backoff);
                    backoff *= 2;
                }
            }
            Err(error) if awaits_settlement(&error) => {
                return Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement))
            }
            Err(CloudError::Http { ref code, .. }) if code == "github_not_connected" => {
                return Err(LaunchFailure::Refused(CloudRefusal::GithubNotConnected))
            }
            Err(CloudError::Http { ref code, .. }) if code == "github_authorization_expired" => {
                return Err(LaunchFailure::Refused(
                    CloudRefusal::GithubAuthorizationExpired,
                ))
            }
            Err(CloudError::Http { ref code, .. }) if code == "github_source_off" => {
                return Err(LaunchFailure::Refused(CloudRefusal::GithubSourceOff))
            }
            Err(error) => {
                return Err(LaunchFailure::Refused(CloudRefusal::SubmitRejected {
                    detail: error.to_string(),
                }))
            }
        }
    }
}

/// Swaps an expired request id for `fresh` while the stored id is still `expired`. Otherwise another attempt already
/// rotated it, so the stored id is the one to replay (DPES-882 decision 002-3). An earlier send whose outcome is unknown
/// keeps the id: a fresh one could start a second run, so the launch waits for settlement (DPES-881).
fn rotate_request_uuid(
    store: &SqliteStore,
    task_id: &str,
    expired: &str,
    fresh: &str,
) -> Result<String, LaunchFailure> {
    if store
        .cloud_outcome_unknown(task_id)
        .map_err(map_store_error)?
    {
        return Err(LaunchFailure::Refused(CloudRefusal::AwaitingSettlement));
    }
    if store
        .rotate_cloud_request_uuid(task_id, expired, fresh)
        .map_err(map_store_error)?
    {
        return Ok(fresh.to_owned());
    }
    store
        .cloud_request_uuid(task_id)
        .map_err(map_store_error)?
        .ok_or(LaunchFailure::Fault(RpcError::Internal))
}

/// The `owner/name` of the project repository's `origin` remote (DPES-882 decision 002-1). A repository
/// with no origin, or an origin the parser refuses, is a permanent refusal.
fn origin_repository_of(root: &Path) -> Result<String, &'static str> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(root)
        .args(["remote", "get-url", "origin"]);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, 0x0800_0000);
    let output = command
        .output()
        .map_err(|_| "the project repository could not be read")?;
    if !output.status.success() {
        return Err("the project repository has no origin remote");
    }
    let url = std::str::from_utf8(&output.stdout).map_err(|_| "the origin URL is not UTF-8")?;
    origin_repository_from_url(url.trim())
}

/// Parses `owner/name` from a GitHub origin URL: `https://github.com/`, `ssh://[git@]github.com/`,
/// or `[git@]github.com:` (`.git` optional). Bare `git@` is accepted on SSH forms because GitHub
/// uses it as the fixed SSH login name and it carries no secret. Any other userinfo, including any
/// userinfo on HTTPS or a password or non-`git` user on SSH, is refused and never stripped, so a
/// credential in a remote is never kept or used (DPES-882 amendment A1). The refusal names `origin`,
/// never the URL.
pub(super) fn origin_repository_from_url(url: &str) -> Result<String, &'static str> {
    let not_github = "the origin is not a GitHub repository";
    let credentials = "the origin URL carries credentials, which the cloud path does not accept";
    let (is_ssh, authority, path) = if let Some(rest) = url.strip_prefix("https://") {
        let (authority, path) = rest.split_once('/').ok_or(not_github)?;
        (false, authority, path)
    } else if let Some(rest) = url.strip_prefix("ssh://") {
        let (authority, path) = rest.split_once('/').ok_or(not_github)?;
        (true, authority, path)
    } else if !url.contains("://") {
        let (authority, path) = url.split_once(':').ok_or(not_github)?;
        (true, authority, path)
    } else {
        return Err(not_github);
    };
    let host = if is_ssh {
        authority.strip_prefix("git@").unwrap_or(authority)
    } else {
        authority
    };
    if host.contains('@') {
        return Err(credentials);
    }
    if host != "github.com" {
        return Err(not_github);
    }
    let path = path.strip_suffix(".git").unwrap_or(path);
    if !submit::is_repository(path) {
        return Err("the origin is not owner/name on GitHub");
    }
    Ok(path.to_owned())
}

/// Rejects a run id that is not `run_` and 32 lowercase hex digits, the protocol's RUN_ID_PATTERN.
/// The id becomes part of a URL path, so this runs before any request is built.
fn check_run_id(run_id: &str) -> Result<(), RpcError> {
    let valid = run_id.strip_prefix("run_").is_some_and(|hex| {
        hex.len() == 32
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    });
    if valid {
        Ok(())
    } else {
        Err(RpcError::InvalidParams)
    }
}

/// Runs `work` in a fresh owner-only directory under the system temp directory, then removes it.
/// Source archives and downloaded bundles are written there and nowhere else.
fn with_scratch<T, E: From<RpcError>>(work: impl FnOnce(&Path) -> Result<T, E>) -> Result<T, E> {
    let dir = std::env::temp_dir().join(format!("mao-cloud-{}", Uuid::new_v4()));
    orchestrator_private_fs::create_private_dir(&dir).map_err(|error| internal("cloud", &error))?;
    let result = work(&dir);
    if let Err(error) = fs::remove_dir_all(&dir) {
        // A leftover scratch directory is reported; the call's own result stands.
        let _ = internal("cloud-scratch", &error);
    }
    result
}

fn export_json(exported: &source::SourceExport) -> Value {
    json!({
        "base_sha": exported.base_sha,
        "source_digest": exported.source_digest,
        "task_digest": exported.task_digest,
        "archive_path": exported.archive_path.display().to_string(),
        "archive_sha256": exported.archive_sha256,
        "archive_size": exported.archive_size,
    })
}

fn fetched_json(fetched: &import::FetchedResult) -> Value {
    json!({
        "run_id": fetched.run_id,
        "attempt": fetched.attempt,
        "base_sha": fetched.base_sha,
        "final_sha": fetched.final_sha,
        "bundle": fetched.bundle.display().to_string(),
        "result": fetched.result,
    })
}

/// The slot of `repository`'s pool whose lease is held by `holder`, if one holds it.
fn leased_review_slot(
    treehouse: &Treehouse,
    root: &Path,
    repository: &Repository,
    holder: &str,
) -> Result<Option<PathBuf>, RpcError> {
    let slots = treehouse
        .status(root, repository.path())
        .map_err(|error| internal("cloud", &error))?;
    Ok(slots
        .into_iter()
        .find(|slot| slot.lease_holder.as_deref() == Some(holder))
        .map(|slot| slot.path))
}

/// Whether `branch` is a review branch, so a release names only those and never a task's slot.
fn is_review_branch(branch: &str) -> bool {
    branch.starts_with("cloud-review/") && is_safe_branch_name(branch)
}

/// Whether the slot at `slot` has `review`'s branch checked out, at the reviewed commit. A detached or
/// switched HEAD fails even when the commit matches, so a repeat never hands out another branch.
fn slot_holds_review(slot: &Path, review: &import::ReviewRef) -> Result<bool, RpcError> {
    let symbolic = slot_git_command(slot)
        .args(["symbolic-ref", "--quiet", "HEAD"])
        .output()
        .map_err(|error| internal("cloud", &error))?;
    let branch = format!("refs/heads/{}", review.branch);
    let on_branch = String::from_utf8_lossy(&symbolic.stdout).trim() == branch;
    let head = Repository::new(slot)
        .and_then(|checkout| checkout.resolve_base_ref("HEAD"))
        .map_err(|error| internal("cloud", &error))?;
    Ok(on_branch && head == review.sha)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::ExecutorConfig;
    use orchestrator_git::{create_task_worktree, BranchPrefix};

    const INVOKER: &str = "invoker@project.iam.gserviceaccount.com";
    const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";

    #[test]
    fn rotation_snapshot_keeps_both_request_ids_until_either_can_be_recovered() {
        let root = tempfile::tempdir().unwrap();
        let archive = root.path().join("source");
        fs::write(&archive, b"source").unwrap();
        let request = submit::SubmitRequest {
            source: submit::SubmitSource::Reference {
                repository: "octo/demo".into(),
                export: source::SourceExport {
                    base_sha: "a".repeat(40),
                    source_digest: "b".repeat(64),
                    task_digest: "c".repeat(64),
                    archive_path: archive.clone(),
                    archive_sha256: replay_file_digest(&archive).unwrap().1,
                    archive_size: 6,
                },
                publication: submit::ReferencePublication::NewPullRequest,
            },
            target: "target".into(),
            harness: "deepagents".into(),
            model: "gemini-3.8-flash".into(),
            thinking: "low".into(),
            toolchain_profile: "profile".into(),
            max_runtime_seconds: 60,
            task_id: "task-1".into(),
            workflow_correlation: "correlation".into(),
            origin_repository: "octo/demo".into(),
            managed_assignment: None,
            assignment_id: None,
            request_uuid: Some("018f0000-0000-7000-8000-000000000001".into()),
            requester: None,
            dependencies: None,
        };
        let old = request.request_uuid.as_deref().unwrap();
        let fresh = "018f0000-0000-7000-8000-000000000002";
        save_replay(root.path(), root.path(), &request, None).unwrap();
        update_replay_uuid(root.path(), "task-1", old, fresh).unwrap();
        assert_eq!(
            load_replay(root.path(), "task-1", old)
                .unwrap()
                .request
                .request_uuid
                .as_deref(),
            Some(old)
        );
        assert_eq!(
            load_replay(root.path(), "task-1", fresh)
                .unwrap()
                .request
                .request_uuid
                .as_deref(),
            Some(fresh)
        );
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000003"
        )
        .is_err());
    }

    #[test]
    fn replay_snapshot_survives_restart_and_refuses_missing_or_changed_artifacts() {
        let root = tempfile::tempdir().unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let archive = scratch.path().join("source.tar");
        let dependency = scratch.path().join("dependency.tar");
        fs::write(&archive, b"original source").unwrap();
        fs::write(&dependency, b"original dependency").unwrap();
        let source = source::SourceExport {
            base_sha: "a".repeat(40),
            source_digest: "b".repeat(64),
            task_digest: "c".repeat(64),
            archive_sha256: replay_file_digest(&archive).unwrap().1,
            archive_path: archive,
            archive_size: 15,
        };
        let request = submit::SubmitRequest {
            source: submit::SubmitSource::Reference {
                repository: "octo/demo".into(),
                export: source,
                publication: submit::ReferencePublication::NewPullRequest,
            },
            target: "target".into(),
            harness: "deepagents".into(),
            model: "gemini-3.8-flash".into(),
            thinking: "low".into(),
            toolchain_profile: "profile".into(),
            max_runtime_seconds: 60,
            task_id: "task-1".into(),
            workflow_correlation: "correlation".into(),
            origin_repository: "octo/demo".into(),
            managed_assignment: None,
            assignment_id: None,
            request_uuid: Some("018f0000-0000-7000-8000-000000000001".into()),
            requester: None,
            dependencies: Some(DependencyBundle {
                sha256: replay_file_digest(&dependency).unwrap().1,
                archive: dependency,
                size_bytes: 19,
                manifest_digest: "f".repeat(64),
            }),
        };
        save_replay(root.path(), scratch.path(), &request, None).unwrap();
        let replay = replay_dir(root.path(), "task-1");
        for path in [
            &replay,
            &replay.join("request.json"),
            &replay.join("source.tar"),
            &replay.join("dependencies.tar"),
        ] {
            assert!(orchestrator_private_fs::is_owner_only(path).unwrap());
        }
        drop(request);
        let restored = load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000001",
        )
        .unwrap()
        .request;
        let submit::SubmitSource::Reference { export, .. } = restored.source else {
            panic!("reference changed")
        };
        assert_eq!(fs::read(export.archive_path).unwrap(), b"original source");
        assert_eq!(
            fs::read(restored.dependencies.unwrap().archive).unwrap(),
            b"original dependency"
        );
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000002"
        )
        .is_err());
        fs::write(
            replay_dir(root.path(), "task-1").join("dependencies.tar"),
            b"altered dependency!",
        )
        .unwrap();
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000001"
        )
        .is_err());
        fs::write(
            replay_dir(root.path(), "task-1").join("dependencies.tar"),
            b"original dependency",
        )
        .unwrap();
        let manifest = replay_dir(root.path(), "task-1").join("request.json");
        let original_manifest = fs::read(&manifest).unwrap();
        let mut altered: Value = serde_json::from_slice(&original_manifest).unwrap();
        altered["snapshot"]["request"]["target"] = json!("different");
        fs::write(&manifest, serde_json::to_vec(&altered).unwrap()).unwrap();
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000001"
        )
        .is_err());
        fs::write(manifest, original_manifest).unwrap();
        update_replay_uuid(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000001",
            "018f0000-0000-7000-8000-000000000002",
        )
        .unwrap();
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000001"
        )
        .is_ok());
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000002"
        )
        .is_ok());
        finish_replay_rotation(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000002",
        )
        .unwrap();
        fs::remove_file(replay_dir(root.path(), "task-1").join("source.tar")).unwrap();
        assert!(load_replay(
            root.path(),
            "task-1",
            "018f0000-0000-7000-8000-000000000002"
        )
        .is_err());
    }

    fn new_api(cloud: CloudConfig) -> (tempfile::TempDir, DaemonApi) {
        let directory = tempfile::tempdir().unwrap();
        let mut config = ExecutorConfig::for_data_dir(directory.path());
        config.cloud = cloud;
        let api = DaemonApi::with_config(
            directory.path(),
            config,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
            Arc::new(crate::base_resolver::FakeBaseResolver::new()),
            Arc::new(crate::api::project_root::FakeRoots::new()),
        )
        .unwrap();
        (directory, api)
    }

    use orchestrator_cloud::github::{Grant, GrantStatus};

    struct Source(GrantStatus);
    impl Uploader for Source {
        fn upload(&self, _: &submit::SubmitRequest) -> Result<Value, CloudError> {
            unreachable!("source selection must not submit")
        }
        fn github_status(&self) -> Result<GrantStatus, CloudError> {
            Ok(self.0.clone())
        }
        fn pause(&self, _: Duration) {}
    }

    #[test]
    fn an_unavailable_repair_source_never_falls_back_to_a_repository_upload() {
        let scratch = tempfile::tempdir().unwrap();
        let derived = Derived {
            repo: scratch.path().join("never opened"),
            commit: "a".repeat(40),
            tree: None,
            objective: "Repair the original pull request".into(),
            target: "target-one".into(),
            harness: "deepagents".into(),
            model: "model-one".into(),
            thinking: "low".into(),
            toolchain_profile: "profile-one".into(),
            max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
            task_id: "repair".into(),
            workflow_correlation: "repair".into(),
            origin_repository: "octo/demo".into(),
            publication: submit::ReferencePublication::CandidateOnly {
                merge_from_sha: None,
            },
            delivery: DeliveryPolicy::LocalReview,
            reference_dependencies: true,
            managed_assignment: submit::ManagedAssignment {
                target_branch: "main".into(),
                delivery_mode: "no-mistakes".into(),
                helper_allowance: Vec::new(),
            },
            requester: None,
        };
        let diag = orchestrator_diagnostics::Diagnostics::memory();
        for (status, expected) in [
            (GrantStatus::Disconnected, CloudRefusal::GithubNotConnected),
            (
                GrantStatus::Connected(Grant {
                    login: "octocat".into(),
                    github_user_id: 1,
                    refresh_expires_at: "2027-01-01T00:00:00Z".into(),
                    candidate_repairs: false,
                }),
                CloudRefusal::RepairBackendUnavailable,
            ),
        ] {
            assert!(matches!(
                run_source(
                    &Source(status), scratch.path(), &derived, false, 512, &diag,
                    |_, _, _| panic!("an unavailable repair must not prepare dependencies"),
                ),
                Err(LaunchFailure::Refused(actual)) if actual == expected
            ));
        }
        assert_eq!(scratch.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn only_an_explicit_authorized_reference_prepares_dependencies_for_its_pinned_commit() {
        let repository = tempfile::tempdir().unwrap();
        let root = repository.path();
        git(root, &["init", "-q"]);
        fs::write(root.join("Cargo.lock"), "pinned lockfile contents").unwrap();
        git(root, &["add", "Cargo.lock"]);
        git(root, &["commit", "-q", "-m", "pinned"]);
        let commit = git(root, &["rev-parse", "HEAD"]);
        git(root, &["update-ref", "refs/remotes/origin/main", &commit]);
        fs::write(root.join("Cargo.lock"), "uncommitted lockfile contents").unwrap();
        let source = Source(GrantStatus::Connected(Grant {
            login: "octocat".into(),
            github_user_id: 1,
            refresh_expires_at: "2027-01-01T00:00:00Z".into(),
            candidate_repairs: true,
        }));
        let mut derived = Derived {
            repo: root.to_path_buf(),
            commit: commit.clone(),
            tree: None,
            objective: "Inspect the worktree".into(),
            target: "target-one".into(),
            harness: "deepagents".into(),
            model: "model-one".into(),
            thinking: "low".into(),
            toolchain_profile: "profile-one".into(),
            max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
            task_id: "task-one".into(),
            workflow_correlation: "task-one".into(),
            origin_repository: "octo/demo".into(),
            publication: submit::ReferencePublication::NewPullRequest,
            delivery: DeliveryPolicy::PullRequest,
            reference_dependencies: false,
            managed_assignment: submit::ManagedAssignment {
                target_branch: "main".into(),
                delivery_mode: "direct-PR".into(),
                helper_allowance: Vec::new(),
            },
            requester: None,
        };
        let diag = orchestrator_diagnostics::Diagnostics::memory();
        for (permitted, placed, repair, expected) in [
            (false, false, false, false),
            (true, false, false, true),
            (true, true, false, false),
            (true, false, true, false),
        ] {
            derived.reference_dependencies = permitted;
            derived.publication = if repair {
                submit::ReferencePublication::CandidateOnly {
                    merge_from_sha: None,
                }
            } else {
                submit::ReferencePublication::NewPullRequest
            };
            let scratch = tempfile::tempdir().unwrap();
            let (selected, bundle) = run_source(
                &source,
                scratch.path(),
                &derived,
                placed,
                512,
                &diag,
                |request, tree, scratch| {
                    assert!(expected);
                    assert_eq!(request.commit, commit);
                    assert_eq!(tree, ["Cargo.lock"]);
                    assert_eq!(
                        git(root, &["show", &format!("{}:Cargo.lock", request.commit)]),
                        "pinned lockfile contents"
                    );
                    Ok(Some(DependencyBundle {
                        archive: scratch.join("dependencies.tar"),
                        sha256: "a".repeat(64),
                        size_bytes: 1,
                        manifest_digest: "b".repeat(64),
                    }))
                },
            )
            .unwrap();
            let submit::SubmitSource::Reference { export, .. } = selected else {
                panic!("a pushed commit must use a reference");
            };
            assert_eq!(export.base_sha, commit);
            let archive = fs::read(export.archive_path).unwrap();
            assert!(!archive
                .windows(b"Cargo.lock".len())
                .any(|bytes| bytes == b"Cargo.lock"));
            assert_eq!(bundle.is_some(), expected);
        }
    }

    fn configured(origin: &str) -> CloudConfig {
        CloudConfig {
            origin: Some(origin.to_owned()),
            invoker: Some(INVOKER.to_owned()),
            bucket: Some("bucket-one".to_owned()),
        }
    }

    /// The `cloud.submit` params for `task-one`. The daemon derives every other submit value from the task.
    fn submit_params() -> Value {
        json!({"task_id": "task-one"})
    }

    fn call_every_networked_method(
        api: &DaemonApi,
        directory: &Path,
    ) -> Vec<(&'static str, RpcError)> {
        let run = json!({"run_id": RUN_ID});
        let logs = json!({"run_id": RUN_ID});
        let fetch =
            json!({"run_id": RUN_ID, "out_dir": directory.join("out").display().to_string()});
        let import = json!({"run_id": RUN_ID, "repo": directory.display().to_string()});
        [
            ("submit", api.cloud_submit(submit_params())),
            ("status", api.cloud_status(run.clone())),
            ("logs", api.cloud_logs(logs)),
            ("cancel", api.cloud_cancel(run)),
            ("fetch", api.cloud_fetch(fetch)),
            ("result_import", api.cloud_result_import(import.clone())),
            ("review_checkout", api.cloud_review_checkout(import)),
        ]
        .into_iter()
        .map(|(name, result)| (name, result.unwrap_err()))
        .collect()
    }

    #[test]
    fn a_configured_origin_and_bucket_connect_without_an_invoker() {
        let cloud = CloudConfig {
            invoker: None,
            ..configured("https://control.example.invalid")
        };
        assert!(connect(&cloud).is_ok());
        assert!(ensure_transfer_configured(&cloud).is_ok());
    }

    #[test]
    fn every_cloud_call_is_refused_when_no_origin_is_configured() {
        let unset = CloudConfig::default();
        let no_origin = CloudConfig {
            origin: None,
            ..configured("https://control.example.invalid")
        };
        for cloud in [unset, no_origin] {
            let (directory, api) = new_api(cloud);
            for (name, error) in call_every_networked_method(&api, directory.path()) {
                assert!(
                    matches!(&error, RpcError::InvalidParamsDetail(detail) if detail == NOT_CONFIGURED),
                    "cloud.{name} gave {error:?}"
                );
            }
            let export = json!({
                "repo": directory.path().display().to_string(),
                "commit": "0123456789abcdef0123456789abcdef01234567",
                "task_file": directory.path().join("task.md").display().to_string(),
                "out_dir": directory.path().join("export").display().to_string(),
            });
            assert_eq!(
                api.cloud_source_export(export).unwrap_err(),
                RpcError::InvalidParamsDetail(NOT_CONFIGURED.to_owned())
            );
        }
    }

    #[test]
    fn every_transfer_is_refused_before_anything_is_sent_without_a_bucket() {
        let (directory, api) = new_api(CloudConfig {
            bucket: None,
            ..configured("https://control.example.invalid")
        });
        let fetch = json!({
            "run_id": RUN_ID,
            "out_dir": directory.path().join("out").display().to_string(),
        });
        let import = json!({"run_id": RUN_ID, "repo": directory.path().display().to_string()});
        for error in [
            api.cloud_submit(submit_params()).unwrap_err(),
            api.cloud_fetch(fetch).unwrap_err(),
            api.cloud_result_import(import.clone()).unwrap_err(),
            api.cloud_review_checkout(import).unwrap_err(),
        ] {
            assert_eq!(
                error,
                RpcError::InvalidParamsDetail(NOT_CONFIGURED.to_owned())
            );
        }
    }

    #[test]
    fn a_configured_origin_that_is_not_https_refuses_every_cloud_call() {
        for origin in [
            "http://control.example.invalid",
            "https://control.example.invalid/path",
            "https://user@control.example.invalid",
        ] {
            let (directory, api) = new_api(configured(origin));
            for (name, error) in call_every_networked_method(&api, directory.path()) {
                assert!(
                    matches!(error, RpcError::InvalidParamsDetail(_)),
                    "cloud.{name} with origin {origin} gave {error:?}"
                );
            }
        }
    }

    #[test]
    fn a_call_cannot_name_its_own_origin_or_invoker() {
        let (_directory, api) = new_api(CloudConfig::default());
        let mut params = submit_params();
        params["origin"] = json!("https://attacker.example");
        params["invoker"] = json!(INVOKER);
        assert_eq!(
            api.cloud_submit(params).unwrap_err(),
            RpcError::InvalidParams
        );
        let error = api
            .cloud_status(json!({
                "origin": "https://attacker.example",
                "invoker": INVOKER,
                "run_id": RUN_ID,
            }))
            .unwrap_err();
        assert_eq!(error, RpcError::InvalidParams);
    }

    #[test]
    fn source_export_refuses_a_branch_name_as_the_commit() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let task_file = directory.path().join("task.txt");
        fs::write(&task_file, "task").unwrap();
        let error = api
            .cloud_source_export(json!({
                "repo": directory.path().display().to_string(),
                "commit": "main",
                "task_file": task_file.display().to_string(),
                "out_dir": directory.path().join("out").display().to_string(),
            }))
            .unwrap_err();
        assert!(
            matches!(&error, RpcError::InvalidParamsDetail(detail) if detail != NOT_CONFIGURED),
            "{error:?}"
        );
    }

    #[test]
    fn a_run_id_outside_the_protocol_pattern_never_reaches_a_url() {
        let (_directory, api) = new_api(configured("https://control.example.invalid"));
        let error = api
            .cloud_status(json!({"run_id": "run_../../admin"}))
            .unwrap_err();
        assert_eq!(error, RpcError::InvalidParams);
    }

    fn http(status: u16, code: &str, retryable: bool) -> CloudError {
        CloudError::Http {
            status,
            code: code.to_owned(),
            message: "refused".to_owned(),
            retryable,
        }
    }

    #[test]
    fn a_submit_the_same_request_id_cannot_complete_is_named_by_its_code_whatever_the_status() {
        for (status, code) in [
            (409, "idempotency_expired"),
            (410, "idempotency_expired"),
            (412, "upload_unknown"),
            (200, "upload_unknown"),
        ] {
            assert_eq!(
                cloud_error(http(status, code, false)),
                RpcError::InvalidParamsNewRequestId(code.to_owned()),
                "{status} {code}"
            );
        }
        for (status, code) in [(200, "run_failed"), (201, "start_not_accepted")] {
            assert_eq!(
                cloud_error(http(status, code, false)),
                RpcError::InvalidParamsNewRequestId("start_not_accepted".to_owned()),
                "{status} {code}"
            );
        }
        assert_eq!(
            cloud_error(http(400, "invalid_argument", false)),
            RpcError::InvalidParamsDetail("invalid_argument".to_owned())
        );
    }

    #[test]
    fn a_start_not_accepted_refusal_reports_the_services_failure_to_diagnostics() {
        let directory = tempfile::tempdir().unwrap();
        let diagnostics = orchestrator_diagnostics::Diagnostics::memory();
        let mut config = ExecutorConfig::for_data_dir(directory.path());
        config.diagnostics = diagnostics.clone();
        let api = DaemonApi::with_config(
            directory.path(),
            config,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
            Arc::new(crate::base_resolver::FakeBaseResolver::new()),
            Arc::new(crate::api::project_root::FakeRoots::new()),
        )
        .unwrap();
        let failure = CloudError::Http {
            status: 200,
            code: "agent_failed".to_owned(),
            message: "the agent exited with status 3".to_owned(),
            retryable: false,
        };

        let error = api.report_internal(|| cloud_error(failure));

        assert_eq!(
            error,
            RpcError::InvalidParamsNewRequestId(START_NOT_ACCEPTED.to_owned())
        );
        let lines = diagnostics.lines().join("\n");
        assert!(lines.contains("\"event\":\"internal_error\""), "{lines}");
        assert!(lines.contains("\"source\":\"cloud\""), "{lines}");
        assert!(lines.contains("agent_failed"), "{lines}");
        assert!(lines.contains("the agent exited with status 3"), "{lines}");
    }

    #[test]
    fn a_refused_upload_url_stays_forbidden_so_the_same_request_id_is_retried() {
        assert_eq!(
            cloud_error(http(403, "upload_expired", true)),
            RpcError::Forbidden
        );
    }

    /// Runs git in `dir` with a test identity, isolated from the machine's global config.
    fn git(dir: &Path, args: &[&str]) -> String {
        let output = orchestrator_git::slot_git_command(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn path_str(path: &Path) -> &str {
        path.to_str().expect("a UTF-8 temp path")
    }

    fn review_branch() -> String {
        format!("cloud-review/{RUN_ID}-a1")
    }

    /// A repository with one commit, registered as a project. Its root is the project id.
    fn registered_project(api: &DaemonApi, directory: &Path) -> Repository {
        let root = directory.join("project");
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        fs::write(root.join("README.md"), "hello\n").unwrap();
        git(&root, &["add", "README.md"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let repository = Repository::new(&root).unwrap();
        let id = repository.path().display().to_string();
        api.store
            .register_project(&Project {
                id: id.clone(),
                root_path: id,
                settings: json!({}),
            })
            .unwrap();
        repository
    }

    /// The fetched result of a run whose scratch clone commits `files` on `run-work`. The bundle
    /// carries that commit with `repository`'s HEAD as its prerequisite, and the project keeps no
    /// branch from it.
    fn returned_run(
        scratch: &Path,
        repository: &Repository,
        files: &[(&str, &str)],
    ) -> import::FetchedResult {
        let base = git(repository.path(), &["rev-parse", "HEAD"]);
        let clone = scratch.join("returned");
        git(
            scratch,
            &["clone", "-q", path_str(repository.path()), path_str(&clone)],
        );
        git(&clone, &["switch", "-q", "-c", "run-work"]);
        for (path, content) in files {
            let file = clone.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, content).unwrap();
        }
        git(&clone, &["add", "-A"]);
        git(&clone, &["commit", "-q", "-m", "returned"]);
        let tip = git(&clone, &["rev-parse", "HEAD"]);
        let bundle = scratch.join("return.bundle");
        git(
            &clone,
            &[
                "bundle",
                "create",
                path_str(&bundle),
                "refs/heads/run-work",
                &format!("^{base}"),
            ],
        );
        import::FetchedResult {
            run_id: RUN_ID.to_owned(),
            attempt: 1,
            base_sha: base,
            final_sha: tip,
            bundle,
            result: json!({"outcome": "succeeded"}),
        }
    }

    /// The canonical paths of every slot in `repository`'s pool that holds the lease `branch`.
    fn leased_slots(api: &DaemonApi, repository: &Repository, branch: &str) -> Vec<PathBuf> {
        let (root, treehouse) = api.review_pool().unwrap();
        treehouse
            .status(&root, repository.path())
            .unwrap()
            .into_iter()
            .filter(|slot| slot.lease_holder.as_deref() == Some(branch))
            .map(|slot| fs::canonicalize(slot.path).unwrap())
            .collect()
    }

    fn no_review_ref(repository: &Repository) -> bool {
        git(
            repository.path(),
            &["for-each-ref", "refs/heads/cloud-review"],
        )
        .is_empty()
    }

    #[test]
    fn a_slot_whose_head_left_the_review_branch_is_refused_not_reused() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(
            directory.path(),
            &repository,
            &[("returned.txt", "returned\n")],
        );
        let checkout = api.checkout_review(&repository, &fetched).unwrap();
        let slot = PathBuf::from(checkout["path"].as_str().unwrap());
        git(&slot, &["switch", "-q", "--detach"]);

        assert_eq!(
            api.checkout_review(&repository, &fetched).unwrap_err(),
            RpcError::InvalidParamsDetail(REVIEW_SLOT_MOVED.to_owned())
        );
        assert_eq!(leased_slots(&api, &repository, &review_branch()).len(), 1);
    }

    #[test]
    fn two_checkouts_of_one_run_return_one_slot() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(
            directory.path(),
            &repository,
            &[("returned.txt", "returned\n")],
        );

        let first = api.checkout_review(&repository, &fetched).unwrap();
        let second = api.checkout_review(&repository, &fetched).unwrap();

        assert_eq!(first["branch"].as_str(), Some(review_branch().as_str()));
        let slot = fs::canonicalize(first["path"].as_str().unwrap()).unwrap();
        assert_eq!(
            fs::canonicalize(second["path"].as_str().unwrap()).unwrap(),
            slot
        );
        assert_eq!(
            leased_slots(&api, &repository, &review_branch()),
            vec![slot]
        );
    }

    #[test]
    fn a_branch_checked_out_in_another_slot_is_refused_and_not_moved() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(
            directory.path(),
            &repository,
            &[("returned.txt", "returned\n")],
        );
        import::create_review_ref(repository.path(), &fetched, &import::Unstamped).unwrap();
        let (root, treehouse) = api.review_pool().unwrap();
        let other = create_task_worktree(
            &repository,
            "other",
            "HEAD",
            &root,
            &BranchPrefix::default(),
            &treehouse,
            "other-holder",
        )
        .unwrap();
        git(other.path(), &["switch", "-q", &review_branch()]);

        assert_eq!(
            api.checkout_review(&repository, &fetched).unwrap_err(),
            RpcError::InvalidParamsDetail(REVIEW_BRANCH_IN_USE.to_owned())
        );
        assert_eq!(
            git(other.path(), &["rev-parse", "--abbrev-ref", "HEAD"]),
            review_branch()
        );
        assert!(leased_slots(&api, &repository, &review_branch()).is_empty());
    }

    #[test]
    fn a_failed_run_gets_no_checkout_and_no_ref() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let mut fetched = returned_run(
            directory.path(),
            &repository,
            &[("returned.txt", "returned\n")],
        );
        fetched.result = json!({"outcome": "failed"});

        assert_eq!(
            api.checkout_review(&repository, &fetched).unwrap_err(),
            RpcError::InvalidParamsDetail(RUN_NOT_SUCCEEDED.to_owned())
        );
        assert!(no_review_ref(&repository));
        assert!(leased_slots(&api, &repository, &review_branch()).is_empty());
    }

    #[test]
    fn a_driver_in_the_returned_attributes_is_refused_before_checkout() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(
            directory.path(),
            &repository,
            &[
                (".gitattributes", "*.bin filter=lfs\n"),
                ("data.bin", "bytes\n"),
            ],
        );

        let refused = api.checkout_review(&repository, &fetched).unwrap_err();

        assert!(
            matches!(refused, RpcError::InvalidParamsDetail(_)),
            "{refused:?}"
        );
        assert!(no_review_ref(&repository));
        assert!(leased_slots(&api, &repository, &review_branch()).is_empty());
    }

    #[test]
    fn a_dirty_release_is_refused_and_reported_and_the_slot_stays_leased() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(
            directory.path(),
            &repository,
            &[("returned.txt", "returned\n")],
        );
        let checkout = api.checkout_review(&repository, &fetched).unwrap();
        let slot = fs::canonicalize(checkout["path"].as_str().unwrap()).unwrap();
        fs::write(slot.join("scratch.txt"), "uncommitted\n").unwrap();
        let repo = repository.path().display().to_string();
        let release = json!({"repo": repo, "branch": review_branch()});

        assert_eq!(
            api.cloud_review_release(json!({"repo": repo, "branch": "main"}))
                .unwrap_err(),
            RpcError::InvalidParamsDetail(NOT_REVIEW_BRANCH.to_owned())
        );
        assert_eq!(
            api.cloud_review_release(release.clone()).unwrap()["status"],
            "dirty"
        );
        assert_eq!(
            leased_slots(&api, &repository, &review_branch()),
            vec![slot.clone()]
        );

        fs::remove_file(slot.join("scratch.txt")).unwrap();
        assert_eq!(
            api.cloud_review_release(release.clone()).unwrap()["status"],
            "returned"
        );
        assert!(leased_slots(&api, &repository, &review_branch()).is_empty());
        assert_eq!(
            api.cloud_review_release(release).unwrap()["status"],
            "not_leased"
        );
    }

    #[test]
    fn an_unregistered_repo_is_refused_before_anything_is_fetched_or_written() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let loose = directory.path().join("loose");
        fs::create_dir_all(&loose).unwrap();
        git(&loose, &["init", "-q"]);
        let params = json!({"run_id": RUN_ID, "repo": loose.display().to_string()});
        let not_registered = RpcError::InvalidParamsDetail(NOT_REGISTERED.to_owned());

        assert_eq!(
            api.cloud_review_checkout(params.clone()).unwrap_err(),
            not_registered
        );
        assert_eq!(api.cloud_result_import(params).unwrap_err(), not_registered);
        assert!(!api.config.worktrees_root.join(".treehouse").exists());
    }

    /// A filter command that records its run by appending to `marker`, then passes its input on.
    fn marker_filter(marker: &Path) -> String {
        format!(
            "sh -c 'printf ran >> {}; cat'",
            marker.display().to_string().replace('\\', "/")
        )
    }

    #[test]
    fn a_local_attribute_macro_setting_a_filter_is_not_honoured_by_a_checkout() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let macros = directory.path().join("macros");
        fs::write(&macros, "[attr]lfs filter=evil\n*.bin lfs\n").unwrap();
        git(
            repository.path(),
            &["config", "core.attributesFile", path_str(&macros)],
        );
        let marker = directory.path().join("ran");
        let filter = marker_filter(&marker);
        git(
            repository.path(),
            &["config", "filter.evil.smudge", filter.as_str()],
        );
        let fetched = returned_run(directory.path(), &repository, &[("data.bin", "raw\n")]);

        let checkout = api.checkout_review(&repository, &fetched).unwrap();

        assert!(!marker.exists(), "the laptop's filter ran on returned code");
        let slot = PathBuf::from(checkout["path"].as_str().unwrap());
        assert_eq!(fs::read_to_string(slot.join("data.bin")).unwrap(), "raw\n");
    }

    #[test]
    fn a_changed_file_released_dirty_is_not_run_through_the_laptop_clean_filter() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let macros = directory.path().join("macros");
        fs::write(&macros, "*.bin lfs\n").unwrap();
        git(
            repository.path(),
            &["config", "core.attributesFile", path_str(&macros)],
        );
        let marker = directory.path().join("ran");
        let filter = marker_filter(&marker);
        git(
            repository.path(),
            &["config", "filter.lfs.clean", filter.as_str()],
        );
        let fetched = returned_run(directory.path(), &repository, &[("data.bin", "raw\n")]);
        let checkout = api.checkout_review(&repository, &fetched).unwrap();
        let slot = fs::canonicalize(checkout["path"].as_str().unwrap()).unwrap();
        // The same size, so git must hash the file to see the change.
        fs::write(slot.join("data.bin"), "raz\n").unwrap();
        let release = json!({
            "repo": repository.path().display().to_string(),
            "branch": review_branch(),
        });

        assert_eq!(
            api.cloud_review_release(release).unwrap()["status"],
            "dirty"
        );
        assert!(
            !marker.exists(),
            "the laptop's clean filter ran on returned code"
        );
        assert_eq!(
            leased_slots(&api, &repository, &review_branch()),
            vec![slot]
        );
    }

    #[test]
    fn a_shared_attributes_file_with_rules_refuses_the_checkout_before_anything_is_written() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let shared = repository.git_common_dir().join("info").join("attributes");
        fs::create_dir_all(shared.parent().unwrap()).unwrap();
        fs::write(&shared, "*.bin filter=lfs\n").unwrap();
        let fetched = returned_run(directory.path(), &repository, &[("data.bin", "raw\n")]);

        assert_eq!(
            api.checkout_review(&repository, &fetched).unwrap_err(),
            RpcError::InvalidParamsDetail(ATTRIBUTES_NOT_NEUTRALISED.to_owned())
        );
        assert!(no_review_ref(&repository));
        assert!(leased_slots(&api, &repository, &review_branch()).is_empty());
    }

    #[test]
    fn a_review_release_is_refused_while_the_shared_attributes_hold_rules() {
        let (directory, api) = new_api(configured("https://control.example.invalid"));
        let repository = registered_project(&api, directory.path());
        let fetched = returned_run(directory.path(), &repository, &[("data.bin", "raw\n")]);
        let checkout = api.checkout_review(&repository, &fetched).unwrap();
        let slot = fs::canonicalize(checkout["path"].as_str().unwrap()).unwrap();
        let shared = repository.git_common_dir().join("info").join("attributes");
        fs::create_dir_all(shared.parent().unwrap()).unwrap();
        fs::write(&shared, "*.bin filter=lfs\n").unwrap();
        let release = json!({
            "repo": repository.path().display().to_string(),
            "branch": review_branch(),
        });

        assert_eq!(
            api.cloud_review_release(release.clone()).unwrap_err(),
            RpcError::InvalidParamsDetail(ATTRIBUTES_NOT_NEUTRALISED.to_owned())
        );
        assert_eq!(
            leased_slots(&api, &repository, &review_branch()),
            vec![slot]
        );

        fs::remove_file(&shared).unwrap();
        assert_eq!(
            api.cloud_review_release(release).unwrap()["status"],
            "returned"
        );
    }
}
