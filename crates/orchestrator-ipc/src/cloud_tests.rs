//! The `cloud.*` IPC methods through the public `Client` and `Server` API (DPES-881). The fake
//! daemon records each call that reaches its handler, so a refusal at a gate (negotiation or the
//! user-only check) is told apart from a call the daemon answered. The cloud service is never
//! contacted, and no origin, invoker, or credential appears here. No platform-specific socket
//! code, so these also compile and run on Windows.

use crate::grants_tests::{connect, serve, stop};
use crate::{
    ApproverSecret, Capability, Client, IpcError, IpcEvent, RpcError, RpcHandler,
    DEFAULT_IO_TIMEOUT,
};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// The typed refusal the daemon gives when a cloud origin, invoker or bucket is not configured (`api_cloud.rs`).
const NOT_CONFIGURED: &str = "cloud_not_configured";

/// Answers every `cloud.*` call and records each call that reaches it. With `configured: false`
/// it refuses each call the way the daemon does with no cloud configuration.
struct CloudDaemon {
    configured: bool,
    calls: Mutex<Vec<(String, Value)>>,
}

impl CloudDaemon {
    fn new(configured: bool) -> Arc<Self> {
        Arc::new(Self {
            configured,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

impl RpcHandler for CloudDaemon {
    fn capabilities(&self) -> Vec<Capability> {
        vec![Capability::Health, Capability::Cloud]
    }

    fn dispatch(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        self.calls
            .lock()
            .unwrap()
            .push((method.to_owned(), params.clone()));
        if let Some(error) = params.get("fake_error") {
            return Err(serde_json::from_value(error.clone()).unwrap());
        }
        if !self.configured {
            return Err(RpcError::InvalidParamsDetail(NOT_CONFIGURED.to_owned()));
        }
        Ok(json!({"method": method, "params": params}))
    }

    fn events_after(&self, _after_sequence: i64, _limit: usize) -> Result<Vec<IpcEvent>, RpcError> {
        Ok(Vec::new())
    }
}

#[test]
fn repo_less_work_methods_require_the_owner_before_touching_files_or_runs() {
    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(true);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut agent = connect(dir.path(), &[Capability::Cloud], None);
    let mut owner = connect(dir.path(), &[Capability::Cloud], Some(&approver));
    for operation in [
        crate::CloudWorkOperation::Preview,
        crate::CloudWorkOperation::Submit,
        crate::CloudWorkOperation::Status,
        crate::CloudWorkOperation::Result,
        crate::CloudWorkOperation::Save,
    ] {
        assert!(matches!(
            agent.cloud_work(operation, json!({})),
            Err(IpcError::Forbidden)
        ));
        owner.cloud_work(operation, json!({})).unwrap();
    }
    assert_eq!(
        daemon
            .calls()
            .iter()
            .map(|(method, _)| method.as_str())
            .collect::<Vec<_>>(),
        [
            "cloud.work_preview",
            "cloud.work_submit",
            "cloud.work_status",
            "cloud.work_result",
            "cloud.work_save"
        ]
    );
    stop(dir.path(), server);
}

#[test]
fn the_cloud_methods_reach_the_daemon_with_their_arguments() {
    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(true);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut user = connect(
        dir.path(),
        &[Capability::Health, Capability::Cloud],
        Some(&approver),
    );

    let submit = json!({"request_uuid": "req-1", "task_id": "task-1"});
    assert_eq!(
        user.cloud_submit(submit.clone()).unwrap()["method"],
        "cloud.submit"
    );
    user.cloud_status("run_1").unwrap();
    user.cloud_logs("run_1", Some("cursor-2"), Some(50))
        .unwrap();
    user.cloud_logs("run_1", None, None).unwrap();
    user.cloud_cancel("run_1").unwrap();
    user.cloud_fetch("run_1", "out").unwrap();
    user.cloud_source_export("repo", "commit", "task", "out")
        .unwrap();
    user.cloud_result_import("run_1", "repo").unwrap();
    user.cloud_review_checkout("run_1", "repo").unwrap();
    user.cloud_review_release("repo", "cloud-review/run_1-a1")
        .unwrap();
    user.cloud_github_connect().unwrap();
    user.cloud_github_poll("flow_abc-123").unwrap();
    user.cloud_github_status().unwrap();
    user.cloud_github_disconnect().unwrap();
    user.cloud_check_sign_in().unwrap();
    assert_eq!(
        daemon.calls(),
        [
            ("cloud.submit".to_owned(), submit),
            ("cloud.status".to_owned(), json!({"run_id": "run_1"})),
            (
                "cloud.logs".to_owned(),
                json!({"run_id": "run_1", "cursor": "cursor-2", "limit": 50}),
            ),
            (
                "cloud.logs".to_owned(),
                json!({"run_id": "run_1", "cursor": null, "limit": null}),
            ),
            ("cloud.cancel".to_owned(), json!({"run_id": "run_1"})),
            (
                "cloud.fetch".to_owned(),
                json!({"run_id": "run_1", "out_dir": "out"}),
            ),
            (
                "cloud.source_export".to_owned(),
                json!({"repo": "repo", "commit": "commit", "task_file": "task", "out_dir": "out"}),
            ),
            (
                "cloud.result_import".to_owned(),
                json!({"run_id": "run_1", "repo": "repo"}),
            ),
            (
                "cloud.review_checkout".to_owned(),
                json!({"run_id": "run_1", "repo": "repo"}),
            ),
            (
                "cloud.review_release".to_owned(),
                json!({"repo": "repo", "branch": "cloud-review/run_1-a1"}),
            ),
            ("cloud.github.connect".to_owned(), json!({})),
            (
                "cloud.github.poll".to_owned(),
                json!({"flow_id": "flow_abc-123"}),
            ),
            ("cloud.github.status".to_owned(), json!({})),
            ("cloud.github.disconnect".to_owned(), json!({})),
            ("cloud.check_sign_in".to_owned(), json!({})),
        ]
    );
    drop(user);
    stop(dir.path(), server);
}

#[test]
fn the_cloud_methods_need_the_cloud_capability() {
    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(true);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut health_only = connect(dir.path(), &[Capability::Health], Some(&approver));

    let refusals = [
        health_only.cloud_submit(json!({})).err(),
        health_only.cloud_status("run_1").err(),
        health_only.cloud_logs("run_1", None, None).err(),
        health_only.cloud_cancel("run_1").err(),
        health_only.cloud_fetch("run_1", "out").err(),
        health_only
            .cloud_source_export("repo", "commit", "task", "out")
            .err(),
        health_only.cloud_result_import("run_1", "repo").err(),
        health_only.cloud_review_checkout("run_1", "repo").err(),
        health_only
            .cloud_review_release("repo", "cloud-review/run_1-a1")
            .err(),
        health_only.cloud_github_connect().err(),
        health_only.cloud_github_poll("flow_abc-123").err(),
        health_only.cloud_github_status().err(),
        health_only.cloud_github_disconnect().err(),
        health_only.cloud_check_sign_in().err(),
    ];
    for refusal in refusals {
        assert!(matches!(refusal, Some(IpcError::UnsupportedCapability)));
    }
    assert!(daemon.calls().is_empty());
    drop(health_only);
    stop(dir.path(), server);
}

#[test]
fn a_session_without_the_approver_secret_is_refused_before_the_handler() {
    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(true);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut token_only = connect(dir.path(), &[Capability::Health, Capability::Cloud], None);

    assert!(!token_only.is_approver());
    let refusals = [
        token_only.cloud_submit(json!({})).err(),
        token_only.cloud_status("run_1").err(),
        token_only.cloud_cancel("run_1").err(),
        token_only.cloud_review_checkout("run_1", "repo").err(),
        token_only
            .cloud_review_release("repo", "cloud-review/run_1-a1")
            .err(),
        token_only.cloud_github_connect().err(),
        token_only.cloud_github_poll("flow_abc-123").err(),
        token_only.cloud_github_status().err(),
        token_only.cloud_github_disconnect().err(),
        token_only.cloud_check_sign_in().err(),
    ];
    for refusal in refusals {
        assert!(matches!(refusal, Some(IpcError::Forbidden)));
    }
    assert!(daemon.calls().is_empty());
    drop(token_only);
    stop(dir.path(), server);
}

#[test]
fn a_daemon_with_no_cloud_origin_refuses_every_method_as_invalid_params() {
    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(false);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut user = connect(
        dir.path(),
        &[Capability::Health, Capability::Cloud],
        Some(&approver),
    );

    let refusals = [
        user.cloud_submit(json!({})).err(),
        user.cloud_status("run_1").err(),
        user.cloud_logs("run_1", None, None).err(),
        user.cloud_cancel("run_1").err(),
        user.cloud_fetch("run_1", "out").err(),
        user.cloud_source_export("repo", "commit", "task", "out")
            .err(),
        user.cloud_result_import("run_1", "repo").err(),
        user.cloud_review_checkout("run_1", "repo").err(),
        user.cloud_github_connect().err(),
        user.cloud_github_poll("flow_abc-123").err(),
        user.cloud_github_status().err(),
        user.cloud_github_disconnect().err(),
    ];
    for refusal in refusals {
        assert!(matches!(refusal, Some(IpcError::InvalidParams)));
    }
    assert_eq!(daemon.calls().len(), 12);
    drop(user);
    stop(dir.path(), server);
}

#[test]
fn only_owner_cloud_work_surfaces_known_refusal_details() {
    use crate::CloudWorkOperation::{Preview, Save, Submit};

    let dir = TempDir::new().unwrap();
    let daemon = CloudDaemon::new(true);
    let approver = Arc::new(ApproverSecret::generate().unwrap());
    let server = serve(dir.path(), &daemon, &approver);
    let mut owner = connect(dir.path(), &[Capability::Cloud], Some(&approver));
    for (operation, detail) in [
        (Preview, "work filenames must be portable ASCII basenames"),
        (Save, "that filename is not in the verified result"),
        (Save, "that file already exists; nothing was overwritten"),
        (Submit, "cloud_sign_in_required"),
        (Submit, "cloud_work_idempotency_expired"),
        (Submit, "work changed after preview; review the inputs again"),
    ] {
        let params = json!({"fake_error": RpcError::InvalidParamsDetail(detail.to_owned())});
        assert_eq!(
            owner.cloud_work(operation, params.clone()).unwrap_err().to_string(),
            detail
        );
        assert!(matches!(owner.cloud_submit(params), Err(IpcError::InvalidParams)));
    }

    for private in [
        "",
        "private_human_note",
        "cloud_sign_in_required: /private/credentials",
        "that filename is not in the verified result\n/private/input",
    ] {
        let params = json!({"fake_error": RpcError::InvalidParamsDetail(private.to_owned())});
        assert!(matches!(owner.cloud_work(Submit, params), Err(IpcError::InvalidParams)));
    }

    let params = json!({"fake_error": RpcError::Internal});
    assert!(matches!(
        owner.cloud_work(Submit, params.clone()),
        Err(IpcError::CloudWorkSubmissionUnconfirmed)
    ));
    assert!(matches!(owner.cloud_work(Preview, params), Err(IpcError::Operation)));
    drop(owner);
    stop(dir.path(), server);
}

#[test]
fn no_daemon_token_is_refused_before_connecting() {
    let dir = TempDir::new().unwrap();
    assert!(matches!(
        Client::connect_with_timeout(dir.path(), &[Capability::Cloud], DEFAULT_IO_TIMEOUT),
        Err(IpcError::Authentication)
    ));
}
