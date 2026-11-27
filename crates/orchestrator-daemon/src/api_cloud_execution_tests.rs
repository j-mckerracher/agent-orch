//! Cloud admission (DPES-882): the target is named first, then the grant, then the queue's room; each
//! refusal is typed, and a refused submission writes nothing. Fakes only: no cloud client is built.

use std::sync::Arc;

use orchestrator_core::contract::EXECUTION_TARGET_REQUIRED;
use orchestrator_core::execution_guard::CloudRefusal;
use orchestrator_core::records::Project;
use orchestrator_store::ProjectDefaultsRow;
use serde_json::{json, Value};

use super::cloud::cloud_refusal;
use super::*;
use crate::base_resolver::BaseResolver;
use crate::executor::{CloudCaps, CloudRunSettings};
use orchestrator_git::{Error as GitError, Repository};
use std::path::PathBuf;
use std::time::Duration;

use std::cell::RefCell;
use std::rc::Rc;

use super::cloud::{
    origin_repository_from_url, submit_attempts, submit_cloud_run_with, LaunchFailure, Uploader,
};
use orchestrator_cloud::limits::{
    CLOUD_RUNTIME_SECONDS, CLOUD_SUBMIT_ATTEMPTS, CLOUD_SUBMIT_BACKOFF_SECS,
};
use orchestrator_cloud::source::SourceExport;
use orchestrator_cloud::{submit, Error as CloudError};
use orchestrator_core::task::TaskState;

const RUN_ID: &str = "run_0123456789abcdef0123456789abcdef";

const PROJECT: &str = "project-cloud";

fn daemon() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let config = ExecutorConfig::for_data_dir(directory.path());
    let api = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        Arc::new(crate::base_resolver::FakeBaseResolver::new()),
    )
    .unwrap();
    (directory, api)
}

/// Registers `PROJECT`, whose defaults grant cloud execution when `granted`.
fn project(api: &DaemonApi, granted: bool) {
    project_at(api, PROJECT, granted);
}

/// Registers `PROJECT` rooted at `root`, whose defaults grant cloud execution when `granted`.
fn project_at(api: &DaemonApi, root: &str, granted: bool) {
    api.store
        .register_project(&Project {
            id: PROJECT.to_owned(),
            root_path: root.to_owned(),
            settings: json!({}),
        })
        .unwrap();
    set_grant(api, granted);
}

/// Sets `PROJECT`'s cloud grant. The mode stays direct-pr, so only the grant changes.
fn set_grant(api: &DaemonApi, granted: bool) {
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: PROJECT.to_owned(),
            mode: "direct-pr".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: granted,
        })
        .unwrap();
}

/// A `tasks.submit` body for a `pi` task on the protocol's model, with `target` when given.
fn submit_params(target: Option<&str>) -> Value {
    let mut contract = json!({
        "project_id": PROJECT,
        "objective": "Add a unit test.",
        "kind": "Implement",
        "agent": "pi",
        "dependencies": [],
        "autonomy": "WorkspaceWrites",
        "max_retries": 0,
        "max_repairs": 0,
        "model_selection": {"model": "gemini-3.8-flash", "effort": "low"},
        "permission": "restricted",
        "profile": "standard",
    });
    if let Some(target) = target {
        contract["execution_target"] = json!(target);
    }
    json!({"idempotency_key": "cloud-1", "contract": contract})
}

fn parsed(target: Option<&str>) -> TaskSubmission {
    serde_json::from_value(submit_params(target)["contract"].clone()).unwrap()
}

/// A local `tasks.submit` body for a `codex` task on `PROJECT`, with no model selection.
fn local_params() -> Value {
    json!({"idempotency_key": "local-1", "contract": {
        "execution_target": "local",
        "project_id": PROJECT,
        "parent_id": null,
        "objective": "Add a unit test.",
        "kind": "Implement",
        "agent": "codex",
        "dependencies": [],
        "verification": "None",
        "delivery": "ReportOnly",
        "autonomy": "WorkspaceWrites",
        "max_retries": 0,
        "max_repairs": 0,
        "profile": "standard",
        "permission": "restricted"
    }})
}

