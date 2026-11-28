//! DPES-881: the motif-mcao-cloud client over IPC. Every `cloud.*` method is user-only
//! (`USER_ONLY_METHODS`), so only the desktop's approver session reaches these handlers. The
//! control origin, the invoker, and the storage bucket come from the daemon's own configuration
//! (`CloudConfig`), never from a call: the bearer is minted for the configured origin and sent
//! nowhere else, and signed storage URLs must name the configured bucket. Archives and bundles that
//! the call does not keep go into an owner-only scratch directory, removed on return.

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_cloud::{auth, import, source, submit, Client, Error as CloudError};
use orchestrator_git::{
    is_safe_branch_name, release_review_worktree, reopen_review_worktree, slot_git_command,
    Released, ReviewGuard, Treehouse,
};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::*;
use crate::executor::{unix_now_ms, CloudConfig};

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
            submit::submit(&client, &request).map_err(cloud_error)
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
            let review =
                import::create_review_ref(repository.path(), &fetched).map_err(cloud_error)?;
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
        let _guard = crate::executor::lock(&REVIEW_CHECKOUTS);
        let review_guard = ReviewGuard::for_repository(repository).map_err(review_error)?;
        let review = import::create_review_ref(repository.path(), fetched).map_err(cloud_error)?;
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

/// Refuses a call that moves an archive when the origin, invoker or bucket is unset, before
/// anything is sent.
fn ensure_transfer_configured(cloud: &CloudConfig) -> Result<(), RpcError> {
    origin_and_invoker(cloud)?;
    if cloud.bucket.is_none() {
        return Err(not_configured());
    }
    Ok(())
}

/// The client for a call that moves an archive. Without a storage bucket the service would create the run and then
/// refuse its upload, so this refuses, under the same code, before anything is sent.
fn connect_for_transfer(cloud: &CloudConfig) -> Result<Client, RpcError> {
    ensure_transfer_configured(cloud)?;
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
fn with_scratch<T>(work: impl FnOnce(&Path) -> Result<T, RpcError>) -> Result<T, RpcError> {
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
            ("result_import", api.cloud_result_import(import.clone())),
            ("review_checkout", api.cloud_review_checkout(import)),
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
        import::create_review_ref(repository.path(), &fetched).unwrap();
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
