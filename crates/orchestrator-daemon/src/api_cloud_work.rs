use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use orchestrator_cloud::submit::IDEMPOTENCY_EXPIRED;
use orchestrator_cloud::work::{self, Approval, Draft, WorkReference};
use orchestrator_cloud::{toolchain, Error as CloudError};
use orchestrator_core::execution_guard::CloudRefusal;
use orchestrator_store::{CloudWorkApproval, ReviewedCloudInput};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::cloud::{cloud_refusal, connect, connect_for_transfer};
use super::{parse_params, record_internal_cause, DaemonApi, RpcError};
use crate::executor::{CloudRunSettings, CloudRunSettingsError};

#[path = "api_cloud_work_save.rs"]
mod save;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SubmitParams {
    draft: Draft,
    approval: Approval,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RunParams {
    reference: WorkReference,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveParams {
    reference: WorkReference,
    package_sha256: String,
    name: String,
    directory: PathBuf,
}

impl DaemonApi {
    pub(super) fn cloud_work_preview(&self, params: Value) -> Result<Value, RpcError> {
        let draft = parse_params(params)?;
        answer(work::prepare(&draft).map_err(work_error)?.preview())
    }

    pub(super) fn cloud_work_submit(&self, params: Value) -> Result<Value, RpcError> {
        self.submit_cloud_work_with(
            params,
            |params, settings| {
                let client = connect_for_transfer(&self.config.cloud)?;
                answer(
                    work::submit(
                        &client,
                        &params.draft,
                        &params.approval,
                        &settings.target,
                        settings
                            .toolchain_profile
                            .as_deref()
                            .unwrap_or(toolchain::STANDARD),
                    )
                    .map_err(work_error)?,
                )
            },
            |reference| {
                let client = connect(&self.config.cloud)?;
                let mut status = answer(work::status(&client, reference).map_err(work_error)?)?;
                Ok(if status["state"] == "awaiting_upload" {
                    json!("submission_unconfirmed")
                } else {
                    status["state"].take()
                })
            },
        )
    }

    fn submit_cloud_work_with(
        &self,
        params: Value,
        submit: impl FnOnce(SubmitParams, &CloudRunSettings) -> Result<Value, RpcError>,
        read_state: impl FnOnce(&WorkReference) -> Result<Value, RpcError>,
    ) -> Result<Value, RpcError> {
        let cloud = &self.config.cloud;
        let encoded = serde_json::to_vec(&(&cloud.origin, &cloud.invoker, &params))
            .map_err(|_| RpcError::Internal)?;
        let fingerprint = format!("{:x}", Sha256::digest(encoded));
        let input_policy = params["draft"]["input_policy"]
            .as_str()
            .ok_or(RpcError::InvalidParams)?
            .to_owned();
        let approval_sha256 = params["approval"]["approval_sha256"]
            .as_str()
            .ok_or(RpcError::InvalidParams)?
            .to_owned();
        let params: SubmitParams = parse_params(params)?;
        let held = {
            let _pause = self
                .config
                .work_pause_gate
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let settings = self
                .store
                .orchestrator_settings()
                .map_err(super::map_store_error)?;
            self.dispatch_held(&settings)
        };
        if held {
            let Some(reference) = self
                .store
                .cloud_work_reference(&fingerprint)
                .map_err(crate::idempotency::map_store_error)?
            else {
                return Err(RpcError::ConflictDetail(
                    "Cloud dispatch is paused. Resume dispatch, then retry the same reviewed request."
                        .to_owned(),
                ));
            };
            let parsed = serde_json::from_value(reference.clone())
                .map_err(|error| super::internal("cloud_work", &error))?;
            // Recheck service ownership. A paused replay may read, but cannot resume an upload or start.
            let status = read_state(&parsed)?;
            return Ok(json!({"reference": reference, "status": status}));
        }

        // The daemon's cap counts scheduled project tasks only. The service admits owner work
        // against its own per-owner quota, which also sees runs from other daemon instances.
        let settings = self
            .config
            .cloud_run
            .as_ref()
            .map_err(work_settings_error)?;
        // The transport independently remeasures and checks this same digest before sending bytes.
        let preview = work::prepare(&params.draft).map_err(work_error)?.preview();
        if answer(preview.approval)?["approval_sha256"] != approval_sha256 {
            return Err(detail(
                "work changed after preview; review the inputs again",
            ));
        }
        self.store
            .record_cloud_work_approval(
                &fingerprint,
                CloudWorkApproval {
                    approval_sha256,
                    input_policy,
                    inputs: preview
                        .inputs
                        .into_iter()
                        .map(|input| ReviewedCloudInput {
                            path: input.path,
                            sha256: input.file.sha256,
                        })
                        .collect(),
                },
            )
            .map_err(|error| super::internal("cloud_work_approval", &error))?;

        let receipt = submit(params, settings)?;
        if let Err(error) = self.store.record_cloud_work_receipt(&fingerprint, &receipt) {
            // The run already exists. Return its reference even if the journal could not record it.
            record_internal_cause("cloud_work_receipt", &error);
        }
        Ok(receipt)
    }

    pub(super) fn cloud_work_status(&self, params: Value) -> Result<Value, RpcError> {
        let params: RunParams = parse_params(params)?;
        let client = connect(&self.config.cloud)?;
        answer(work::status(&client, &params.reference).map_err(work_error)?)
    }

    pub(super) fn cloud_work_result(&self, params: Value) -> Result<Value, RpcError> {
        let params: RunParams = parse_params(params)?;
        let client = connect_for_transfer(&self.config.cloud)?;
        let verified = work::fetch(&client, &params.reference).map_err(work_error)?;
        Ok(
            json!({"report": verified.report(), "outputs": verified.files().collect::<Vec<_>>(), "package_sha256": verified.sha256()}),
        )
    }

    pub(super) fn cloud_work_save(&self, params: Value) -> Result<Value, RpcError> {
        let params: SaveParams = parse_params(params)?;
        if !params.directory.is_absolute() {
            return Err(detail("choose an absolute save directory"));
        }
        let client = connect_for_transfer(&self.config.cloud)?;
        let verified = work::fetch(&client, &params.reference).map_err(work_error)?;
        if params.package_sha256 != verified.sha256() {
            return Err(detail("the work result changed; inspect it again"));
        }
        let bytes = verified
            .output(&params.name)
            .ok_or_else(|| detail("that filename is not in the verified result"))?;
        save_new(&params.directory, &params.name, bytes)?;
        Ok(json!({"saved": params.name}))
    }
}

fn answer(value: impl Serialize) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|_| RpcError::Internal)
}