#[test]
fn a_submission_that_names_no_target_is_refused_before_anything_is_written() {
    let (_directory, api) = daemon();
    project(&api, true);
    assert_eq!(
        api.submit_task(submit_params(None)),
        Err(RpcError::InvalidParamsDetail(
            EXECUTION_TARGET_REQUIRED.to_owned()
        ))
    );
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn a_cloud_submission_without_a_grant_is_forbidden_and_writes_no_task() {
    let (_directory, api) = daemon();
    project(&api, false);
    assert_eq!(
        api.submit_task(submit_params(Some("cloud"))),
        Err(RpcError::Forbidden)
    );
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn an_ungranted_cloud_submission_on_a_full_queue_is_forbidden_not_capacity() {
    let (_directory, mut api) = daemon();
    project(&api, false);
    api.config.cloud_caps.max_queued = 0;
    assert_eq!(
        api.submit_task(submit_params(Some("cloud"))),
        Err(RpcError::Forbidden)
    );
}

#[test]
fn a_granted_cloud_submission_on_a_full_queue_is_transient_capacity_and_writes_no_task() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    api.config.cloud_caps.max_queued = 1;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let mut second = submit_params(Some("cloud"));
    second["idempotency_key"] = json!("cloud-2");
    assert_eq!(api.submit_task(second), Err(RpcError::CapacityExhausted));
    assert_eq!(api.store.list().unwrap().len(), 1);
}

#[test]
fn a_granted_cloud_submission_with_room_in_the_queue_passes_admission() {
    let (_directory, api) = daemon();
    project(&api, true);
    let submission = parsed(Some("cloud"));
    assert_eq!(
        api.cloud_admission(
            &submission.project_id,
            submission.kind,
            &submission.agent,
            submission.model_selection.as_ref(),
        ),
        Ok(())
    );
}

#[test]
fn a_local_submission_takes_the_unchanged_path_whatever_the_cloud_grant_and_queue() {
    let (_directory, mut api) = daemon();
    project(&api, false);
    api.config.cloud_caps.max_queued = 0;
    api.submit_task(local_params()).unwrap();
    let tasks = api.store.list().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0].contract.execution_target,
        Some(ExecutionTarget::Local)
    );
    let events = api
        .store
        .task_events_after(&tasks[0].contract.id, 0, 100)
        .unwrap();
    assert!(events
        .iter()
        .all(|event| event.payload.get("guard").is_none()));
}

#[test]
fn only_a_retryable_refusal_is_the_transient_capacity_error() {
    let refusals = [
        CloudRefusal::Unauthorized,
        CloudRefusal::QueueFull { limit: 1 },
        CloudRefusal::ConcurrencyFull { limit: 1 },
        CloudRefusal::BatchTooLarge { limit: 1 },
        CloudRefusal::SourceTooLarge { bytes: 2, limit: 1 },
        CloudRefusal::InvalidRequest { field: "model" },
    ];
    for refusal in refusals {
        let transient = matches!(cloud_refusal(refusal.clone()), RpcError::CapacityExhausted);
        assert_eq!(transient, refusal.retryable(), "{refusal:?}");
    }
    assert_eq!(
        cloud_refusal(CloudRefusal::Unauthorized),
        RpcError::Forbidden
    );
    assert!(matches!(
        cloud_refusal(CloudRefusal::InvalidRequest { field: "model" }),
        RpcError::InvalidParamsDetail(_)
    ));
}

#[cfg(unix)]
#[test]
fn a_cloud_submission_is_not_refused_by_a_host_cli_it_never_launches() {
    use std::os::unix::fs::PermissionsExt;
    // Each host CLI exits nonzero. A cloud task never launches one, so it is admitted.
    let directory = tempfile::tempdir().unwrap();
    let broken = |name: &str| {
        let path = directory.path().join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    };
    let mut config = ExecutorConfig::for_data_dir(directory.path());
    config.codex_program = Some(broken("codex"));
    config.pi_program = Some(broken("pi"));
    let mut api = DaemonApi::with_executor(directory.path(), config).unwrap();
    let (repository, base) = one_commit_repository();
    api.base_resolver = Arc::new(PinnedBase(base));
    project_at(&api, &repository.path().display().to_string(), true);
    let submitted = api.submit_task(submit_params(Some("cloud")));
    assert!(submitted.is_ok(), "{submitted:?}");
    assert_eq!(api.store.list().unwrap().len(), 1);
    // The local codex task hits its broken CLI probe; the cloud pi task never probes.
    assert_eq!(api.submit_task(local_params()), Err(RpcError::Conflict));
    assert_eq!(api.store.list().unwrap().len(), 1);
}

fn environment<'a>(
    vars: &'a [(&'static str, &'static str)],
) -> impl Fn(&str) -> Result<String, std::env::VarError> + 'a {
    move |name| {
        vars.iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
            .ok_or(std::env::VarError::NotPresent)
    }
}

