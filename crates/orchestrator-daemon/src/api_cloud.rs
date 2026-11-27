//! DPES-881: the motif-mcao-cloud client over IPC. Every `cloud.*` method is user-only
//! (`USER_ONLY_METHODS`), so only the desktop's approver session reaches these handlers. The
//! control origin, the invoker, and the storage bucket come from the daemon's own configuration
//! (`CloudConfig`), never from a call: the bearer is minted for the configured origin and sent
//! nowhere else, and signed storage URLs must name the configured bucket. Archives and bundles that
//! the call does not keep go into an owner-only scratch directory, removed on return.

use std::fs;
use std::path::{Path, PathBuf};

use orchestrator_cloud::{auth, import, source, submit, Client, Error as CloudError};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::*;
use crate::executor::CloudConfig;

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