fn detail(message: &str) -> RpcError {
    RpcError::InvalidParamsDetail(message.to_owned())
}

fn work_settings_error(error: &CloudRunSettingsError) -> RpcError {
    match error {
        CloudRunSettingsError::Missing("AGENT_ORCH_CLOUD_TARGET") => {
            detail("cloud_work_target_not_configured")
        }
        CloudRunSettingsError::Missing(setting) => {
            cloud_refusal(CloudRefusal::MissingSetting { setting })
        }
        CloudRunSettingsError::Invalid(setting) => {
            cloud_refusal(CloudRefusal::InvalidSetting { setting })
        }
    }
}

fn work_error(error: CloudError) -> RpcError {
    match error {
        CloudError::Refused(message) => detail(&message),
        CloudError::Credentials(_) => detail("cloud_sign_in_required"),
        CloudError::Http { ref code, .. } if code == IDEMPOTENCY_EXPIRED => {
            detail("cloud_work_idempotency_expired")
        }
        CloudError::Http {
            status: 401 | 403, ..
        } => RpcError::Forbidden,
        CloudError::Http { status: 404, .. } => RpcError::NotFound,
        CloudError::Http { status: 409, .. } => RpcError::Conflict,
        CloudError::Http { status: 429, .. } => RpcError::CapacityExhausted,
        CloudError::Http {
            status: 400..=499, ..
        } => detail("the cloud service refused this work request"),
        other => {
            match other {
                CloudError::Http { status, .. } => record_internal_cause(
                    "cloud_work",
                    &format_args!("cloud service returned HTTP {status}"),
                ),
                _ => record_internal_cause("cloud_work", &other),
            }
            RpcError::Internal
        }
    }
}