#[test]
fn cloud_count_overrides_are_accepted_only_from_one_to_their_ceiling() {
    let defaults = CloudCaps::default();
    assert_eq!(CloudCaps::from_vars(environment(&[])), Ok(defaults));
    let raised = CloudCaps::from_vars(environment(&[
        ("AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS", "10000"),
        ("AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS", "1000000"),
    ]))
    .unwrap();
    assert_eq!(raised.max_concurrent, 10_000);
    assert_eq!(raised.max_queued, 1_000_000);
    for refused in ["0", "10001", "many", "-1"] {
        assert!(
            CloudCaps::from_vars(environment(&[(
                "AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS",
                refused
            )]))
            .is_err(),
            "{refused}"
        );
    }
    assert!(CloudCaps::from_vars(environment(&[(
        "AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS",
        "1000001"
    )]))
    .is_err());
}

#[test]
fn a_missing_cloud_setting_fails_the_task_before_any_export_or_upload() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    api.config.cloud_run = Err(crate::executor::CloudRunSettingsError::Missing(
        "AGENT_ORCH_CLOUD_TARGET",
    ));
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    // Nothing was exported, so no request id was minted and nothing was uploaded.
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn an_origin_with_credentials_is_refused_and_never_stripped() {
    assert!(origin_repository_from_url(
        concat!("https://", "x-access-token", ":", "ghp_secret", "@github.com/octo/demo.git")
    )
    .is_err());
    assert!(origin_repository_from_url("https://user@github.com/octo/demo").is_err());
    assert!(origin_repository_from_url("ssh://git@github.com/octo/demo.git").is_err());
    assert!(origin_repository_from_url("git@github.com:octo/demo.git").is_err());
    assert_eq!(
        origin_repository_from_url("ssh://github.com/octo/demo.git"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("https://github.com/octo/demo"),
        Ok("octo/demo".to_owned())
    );
    assert!(origin_repository_from_url("https://gitlab.com/octo/demo").is_err());
}

fn git(directory: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn a_task_whose_origin_carries_credentials_fails_before_any_upload() {
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &[
            "remote",
            "add",
            "origin",
            concat!("https://", "user", ":", "token", "@github.com/octo/demo.git"),
        ],
    );
    let (_directory, api) = daemon();
    project_at(&api, &repository.path().display().to_string(), true);
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
}

/// Stands in for the base resolver with a commit the test repository has. Admission pins it, and
/// the export reads it; the fake resolver names a commit the repository does not have.
struct PinnedBase(String);

impl BaseResolver for PinnedBase {
    fn resolve(&self, _project_id: &str, _base_branch: Option<&str>) -> Result<String, GitError> {
        Ok(self.0.clone())
    }
}

/// A repository with one commit and a GitHub origin, and the id of that commit as its base.
fn one_commit_repository() -> (tempfile::TempDir, String) {
    let repository = tempfile::tempdir().unwrap();
    git(repository.path(), &["init", "-q"]);
    git(
        repository.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/octo/demo.git",
        ],
    );
    git(
        repository.path(),
        &[
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    let base = Repository::new(repository.path())
        .unwrap()
        .resolve_base_ref("HEAD")
        .unwrap();
    (repository, base)
}

/// A granted GitHub project on a repository with one commit, whose admission pins that commit.
fn granted_repository() -> (tempfile::TempDir, tempfile::TempDir, DaemonApi) {
    let (repository, base) = one_commit_repository();
    let (directory, mut api) = daemon();
    api.base_resolver = Arc::new(PinnedBase(base));
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: "profile-one".to_owned(),
    });
    project_at(&api, &repository.path().display().to_string(), true);
    (repository, directory, api)
}

#[test]
fn a_revoked_grant_cancels_the_queued_task_and_uploads_nothing() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    set_grant(&api, false);
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Cancelled);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn a_full_run_slot_leaves_the_task_queued_and_uploads_nothing() {
    let (_repository, _directory, mut api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    api.config.cloud_caps.max_concurrent = 0;
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn an_oversized_source_fails_the_task_before_any_upload() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_caps.source_max_bytes = 0;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn a_source_within_the_limit_is_uploaded_once_and_starts_the_run() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Running);
    assert_eq!(uploader.sent.borrow().len(), 1);
}

/// The upload requests a test upload has received: (request id, archive digest).
type Sent = Rc<RefCell<Vec<(Option<String>, String)>>>;

