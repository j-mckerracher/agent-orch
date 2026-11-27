//! DPES-881: the motif-mcao-cloud client over IPC. Every `cloud.*` method is user-only
//! (`USER_ONLY_METHODS`), so only the desktop's approver session reaches these handlers. The
//! control origin, the invoker, and the storage bucket come from the daemon's own configuration
//! (`CloudConfig`), never from a call: the bearer is minted for the configured origin and sent
//! nowhere else, and signed storage URLs must name the configured bucket. Archives and bundles that
//! the call does not keep go into an owner-only scratch directory, removed on return.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use orchestrator_cloud::{auth, import, source, submit, Client, Error as CloudError};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::projects_defaults::envelope_for;
use super::*;
use crate::executor::{CloudConfig, CloudRunSettingsError, ExecutorConfig, Inner};
use orchestrator_cloud::limits::{
    CLOUD_DISPATCH_PAGE_SIZE, CLOUD_RUNTIME_SECONDS, CLOUD_SUBMIT_ATTEMPTS,
    CLOUD_SUBMIT_BACKOFF_SECS, CLOUD_SUBMIT_CONCURRENCY,
};
use orchestrator_core::execution_guard::{self, CloudProtocol, CloudRefusal, DispatchGate};
use orchestrator_store::{SqliteStore, TaskRecord};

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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitParams {
    repo: PathBuf,
    commit: String,
    task_file: PathBuf,
    target: String,
    harness: String,
    model: String,
    thinking: String,
    toolchain_profile: String,
    max_runtime_seconds: u64,
    task_id: String,
    workflow_correlation: String,
    origin_repository: String,
    assignment_id: Option<String>,
    request_uuid: Option<String>,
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

impl DaemonApi {
    /// Exports `commit` and the task file into `out_dir`. The commit must be a full lowercase
    /// SHA-1: the cloud crate refuses any other form before it reads the repository.
    pub(super) fn cloud_source_export(&self, params: Value) -> Result<Value, RpcError> {
        let params: ExportParams = parse_params(params)?;
        // Refused like every cloud.* call when unset, though it sends nothing.
        origin_and_invoker(&self.config.cloud)?;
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

    /// Exports the commit, creates the run, uploads the archive, and starts it. Keep the
    /// `request_uuid` across retries: after a lost answer, the same id replays the same run.
    pub(super) fn cloud_submit(&self, params: Value) -> Result<Value, RpcError> {
        let params: SubmitParams = parse_params(params)?;
        let client = connect_for_transfer(&self.config.cloud)?;
        with_scratch(|scratch| {
            let exported = source::export(&params.repo, &params.commit, &params.task_file, scratch)
                .map_err(cloud_error)?;
            let request = submit::SubmitRequest {
                source: exported,
                target: params.target,
                harness: params.harness,
                model: params.model,
                thinking: params.thinking,
                toolchain_profile: params.toolchain_profile,
                max_runtime_seconds: params.max_runtime_seconds,
                task_id: params.task_id,
                workflow_correlation: params.workflow_correlation,
                origin_repository: params.origin_repository,
                assignment_id: params.assignment_id,
                request_uuid: params.request_uuid,
            };
            submit_run(&client, &request)
        })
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
    /// branch in `repo`. Create-only: a branch at another commit is refused.
    pub(super) fn cloud_result_import(&self, params: Value) -> Result<Value, RpcError> {
        let params: ImportParams = parse_params(params)?;
        check_run_id(&params.run_id)?;
        let client = connect_for_transfer(&self.config.cloud)?;
        with_scratch(|scratch| {
            let fetched = import::fetch(&client, &params.run_id, scratch).map_err(cloud_error)?;
            let review = import::create_review_ref(&params.repo, &fetched).map_err(cloud_error)?;
            Ok(json!({
                "branch": review.branch,
                "sha": review.sha,
                "base_sha": review.base_sha,
            }))
        })
    }
}

/// The client for one call. With no configured origin or invoker the call is refused before any
/// credential is read, and `Client::new` checks the origin before it reads the credential file.
fn connect(cloud: &CloudConfig) -> Result<Client, RpcError> {
    let (origin, invoker) = origin_and_invoker(cloud)?;
    let adc = auth::default_adc_path().map_err(cloud_error)?;
    Client::new(origin, invoker, cloud.bucket.as_deref(), &adc).map_err(cloud_error)
}

/// The control origin and invoker that every `cloud.*` call needs. Either one being unset
/// refuses the call before anything is read or sent.
fn origin_and_invoker(cloud: &CloudConfig) -> Result<(&str, &str), RpcError> {
    let origin = cloud.origin.as_deref().ok_or_else(not_configured)?;
    let invoker = cloud.invoker.as_deref().ok_or_else(not_configured)?;
    Ok((origin, invoker))
}

/// The code for a daemon with no cloud origin, invoker or bucket configured. It is the whole detail, so a client
/// keys on the code and never on a sentence.
const NOT_CONFIGURED: &str = "cloud_not_configured";

fn not_configured() -> RpcError {
    RpcError::InvalidParamsDetail(NOT_CONFIGURED.to_owned())
}

/// The client for a call that moves an archive. Without a storage bucket the service would create the run and then
/// refuse its upload, so this refuses, under the same code, before anything is sent.
fn connect_for_transfer(cloud: &CloudConfig) -> Result<Client, RpcError> {
    if cloud.bucket.is_none() {
        return Err(not_configured());
    }
    connect(cloud)
}

/// A submit replay whose run is past upload but was never started: its create answered, its start did not.
const START_NOT_ACCEPTED: &str = "start_not_accepted";

/// Submit refusals that the same `request_uuid` can never get past: the id is past its window, an
/// earlier upload under it already landed, or its run was not started.
const NEW_REQUEST_ID_CODES: [&str; 3] =
    ["idempotency_expired", "upload_unknown", START_NOT_ACCEPTED];

/// Maps a cloud failure to the IPC failure. A refusal and a service's typed code are safe to show,
/// so they travel as the detail. Anything unexpected is `Internal`, and its cause goes to
/// diagnostics. A submit whose answer was lost is `Internal` as well: retry it with the same
/// `request_uuid`. A submit that the same `request_uuid` can never complete travels as one of
/// [`NEW_REQUEST_ID_CODES`], whatever the service's status, flagged so a client mints a new one.
fn cloud_error(error: CloudError) -> RpcError {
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
        _ => internal("cloud", &error),
    }
}

/// The upload of an exported source, shared by `cloud.submit` and dispatch (DPES-882). The source must
/// still be in its scratch directory until this returns.
fn submit_run(client: &Client, request: &submit::SubmitRequest) -> Result<Value, RpcError> {
    submit::submit(client, request).map_err(cloud_error)
}

/// The IPC answer to a refused cloud admission. Only a capacity refusal is transient
/// (`CapacityExhausted`); a grant refusal is `Forbidden`; a request the protocol does not take is
/// `InvalidParamsDetail`.
pub(super) fn cloud_refusal(refusal: CloudRefusal) -> RpcError {
    match refusal {
        CloudRefusal::Unauthorized => RpcError::Forbidden,
        CloudRefusal::QueueFull { .. } | CloudRefusal::ConcurrencyFull { .. } => {
            RpcError::CapacityExhausted
        }
        CloudRefusal::SourceTooLarge { .. } => {
            RpcError::InvalidParamsDetail("the source is larger than the cloud accepts".to_owned())
        }
        CloudRefusal::BatchTooLarge { .. } => RpcError::InvalidParamsDetail(
            "the batch adds more cloud tasks than the queue can hold".to_owned(),
        ),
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
        CloudRefusal::SubmitAttemptsExhausted { .. } | CloudRefusal::SubmitRejected { .. } => {
            RpcError::Internal
        }
    }
}

impl DaemonApi {
    /// The guard a cloud task passes before anything is written for it (DPES-882), in the approved
    /// order: authority, then protocol, then one free slot in the queue. Refusals are returned, not stored.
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

    /// Authority, then protocol: the refusals no capacity cures (DPES-882). A replacement runs this
    /// for each cloud task it makes, before its batch is written; the queue room is checked in the store.
    pub(super) fn cloud_permission(
        &self,
        project_id: &str,
        kind: TaskKind,
        agent: &str,
        selection: Option<&ModelSelection>,
    ) -> Result<(), RpcError> {
        self.cloud_grant(project_id, kind)?;
        let protocol = CloudProtocol {
            harnesses: &submit::HARNESSES,
            models: &submit::MODELS,
            thinking: &submit::THINKING_LEVELS,
        };
        execution_guard::admission_contract(
            agent,
            selection.and_then(|selection| selection.model.as_deref()),
            selection.and_then(|selection| selection.effort.as_deref()),
            &protocol,
        )
        .map_err(cloud_refusal)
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
}

impl Inner {
    /// Starts an upload worker for each queued cloud task that the free run slots and the upload bound
    /// allow (DPES-882). The tick only claims tasks: the grant, the export and every submit attempt, with
    /// its backoff, run on the worker.
    pub(crate) fn dispatch_cloud_tasks(&self) {
        let caps = self.config.cloud_caps;
        let diag = &self.config.diagnostics;
        let running = match self
            .store
            .count_cloud_tasks(TaskState::Running, caps.max_concurrent)
        {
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
        let budget = upload_budget(caps.max_concurrent, running, self.cloud_uploads_in_flight());
        if budget == 0 {
            return;
        }
        let mut started = 0;
        let mut after = 0;
        loop {
            let page =
                match self
                    .store
                    .cloud_task_page(TaskState::Queued, after, CLOUD_DISPATCH_PAGE_SIZE)
                {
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
                if self.start_cloud_upload(task_id) {
                    started += 1;
                }
            }
            after = last;
        }
    }

    /// Uploads in flight: the claims of workers that have not returned.
    fn cloud_uploads_in_flight(&self) -> usize {
        self.cloud_uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Starts the worker that submits `task_id`, unless a worker already holds it. Returns whether a worker
    /// started. A worker that cannot start drops its claim with the closure, so nothing stays held.
    fn start_cloud_upload(&self, task_id: String) -> bool {
        let Some(claim) = UploadClaim::take(&self.cloud_uploads, task_id) else {
            return false;
        };
        let store = Arc::clone(&self.store);
        let config = self.config.clone();
        let spawned = std::thread::Builder::new()
            .name("cloud-submit".to_owned())
            .spawn(move || {
                let claim = claim;
                submit_cloud_run(&store, &config, &claim.task_id);
            });
        match spawned {
            Ok(_) => true,
            Err(error) => {
                self.config.diagnostics.error(
                    "cloud",
                    "cloud_worker_unstarted",
                    &[("error", &error.to_string())],
                );
                false
            }
        }
    }
}

/// Where a launch uploads, and how it waits between submit attempts: the cloud client and the thread in
/// production, a recording fake in tests (DPES-882).
pub(super) trait Uploader {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError>;

    fn pause(&self, pause: Duration) {
        std::thread::sleep(pause);
    }
}

impl Uploader for Client {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError> {
        submit::submit(self, request)
    }
}

/// A task's upload claim, held by its worker until the worker returns. Dropping it releases the claim, so
/// a worker that never starts releases it too (DPES-882).
struct UploadClaim {
    uploads: Arc<Mutex<BTreeSet<String>>>,
    task_id: String,
}

impl UploadClaim {
    /// Claims `task_id`, or returns `None` when a worker already holds it.
    fn take(uploads: &Arc<Mutex<BTreeSet<String>>>, task_id: String) -> Option<Self> {
        let inserted = uploads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(task_id.clone());
        inserted.then(|| Self {
            uploads: Arc::clone(uploads),
            task_id,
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
            Self::Refused(refusal) => format!("{refusal:?}"),
            Self::Fault(error) => format!("{error:?}"),
        }
    }
}

/// Dispatches one queued cloud task (DPES-882). The only path that uploads a cloud run. Order: the grant
/// is re-checked (revoked: cancelled, nothing uploaded); a run slot must be free (none free: the task
/// stays queued); then the launch, which starts the run or fails the task with its typed reason.
pub(crate) fn submit_cloud_run(store: &SqliteStore, config: &ExecutorConfig, task_id: &str) {
    submit_cloud_run_with(store, config, task_id, || connect(&config.cloud));
}

/// [`submit_cloud_run`] over any uploader. `connect` runs only after every refusal before the upload has passed.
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
            let reason = format!("{:?}", CloudRefusal::Unauthorized);
            if let Err(error) = store.cancel_cloud_task(task_id, &reason) {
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
    let failure = match launch(store, config, task_id, &task, connect) {
        Ok(run_id) => match store.start_cloud_run(task_id, &run_id) {
            Ok(_) => return,
            Err(error) => LaunchFailure::Fault(map_store_error(error)),
        },
        Err(failure) => failure,
    };
    let reason = failure.reason();
    diag.warn(
        "cloud",
        "cloud_run_not_started",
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

/// Launches the task's run (DPES-882 guard order, after the grant and the run slot): the run settings,
/// the origin repository, the export and its size check, then the submit under the retry rules. Nothing
/// is uploaded unless every earlier step passes. Returns the run id the service issued.
fn launch<U: Uploader>(
    store: &SqliteStore,
    config: &ExecutorConfig,
    task_id: &str,
    task: &TaskRecord,
    connect: impl FnOnce() -> Result<U, RpcError>,
) -> Result<String, LaunchFailure> {
    let settings = config.cloud_run.as_ref().map_err(|error| {
        LaunchFailure::Refused(match error {
            CloudRunSettingsError::Missing(setting) => {
                CloudRefusal::MissingSetting { setting }
            }
            CloudRunSettingsError::Invalid(setting) => {
                CloudRefusal::InvalidSetting { setting }
            }
        })
    })?;
    let project = store
        .get_project(&task.contract.project_id)
        .map_err(|error| LaunchFailure::Fault(map_store_error(error)))?;
    let origin_repository = origin_repository_of(Path::new(&project.root_path))
        .map_err(|reason| LaunchFailure::Refused(CloudRefusal::OriginRepository { reason }))?;
    let contract = &task.contract;
    let base = task
        .assignment
        .as_ref()
        .and_then(|assignment| assignment.base_commit.clone())
        .ok_or_else(|| {
            LaunchFailure::Fault(RpcError::InvalidParamsDetail(
                "the task has no pinned base commit".to_owned(),
            ))
        })?;
    let model = contract
        .model_selection
        .as_ref()
        .and_then(|selection| selection.model.clone());
    let thinking = contract
        .model_selection
        .as_ref()
        .and_then(|selection| selection.effort.clone());
    let (Some(model), Some(thinking)) = (model, thinking) else {
        return Err(LaunchFailure::Fault(RpcError::InvalidParamsDetail(
            "the cloud run needs a model and a thinking level".to_owned(),
        )));
    };
    with_scratch(|scratch| {
        let task_file = scratch.join("task.txt");
        fs::write(&task_file, contract.objective.as_bytes())
            .map_err(|error| internal("cloud", &error))?;
        let exported = source::export(Path::new(&project.root_path), &base, &task_file, scratch)
            .map_err(|error| LaunchFailure::Fault(cloud_error(error)))?;
        execution_guard::source_size(exported.archive_size, config.cloud_caps.source_max_bytes)
            .map_err(LaunchFailure::Refused)?;
        let uploader = connect()?;
        // The request id is durable before the first attempt: the first stored one wins, so a restart replays it.
        let request_uuid = store
            .ensure_cloud_request(task_id, &submit::new_request_id())
            .map_err(map_store_error)?;
        let mut request = submit::SubmitRequest {
            source: exported,
            target: settings.target.clone(),
            harness: contract.agent.clone(),
            model,
            thinking,
            toolchain_profile: settings.toolchain_profile.clone(),
            max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
            task_id: contract.id.clone(),
            workflow_correlation: contract.id.clone(),
            origin_repository,
            assignment_id: None,
            request_uuid: Some(request_uuid),
        };
        let receipt = submit_attempts(
            &mut request,
            || store.begin_cloud_attempt(task_id).map_err(map_store_error),
            |sent| uploader.upload(sent),
            |expired, fresh| rotate_request_uuid(store, task_id, expired, fresh),
            |pause| uploader.pause(pause),
        )?;
        receipt["run_id"]
            .as_str()
            .map(str::to_owned)
            .ok_or(LaunchFailure::Fault(RpcError::Internal))
    })
}

/// Submits `request` under the retry rules of DPES-882 decision 002-3. `begin` records each attempt in the
/// store and returns the count so far, so the bound holds across a restart: past `CLOUD_SUBMIT_ATTEMPTS`
/// the launch is refused without sending. A lost answer, or a refusal the service marks retryable, is
/// retried with the same request id and source, after a backoff that doubles from `CLOUD_SUBMIT_BACKOFF_SECS`.
/// An expired id is replaced by what `rotate` returns. Any other refusal is permanent.
pub(super) fn submit_attempts(
    request: &mut submit::SubmitRequest,
    mut begin: impl FnMut() -> Result<u32, RpcError>,
    mut send: impl FnMut(&submit::SubmitRequest) -> Result<Value, CloudError>,
    mut rotate: impl FnMut(&str, &str) -> Result<String, RpcError>,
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
        match send(request) {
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
            Err(error) => {
                return Err(LaunchFailure::Refused(CloudRefusal::SubmitRejected {
                    detail: error.to_string(),
                }))
            }
        }
    }
}

/// Swaps an expired request id for `fresh` while the stored id is still `expired`. Otherwise another
/// attempt already rotated it, so the stored id is the one to replay (DPES-882 decision 002-3).
fn rotate_request_uuid(
    store: &SqliteStore,
    task_id: &str,
    expired: &str,
    fresh: &str,
) -> Result<String, RpcError> {
    if store
        .rotate_cloud_request_uuid(task_id, expired, fresh)
        .map_err(map_store_error)?
    {
        return Ok(fresh.to_owned());
    }
    store
        .cloud_request_uuid(task_id)
        .map_err(map_store_error)?
        .ok_or(RpcError::Internal)
}

/// The `owner/name` of the project repository's `origin` remote (DPES-882 decision 002-1). A repository
/// with no origin, or an origin the parser refuses, is a permanent refusal.
fn origin_repository_of(root: &Path) -> Result<String, &'static str> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["remote", "get-url", "origin"])
        .output()
        .map_err(|_| "the project repository could not be read")?;
    if !output.status.success() {
        return Err("the project repository has no origin remote");
    }
    let url = std::str::from_utf8(&output.stdout).map_err(|_| "the origin URL is not UTF-8")?;
    origin_repository_from_url(url.trim())
}

/// Parses `owner/name` from an origin URL: `https://github.com/`, `ssh://github.com/`, or `github.com:`
/// (`.git` optional). Userinfo is refused in every form, the SSH user `git` included, and never stripped,
/// so a credential in a remote is never kept or used (DPES-882 amendment A1). The refusal names `origin`,
/// never the URL.
pub(super) fn origin_repository_from_url(url: &str) -> Result<String, &'static str> {
    let not_github = "the origin is not a GitHub repository";
    let (authority, path) = match url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
    {
        Some(rest) => rest.split_once('/').ok_or(not_github)?,
        None => url.split_once(':').ok_or(not_github)?,
    };
    if authority.contains('@') {
        return Err("the origin URL carries credentials, which the cloud path does not accept");
    }
    if authority != "github.com" {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::ExecutorConfig;

    const INVOKER: &str = "invoker@project.iam.gserviceaccount.com";
    const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";

    fn new_api(cloud: CloudConfig) -> (tempfile::TempDir, DaemonApi) {
        let directory = tempfile::tempdir().unwrap();
        let mut config = ExecutorConfig::for_data_dir(directory.path());
        config.cloud = cloud;
        let api = DaemonApi::with_config(
            directory.path(),
            config,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
            Arc::new(crate::base_resolver::FakeBaseResolver::new()),
        )
        .unwrap();
        (directory, api)
    }

    fn configured(origin: &str) -> CloudConfig {
        CloudConfig {
            origin: Some(origin.to_owned()),
            invoker: Some(INVOKER.to_owned()),
            bucket: Some("bucket-one".to_owned()),
        }
    }

    fn submit_params(directory: &Path) -> Value {
        json!({
            "repo": directory.display().to_string(),
            "commit": "0123456789abcdef0123456789abcdef01234567",
            "task_file": directory.join("task.txt").display().to_string(),
            "target": "target-one",
            "harness": "pi",
            "model": "model-one",
            "thinking": "low",
            "toolchain_profile": "profile-one",
            "max_runtime_seconds": 300,
            "task_id": "task-one",
            "workflow_correlation": "correlation-one",
            "origin_repository": "mc-innersource/motif-mcao",
        })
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
            ("submit", api.cloud_submit(submit_params(directory))),
            ("status", api.cloud_status(run.clone())),
            ("logs", api.cloud_logs(logs)),
            ("cancel", api.cloud_cancel(run)),
            ("fetch", api.cloud_fetch(fetch)),
            ("result_import", api.cloud_result_import(import)),
        ]
        .into_iter()
        .map(|(name, result)| (name, result.unwrap_err()))
        .collect()
    }

    #[test]
    fn every_cloud_call_is_refused_when_no_origin_or_invoker_is_configured() {
        let unset = CloudConfig::default();
        let no_invoker = CloudConfig {
            invoker: None,
            ..configured("https://control.example.invalid")
        };
        let no_origin = CloudConfig {
            origin: None,
            ..configured("https://control.example.invalid")
        };
        for cloud in [unset, no_invoker, no_origin] {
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
            api.cloud_submit(submit_params(directory.path()))
                .unwrap_err(),
            api.cloud_fetch(fetch).unwrap_err(),
            api.cloud_result_import(import).unwrap_err(),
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
        let (directory, api) = new_api(CloudConfig::default());
        let mut params = submit_params(directory.path());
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
}