fn save_new(directory: &Path, name: &str, bytes: &[u8]) -> Result<(), RpcError> {
    save::publish(directory, name, bytes).map_err(|error| match error.kind() {
        ErrorKind::AlreadyExists => detail("that file already exists; nothing was overwritten"),
        ErrorKind::NotFound | ErrorKind::NotADirectory => detail("Choose an existing save directory."),
        ErrorKind::PermissionDenied => detail(
            "Permission denied. Choose a writable save directory whose entries and parent directories cannot be replaced by other users.",
        ),
        _ => {
            record_internal_cause("cloud_work_save", &error);
            detail("could not save to that directory; no existing file was replaced")
        }
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use orchestrator_diagnostics::Diagnostics;
    use orchestrator_store::SettingsPatch;

    use super::*;
    use crate::executor::{CloudRunSettings, ExecutorConfig};

    fn daemon(directory: &Path, diagnostics: Diagnostics) -> DaemonApi {
        let mut config = ExecutorConfig::for_data_dir(directory);
        config.cloud_run = Ok(CloudRunSettings {
            target: "test".to_owned(),
            toolchain_profile: None,
            attribution: false,
        });
        config.diagnostics = diagnostics;
        DaemonApi::with_config(
            directory,
            config,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
            Arc::new(crate::base_resolver::FakeBaseResolver::new()),
            Arc::new(crate::api::project_root::FakeRoots::new()),
        )
        .unwrap()
    }

    fn submission() -> Value {
        json!({
            "draft": {"kind": "report", "input_policy": "synthetic", "task": "Report the results.",
                      "inputs": [], "outputs": []},
            "approval": {"request_uuid": "325c49e3-162b-4b3d-9bf4-82a66be47bac",
                         "approval_sha256": "a".repeat(64)}
        })
    }

    fn set_pause(api: &DaemonApi, paused: bool) {
        api.store
            .update_orchestrator_settings(&SettingsPatch {
                work_paused: Some(paused),
                ..Default::default()
            })
            .unwrap();
    }

    fn work_audit(directory: &Path) -> Vec<(String, Value)> {
        use sqlx::Connection;
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let url = format!("sqlite://{}", directory.join("store.sqlite").display());
                let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
                let rows: Vec<(String, String)> =
                    sqlx::query_as("SELECT kind, payload FROM cloud_work_audit ORDER BY sequence")
                        .fetch_all(&mut connection)
                        .await
                        .unwrap();
                rows.into_iter()
                    .map(|(kind, payload)| (kind, serde_json::from_str(&payload).unwrap()))
                    .collect()
            })
    }

    #[test]
    fn cloud_work_records_reviewed_metadata_before_send_and_keeps_the_receipt_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let api = daemon(directory.path(), Diagnostics::memory());
        set_pause(&api, false);
        let path = directory.path().join("reviewed.txt");
        let content = b"Private reviewed input.";
        fs::write(&path, content).unwrap();
        let draft = json!({
            "kind": "report", "input_policy": "approved", "task": "Private work instructions.",
            "inputs": [&path], "outputs": []
        });
        let preview = api.cloud_work_preview(draft.clone()).unwrap();
        let params = json!({"draft": draft, "approval": preview["approval"]});
        fs::write(&path, b"Changed after review.").unwrap();
        assert_eq!(
            api.submit_cloud_work_with(
                params.clone(),
                |_, _| panic!("sent an input that changed after review"),
                |_| panic!("read a run on first submit")
            ),
            Err(detail(
                "work changed after preview; review the inputs again"
            ))
        );
        assert!(work_audit(directory.path()).is_empty());

        fs::write(&path, content).unwrap();
        let receipt = json!({
            "reference": {"run_id": "run_0123456789abcdef0123456789abcdef",
                          "source_sha256": preview["source_sha256"], "kind": "report", "outputs": []},
            "status": "submission_unconfirmed"
        });
        api.submit_cloud_work_with(
            params.clone(),
            |_, _| {
                let rows = work_audit(directory.path());
                let [(kind, grant)] = rows.as_slice() else {
                    panic!("expected only the approval before sending: {rows:?}");
                };
                assert_eq!(kind, "cloud_work.export_authorized");
                assert_eq!(grant["input_policy"], "approved");
                assert_eq!(
                    grant["approval_sha256"],
                    params["approval"]["approval_sha256"]
                );
                assert_eq!(
                    grant["inputs"],
                    json!([{"path": path, "sha256": format!("{:x}", Sha256::digest(content))}])
                );
                assert!(!grant.to_string().contains("Private "));
                Ok(receipt.clone())
            },
            |_| panic!("read a run on first submit"),
        )
        .unwrap();

        set_pause(&api, true);
        drop(api);
        let api = daemon(directory.path(), Diagnostics::memory());
        let rows = work_audit(directory.path());
        let [(_, grant), (kind, admitted)] = rows.as_slice() else {
            panic!("expected an approval and a receipt: {rows:?}");
        };
        assert_eq!(kind, "cloud_work.run_admitted");
        assert_eq!(admitted["run_id"], receipt["reference"]["run_id"]);
        assert_eq!(admitted["status"], "submission_unconfirmed");
        assert_eq!(
            admitted["request_fingerprint"],
            grant["request_fingerprint"]
        );
        assert_eq!(api.store.verify_cloud_work_audit_chain().unwrap(), 2);
        assert_eq!(api.store.verify_audit_chain().unwrap().head_sequence, 0);
        assert!(api.store.stream_events_after(0, 20).unwrap().is_empty());
        api.submit_cloud_work_with(
            params,
            |_, _| panic!("sent again while paused"),
            |_| Ok(json!("running")),
        )
        .unwrap();
        assert_eq!(work_audit(directory.path()), rows);
    }

    #[test]
    fn paused_submit_blocks_new_work_but_replays_the_same_receipt_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let api = daemon(directory.path(), Diagnostics::memory());
        let mut params = submission();
        params["approval"] =
            api.cloud_work_preview(params["draft"].clone()).unwrap()["approval"].clone();
        set_pause(&api, true);
        assert_eq!(
            api.submit_cloud_work_with(
                params.clone(),
                |_, _| panic!("submitted while paused"),
                |_| panic!("looked up an unknown run")
            ),
            Err(RpcError::ConflictDetail(
                "Cloud dispatch is paused. Resume dispatch, then retry the same reviewed request."
                    .to_owned()
            ))
        );
        set_pause(&api, false);
        let receipt = json!({
            "reference": {"run_id": "run_0123456789abcdef0123456789abcdef",
                          "source_sha256": "b".repeat(64), "kind": "report", "outputs": []},
            "status": "submission_unconfirmed"
        });
        assert_eq!(
            api.submit_cloud_work_with(
                params.clone(),
                |_, _| Ok(receipt.clone()),
                |_| panic!("replayed before submit")
            )
            .unwrap(),
            receipt
        );

        set_pause(&api, true);
        drop(api);
        let api = daemon(directory.path(), Diagnostics::memory());
        let replayed = api
            .submit_cloud_work_with(
                params.clone(),
                |_, _| panic!("re-uploaded while paused"),
                |reference| {
                    assert_eq!(answer(reference).unwrap(), receipt["reference"]);
                    Ok(json!("running"))
                },
            )
            .unwrap();
        assert_eq!(replayed["reference"], receipt["reference"]);
        assert_eq!(replayed["status"], "running");
        assert_eq!(
            api.submit_cloud_work_with(
                params.clone(),
                |_, _| panic!("submitted while paused"),
                |_| Err(RpcError::Forbidden)
            ),
            Err(RpcError::Forbidden)
        );

        let mut changed = params.clone();
        changed["draft"]["task"] = json!("A different task.");
        assert_eq!(
            api.submit_cloud_work_with(
                changed,
                |_, _| panic!("submitted while paused"),
                |_| panic!("replayed a different draft")
            ),
            Err(RpcError::ConflictDetail(
                "Cloud dispatch is paused. Resume dispatch, then retry the same reviewed request."
                    .to_owned()
            ))
        );

        set_pause(&api, false);
        assert_eq!(
            api.submit_cloud_work_with(
                params,
                |_, _| Err(RpcError::CapacityExhausted),
                |_| panic!("read-only replay replaced an active retry")
            ),
            Err(RpcError::CapacityExhausted)
        );
    }

    #[test]
    fn a_work_submit_names_the_actual_invalid_setting() {
        let directory = tempfile::tempdir().unwrap();
        let mut api = daemon(directory.path(), Diagnostics::memory());
        set_pause(&api, false);
        for setting in [
            "AGENT_ORCH_CLOUD_TARGET",
            "AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE",
            "AGENT_ORCH_CLOUD_ATTRIBUTION",
        ] {
            api.config.cloud_run = Err(CloudRunSettingsError::Invalid(setting));
            assert_eq!(
                api.cloud_work_submit(submission()),
                Err(detail(&format!("the daemon's {setting} is invalid")))
            );
        }
        api.config.cloud_run = Err(CloudRunSettingsError::Missing("AGENT_ORCH_CLOUD_TARGET"));
        assert_eq!(
            api.cloud_work_submit(submission()),
            Err(detail("cloud_work_target_not_configured"))
        );
    }

    #[test]
    fn unknown_work_failures_keep_fixed_details_and_record_only_safe_causes() {
        let directory = tempfile::tempdir().unwrap();
        let diagnostics = Diagnostics::memory();
        let api = daemon(directory.path(), diagnostics.clone());
        for error in [
            CloudError::NoAnswer,
            CloudError::Local("disk failed password=EXAMPLE_SENSITIVE_VALUE".to_owned()),
            CloudError::Http {
                status: 503,
                code: "untrusted-code".to_owned(),
                message: "untrusted body".to_owned(),
                retryable: true,
            },
        ] {
            assert_eq!(
                api.report_internal(|| work_error(error)),
                RpcError::Internal
            );
        }
        let lines = diagnostics.lines().join("\n");
        assert!(lines.contains("outcome is unknown"), "{lines}");
        assert!(lines.contains("disk failed"), "{lines}");
        assert!(lines.contains("HTTP 503"), "{lines}");
        for redacted in [
            "EXAMPLE_SENSITIVE_VALUE",
            "untrusted-code",
            "untrusted body",
        ] {
            assert!(!lines.contains(redacted), "{lines}");
        }
        assert_eq!(
            work_error(CloudError::Http {
                status: 409,
                code: orchestrator_cloud::submit::IDEMPOTENCY_EXPIRED.to_owned(),
                message: "untrusted body".to_owned(),
                retryable: false,
            }),
            detail("cloud_work_idempotency_expired")
        );
    }

    #[cfg(unix)]
    #[test]
    fn save_rejects_a_replaceable_directory_and_its_children() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let shared = directory.path().join("shared");
        let nested = shared.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::set_permissions(&shared, fs::Permissions::from_mode(0o770)).unwrap();
        for unsafe_directory in [&shared, &nested] {
            assert_eq!(
                save_new(unsafe_directory, "findings.txt", b"report"),
                Err(detail(
                    "Permission denied. Choose a writable save directory whose entries and parent directories cannot be replaced by other users."
                ))
            );
            assert!(!unsafe_directory.join("findings.txt").exists());
        }
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&nested).unwrap().count(), 0);
    }

    #[test]
    fn save_requires_an_existing_directory() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing");
        let file = directory.path().join("regular.txt");
        fs::write(&file, b"original").unwrap();
        for destination in [&missing, &file] {
            assert_eq!(
                save_new(destination, "findings.txt", b"report"),
                Err(detail("Choose an existing save directory."))
            );
        }
        assert!(!missing.exists());
        assert_eq!(fs::read(&file).unwrap(), b"original");
    }

    #[cfg(windows)]
    #[test]
    fn save_refuses_a_directory_it_cannot_pin() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ADD_FILE, FILE_FLAG_BACKUP_SEMANTICS};

        let directory = tempfile::tempdir().unwrap();
        let _writable = fs::OpenOptions::new()
            .access_mode(FILE_ADD_FILE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(directory.path())
            .unwrap();
        assert!(save_new(directory.path(), "findings.txt", b"report").is_err());
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn save_publishes_a_private_complete_file_and_refuses_to_replace_it() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("findings.txt");
        save_new(directory.path(), "findings.txt", b"original report").unwrap();
        assert!(orchestrator_private_fs::is_owner_only(&path).unwrap());
        assert!(save_new(directory.path(), "findings.txt", b"replacement").is_err());
        assert_eq!(fs::read(path).unwrap(), b"original report");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn save_does_not_follow_an_existing_output_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("not-created.txt");
        std::os::unix::fs::symlink(&target, directory.path().join("findings.txt")).unwrap();
        assert!(save_new(directory.path(), "findings.txt", b"no").is_err());
        assert!(!target.exists());
    }
}