/// A test upload: records each request as (request id, archive digest) and answers with `answer`. It
/// never sleeps, so a retry runs at once.
#[derive(Clone)]
struct Recorder {
    sent: Sent,
    answer: fn() -> Result<Value, CloudError>,
}

impl Recorder {
    fn answering(answer: fn() -> Result<Value, CloudError>) -> Self {
        Self {
            sent: Rc::default(),
            answer,
        }
    }
}

impl Uploader for Recorder {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError> {
        self.sent.borrow_mut().push((
            request.request_uuid.clone(),
            request.source.archive_sha256.clone(),
        ));
        (self.answer)()
    }

    fn pause(&self, _: Duration) {}
}

fn submit_request() -> submit::SubmitRequest {
    submit::SubmitRequest {
        source: SourceExport {
            base_sha: "a".repeat(40),
            source_digest: "b".repeat(64),
            task_digest: "c".repeat(64),
            archive_path: PathBuf::from("archive.tar"),
            archive_sha256: "d".repeat(64),
            archive_size: 9,
        },
        target: "target-one".to_owned(),
        harness: "pi".to_owned(),
        model: "model-one".to_owned(),
        thinking: "low".to_owned(),
        toolchain_profile: "profile-one".to_owned(),
        max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
        task_id: "task-one".to_owned(),
        workflow_correlation: "task-one".to_owned(),
        origin_repository: "octo/demo".to_owned(),
        assignment_id: None,
        request_uuid: Some("uuid-1".to_owned()),
    }
}

fn http(code: &str) -> CloudError {
    CloudError::Http {
        status: 409,
        code: code.to_owned(),
        message: String::new(),
        retryable: false,
    }
}

/// The durable attempt count a fresh store hands out: 1, 2, 3, ...
fn attempt_counter() -> impl FnMut() -> Result<u32, RpcError> {
    let mut count = 0;
    move || {
        count += 1;
        Ok(count)
    }
}

#[test]
fn a_lost_answer_is_retried_with_the_same_uuid_and_the_same_source() {
    let mut request = submit_request();
    let digest = request.source.archive_sha256.clone();
    let mut sent = Vec::new();
    let mut pauses = Vec::new();
    let receipt = submit_attempts(
        &mut request,
        attempt_counter(),
        |attempt| {
            sent.push((
                attempt.request_uuid.clone(),
                attempt.source.archive_sha256.clone(),
            ));
            if sent.len() == 1 {
                Err(CloudError::NoAnswer)
            } else {
                Ok(json!({"run_id": RUN_ID}))
            }
        },
        |_, _| panic!("a lost answer mints no fresh request id"),
        |pause| pauses.push(pause),
    )
    .unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(sent, vec![(Some("uuid-1".to_owned()), digest.clone()); 2]);
    assert_eq!(pauses, [Duration::from_secs(CLOUD_SUBMIT_BACKOFF_SECS)]);
}

#[test]
fn exhausted_lost_answers_are_a_refusal_and_back_off_by_doubling() {
    let mut request = submit_request();
    let mut sent = 0;
    let mut pauses = Vec::new();
    let failure = submit_attempts(
        &mut request,
        attempt_counter(),
        |_| {
            sent += 1;
            Err(CloudError::NoAnswer)
        },
        |_, _| panic!("no expired id"),
        |pause| pauses.push(pause),
    )
    .unwrap_err();
    assert_eq!(sent, CLOUD_SUBMIT_ATTEMPTS as usize);
    assert!(matches!(
        failure,
        LaunchFailure::Refused(CloudRefusal::SubmitAttemptsExhausted { attempts }) if attempts == CLOUD_SUBMIT_ATTEMPTS
    ));
    let expected: Vec<Duration> = (1..CLOUD_SUBMIT_ATTEMPTS)
        .map(|retry| Duration::from_secs(CLOUD_SUBMIT_BACKOFF_SECS << (retry - 1)))
        .collect();
    assert_eq!(pauses, expected);
}

#[test]
fn an_expired_request_id_is_rotated_and_the_rotated_id_is_submitted_again() {
    let mut request = submit_request();
    let mut sent = Vec::new();
    let mut rotated = Vec::new();
    let receipt = submit_attempts(
        &mut request,
        attempt_counter(),
        |attempt| {
            sent.push(attempt.request_uuid.clone());
            if sent.len() == 1 {
                Err(http(submit::IDEMPOTENCY_EXPIRED))
            } else {
                Ok(json!({"run_id": RUN_ID}))
            }
        },
        |expired, fresh| {
            assert_eq!(expired, "uuid-1");
            rotated.push(fresh.to_owned());
            Ok(fresh.to_owned())
        },
        |_| {},
    )
    .unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(rotated.len(), 1);
    assert_ne!(rotated[0], "uuid-1");
    assert_eq!(
        sent,
        vec![Some("uuid-1".to_owned()), Some(rotated[0].clone())]
    );
}

#[test]
fn a_durable_count_past_the_cap_is_refused_without_sending() {
    let mut request = submit_request();
    let mut sent = 0;
    let failure = submit_attempts(
        &mut request,
        || Ok(CLOUD_SUBMIT_ATTEMPTS + 1),
        |_| {
            sent += 1;
            Ok(json!({}))
        },
        |_, _| panic!("no rotation past the cap"),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(sent, 0);
    assert!(matches!(
        failure,
        LaunchFailure::Refused(CloudRefusal::SubmitAttemptsExhausted { .. })
    ));
}

#[test]
fn any_other_refusal_is_permanent_with_no_retry_and_no_new_uuid() {
    let mut request = submit_request();
    let mut sent = 0;
    let failure = submit_attempts(
        &mut request,
        attempt_counter(),
        |_| {
            sent += 1;
            Err(http("invalid_request"))
        },
        |_, _| panic!("a permanent refusal mints no fresh request id"),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(sent, 1);
    assert!(matches!(
        failure,
        LaunchFailure::Refused(CloudRefusal::SubmitRejected { .. })
    ));
}

#[test]
fn a_cloud_admission_journals_the_guard_verdict_beside_the_target() {
    let (_directory, api) = daemon();
    project(&api, true);
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let events = api.store.task_events_after(&id, 0, 100).unwrap();
    let admitted = events
        .iter()
        .find(|event| event.payload.get("guard").is_some())
        .expect("the cloud admission journals its guard verdict");
    assert_eq!(
        admitted.payload["guard"],
        orchestrator_core::execution_guard::GUARD_ADMITTED
    );
    assert_eq!(admitted.payload["execution_target"], "cloud");
}

/// The first attempt of a cloud task, as the store records it before a run.
fn cloud_attempt(task_id: &str) -> orchestrator_core::task::Attempt {
    orchestrator_core::task::Attempt {
        id: "attempt-1".into(),
        task_id: task_id.into(),
        attempt_number: 1,
        state: orchestrator_core::task::AttemptState::Pending,
        failure_reason: None,
        summary: None,
        changed_files: None,
    }
}
/// A `workstreams.add_task` body for a `pi` task on `PROJECT`, linked to `workstream`.
fn add_task_params(workstream: &str, target: Option<&str>, key: &str) -> Value {
    let mut body = submit_params(target);
    body["idempotency_key"] = json!(key);
    json!({"workstream_id": workstream, "idempotency_key": key, "contract": body["contract"]})
}

fn cloud_workstream(api: &DaemonApi) -> String {
    api.dispatch(
        "workstreams.create",
        json!({"title": "Cloud plan", "summary": "", "idempotency_key": "ws-cloud"}),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn add_task_with_no_target_is_refused_before_any_task_is_written() {
    let (_directory, api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    assert_eq!(
        api.dispatch(
            "workstreams.add_task",
            add_task_params(&workstream, None, "a-none")
        ),
        Err(RpcError::InvalidParamsDetail(
            EXECUTION_TARGET_REQUIRED.to_owned()
        ))
    );
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn a_local_add_task_with_an_explicit_target_is_accepted_without_a_cloud_grant() {
    // A store-only API never probes host CLIs, so the result does not depend on which agents are installed.
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    project(&api, false);
    let workstream = cloud_workstream(&api);
    let body = json!({"workstream_id": workstream, "idempotency_key": "a-local", "contract": local_params()["contract"]});
    api.dispatch("workstreams.add_task", body).unwrap();
    let tasks = api.store.list().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        tasks[0].contract.execution_target,
        Some(ExecutionTarget::Local)
    );
    let events = api
        .store
        .task_events_after(&tasks[0].contract.id, 0, 100)
        .unwrap();
    assert!(events
        .iter()
        .all(|event| event.payload.get("guard").is_none()));
}

#[test]
fn an_ungranted_cloud_add_task_is_forbidden_and_writes_no_task_or_event() {
    let (_directory, api) = daemon();
    project(&api, false);
    let workstream = cloud_workstream(&api);
    assert_eq!(
        api.dispatch(
            "workstreams.add_task",
            add_task_params(&workstream, Some("cloud"), "a-ungranted")
        ),
        Err(RpcError::Forbidden)
    );
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn a_granted_cloud_add_task_on_a_full_queue_is_retryable_capacity_and_writes_no_task() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    api.config.cloud_caps.max_queued = 1;
    api.dispatch(
        "workstreams.add_task",
        add_task_params(&workstream, Some("cloud"), "a-room"),
    )
    .unwrap();
    assert_eq!(
        api.dispatch(
            "workstreams.add_task",
            add_task_params(&workstream, Some("cloud"), "a-full")
        ),
        Err(RpcError::CapacityExhausted)
    );
    assert_eq!(api.store.list().unwrap().len(), 1);
}

#[test]
fn a_granted_cloud_add_task_is_queued_with_its_guard_journaled() {
    let (_directory, api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    let added = api
        .dispatch(
            "workstreams.add_task",
            add_task_params(&workstream, Some("cloud"), "a-ok"),
        )
        .unwrap();
    let id = added["created"][0].as_str().unwrap().to_owned();
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    let events = api.store.task_events_after(&id, 0, 100).unwrap();
    let admitted = events
        .iter()
        .find(|event| event.payload.get("guard").is_some())
        .expect("the cloud add_task journals its guard verdict");
    assert_eq!(
        admitted.payload["guard"],
        orchestrator_core::execution_guard::GUARD_ADMITTED
    );
    assert_eq!(admitted.payload["execution_target"], "cloud");
}

#[test]
fn authority_refuses_before_capacity_when_both_fail() {
    // No grant and no room: authority decides, so the refusal is Forbidden, not capacity.
    let (_directory, mut api) = daemon();
    project(&api, false);
    api.config.cloud_caps.max_queued = 0;
    assert_eq!(
        api.cloud_admission(PROJECT, TaskKind::Implement, "pi", None),
        Err(RpcError::Forbidden)
    );
    assert!(api.store.list().unwrap().is_empty());
}

/// A granted cloud task driven through admit, start and failure, so a retry has a failed run to requeue.
fn failed_cloud_task(api: &DaemonApi) -> String {
    let mut body = submit_params(Some("cloud"));
    body["contract"]["max_retries"] = json!(1);
    api.submit_task(body).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    api.store.add_attempt(&id, &cloud_attempt(&id)).unwrap();
    api.store
        .transition(&id, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state(&id, "attempt-1", AttemptState::Running)
        .unwrap();
    api.store
        .record_attempt_failure(&id, "attempt-1", "attempt failed")
        .unwrap();
    api.store
        .transition(&id, TaskEvent::ExecutionFailed)
        .unwrap();
    id
}

#[test]
fn retry_of_a_failed_cloud_task_without_a_grant_is_refused_and_leaves_state_unchanged() {
    let (_directory, api) = daemon();
    project(&api, true);
    let id = failed_cloud_task(&api);
    let before = api.store.get(&id).unwrap();
    set_grant(&api, false);
    assert_eq!(api.retry_task_inner(&id), Err(RpcError::Forbidden));
    let after = api.store.get(&id).unwrap();
    assert_eq!(after.state, TaskState::Failed);
    assert_eq!(after.attempts.len(), before.attempts.len());
}

#[test]
fn a_granted_cloud_retry_is_queued_again_with_its_guard_journaled() {
    let (_directory, api) = daemon();
    project(&api, true);
    let id = failed_cloud_task(&api);
    api.retry_task_inner(&id).unwrap();
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    let events = api.store.task_events_after(&id, 0, 100).unwrap();
    let retried = events
        .iter()
        .rev()
        .find(|event| event.payload.get("guard").is_some())
        .expect("the cloud retry journals its guard verdict");
    assert_eq!(
        retried.payload["guard"],
        orchestrator_core::execution_guard::GUARD_ADMITTED
    );
    assert_eq!(retried.payload["execution_target"], "cloud");
}

/// The parser stores only `codex`, `claude-code` and `github-copilot` proposals, so a `codex` cloud proposal is
/// the one that reaches the cloud guard: its protocol refuses the agent before any task is written.
#[test]
fn an_approved_cloud_proposal_outside_the_protocol_writes_no_task_and_fails() {
    let (_directory, api) = daemon();
    project(&api, true);
    let code = super::actions::project_code(PROJECT);
    let block = format!(
        r#"{{"kind": "task.propose", "execution_target": "cloud", "project": "{code}", "objective": "Add a unit test.", "agent": "codex", "delivery": "PullRequest"}}"#
    );
    let ids = super::actions_tests::propose(&api, "cloud-turn", &block);
    let resolved = super::actions_tests::resolve(&api, &ids[0], "approve", "cloud-propose-key");
    assert_eq!(
        resolved.unwrap()["proposal"]["state"],
        "failed",
        "a cloud proposal the protocol refuses must not execute"
    );
    assert!(api.store.list().unwrap().is_empty());
}

/// A granted cloud task added to `workstream` under `key`, returned by id.
fn cloud_add_task(api: &DaemonApi, workstream: &str, key: &str) -> String {
    api.dispatch(
        "workstreams.add_task",
        add_task_params(workstream, Some("cloud"), key),
    )
    .unwrap()["created"][0]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A `workstreams.set_task_policy` that changes the retry budget, so the task is replaced.
fn policy_params(workstream: &str, task_id: &str, key: &str) -> Value {
    json!({"workstream_id": workstream, "task_id": task_id, "max_retries": 1, "idempotency_key": key})
}

#[test]
fn a_replacement_of_a_queued_cloud_source_without_a_grant_is_refused_and_cancels_nothing() {
    let (_directory, api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    let source = cloud_add_task(&api, &workstream, "f-source");
    set_grant(&api, false);
    assert_eq!(
        api.dispatch(
            "workstreams.set_task_policy",
            policy_params(&workstream, &source, "f-policy")
        ),
        Err(RpcError::Forbidden)
    );
    assert_eq!(api.store.get(&source).unwrap().state, TaskState::Queued);
    assert_eq!(api.store.list().unwrap().len(), 1);
}

#[test]
fn a_replacement_that_cancels_a_queued_cloud_source_fits_the_slot_it_frees() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    let source = cloud_add_task(&api, &workstream, "g-source");
    // The queue is at its bound: the replacement fits only because the source it cancels leaves.
    api.config.cloud_caps.max_queued = 1;
    let replaced = api
        .dispatch(
            "workstreams.set_task_policy",
            policy_params(&workstream, &source, "g-policy"),
        )
        .unwrap();
    let replacement = replaced["created"][0].as_str().unwrap().to_owned();
    assert_eq!(api.store.get(&source).unwrap().state, TaskState::Cancelled);
    assert_eq!(
        api.store.get(&replacement).unwrap().state,
        TaskState::Queued
    );
    assert_eq!(
        api.store.count_cloud_tasks(TaskState::Queued, 10).unwrap(),
        1
    );
    let events = api.store.task_events_after(&replacement, 0, 100).unwrap();
    let admitted = events
        .iter()
        .find(|event| event.payload.get("guard").is_some())
        .expect("the cloud replacement journals its guard verdict");
    assert_eq!(admitted.payload["execution_target"], "cloud");
}

#[test]
fn a_replacement_that_cancels_no_queued_cloud_source_is_refused_at_a_full_queue() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    let kept = cloud_add_task(&api, &workstream, "g2-kept");
    let failed = cloud_add_task(&api, &workstream, "g2-failed");
    // A failed task is neither queued nor cancelled by a replace, so its replacement needs a free slot.
    api.store
        .fail_cloud_task(&failed, "attempt failed", None)
        .unwrap();
    api.config.cloud_caps.max_queued = 1;
    assert_eq!(
        api.dispatch(
            "workstreams.set_task_policy",
            policy_params(&workstream, &failed, "g2-policy")
        ),
        Err(RpcError::CapacityExhausted)
    );
    assert_eq!(api.store.get(&failed).unwrap().state, TaskState::Failed);
    assert_eq!(api.store.get(&kept).unwrap().state, TaskState::Queued);
    assert_eq!(api.store.list().unwrap().len(), 2);
}

#[test]
fn an_ungranted_cloud_task_with_a_model_the_protocol_refuses_is_forbidden_not_invalid() {
    let (_directory, api) = daemon();
    project(&api, false);
    let mut body = submit_params(Some("cloud"));
    body["contract"]["model_selection"] = json!({"model": "not-a-model", "effort": "low"});
    assert_eq!(api.submit_task(body), Err(RpcError::Forbidden));
    assert!(api.store.list().unwrap().is_empty());
}

#[test]
fn at_dispatch_a_revoked_grant_wins_over_full_run_slots_and_nothing_uploads() {
    let (_repository, _directory, mut api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    set_grant(&api, false);
    api.config.cloud_caps.max_concurrent = 0;
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Cancelled);
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn at_dispatch_a_stored_cloud_flag_on_a_local_only_project_is_never_honored() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    api.store
        .set_project_defaults(&ProjectDefaultsRow {
            project_id: PROJECT.to_owned(),
            mode: "local-only".to_owned(),
            base_branch: None,
            branch_prefix: None,
            checks: Vec::new(),
            focused_checks: Vec::new(),
            merge_method: "squash".to_owned(),
            agent: None,
            rules: None,
            updated_at: String::new(),
            cloud_execution: true,
        })
        .unwrap();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Cancelled);
    assert!(uploader.sent.borrow().is_empty());
}

/// A stopped run left its cloud task made and never admitted. Its rerun admits it, so the guard runs first:
/// a `codex` task the protocol refuses stays `Created`, and is never queued.
#[test]
fn a_stopped_cloud_proposal_is_not_admitted_past_the_guard_on_its_rerun() {
    let (_directory, api) = daemon();
    project(&api, true);
    let code = super::actions::project_code(PROJECT);
    let block = format!(
        r#"{{"kind": "task.propose", "execution_target": "cloud", "project": "{code}", "objective": "Add a unit test.", "agent": "codex", "delivery": "PullRequest"}}"#
    );
    let ids = super::actions_tests::propose(&api, "cloud-turn-stop", &block);
    let task_id = super::actions_task_tests::proposed_task_id(&ids[0]);
    let contract = TaskContract {
        id: task_id.clone(),
        project_id: PROJECT.to_owned(),
        parent_id: None,
        objective: "Add a unit test.".to_owned(),
        kind: TaskKind::Implement,
        agent: "codex".to_owned(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::PullRequest,
        autonomy: AutonomyPolicy::ApprovalRequired,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: PermissionLevel::Restricted,
        work_item: None,
        execution_target: Some(ExecutionTarget::Cloud),
        title: None,
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    let resolved = super::actions_tests::resolve(&api, &ids[0], "approve", "cloud-stop-key");
    assert_eq!(resolved.unwrap()["proposal"]["state"], "failed");
    assert_eq!(api.store.get(&task_id).unwrap().state, TaskState::Created);
}

/// A missing or invalid run setting fails the task permanently, and the journaled reason names the setting.
#[test]
fn a_missing_or_invalid_setting_fails_the_task_with_the_setting_named() {
    for (refusal, setting) in [
        (
            crate::executor::CloudRunSettingsError::Missing("AGENT_ORCH_CLOUD_TARGET"),
            "AGENT_ORCH_CLOUD_TARGET",
        ),
        (
            crate::executor::CloudRunSettingsError::Invalid("AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE"),
            "AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE",
        ),
    ] {
        let (_directory, mut api) = daemon();
        project(&api, true);
        api.config.cloud_run = Err(refusal);
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let id = api.store.list().unwrap()[0].contract.id.clone();
        let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
        submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
        assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
        let events = api.store.task_events_after(&id, 0, 100).unwrap();
        let failed = events
            .iter()
            .find(|event| event.payload.get("reason").is_some())
            .expect("the failure journals its reason");
        let reason = failed.payload["reason"].as_str().unwrap();
        assert!(reason.contains(setting), "{reason}");
        assert!(uploader.sent.borrow().is_empty());
    }
}

#[test]
fn a_capacity_refusal_releases_its_key_so_the_same_key_can_retry() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    let failed = failed_cloud_task(&api);
    let workstream = cloud_workstream(&api);
    // A queued cloud task takes the only slot, so the retry is refused for capacity.
    cloud_add_task(&api, &workstream, "fill-the-slot");
    api.config.cloud_caps.max_queued = 1;
    let retry = json!({"idempotency_key": "retry-after-capacity", "task_id": failed});
    assert_eq!(
        api.dispatch("tasks.retry", retry.clone()),
        Err(RpcError::CapacityExhausted)
    );
    assert_eq!(api.store.get(&failed).unwrap().state, TaskState::Failed);
    // The refusal stored no reply, so the same key runs the retry once a slot is free.
    api.config.cloud_caps.max_queued = 2;
    api.dispatch("tasks.retry", retry).unwrap();
    assert_eq!(api.store.get(&failed).unwrap().state, TaskState::Queued);
}
