//! Cloud admission (DPES-882): the target is named first, then the grant, then the queue's room; each
//! refusal is typed, and a refused submission writes nothing. Fakes only: no cloud client is built.

use std::collections::BTreeSet;
use std::sync::Arc;

use orchestrator_core::contract::EXECUTION_TARGET_REQUIRED;
use orchestrator_core::execution_guard::CloudRefusal;
use orchestrator_core::records::Project;
use orchestrator_store::ProjectDefaultsRow;
use serde_json::{json, Value};

use super::cloud::cloud_refusal;
use super::*;
use crate::base_resolver::BaseResolver;
use crate::executor::{CloudCaps, CloudConfig, CloudRunSettings};
use orchestrator_git::{Error as GitError, Repository};
use std::path::PathBuf;
use std::time::Duration;

use std::cell::RefCell;
use std::rc::Rc;

use super::cloud::{
    dispatch_cloud_queue, origin_repository_from_url, submit_attempts, submit_cloud_run_with,
    LaunchFailure, SubmitParams, UploadClaim, Uploader,
};
use orchestrator_cloud::auth::{GcloudLoginError, GcloudLoginMode};
use orchestrator_cloud::limits::{
    CLOUD_DISPATCH_PAGE_SIZE, CLOUD_RUNTIME_SECONDS, CLOUD_SUBMIT_ATTEMPTS,
    CLOUD_SUBMIT_BACKOFF_SECS, CLOUD_SUBMIT_CONCURRENCY,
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
        Arc::new(crate::api::project_root::FakeRoots::new()),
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
        "agent": "deepagents",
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
fn an_unsaved_repository_accepts_a_cloud_submission_with_inherited_delivery() {
    let (_directory, api) = daemon();
    api.store
        .register_project(&Project {
            id: PROJECT.to_owned(),
            root_path: PROJECT.to_owned(),
            settings: json!({}),
        })
        .unwrap();

    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let tasks = api.store.list().unwrap();
    assert_eq!(
        tasks[0].contract.execution_target,
        Some(ExecutionTarget::Cloud)
    );
    assert_eq!(tasks[0].contract.delivery, DeliveryPolicy::PullRequest);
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
fn a_queue_longer_than_one_dispatch_page_refuses_exactly_at_its_bound() {
    let (_directory, mut api) = daemon();
    project(&api, true);
    let bound = CLOUD_DISPATCH_PAGE_SIZE + 2;
    api.config.cloud_caps.max_queued = bound;
    for index in 0..bound {
        let mut submission = submit_params(Some("cloud"));
        submission["idempotency_key"] = json!(format!("cloud-{index}"));
        api.submit_task(submission).unwrap();
    }
    let mut over = submit_params(Some("cloud"));
    over["idempotency_key"] = json!("cloud-over");
    assert_eq!(api.submit_task(over), Err(RpcError::CapacityExhausted));
    assert_eq!(api.store.list().unwrap().len(), bound);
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
        CloudRefusal::UploadInFlight,
        CloudRefusal::BatchTooLarge { limit: 1 },
        CloudRefusal::SourceTooLarge { bytes: 2, limit: 1 },
        CloudRefusal::InvalidRequest { field: "model" },
        CloudRefusal::SubmitRejected {
            detail: String::new(),
        },
        CloudRefusal::SubmitAttemptsExhausted { attempts: 1 },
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
    api.config.cloud = configured_cloud();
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
    assert!(origin_repository_from_url(concat!(
        "https://",
        "x-access-token",
        ":",
        "fixture-value",
        "@github.com/octo/demo.git"
    ))
    .is_err());
    assert!(origin_repository_from_url("https://user@github.com/octo/demo").is_err());
    assert!(origin_repository_from_url("https://git@github.com/octo/demo.git").is_err());
    assert!(origin_repository_from_url("ssh://user@github.com/octo/demo.git").is_err());
    assert!(origin_repository_from_url(concat!(
        "ssh://",
        "git",
        ":",
        "fixture-value",
        "@github.com/octo/demo.git"
    ))
    .is_err());
    assert!(origin_repository_from_url("ssh://git@extra@github.com/octo/demo.git").is_err());
    assert!(origin_repository_from_url("user@github.com:octo/demo.git").is_err());
    assert_eq!(
        origin_repository_from_url("ssh://git@github.com/octo/demo.git"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("git@github.com:octo/demo.git"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("git@github.com:octo/demo"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("ssh://github.com/octo/demo.git"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("github.com:octo/demo.git"),
        Ok("octo/demo".to_owned())
    );
    assert_eq!(
        origin_repository_from_url("https://github.com/octo/demo"),
        Ok("octo/demo".to_owned())
    );
    assert!(origin_repository_from_url("git@gitlab.com:octo/demo.git").is_err());
    assert!(origin_repository_from_url("https://gitlab.com/octo/demo").is_err());
    assert!(origin_repository_from_url("http://github.com/octo/demo.git").is_err());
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

/// An origin that carries credentials is refused on `cloud.submit` before any request id or upload (DPES-882): the
/// derivation refuses it before the request id is minted.
#[test]
fn a_cloud_submit_whose_origin_carries_credentials_is_refused_before_any_upload() {
    let (repository, _directory, api) = granted_repository();
    git(
        repository.path(),
        &[
            "remote",
            "set-url",
            "origin",
            concat!(
                "https://",
                "user",
                ":",
                "token",
                "@github.com/octo/demo.git"
            ),
        ],
    );
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let refused = submit_with(&api, json!({"task_id": id}), &uploader);
    assert!(
        matches!(&refused, Err(RpcError::InvalidParamsDetail(_))),
        "{refused:?}"
    );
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

fn commit_empty(root: &std::path::Path, message: &str) {
    git(
        root,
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
            message,
        ],
    );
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
    commit_empty(repository.path(), "base");
    let base = Repository::new(repository.path())
        .unwrap()
        .resolve_base_ref("HEAD")
        .unwrap();
    (repository, base)
}

#[test]
fn cloud_admission_pins_the_fetched_main_tip_from_a_behind_default_checkout() {
    let (repository, local) = one_commit_repository();
    let (_directory, mut api) = daemon();
    let project_id = repository.path().display().to_string();
    api.store
        .register_project(&Project {
            id: project_id.clone(),
            root_path: project_id.clone(),
            settings: json!({}),
        })
        .unwrap();
    let mut defaults = ProjectDefaultsRow::local(&project_id);
    defaults.mode = "direct-pr".to_owned();
    defaults.cloud_execution = true;
    api.store.set_project_defaults(&defaults).unwrap();
    api.base_resolver = Arc::new(crate::base_resolver::GitBaseResolver);
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: false,
    });
    api.config.cloud = configured_cloud();

    let root = repository.path();
    let git_repository = Repository::new(root).unwrap();
    git(root, &["branch", "-M", "main"]);
    git(root, &["switch", "-c", "upstream-main"]);
    commit_empty(root, "upstream");
    let fetched = git_repository.resolve_base_ref("HEAD").unwrap();
    git(root, &["update-ref", "refs/remotes/origin/main", &fetched]);
    git(root, &["switch", "main"]);

    let submit_at = |mut params: Value, key| {
        params["contract"]["project_id"] = json!(project_id);
        params["idempotency_key"] = json!(key);
        let result = api.submit_task(params).unwrap();
        api.store
            .get(result["contract"]["id"].as_str().unwrap())
            .unwrap()
    };
    let cloud = submit_at(submit_params(Some("cloud")), "cloud-default-main");
    assert_eq!(
        cloud.assignment.unwrap().base_commit.as_deref(),
        Some(fetched.as_str())
    );
    let local_task = submit_at(local_params(), "local-default-main");
    assert_eq!(
        local_task.assignment.unwrap().base_commit.as_deref(),
        Some(local.as_str())
    );
    assert_eq!(git_repository.resolve_base_ref("HEAD").unwrap(), local);

    git(root, &["switch", "--detach", &local]);
    let detached = submit_at(submit_params(Some("cloud")), "cloud-detached-head");
    assert_eq!(
        detached.assignment.unwrap().base_commit.as_deref(),
        Some(local.as_str())
    );

    git(root, &["switch", "main"]);
    commit_empty(root, "unpublished");
    let unpublished = git_repository.resolve_base_ref("HEAD").unwrap();
    let diverged = submit_at(submit_params(Some("cloud")), "cloud-diverged-main");
    assert_eq!(
        diverged.assignment.unwrap().base_commit.as_deref(),
        Some(unpublished.as_str())
    );

    git(root, &["update-ref", "refs/remotes/origin/main", &local]);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&api, json!({"task_id": cloud.contract.id}), &uploader).unwrap();
    let sent = uploader.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(bundle(&sent[0]).base_sha, fetched);
}

/// A granted GitHub project on a repository with one commit, whose admission pins that commit.
fn granted_repository() -> (tempfile::TempDir, tempfile::TempDir, DaemonApi) {
    let (repository, base) = one_commit_repository();
    let (directory, mut api) = daemon();
    api.base_resolver = Arc::new(PinnedBase(base));
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: false,
    });
    api.config.cloud = configured_cloud();
    project_at(&api, &repository.path().display().to_string(), true);
    (repository, directory, api)
}

#[test]
fn ordinary_cloud_delivery_does_not_broaden_source_or_publication_authority() {
    for (delivery, pushed, connected) in [
        ("LocalReview", true, true),
        ("LocalReview", false, true),
        ("LocalReview", true, false),
        ("PullRequest", true, true),
    ] {
        let (repository, _directory, api) = granted_repository();
        if pushed {
            let base = Repository::new(repository.path())
                .unwrap()
                .resolve_base_ref("HEAD")
                .unwrap();
            git(
                repository.path(),
                &["update-ref", "refs/remotes/origin/main", &base],
            );
        }
        let mut params = submit_params(Some("cloud"));
        params["contract"]["delivery"] = json!(delivery);
        api.submit_task(params).unwrap();
        let task = api.store.list().unwrap().pop().unwrap();
        let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
        let uploader = if connected {
            uploader.connected()
        } else {
            uploader
        };
        let result = submit_with(&api, json!({"task_id": task.contract.id}), &uploader);
        let sent = uploader.sent.borrow();

        match (delivery, pushed, connected) {
            ("LocalReview", true, true) => {
                assert_eq!(
                    result,
                    Err(cloud_refusal(CloudRefusal::ReviewOnlyGitHubReference))
                );
                assert!(sent.is_empty());
            }
            ("PullRequest", true, true) => {
                result.unwrap();
                let [request] = sent.as_slice() else {
                    panic!("expected one reference submission");
                };
                assert!(matches!(
                    request.source,
                    submit::SubmitSource::Reference {
                        publication: submit::ReferencePublication::NewPullRequest,
                        ..
                    }
                ));
            }
            _ => {
                result.unwrap();
                let [request] = sent.as_slice() else {
                    panic!("expected one bundle submission");
                };
                assert!(matches!(request.source, submit::SubmitSource::Bundle(_)));
            }
        }
    }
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

/// The race the dispatcher's grant read cannot close alone: the grant is absent when the dispatcher reads it and back
/// when the worker does. The reconciler settles the run this launch starts, so the worker launches it (DPES-882 Part B).
#[test]
fn a_worker_that_finds_the_grant_back_launches_the_run_once() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    let task = api.store.get(&id).unwrap();
    assert_eq!(task.state, TaskState::Running);
    assert_eq!(
        api.store.cloud_run_id(&id).unwrap().as_deref(),
        Some(RUN_ID)
    );
    assert_eq!(uploader.sent.borrow().len(), 1);
}

/// A queued cloud task whose dependency has not succeeded waits: the dispatcher neither spawns a worker for it nor
/// uploads (DPES-882), as the scheduler holds a local task back.
#[test]
fn a_queued_cloud_task_waits_while_a_dependency_has_not_succeeded() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(local_params()).unwrap();
    let dependency = api.store.list().unwrap()[0].contract.id.clone();
    let mut params = submit_params(Some("cloud"));
    params["contract"]["dependencies"] = json!([dependency]);
    api.submit_task(params).unwrap();
    let id = cloud_task_id(&api);
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|_work| {
        spawns.set(spawns.get() + 1);
        Err(std::io::Error::other("no worker may start"))
    });
    assert_eq!(spawns.get(), 0);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

/// A queued cloud task with an open question waits: the dispatcher neither spawns a worker for it nor uploads.
#[test]
fn a_queued_cloud_task_with_an_open_question_waits() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    api.store
        .raise_question(
            "question-open",
            &id,
            "Which path?",
            &[],
            None,
            orchestrator_store::QuestionRaiser::Orchestrator,
        )
        .unwrap();
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|_work| {
        spawns.set(spawns.get() + 1);
        Err(std::io::Error::other("no worker may start"))
    });
    assert_eq!(spawns.get(), 0);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn an_amendment_to_a_cloud_task_is_saved_without_sending_it() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    api.store
        .raise_question(
            "question-cloud",
            &id,
            "Which path?",
            &[],
            None,
            orchestrator_store::QuestionRaiser::Orchestrator,
        )
        .unwrap();
    api.store
        .answer_question("question-cloud", "Original")
        .unwrap();
    let amended = api
        .dispatch(
            "decisions.amend",
            json!({"question_id": "question-cloud", "answer": "Corrected", "idempotency_key": "amend"}),
        )
        .unwrap();
    assert_eq!(amended["question"]["closing"]["text"], "Corrected");
    assert_eq!(amended["delivery"], "history_only");
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
}

/// Links `task_id` to a new workstream and suspends it.
fn suspend_workstream_of(api: &DaemonApi, task_id: &str) {
    let created = api
        .dispatch(
            "workstreams.create",
            json!({"title": "Paused", "summary": "", "idempotency_key": "ws-create"}),
        )
        .unwrap();
    let workstream = created["id"].as_str().unwrap().to_owned();
    api.dispatch(
        "workstreams.link_task",
        json!({"workstream_id": workstream, "task_id": task_id, "idempotency_key": "ws-link"}),
    )
    .unwrap();
    let revision = api
        .dispatch("workstreams.get", json!({"workstream_id": workstream}))
        .unwrap()["workstream"]["revision"]
        .clone();
    api.dispatch(
        "workstreams.update",
        json!({"workstream_id": workstream, "expected_revision": revision, "state": "suspended", "idempotency_key": "ws-suspend"}),
    )
    .unwrap();
}

/// A queued cloud task of a suspended workstream waits: the dispatcher neither spawns a worker for it nor uploads.
#[test]
fn a_queued_cloud_task_of_a_suspended_workstream_waits() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    suspend_workstream_of(&api, &id);
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|_work| {
        spawns.set(spawns.get() + 1);
        Err(std::io::Error::other("no worker may start"))
    });
    assert_eq!(spawns.get(), 0);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

/// An explicit `cloud.submit` of a task whose workstream is suspended is refused and uploads nothing.
#[test]
fn a_cloud_submit_of_a_suspended_workstream_task_is_refused_and_uploads_nothing() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    suspend_workstream_of(&api, &id);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::Conflict)
    );
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(uploader.sent.borrow().is_empty());
}

/// The upload requests a test upload has received, in call order.
type Sent = Rc<RefCell<Vec<submit::SubmitRequest>>>;

/// A test upload: records each request it receives and answers with `answer`. It never sleeps, so a retry runs
/// at once.
#[derive(Clone)]
struct Recorder {
    sent: Sent,
    artifacts: Rc<RefCell<Vec<(Vec<u8>, Option<Vec<u8>>)>>>,
    answer: fn() -> Result<Value, CloudError>,
    /// Refuses the next upload as an expired request id, once.
    expire_next: Rc<RefCell<bool>>,
    /// The owner's GitHub grant state the recorder reports. Off by default, so a run is uploaded as before.
    github_connected: bool,
}

impl Recorder {
    fn answering(answer: fn() -> Result<Value, CloudError>) -> Self {
        Self {
            sent: Rc::default(),
            artifacts: Rc::default(),
            answer,
            expire_next: Rc::default(),
            github_connected: false,
        }
    }

    /// Answers the first upload as an expired request id, then as `answer` does.
    fn expiring_once(answer: fn() -> Result<Value, CloudError>) -> Self {
        Self {
            expire_next: Rc::new(RefCell::new(true)),
            ..Self::answering(answer)
        }
    }

    /// The owner has a GitHub grant, so an explicit run is submitted by reference (DPES-1292).
    fn connected(mut self) -> Self {
        self.github_connected = true;
        self
    }
}

impl Uploader for Recorder {
    fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError> {
        let source = match &request.source {
            submit::SubmitSource::Bundle(source)
            | submit::SubmitSource::Reference { export: source, .. } => source,
        };
        self.artifacts.borrow_mut().push((
            std::fs::read(&source.archive_path).unwrap(),
            request
                .dependencies
                .as_ref()
                .map(|dependency| std::fs::read(&dependency.archive).unwrap()),
        ));
        self.sent.borrow_mut().push(request.clone());
        if self.expire_next.replace(false) {
            return Err(http(submit::IDEMPOTENCY_EXPIRED));
        }
        (self.answer)()
    }

    fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
        Ok(if self.github_connected {
            orchestrator_cloud::github::GrantStatus::Connected(orchestrator_cloud::github::Grant {
                login: "octocat".to_owned(),
                github_user_id: 1,
                refresh_expires_at: "2027-01-01T00:00:00Z".to_owned(),
                candidate_repairs: false,
            })
        } else {
            orchestrator_cloud::github::GrantStatus::Disconnected
        })
    }

    fn pause(&self, _: Duration) {}
}

fn submit_request() -> submit::SubmitRequest {
    submit::SubmitRequest {
        source: submit::SubmitSource::Bundle(SourceExport {
            base_sha: "a".repeat(40),
            source_digest: "b".repeat(64),
            task_digest: "c".repeat(64),
            archive_path: PathBuf::from("archive.tar"),
            archive_sha256: "d".repeat(64),
            archive_size: 9,
        }),
        target: "target-one".to_owned(),
        harness: "deepagents".to_owned(),
        model: "model-one".to_owned(),
        thinking: "low".to_owned(),
        toolchain_profile: "profile-one".to_owned(),
        max_runtime_seconds: CLOUD_RUNTIME_SECONDS,
        task_id: "task-one".to_owned(),
        workflow_correlation: "task-one".to_owned(),
        origin_repository: "octo/demo".to_owned(),
        managed_assignment: None,
        assignment_id: None,
        request_uuid: Some("uuid-1".to_owned()),
        requester: None,
        dependencies: None,
    }
}

/// The archive a bundled request uploads: the digests and base commit the tests check.
fn bundle(request: &submit::SubmitRequest) -> &SourceExport {
    match &request.source {
        submit::SubmitSource::Bundle(export) => export,
        submit::SubmitSource::Reference { .. } => panic!("expected a bundled source"),
    }
}

#[test]
fn a_cloud_repair_hold_reports_its_reason_without_holding_ordinary_dispatch() {
    let hold = crate::executor::CloudDispatchHold::default();
    hold.record_repair("cloud_repair_backend_unavailable");
    assert_eq!(hold.code(), Some("cloud_repair_backend_unavailable"));
    assert!(hold.repair_is_backing_off());
    assert!(!hold.is_backing_off());

    hold.record("cloud_sign_in_required");
    assert_eq!(hold.code(), Some("cloud_sign_in_required"));
    assert!(hold.is_backing_off());

    hold.clear();
    assert_eq!(hold.code(), Some("cloud_repair_backend_unavailable"));
    hold.clear_repair();
    assert_eq!(hold.code(), None);
    assert!(!hold.repair_is_backing_off());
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
    let digest = bundle(&request).archive_sha256.clone();
    let mut sent = Vec::new();
    let mut pauses = Vec::new();
    let receipt = submit_attempts(
        &mut request,
        attempt_counter(),
        || Ok(()),
        |attempt| {
            sent.push((
                attempt.request_uuid.clone(),
                bundle(attempt).archive_sha256.clone(),
            ));
            if sent.len() == 1 {
                Err(CloudError::NoAnswer)
            } else {
                Ok(json!({"run_id": RUN_ID}))
            }
        },
        |_| Ok(()),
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
        || Ok(()),
        |_| {
            sent += 1;
            Err(CloudError::NoAnswer)
        },
        |_| Ok(()),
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
        || Ok(()),
        |attempt| {
            sent.push(attempt.request_uuid.clone());
            if sent.len() == 1 {
                Err(http(submit::IDEMPOTENCY_EXPIRED))
            } else {
                Ok(json!({"run_id": RUN_ID}))
            }
        },
        |_| Ok(()),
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
        || Ok(()),
        |_| {
            sent += 1;
            Ok(json!({}))
        },
        |_| Ok(()),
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
        || Ok(()),
        |_| {
            sent += 1;
            Err(http("invalid_request"))
        },
        |_| Ok(()),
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
fn a_send_is_not_made_when_its_outcome_cannot_be_marked_unknown() {
    let mut request = submit_request();
    let failure = submit_attempts(
        &mut request,
        attempt_counter(),
        || Err(LaunchFailure::Fault(RpcError::Internal)),
        |_| panic!("no send goes out before its outcome is marked unknown"),
        |_| Ok(()),
        |_, _| panic!("no rotation without a marked outcome"),
        |_| {},
    )
    .unwrap_err();
    assert!(matches!(failure, LaunchFailure::Fault(RpcError::Internal)));
}

#[test]
fn a_failed_settlement_after_an_unknown_outcome_stops_before_another_send_or_rotation() {
    let mut request = submit_request();
    let mut sent = 0;
    let failure = submit_attempts(
        &mut request,
        attempt_counter(),
        || Ok(()),
        |_| {
            sent += 1;
            Err(CloudError::NoAnswer)
        },
        |_| Err(LaunchFailure::Fault(RpcError::Internal)),
        |_, _| panic!("a launch whose outcome is unrecorded mints no fresh request id"),
        |_| {},
    )
    .unwrap_err();
    assert_eq!(sent, 1);
    assert!(matches!(failure, LaunchFailure::Fault(RpcError::Internal)));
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
    let selection = orchestrator_core::contract::ModelSelection {
        model: Some(orchestrator_core::contract::CLOUD_MODELS[0].to_owned()),
        effort: Some(orchestrator_core::contract::CLOUD_THINKING_LEVELS[0].to_owned()),
    };
    assert_eq!(
        api.cloud_admission(PROJECT, TaskKind::Implement, "deepagents", Some(&selection)),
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

/// The id of the one cloud-target task in the store.
fn cloud_task_id(api: &DaemonApi) -> String {
    api.store
        .list()
        .unwrap()
        .into_iter()
        .find(|task| {
            task.contract.execution_target
                == Some(orchestrator_core::contract::ExecutionTarget::Cloud)
        })
        .expect("a cloud task was submitted")
        .contract
        .id
}

#[test]
fn a_failed_cloud_submit_retries_with_a_fresh_attempt_budget_and_the_next_submit_sends() {
    let (_repository, _directory, api) = granted_repository();
    let mut body = submit_params(Some("cloud"));
    body["contract"]["max_retries"] = json!(1);
    api.submit_task(body).unwrap();
    let id = cloud_task_id(&api);
    // Lost answers use up the launch's attempts and fail the task, leaving the durable count past its cap.
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(matches!(
        submit_with(&api, json!({"task_id": id}), &lost),
        Err(RpcError::InvalidParamsDetail(_))
    ));
    assert_eq!(lost.sent.borrow().len(), CLOUD_SUBMIT_ATTEMPTS as usize);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    api.retry_task_inner(&id).unwrap();
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    // The next submit gets its full attempt budget again, so it reaches the service.
    let answered = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let receipt = submit_with(&api, json!({"task_id": id}), &answered).unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(answered.sent.borrow().len(), 1);
}

#[test]
fn a_retry_of_a_cloud_task_with_a_recorded_run_is_refused_and_changes_nothing() {
    let (_repository, _directory, api) = granted_repository();
    let mut body = submit_params(Some("cloud"));
    body["contract"]["max_retries"] = json!(1);
    api.submit_task(body).unwrap();
    let id = cloud_task_id(&api);
    let started = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&api, json!({"task_id": id}), &started).unwrap();
    api.store.fail_cloud_task(&id, "run lost", None).unwrap();
    let before = api.store.get(&id).unwrap();
    let refused = api.retry_task_inner(&id);
    assert!(
        matches!(&refused, Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("reconcile")),
        "{refused:?}"
    );
    let after = api.store.get(&id).unwrap();
    assert_eq!(after.state, TaskState::Failed);
    assert_eq!(after.attempts.len(), before.attempts.len());
    assert_eq!(
        api.store.cloud_run_id(&id).unwrap().as_deref(),
        Some(RUN_ID)
    );
    assert_eq!(started.sent.borrow().len(), 1);
}

#[test]
fn a_pre_start_cloud_failure_records_one_failed_attempt_that_the_retry_bound_counts() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_caps.source_max_bytes = 0;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert!(submit_with(&api, json!({"task_id": id}), &uploader).is_err());
    let task = api.store.get(&id).unwrap();
    assert_eq!(task.state, TaskState::Failed);
    assert_eq!(task.attempts.len(), 1);
    assert_eq!(task.attempts[0].state, AttemptState::Failed);
    assert!(task.attempts[0].failure_reason.is_some());
    assert!(uploader.sent.borrow().is_empty());
    // With no retries allowed, the one failed attempt already exhausts the bound.
    assert_eq!(api.retry_task_inner(&id), Err(RpcError::Conflict));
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
fn an_ungranted_cloud_task_with_a_model_the_protocol_refuses_is_invalid_not_forbidden() {
    let (_directory, api) = daemon();
    project(&api, false);
    let mut body = submit_params(Some("cloud"));
    body["contract"]["model_selection"] = json!({"model": "not-a-model", "effort": "low"});
    assert_eq!(
        api.submit_task(body),
        Err(RpcError::InvalidParamsDetail(
            "the cloud protocol does not accept this model".to_owned()
        ))
    );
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

/// A row written before the store refused a cloud flag on a local-only project. The fixture writes it
/// straight to the database, because the store's write path never produces it.
fn stored_local_only_with_cloud_flag(directory: &std::path::Path, project_id: &str) {
    use sqlx::Connection;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        const SQL: &str = "UPDATE project_defaults SET mode = 'local-only' WHERE project_id = ?";
        let url = format!("sqlite://{}", directory.join("store.sqlite").display());
        let mut connection = sqlx::SqliteConnection::connect(&url).await.unwrap();
        let rows = sqlx::query(SQL)
            .bind(project_id)
            .execute(&mut connection)
            .await
            .unwrap()
            .rows_affected();
        assert_eq!(rows, 1, "the project's stored defaults row");
    });
}

#[test]
fn at_dispatch_a_stored_cloud_flag_on_a_local_only_project_is_never_honored() {
    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let row = ProjectDefaultsRow {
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
    };
    // The store refuses the pair at write time, so the API cannot store the flag.
    assert!(api.store.set_project_defaults(&row).is_err());
    // A row written before that refusal holds the pair. Dispatch must not honour its flag.
    stored_local_only_with_cloud_flag(directory.path(), PROJECT);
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
        cloud_overflow: None,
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

/// A missing or invalid run setting is refused to the user by name, before any request id or upload (DPES-882). The
/// refusal is the caller's to retry, so the task stays queued.
#[test]
fn a_missing_or_invalid_setting_is_refused_to_the_user_naming_the_setting() {
    for (refusal, detail) in [
        (
            crate::executor::CloudRunSettingsError::Missing("AGENT_ORCH_CLOUD_TARGET"),
            "the daemon does not configure AGENT_ORCH_CLOUD_TARGET",
        ),
        (
            crate::executor::CloudRunSettingsError::Invalid("AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE"),
            "the daemon's AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE is invalid",
        ),
    ] {
        let (_directory, mut api) = daemon();
        project(&api, true);
        api.config.cloud = configured_cloud();
        api.config.cloud_run = Err(refusal);
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let id = api.store.list().unwrap()[0].contract.id.clone();
        let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
        assert_eq!(
            submit_with(&api, json!({"task_id": id}), &uploader),
            Err(RpcError::InvalidParamsDetail(detail.to_owned()))
        );
        assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
        assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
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

/// A `cloud.submit` body through `uploader`, parsed as the IPC wrapper parses it.
fn submit_with(api: &DaemonApi, params: Value, uploader: &Recorder) -> Result<Value, RpcError> {
    let params: SubmitParams = serde_json::from_value(params).unwrap();
    api.submit_cloud_run_for_task_with(&params, || Ok(uploader.clone()))
}

/// The cloud origin, invoker and bucket a `cloud.submit` call needs, all fixed.
fn configured_cloud() -> CloudConfig {
    CloudConfig {
        origin: Some("https://control.example.invalid".to_owned()),
        invoker: Some("invoker@project.iam.gserviceaccount.com".to_owned()),
        bucket: Some("bucket-one".to_owned()),
    }
}

/// How many events the task has journaled. A refusal leaves it unchanged, so the refusal tests compare it.
fn journaled(api: &DaemonApi, task_id: &str) -> usize {
    api.store.task_events_after(task_id, 0, 100).unwrap().len()
}

/// How many events all tasks have journaled, the queue included.
fn journaled_total(api: &DaemonApi) -> usize {
    api.store
        .list()
        .unwrap()
        .iter()
        .map(|task| journaled(api, &task.contract.id))
        .sum()
}

/// A claim attempt on `task_id` against the daemon's own room and bound, as a dispatch worker makes it.
fn claim_for(api: &DaemonApi, task_id: &str) -> Result<UploadClaim, LaunchFailure> {
    UploadClaim::take_upload(
        &api.config.cloud_uploads,
        &api.store,
        api.config.cloud_caps.max_concurrent,
        task_id,
    )
}

#[test]
fn a_non_cloud_task_is_refused_by_name_before_any_export_or_upload() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(local_params()).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::InvalidParamsDetail(
            "the task is not targeted at cloud".to_owned(),
        )),
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert_eq!(journaled(&api, &id), before);
}

#[test]
fn authority_refuses_before_capacity_and_capacity_before_upload() {
    let (_repository, _directory, mut api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    api.config.cloud_caps.max_concurrent = 0;
    // Ungranted and at the cap: authority decides, so the refusal is Forbidden, not capacity.
    set_grant(&api, false);
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::Forbidden)
    );
    // Granted and at the cap: capacity is transient, and nothing is uploaded.
    set_grant(&api, true);
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(journaled(&api, &id), before);
}

#[test]
fn a_field_the_daemon_derives_is_refused_by_name_when_it_differs() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let differing = [
        ("repo", json!("/elsewhere")),
        ("commit", json!("f".repeat(40))),
        ("task_file", json!("/tmp/task.txt")),
        ("target", json!("other-target")),
        ("harness", json!("codex")),
        ("model", json!("other-model")),
        ("thinking", json!("high")),
        ("toolchain_profile", json!("other-profile")),
        ("max_runtime_seconds", json!(300)),
        ("workflow_correlation", json!("other-correlation")),
        ("origin_repository", json!("octo/other")),
        ("assignment_id", json!("assignment-1")),
    ];
    for (field, value) in differing {
        let before = journaled(&api, &id);
        let mut params = json!({"task_id": id});
        params[field] = value;
        assert_eq!(
            submit_with(&api, params, &uploader),
            Err(cloud_refusal(CloudRefusal::InvalidRequest { field })),
            "{field}"
        );
        assert_eq!(journaled(&api, &id), before, "{field} wrote an event");
    }
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
}

#[test]
fn an_omitted_field_takes_the_derived_value_and_a_matching_one_is_accepted() {
    let (repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let task = api.store.list().unwrap().remove(0);
    let id = task.contract.id.clone();
    let base = task.assignment.unwrap().base_commit.unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let receipt = submit_with(
        &api,
        json!({
            "task_id": id,
            "repo": repository.path().display().to_string(),
            "max_runtime_seconds": CLOUD_RUNTIME_SECONDS,
            "origin_repository": "octo/demo",
        }),
        &uploader,
    )
    .unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    let sent = uploader.sent.borrow();
    assert_eq!(sent.len(), 1);
    let request = &sent[0];
    assert_eq!(bundle(request).base_sha, base);
    assert_eq!(request.target, "target-one");
    assert_eq!(request.harness, "deepagents");
    assert_eq!(request.model, "gemini-3.8-flash");
    assert_eq!(request.thinking, "low");
    assert_eq!(request.toolchain_profile, "profile-one");
    assert_eq!(request.max_runtime_seconds, CLOUD_RUNTIME_SECONDS);
    assert_eq!(request.task_id, id);
    assert_eq!(request.workflow_correlation, id);
    assert_eq!(request.origin_repository, "octo/demo");
    assert_eq!(request.assignment_id, None);
    let minted = request.request_uuid.as_deref().unwrap();
    assert_eq!(uuid::Uuid::parse_str(minted).unwrap().get_version_num(), 7);
}

#[test]
fn a_supplied_null_field_takes_the_derived_value() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let receipt = submit_with(
        &api,
        json!({
            "task_id": id,
            "request_uuid": null,
            "assignment_id": null,
            "repo": null,
            "commit": null,
            "task_file": null,
            "target": null,
            "harness": null,
            "model": null,
            "thinking": null,
            "toolchain_profile": null,
            "max_runtime_seconds": null,
            "workflow_correlation": null,
            "origin_repository": null,
        }),
        &uploader,
    )
    .unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    let sent = uploader.sent.borrow();
    let request = &sent[0];
    assert_eq!(request.target, "target-one");
    assert_eq!(request.toolchain_profile, "profile-one");
    assert_eq!(request.max_runtime_seconds, CLOUD_RUNTIME_SECONDS);
    assert_eq!(request.origin_repository, "octo/demo");
    assert_eq!(request.workflow_correlation, id);
    assert_eq!(request.assignment_id, None);
    assert!(request.request_uuid.is_some());
}

#[test]
fn a_supplied_empty_string_is_refused_naming_its_field() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    for field in [
        "task_id",
        "request_uuid",
        "assignment_id",
        "repo",
        "commit",
        "task_file",
        "target",
        "harness",
        "model",
        "thinking",
        "toolchain_profile",
        "workflow_correlation",
        "origin_repository",
    ] {
        let before = journaled(&api, &id);
        let mut params = json!({"task_id": id});
        params[field] = json!("");
        assert_eq!(
            submit_with(&api, params, &uploader),
            Err(cloud_refusal(CloudRefusal::InvalidRequest { field })),
            "{field}"
        );
        assert_eq!(journaled(&api, &id), before, "{field} wrote an event");
    }
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
}

#[test]
fn a_replay_under_the_same_request_uuid_returns_the_run_without_an_upload() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let first = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let again = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    assert_eq!(again["run_id"], first["run_id"]);
    assert_eq!(again["request_uuid"], uuid);
    assert_eq!(again["status"], "running");
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn a_replay_that_names_a_differing_field_is_refused_by_name_and_uploads_nothing() {
    let (repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let before = journaled(&api, &id);
    let differing = [
        ("repo", json!("/elsewhere")),
        ("commit", json!("f".repeat(40))),
        ("target", json!("other-target")),
        ("model", json!("other-model")),
        ("origin_repository", json!("octo/other")),
    ];
    for (field, value) in differing {
        let mut params = json!({"task_id": id, "request_uuid": &uuid});
        params[field] = value;
        assert_eq!(
            submit_with(&api, params, &uploader),
            Err(cloud_refusal(CloudRefusal::InvalidRequest { field })),
            "{field}"
        );
    }
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert_eq!(journaled(&api, &id), before);
    // A replay whose supplied values all match still answers with the stored receipt.
    let matching = json!({
        "task_id": id,
        "request_uuid": &uuid,
        "repo": repository.path().display().to_string(),
    });
    assert_eq!(
        submit_with(&api, matching, &uploader).unwrap()["run_id"],
        RUN_ID
    );
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn a_manual_submit_whose_id_expired_replays_under_the_id_its_reply_names() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::expiring_once(|| Ok(json!({"run_id": RUN_ID})));
    let first = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let rotated = first["request_uuid"].as_str().unwrap().to_owned();
    assert_ne!(rotated, uuid);
    assert_eq!(uploader.sent.borrow().len(), 2);
    let again = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &rotated}),
        &uploader,
    )
    .unwrap();
    assert_eq!(again["run_id"], first["run_id"]);
    assert_eq!(again["request_uuid"], rotated);
    assert_eq!(uploader.sent.borrow().len(), 2);
}

#[test]
fn a_replay_answers_with_the_same_keys_and_status_as_the_first_reply() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    // The service names its own status; the receipt reports the daemon's record, first reply and replay alike.
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID, "status": "accepted"})));
    let first = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let again = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let keys = |receipt: &Value| {
        receipt
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<BTreeSet<String>>()
    };
    let expected: BTreeSet<String> = ["request_uuid", "run_id", "status"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(keys(&first), expected);
    assert_eq!(keys(&again), expected);
    assert_eq!(first["status"], "running");
    assert_eq!(again["status"], "running");
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn a_different_request_uuid_is_refused_by_name_and_no_request_uuid_replays_the_run() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let first = submit::new_request_id();
    submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &first}),
        &uploader,
    )
    .unwrap();
    let before = journaled(&api, &id);
    let refused = || {
        cloud_refusal(CloudRefusal::InvalidRequest {
            field: "request_uuid",
        })
    };
    let other = submit::new_request_id();
    assert_eq!(
        submit_with(
            &api,
            json!({"task_id": id, "request_uuid": &other}),
            &uploader
        ),
        Err(refused())
    );
    let replayed = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(replayed["request_uuid"], json!(first));
    assert_eq!(replayed["run_id"], json!(RUN_ID));
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert_eq!(journaled(&api, &id), before);
}

#[test]
fn a_stored_request_id_is_kept_and_a_different_caller_id_is_refused_by_name() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let mut second = submit_params(Some("cloud"));
    second["idempotency_key"] = json!("cloud-2");
    api.submit_task(second).unwrap();
    let ids: Vec<String> = api
        .store
        .list()
        .unwrap()
        .into_iter()
        .map(|task| task.contract.id)
        .collect();
    let (held, other) = (&ids[0], &ids[1]);
    // An interrupted dispatch left this id on the task before any run started.
    let stored = submit::new_request_id();
    api.store.ensure_cloud_request(held, &stored).unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let before = journaled(&api, held);
    let different = submit::new_request_id();
    assert_eq!(
        submit_with(
            &api,
            json!({"task_id": held, "request_uuid": &different}),
            &uploader
        ),
        Err(cloud_refusal(CloudRefusal::InvalidRequest {
            field: "request_uuid"
        }))
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(journaled(&api, held), before);
    assert_eq!(
        api.store.cloud_request_uuid(held).unwrap().as_deref(),
        Some(stored.as_str())
    );
    let awaiting = Err(RpcError::InvalidParamsDetail(
        orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned(),
    ));
    assert_eq!(
        submit_with(
            &api,
            json!({"task_id": held, "request_uuid": &stored}),
            &uploader
        ),
        awaiting
    );
    let kept = submit::new_request_id();
    api.store.ensure_cloud_request(other, &kept).unwrap();
    assert_eq!(
        submit_with(&api, json!({"task_id": other}), &uploader),
        awaiting
    );
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn a_task_that_is_not_queued_takes_no_run_and_a_missing_task_is_refused_by_name() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    api.store
        .cancel_cloud_task(&id, "cancelled for the test")
        .unwrap();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    let tasks_before = api.store.list().unwrap().len();
    let refused = || cloud_refusal(CloudRefusal::InvalidRequest { field: "task_id" });
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(refused())
    );
    assert_eq!(
        submit_with(&api, json!({"task_id": "task-missing"}), &uploader),
        Err(refused())
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Cancelled);
    assert_eq!(journaled(&api, &id), before);
    assert_eq!(api.store.list().unwrap().len(), tasks_before);
}

#[test]
fn a_malformed_request_uuid_is_refused_before_anything_is_stored() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    let refused = || {
        cloud_refusal(CloudRefusal::InvalidRequest {
            field: "request_uuid",
        })
    };
    let uppercase = submit::new_request_id().to_uppercase();
    for bad in ["not-a-uuid", uppercase.as_str()] {
        assert_eq!(
            submit_with(&api, json!({"task_id": id, "request_uuid": bad}), &uploader),
            Err(refused())
        );
    }
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(journaled(&api, &id), before);
}

#[test]
fn a_held_claim_refuses_its_task_as_in_flight_and_a_full_bound_as_full_with_no_upload() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploads = &api.config.cloud_uploads;
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    let held = claim_for(&api, &id).unwrap();
    assert!(matches!(
        claim_for(&api, &id),
        Err(LaunchFailure::Refused(CloudRefusal::UploadInFlight))
    ));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    // A refused take holds nothing: the held claim is still the only one.
    assert_eq!(uploads.lock().unwrap().len(), 1);
    drop(held);
    let first = claim_for(&api, "other-1").unwrap();
    let second = claim_for(&api, "other-2").unwrap();
    assert!(matches!(
        claim_for(&api, &id),
        Err(LaunchFailure::Refused(CloudRefusal::ConcurrencyFull {
            limit: CLOUD_SUBMIT_CONCURRENCY
        }))
    ));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(journaled(&api, &id), before);
    drop((first, second));
    assert!(uploads.lock().unwrap().is_empty());
}

#[test]
fn a_cancel_of_a_queued_cloud_task_is_refused_while_its_upload_holds_the_claim() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let claim = claim_for(&api, &id).unwrap();
    // The upload holds the task's claim: the cancel is refused as in flight, and the task stays queued.
    assert_eq!(api.cancel_task_inner(&id), Err(RpcError::CapacityExhausted));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    drop(claim);
    // Once the claim is released the cancel commits, and a later claim finds the task cancelled.
    api.cancel_task_inner(&id).unwrap();
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Cancelled);
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(cloud_refusal(CloudRefusal::InvalidRequest {
            field: "task_id"
        }))
    );
    assert!(uploader.sent.borrow().is_empty());
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn a_replacement_of_a_queued_cloud_source_is_refused_while_its_upload_holds_the_claim() {
    let (_directory, api) = daemon();
    project(&api, true);
    let workstream = cloud_workstream(&api);
    let source = cloud_add_task(&api, &workstream, "h-source");
    let claim = claim_for(&api, &source).unwrap();
    let replace = || {
        api.dispatch(
            "workstreams.set_task_policy",
            policy_params(&workstream, &source, "h-policy"),
        )
    };
    assert_eq!(replace(), Err(RpcError::CapacityExhausted));
    assert_eq!(api.store.get(&source).unwrap().state, TaskState::Queued);
    assert_eq!(api.store.list().unwrap().len(), 1);
    drop(claim);
    replace().unwrap();
    assert_eq!(api.store.get(&source).unwrap().state, TaskState::Cancelled);
}

#[test]
fn a_claim_the_dispatcher_holds_takes_the_last_run_slot_from_a_manual_submit() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_caps.max_concurrent = 1;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let mut second = submit_params(Some("cloud"));
    second["idempotency_key"] = json!("cloud-2");
    api.submit_task(second).unwrap();
    let ids: Vec<String> = api
        .store
        .list()
        .unwrap()
        .into_iter()
        .map(|task| task.contract.id)
        .collect();
    let (dispatched, manual) = (&ids[0], &ids[1]);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    // The dispatcher's worker holds the only run slot, taken the way a worker takes one.
    let claim = claim_for(&api, dispatched).unwrap();
    let before = journaled(&api, manual);
    assert_eq!(
        submit_with(&api, json!({"task_id": manual}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    assert!(matches!(
        claim_for(&api, manual),
        Err(LaunchFailure::Refused(CloudRefusal::ConcurrencyFull {
            limit: 1
        }))
    ));
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(journaled(&api, manual), before);
    // The slot frees with the claim: the manual submit is admitted and uploads once.
    drop(claim);
    let receipt = submit_with(&api, json!({"task_id": manual}), &uploader).unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn two_concurrent_manual_submits_for_different_tasks_admit_exactly_one_into_one_free_run_slot() {
    for _round in 0..5 {
        let (_repository, _directory, mut api) = granted_repository();
        api.config.cloud_caps.max_concurrent = 1;
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let mut second = submit_params(Some("cloud"));
        second["idempotency_key"] = json!("cloud-2");
        api.submit_task(second).unwrap();
        let ids: Vec<String> = api
            .store
            .list()
            .unwrap()
            .into_iter()
            .map(|task| task.contract.id)
            .collect();
        let events_before: Vec<usize> = ids.iter().map(|id| journaled(&api, id)).collect();
        // Both submits start together, so each may reach the run room before the other holds a claim.
        let start = std::sync::Barrier::new(ids.len());
        let outcomes: Vec<(Result<Value, RpcError>, usize)> = std::thread::scope(|scope| {
            let workers: Vec<_> = ids
                .iter()
                .map(|id| {
                    let (api, start) = (&api, &start);
                    scope.spawn(move || {
                        let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
                        start.wait();
                        let outcome = submit_with(api, json!({"task_id": id}), &uploader);
                        let sent = uploader.sent.borrow().len();
                        (outcome, sent)
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect()
        });
        let admitted = outcomes
            .iter()
            .filter(|(outcome, _)| outcome.is_ok())
            .count();
        let uploads: usize = outcomes.iter().map(|(_, sent)| sent).sum();
        assert_eq!(admitted, 1, "{outcomes:?}");
        assert_eq!(uploads, 1, "{outcomes:?}");
        assert_eq!(
            api.store.count_cloud_tasks(TaskState::Running, 10).unwrap(),
            1
        );
        // The refused submit's task stays queued and journals nothing.
        for (index, id) in ids.iter().enumerate() {
            if api.store.get(id).unwrap().state == TaskState::Queued {
                assert_eq!(journaled(&api, id), events_before[index]);
            }
        }
        assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
    }
}

#[test]
fn a_transient_refusal_reaches_the_caller_as_capacity_exhausted_and_a_permanent_one_as_invalid_params(
) {
    let (_repository, _directory, mut api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let before = journaled(&api, &id);
    let default_max = api.config.cloud_caps.max_concurrent;
    // Transient: the run room is full. The same request may succeed later, and the variant says so.
    api.config.cloud_caps.max_concurrent = 0;
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    api.config.cloud_caps.max_concurrent = default_max;
    // Permanent: the caller sent a value the daemon derives differently, so the same request can never pass.
    match submit_with(
        &api,
        json!({"task_id": id, "repo": "/elsewhere"}),
        &uploader,
    ) {
        Err(RpcError::InvalidParamsDetail(detail)) => assert!(detail.contains("repo"), "{detail}"),
        other => panic!("expected InvalidParamsDetail naming repo, got {other:?}"),
    }
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(journaled(&api, &id), before);
}

#[test]
fn an_upload_starts_the_task_and_releases_its_claim_and_a_started_task_is_not_uploaded_again() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let receipt = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Running);
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
    // A dispatch worker that reads the task after it started finds nothing to submit.
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Running);
}

#[test]
fn a_permanent_refusal_fails_the_task_and_releases_its_claim() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(http("invalid_request")));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::InvalidParamsDetail(
            "the cloud refused the submit".to_owned(),
        ))
    );
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn an_oversized_source_fails_the_task_without_reserving_a_request_id() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_caps.source_max_bytes = 0;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Err(CloudError::NoAnswer));
    let error = submit_with(&api, json!({"task_id": id}), &uploader).unwrap_err();
    assert!(
        matches!(error, RpcError::InvalidParamsDetail(_)),
        "{error:?}"
    );
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    // Export must succeed before a request id is reserved.
    assert!(api.store.cloud_request_uuid(&id).unwrap().is_none());
    assert!(uploader.sent.borrow().is_empty());
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

/// Once the reconciler ships, an orchestrator launch of a granted queued cloud task starts a worker. Nothing is
/// uploaded or settled before the worker runs (DPES-882 Part B).
#[test]
fn an_orchestrator_launch_of_a_queued_cloud_task_starts_a_worker() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|work| {
        spawns.set(spawns.get() + 1);
        // The worker is dropped unrun: this test checks the dispatch, not the submit.
        drop(work);
        Ok(std::thread::spawn(|| {}))
    });
    assert_eq!(spawns.get(), 1);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn a_local_task_handed_to_the_dispatch_path_is_not_claimed_or_uploaded() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(local_params()).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let before = api.store.get(&id).unwrap().state;
    assert_eq!(before, TaskState::Queued);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, before);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), None);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn a_failed_export_after_an_unknown_submit_waits_for_settlement() {
    for manual in [false, true] {
        let (_repository, _directory, mut api) = granted_repository();
        api.config.cloud_caps.source_max_bytes = 0;
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let id = cloud_task_id(&api);
        let uuid = "0190f000-0000-7000-8000-00000000000a";
        api.store.ensure_cloud_request(&id, uuid).unwrap();
        api.store.set_cloud_outcome_unknown(&id, true).unwrap();
        let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
        if manual {
            assert_eq!(
                submit_with(&api, json!({"task_id": id}), &uploader),
                Err(RpcError::InvalidParamsDetail(
                    orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
                ))
            );
        } else {
            submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
        }
        assert!(uploader.sent.borrow().is_empty());
        assert!(api.store.cloud_outcome_unknown(&id).unwrap());
        assert_eq!(
            api.store.cloud_request_uuid(&id).unwrap().as_deref(),
            Some(uuid)
        );
        let task = api.store.get(&id).unwrap();
        if !manual {
            assert_eq!(
                task.attempts
                    .last()
                    .and_then(|attempt| attempt.failure_reason.as_deref()),
                Some(orchestrator_core::execution_guard::AWAITING_SETTLEMENT)
            );
        }
    }
}

#[test]
fn a_manual_submit_whose_export_fails_after_its_claim_releases_it_and_fails_the_task() {
    let (_repository, _directory, mut api) = granted_repository();
    // A base commit the repository does not have, so the export fails after the claim is taken.
    api.base_resolver = Arc::new(PinnedBase("0".repeat(40)));
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert!(submit_with(&api, json!({"task_id": id}), &uploader).is_err());
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Failed);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

#[test]
fn a_full_queue_refuses_the_next_admission_and_the_count_stops_at_its_bound() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_caps.max_queued = 2;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let mut second = submit_params(Some("cloud"));
    second["idempotency_key"] = json!("cloud-2");
    api.submit_task(second).unwrap();
    let before = journaled_total(&api);
    let mut third = submit_params(Some("cloud"));
    third["idempotency_key"] = json!("cloud-3");
    assert_eq!(api.submit_task(third), Err(RpcError::CapacityExhausted));
    assert_eq!(journaled_total(&api), before);
    // The count stops at its bound plus one: it reads no more of the queue than that.
    assert_eq!(
        api.store.count_cloud_tasks(TaskState::Queued, 1).unwrap(),
        2
    );
    assert_eq!(api.store.list().unwrap().len(), 2);
}

/// `with_executor` gives its executor and its API the same config instance, so one claim set serves both paths.
/// The scheduler is stopped first, so no pass dispatches the task while the test holds claims. The held claims are
/// taken the way a dispatch worker takes them.
#[test]
fn a_dispatch_claim_refuses_the_manual_submit_and_both_paths_count_one_bound() {
    let directory = tempfile::tempdir().unwrap();
    let (repository, base) = one_commit_repository();
    let mut config = ExecutorConfig::for_data_dir(directory.path());
    config.cloud = configured_cloud();
    config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: false,
    });
    let uploads = Arc::clone(&config.cloud_uploads);
    let mut api = DaemonApi::with_executor(directory.path(), config).unwrap();
    api.executor
        .as_ref()
        .expect("with_executor starts an executor")
        .shutdown();
    api.base_resolver = Arc::new(PinnedBase(base));
    project_at(&api, &repository.path().display().to_string(), true);
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let before = journaled(&api, &id);

    // A dispatch worker holds the task: the manual submit is refused as in flight, on the IPC path too.
    let dispatched = claim_for(&api, &id).unwrap();
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    assert_eq!(
        api.cloud_submit(json!({"task_id": id})),
        Err(RpcError::CapacityExhausted)
    );
    assert!(matches!(
        claim_for(&api, &id),
        Err(LaunchFailure::Refused(CloudRefusal::UploadInFlight))
    ));
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(journaled(&api, &id), before);
    drop(dispatched);

    // Two dispatch claims fill the bound: the manual submit is refused as full, and nothing is uploaded.
    let first = claim_for(&api, "held-1").unwrap();
    let second = claim_for(&api, "held-2").unwrap();
    assert!(matches!(
        claim_for(&api, &id),
        Err(LaunchFailure::Refused(CloudRefusal::ConcurrencyFull {
            limit: CLOUD_SUBMIT_CONCURRENCY
        }))
    ));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::CapacityExhausted)
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(journaled(&api, &id), before);

    // One slot frees: the manual submit takes it, uploads once, and releases its own claim.
    drop(first);
    let receipt = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(receipt["run_id"], RUN_ID);
    assert_eq!(uploader.sent.borrow().len(), 1);
    assert_eq!(uploads.lock().unwrap().len(), 1);
    drop(second);
    assert!(uploads.lock().unwrap().is_empty());
}

#[test]
fn a_submit_that_names_no_request_id_replays_the_run_its_task_already_has() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let first = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    let replayed = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(replayed, first);
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[derive(Clone)]
struct UnreachableGithub;

impl Uploader for UnreachableGithub {
    fn upload(&self, _: &submit::SubmitRequest) -> Result<Value, CloudError> {
        panic!("a source lookup failure must not submit")
    }

    fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
        Err(CloudError::NoAnswer)
    }
}

#[test]
fn retryable_source_failure_before_snapshot_can_be_retried_after_restart() {
    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let params = serde_json::from_value(json!({"task_id": id})).unwrap();
    assert!(api
        .submit_cloud_run_for_task_with(&params, || Ok(UnreachableGithub))
        .is_err());
    assert!(api.store.cloud_request_uuid(&id).unwrap().is_none());
    let config = api.config.clone();
    let resolver = api.base_resolver.clone();
    drop(api);
    let restarted = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        resolver,
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&restarted, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn restart_reuses_a_published_snapshot_without_a_request_row() {
    let (repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let old = submit::new_request_id();
    let archive = directory.path().join("orphan-source");
    std::fs::write(&archive, b"source").unwrap();
    let mut request = submit_request();
    request.task_id = id.clone();
    request.workflow_correlation = id.clone();
    request.request_uuid = Some(old.clone());
    request.model = "gemini-3.8-flash".into();
    let source = match &mut request.source {
        submit::SubmitSource::Bundle(source) => source,
        _ => unreachable!(),
    };
    source.archive_path = archive;
    source.archive_size = 6;
    source.archive_sha256 = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(b"source"));
    super::cloud::save_replay(directory.path(), repository.path(), &request, None).unwrap();
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|work| {
        drop(work);
        Ok(std::thread::spawn(|| {}))
    });
    let config = api.config.clone();
    let resolver = api.base_resolver.clone();
    drop(api);
    let restarted = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        resolver,
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&restarted, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(
        uploader.sent.borrow()[0].request_uuid.as_deref(),
        Some(old.as_str())
    );
    assert_eq!(uploader.artifacts.borrow()[0].0, b"source");
}

#[test]
fn dispatcher_retries_a_source_failure_without_stranding_a_request() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(UnreachableGithub));
    assert!(api.store.cloud_request_uuid(&id).unwrap().is_none());
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn a_stored_request_without_its_snapshot_is_not_regenerated() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let stored = "0190f000-0000-7000-8000-00000000000a";
    api.store.ensure_cloud_request(&id, stored).unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn a_submit_that_names_a_different_id_than_its_task_holds_is_refused_and_uploads_nothing() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    api.store
        .ensure_cloud_request(&id, "0190f000-0000-7000-8000-00000000000a")
        .unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let refused = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": "0190f000-0000-7000-8000-00000000000b"}),
        &uploader,
    );
    assert_eq!(
        refused,
        Err(RpcError::InvalidParamsDetail(
            "the cloud protocol does not accept this request_uuid".to_owned()
        ))
    );
    assert!(uploader.sent.borrow().is_empty());
}

#[test]
fn restart_replays_the_original_reference_even_if_settings_and_origin_change() {
    let (repository, directory, api) = granted_repository();
    let base = Repository::new(repository.path())
        .unwrap()
        .resolve_base_ref("HEAD")
        .unwrap();
    git(
        repository.path(),
        &["update-ref", "refs/remotes/origin/main", &base],
    );
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer)).connected();
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    let original = serde_json::to_value(&lost.sent.borrow()[0]).unwrap();
    let original_artifacts = lost.artifacts.borrow()[0].clone();
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let mut config = api.config.clone();
    config.cloud_run.as_mut().unwrap().target = "different-target".into();
    let resolver = api.base_resolver.clone();
    drop(api);
    git(repository.path(), &["remote", "remove", "origin"]);
    let restarted = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        resolver,
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    let replayed = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&restarted, json!({"task_id": id}), &replayed).unwrap();
    assert_eq!(
        serde_json::to_value(&replayed.sent.borrow()[0]).unwrap(),
        original
    );
    assert_eq!(replayed.artifacts.borrow()[0], original_artifacts);
}

#[test]
fn restart_replays_the_original_prepared_dependency_bytes() {
    use sha2::{Digest, Sha256};
    let (repository, directory, mut api) = granted_repository();
    let base = Repository::new(repository.path())
        .unwrap()
        .resolve_base_ref("HEAD")
        .unwrap();
    git(
        repository.path(),
        &["update-ref", "refs/remotes/origin/main", &base],
    );
    api.config.cloud_reference_dependencies = true;
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer)).connected();
    let params = serde_json::from_value(json!({"task_id": id})).unwrap();
    let bytes = b"original prepared dependencies";
    assert!(api
        .submit_cloud_run_with_prepare(
            &params,
            || Ok(lost.clone()),
            |_, _, scratch| {
                let archive = scratch.join("prepared.tar");
                std::fs::write(&archive, bytes).unwrap();
                Ok(Some(orchestrator_cloud::dependencies::DependencyBundle {
                    archive,
                    sha256: format!("{:x}", Sha256::digest(bytes)),
                    size_bytes: bytes.len() as u64,
                    manifest_digest: "f".repeat(64),
                }))
            }
        )
        .is_err());
    let original = serde_json::to_value(&lost.sent.borrow()[0]).unwrap();
    let artifacts = lost.artifacts.borrow()[0].clone();
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let config = api.config.clone();
    let resolver = api.base_resolver.clone();
    drop(api);
    let restarted = DaemonApi::with_config(
        directory.path(),
        config,
        Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
        resolver,
        Arc::new(crate::api::project_root::FakeRoots::new()),
    )
    .unwrap();
    let replayed = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&restarted, json!({"task_id": id}), &replayed).unwrap();
    assert_eq!(
        serde_json::to_value(&replayed.sent.borrow()[0]).unwrap(),
        original
    );
    assert_eq!(replayed.artifacts.borrow()[0], artifacts);
    assert_eq!(
        replayed.artifacts.borrow()[0].1.as_deref(),
        Some(bytes.as_slice())
    );
}

#[test]
fn restart_recovers_either_side_of_a_staged_uuid_rotation() {
    for commit_rotation in [false, true] {
        let (_repository, directory, api) = granted_repository();
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let id = cloud_task_id(&api);
        let refused = Recorder::answering(|| Err(http("invalid_request")));
        assert!(submit_with(&api, json!({"task_id": id}), &refused).is_err());
        let old = api.store.cloud_request_uuid(&id).unwrap().unwrap();
        let fresh = submit::new_request_id();
        super::cloud::update_replay_uuid(directory.path(), &id, &old, &fresh).unwrap();
        if commit_rotation {
            assert!(api
                .store
                .rotate_cloud_request_uuid(&id, &old, &fresh)
                .unwrap());
        }
        api.store.retry_cloud_task(&id, "guard").unwrap();
        let config = api.config.clone();
        let resolver = api.base_resolver.clone();
        drop(api);
        let restarted = DaemonApi::with_config(
            directory.path(),
            config,
            Arc::new(orchestrator_git::github_fake::FakeGitHub::new()),
            resolver,
            Arc::new(crate::api::project_root::FakeRoots::new()),
        )
        .unwrap();
        let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
        submit_with(&restarted, json!({"task_id": id}), &uploader).unwrap();
        let expected = if commit_rotation { &fresh } else { &old };
        assert_eq!(
            uploader.sent.borrow()[0].request_uuid.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(
            uploader.artifacts.borrow()[0],
            refused.artifacts.borrow()[0]
        );
    }
}

#[test]
fn legacy_unknown_request_without_snapshot_sends_nothing() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    api.store
        .ensure_cloud_request(&id, "018f0000-0000-7000-8000-000000000001")
        .unwrap();
    api.store.set_cloud_outcome_unknown(&id, true).unwrap();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &uploader),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(
        api.cancel_task_inner(&id),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
}

#[test]
fn missing_snapshot_after_retry_never_creates_a_different_request() {
    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    let uuid = api.store.cloud_request_uuid(&id).unwrap();
    api.store.retry_cloud_task(&id, "guard").unwrap();
    std::fs::remove_dir_all(directory.path().join("cloud-submit-replay").join(&id)).unwrap();
    let replayed = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &replayed),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert!(replayed.sent.borrow().is_empty());
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), uuid);
}

#[test]
fn replay_files_are_retained_while_unknown_and_removed_after_settlement() {
    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    let folder = directory.path().join("cloud-submit-replay").join(&id);
    assert!(folder.is_dir());
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|_| {
        panic!("failed task must not dispatch")
    });
    assert!(folder.is_dir());
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let answered = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(&api, json!({"task_id": id}), &answered).unwrap();
    assert!(!folder.exists());
}

#[test]
fn a_task_whose_lost_answers_exhausted_its_attempts_submits_again_after_a_retry() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    assert_eq!(lost.sent.borrow().len(), 3);
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let answered = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let receipt = submit_with(&api, json!({"task_id": id}), &answered).unwrap();
    assert_eq!(receipt["run_id"], json!(RUN_ID));
    assert_eq!(answered.sent.borrow().len(), 1);
}

#[test]
fn a_retry_after_an_unknown_upload_or_an_unstarted_run_resends_the_same_request_id() {
    fn refused_then_retried(refusal: fn() -> Result<Value, CloudError>) {
        let (_repository, _directory, api) = granted_repository();
        api.submit_task(submit_params(Some("cloud"))).unwrap();
        let id = api.store.list().unwrap()[0].contract.id.clone();
        let refused = Recorder::answering(refusal);
        assert_eq!(
            submit_with(&api, json!({"task_id": id}), &refused),
            Err(RpcError::InvalidParamsDetail(
                orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
            ))
        );
        api.store.retry_cloud_task(&id, "guard").unwrap();
        let retried = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
        submit_with(&api, json!({"task_id": id}), &retried).unwrap();
        assert_eq!(refused.sent.borrow().len(), 1);
        assert_eq!(
            retried.sent.borrow()[0].request_uuid,
            refused.sent.borrow()[0].request_uuid
        );
    }
    refused_then_retried(|| Err(http("upload_unknown")));
    refused_then_retried(|| Err(http("start_not_accepted")));
}

#[test]
fn a_task_only_submit_replays_its_stored_receipt_after_the_origin_is_gone() {
    let (repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let first = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    git(repository.path(), &["remote", "remove", "origin"]);
    let replayed = submit_with(&api, json!({"task_id": id}), &uploader).unwrap();
    assert_eq!(replayed, first);
    assert_eq!(uploader.sent.borrow().len(), 1);
}

#[test]
fn an_expired_id_after_an_unknown_outcome_waits_for_settlement_instead_of_rotating() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    let stored = api.store.cloud_request_uuid(&id).unwrap();
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let expired = Recorder::answering(|| Err(http("idempotency_expired")));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &expired),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert_eq!(expired.sent.borrow().len(), 1);
    assert_eq!(api.store.cloud_request_uuid(&id).unwrap(), stored);
}

#[test]
fn lost_answers_that_exhaust_the_attempts_wait_for_settlement() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &lost),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert_eq!(lost.sent.borrow().len(), 3);
}

#[test]
fn a_lost_answer_followed_by_a_permanent_refusal_waits_for_settlement() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let lost = Recorder::answering(|| Err(CloudError::NoAnswer));
    assert!(submit_with(&api, json!({"task_id": id}), &lost).is_err());
    api.store.retry_cloud_task(&id, "guard").unwrap();
    let refused = Recorder::answering(|| Err(http("invalid_request")));
    assert_eq!(
        submit_with(&api, json!({"task_id": id}), &refused),
        Err(RpcError::InvalidParamsDetail(
            orchestrator_core::execution_guard::AWAITING_SETTLEMENT.to_owned()
        ))
    );
    assert_eq!(refused.sent.borrow().len(), 1);
    let task = api.store.get(&id).unwrap();
    assert_eq!(
        task.attempts
            .last()
            .and_then(|attempt| attempt.failure_reason.as_deref()),
        Some(orchestrator_core::execution_guard::AWAITING_SETTLEMENT)
    );
}

#[test]
fn a_dispatch_hold_keeps_a_queued_cloud_task_from_starting_a_worker() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| true, &|work| {
        spawns.set(spawns.get() + 1);
        drop(work);
        Ok(std::thread::spawn(|| {}))
    });
    assert_eq!(spawns.get(), 0);
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.config.cloud_uploads.lock().unwrap().is_empty());
}

/// The requester an attributed dispatch names in these tests: a GitHub login the trailers admit.
const REQUESTER: &str = "requester-login";

#[test]
fn a_dispatch_without_attribution_sends_no_requester_and_binds_no_correlation() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let sent = uploader.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].requester, None);
    assert_eq!(api.store.task_for_correlation_id(&uuid).unwrap(), None);
}

#[test]
fn an_attributed_dispatch_names_the_requester_and_binds_the_attempt_to_its_request_id() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: true,
    });
    api.config.export_user_id = Some(REQUESTER.to_owned());
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    let sent = uploader.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].requester.as_deref(), Some(REQUESTER));
    assert_eq!(api.store.task_for_correlation_id(&uuid).unwrap(), Some(id));
}

#[test]
fn an_attributed_dispatch_whose_requester_the_trailers_cannot_name_refuses_before_any_upload() {
    let (_repository, _directory, mut api) = granted_repository();
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: true,
    });
    // Neither a GitHub login nor an `hmac-sha256:` pseudonym: `valid_requester` refuses it.
    api.config.export_user_id = Some("not a valid login!".to_owned());
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let err = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap_err();
    assert_eq!(err, RpcError::Internal);
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.task_for_correlation_id(&uuid).unwrap(), None);
}

#[test]
fn an_attributed_dispatch_whose_local_identity_cannot_be_resolved_refuses_before_any_upload() {
    let (_repository, directory, mut api) = granted_repository();
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: true,
    });
    // No export id configured: `home_requester` falls back to the local account's pseudonym, which needs
    // the home key file. A file that is not a key cannot be read as one, so the launch refuses before any
    // upload instead of sending a requester that was never resolved.
    std::fs::write(directory.path().join("local-identity.key"), b"not a key").unwrap();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = api.store.list().unwrap()[0].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let err = submit_with(
        &api,
        json!({"task_id": id, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap_err();
    assert_eq!(err, RpcError::Internal);
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.task_for_correlation_id(&uuid).unwrap(), None);
}

#[test]
fn a_submit_refuses_a_request_uuid_that_collides_with_an_existing_attempt_before_sending() {
    let (_repository, directory, mut api) = granted_repository();
    api.config.cloud_run = Ok(CloudRunSettings {
        target: "target-one".to_owned(),
        toolchain_profile: Some("profile-one".to_owned()),
        attribution: true,
    });
    api.config.export_user_id = Some(REQUESTER.to_owned());
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let mut second_params = submit_params(Some("cloud"));
    second_params["idempotency_key"] = json!("cloud-2");
    api.submit_task(second_params).unwrap();
    let tasks = api.store.list().unwrap();
    let first = tasks[0].contract.id.clone();
    let second = tasks[1].contract.id.clone();
    let uuid = submit::new_request_id();
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_with(
        &api,
        json!({"task_id": first, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap();
    assert_eq!(uploader.sent.borrow().len(), 1);

    let err = submit_with(
        &api,
        json!({"task_id": second, "request_uuid": &uuid}),
        &uploader,
    )
    .unwrap_err();
    assert!(matches!(err, RpcError::InvalidParamsDetail(_)), "{err:?}");
    assert_eq!(
        uploader.sent.borrow().len(),
        1,
        "collision must be rejected before any remote submission"
    );
    assert_eq!(api.store.get(&second).unwrap().state, TaskState::Queued);
    assert!(api.store.cloud_request_uuid(&second).unwrap().is_none());
    assert!(!directory
        .path()
        .join("cloud-submit-replay")
        .join(&second)
        .exists());
    let fresh = submit::new_request_id();
    submit_with(
        &api,
        json!({"task_id": second, "request_uuid": fresh}),
        &uploader,
    )
    .unwrap();
    assert_eq!(api.store.get(&second).unwrap().state, TaskState::Running);
    assert_eq!(uploader.sent.borrow().len(), 2);
}

#[test]
fn a_question_opened_during_preparation_keeps_the_task_queued_and_discards_the_snapshot() {
    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let params = serde_json::from_value(json!({"task_id": id})).unwrap();
    let answer = api.submit_cloud_run_with_prepare(
        &params,
        || Ok(uploader.clone()),
        |_, _, _| {
            api.store
                .raise_question(
                    "question-during-prepare",
                    &id,
                    "Which path?",
                    &[],
                    None,
                    orchestrator_store::QuestionRaiser::Orchestrator,
                )
                .unwrap();
            Ok(None)
        },
    );
    assert_eq!(answer, Err(RpcError::Conflict));
    assert!(uploader.sent.borrow().is_empty());
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.store.cloud_request_uuid(&id).unwrap().is_none());
    assert!(!directory
        .path()
        .join("cloud-submit-replay")
        .join(&id)
        .exists());
}

#[test]
fn a_question_opened_during_dispatch_discards_the_unreserved_snapshot() {
    struct QuestionDuringPreparation<'a> {
        store: &'a orchestrator_store::SqliteStore,
        task_id: &'a str,
        recorder: Recorder,
    }

    impl Uploader for QuestionDuringPreparation<'_> {
        fn upload(&self, request: &submit::SubmitRequest) -> Result<Value, CloudError> {
            self.recorder.upload(request)
        }

        fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
            self.store
                .raise_question(
                    "question-during-dispatch",
                    self.task_id,
                    "Which path?",
                    &[],
                    None,
                    orchestrator_store::QuestionRaiser::Orchestrator,
                )
                .unwrap();
            self.recorder.github_status()
        }
    }

    let (_repository, directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || {
        Ok(QuestionDuringPreparation {
            store: &api.store,
            task_id: &id,
            recorder: uploader.clone(),
        })
    });
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert!(api.store.cloud_request_uuid(&id).unwrap().is_none());
    assert!(uploader.sent.borrow().is_empty());
    assert!(!directory
        .path()
        .join("cloud-submit-replay")
        .join(&id)
        .exists());

    api.store
        .answer_question("question-during-dispatch", "Original")
        .unwrap();
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Running);
    assert_eq!(uploader.sent.borrow().len(), 1);
}

/// Cloud overflow (DPES-1296): a held local task is placed on the cloud after its dwell, and the placement is
/// submitted, refused, cancelled and switched off through the daemon's own seams. The executor's thread stops before
/// it runs a pass, so each test runs the overflow pass itself, at a time and with a load gate it chooses.
mod overflow_placement {
    use std::cell::Cell;
    use std::sync::Mutex;
    use std::time::Instant;

    use super::*;
    use crate::api::cloud::RunCancel;
    use crate::api::load::tests::cpu;
    use crate::api::load::LoadHandle;
    use crate::executor::{test_treehouse_program, Executor, PassClock};
    use orchestrator_core::assignment_profile::{AssignmentProfile, TaskAssignment};
    use orchestrator_core::contract::{
        AutonomyPolicy, CloudOverflowConsent, DeliveryPolicy, ExecutionTarget, TaskContract,
        TaskKind, VerificationPolicy,
    };
    use orchestrator_core::overflow::{MachineHold, OverflowCause};
    use orchestrator_core::scheduler::{RejectionReason, StartGate, TaskRejection};
    use orchestrator_core::task::TaskEvent;
    use orchestrator_store::{CloudPlacement, OrchestratorSettings, SettingsPatch, SqliteStore};

    /// The consent every test task carries: the harness, model and thinking level a placement runs.
    fn consent() -> CloudOverflowConsent {
        CloudOverflowConsent {
            agent: "deepagents".to_owned(),
            model: "gemini-3.8-flash".to_owned(),
            thinking: "low".to_owned(),
        }
    }

    /// An executor over `store` whose thread is stopped before any pass. Its tests drive the overflow pass through
    /// [`Executor::inner`]. A dispatching pass would start a real worker, so none runs here.
    fn stopped_executor(store: &Arc<SqliteStore>, config: &ExecutorConfig) -> Executor {
        let executor = Executor::start(Arc::clone(store), config.clone()).unwrap();
        executor.shutdown();
        executor
    }

    /// A granted, consenting project on a repository with one commit, and a daemon whose overflow pass the test
    /// runs. The clock and the load gate are the test's: the executor reads the ones it was built with.
    struct Overflow {
        repository: tempfile::TempDir,
        _directory: tempfile::TempDir,
        api: DaemonApi,
        config: ExecutorConfig,
        executor: Executor,
        load: Arc<LoadHandle>,
        clock: Arc<Mutex<Instant>>,
        base: String,
        /// Where the dwell starts. Every pass in a test is measured from here.
        start: Instant,
    }

    impl Overflow {
        fn new() -> Self {
            let (repository, base) = one_commit_repository();
            let (directory, mut api) = daemon();
            api.config.cloud_run = Ok(CloudRunSettings {
                target: "target-one".to_owned(),
                toolchain_profile: Some("profile-one".to_owned()),
                attribution: false,
            });
            api.config.cloud = configured_cloud();
            project_at(&api, &repository.path().display().to_string(), true);
            api.store.set_cloud_overflow(PROJECT, true).unwrap();
            let start = Instant::now() + Duration::from_secs(60);
            let clock = Arc::new(Mutex::new(start));
            let load = Arc::new(LoadHandle::default());
            let mut config = api.config.clone();
            config.treehouse_program = test_treehouse_program();
            config.load = Arc::clone(&load);
            config.clock = {
                let clock = Arc::clone(&clock);
                PassClock::from_fn(move || *clock.lock().unwrap())
            };
            let executor = stopped_executor(&api.store, &config);
            Self {
                repository,
                _directory: directory,
                api,
                config,
                executor,
                load,
                clock,
                base,
                start,
            }
        }

        /// Makes the base commit reachable from origin, as a fetch of the pushed branch would.
        fn push_base(&self) {
            git(
                self.repository.path(),
                &["update-ref", "refs/remotes/origin/main", self.base.as_str()],
            );
        }

        /// Creates a queued local task of the project that consents to overflow, and returns its id.
        fn queued_task(&self, id: &str) -> String {
            self.queue_task(id, TaskKind::Implement, false)
        }

        fn queue_task(&self, id: &str, kind: TaskKind, proposed: bool) -> String {
            self.queue_task_with_delivery(id, kind, proposed, DeliveryPolicy::PullRequest)
        }

        fn queue_task_with_delivery(
            &self,
            id: &str,
            kind: TaskKind,
            proposed: bool,
            delivery: DeliveryPolicy,
        ) -> String {
            let contract = TaskContract {
                cloud_overflow: (!proposed).then(consent),
                id: id.into(),
                project_id: PROJECT.into(),
                parent_id: None,
                objective: "Add a unit test.".into(),
                kind,
                agent: "codex".into(),
                dependencies: Vec::new(),
                verification: VerificationPolicy::None,
                delivery,
                autonomy: AutonomyPolicy::WorkspaceWrites,
                max_retries: 0,
                max_repairs: 0,
                model_selection: None,
                permission: Default::default(),
                work_item: None,
                execution_target: Some(ExecutionTarget::Local),
                title: None,
            };
            let assignment =
                TaskAssignment::provisional(AssignmentProfile::Standard, &contract, &self.base)
                    .expect("a provisional assignment");
            if proposed {
                self.api
                    .store
                    .create_from_orchestrator(&contract, &assignment)
                    .unwrap();
            } else {
                self.api.store.create(&contract, &assignment).unwrap();
            }
            self.api.store.transition(id, TaskEvent::Admit).unwrap();
            id.to_owned()
        }

        /// Feeds the load gate a hot CPU reading every ten seconds, from fifty seconds before the start up to `until`.
        /// The gate then reads closed at every pass up to `until`, as a sampler's readings keep it.
        fn close_gate_until(&self, until: Instant) {
            let mut at = self.start - Duration::from_secs(50);
            while at <= until {
                self.load.record(cpu(95.0), at);
                at += Duration::from_secs(10);
            }
        }

        /// One overflow pass at `at`, run as the scheduler runs it. The fake clock reads `at`, and a closed load gate
        /// rejects every queued task with its hold. `admission` and `others` are the admission holds and the other
        /// rejections the scheduler reports.
        fn pass(&self, at: Instant, admission: &[(String, MachineHold)], others: &[TaskRejection]) {
            self.pass_as(
                at,
                admission,
                others,
                crate::api::cloud_source::GithubSource::Connected,
            );
        }

        /// [`Self::pass`] with the owner's GitHub source as `github` reports it.
        fn pass_as(
            &self,
            at: Instant,
            admission: &[(String, MachineHold)],
            others: &[TaskRejection],
            github: crate::api::cloud_source::GithubSource,
        ) {
            *self.clock.lock().unwrap() = at;
            let now = self.config.clock.now();
            let gate = self.load.start_gate(now);
            let tasks: Vec<_> = self
                .api
                .store
                .list()
                .unwrap()
                .into_iter()
                .filter(|task| {
                    matches!(self.api.store.cloud_placement(&task.contract.id), Ok(None))
                })
                .collect();
            let mut rejections = others.to_vec();
            if let StartGate::Closed(hold) = gate {
                rejections.extend(tasks.iter().map(|task| TaskRejection {
                    task_id: task.contract.id.clone(),
                    reason: RejectionReason::LoadGateClosed(hold),
                }));
            }
            self.executor.inner().overflow_pass(
                now,
                &tasks,
                admission,
                &rejections,
                &BTreeSet::new(),
                matches!(gate, StartGate::Open),
                &|| Ok(github),
            );
        }

        /// The journaled events of `id` as (kind, payload) pairs, oldest first.
        fn journal(&self, id: &str) -> Vec<(String, Value)> {
            self.api
                .store
                .task_events_after(id, 0, 100)
                .unwrap()
                .into_iter()
                .map(|event| (event.kind, event.payload))
                .collect()
        }

        /// How many journaled events of kind `kind` the task `id` has.
        fn count(&self, id: &str, kind: &str) -> usize {
            self.journal(id)
                .iter()
                .filter(|(journaled, _)| journaled.as_str() == kind)
                .count()
        }

        /// The payload of the first journaled event of kind `kind` for the task `id`.
        fn payload(&self, id: &str, kind: &str) -> Value {
            self.journal(id)
                .into_iter()
                .find(|(journaled, _)| journaled.as_str() == kind)
                .map(|(_, payload)| payload)
                .unwrap_or_else(|| panic!("no {kind} is journaled for {id}"))
        }

        /// The cloud placement of `id`, if it has one.
        fn placement(&self, id: &str) -> Option<CloudPlacement> {
            self.api.store.cloud_placement(id).unwrap()
        }

        /// Submits `id` to the fake cloud, which answers every send with `answer`, and returns the sends it received.
        fn submit(&self, id: &str, answer: fn() -> Result<Value, CloudError>) -> Recorder {
            let uploader = Recorder::answering(answer).connected();
            submit_cloud_run_with(&self.api.store, &self.config, id, || Ok(uploader.clone()));
            uploader
        }

        /// Places `id` on the cloud: one pass at the start of the dwell and one at its end.
        fn place(&self, id: &str) {
            self.pass(self.start, &[], &[]);
            self.pass(self.start + Duration::from_secs(120), &[], &[]);
            assert!(
                self.placement(id).is_some(),
                "a held task overflows once its dwell has run"
            );
        }
    }

    /// The fake cloud's cancel: it records each run it is asked to cancel.
    #[derive(Clone, Default)]
    struct Canceller(Rc<RefCell<Vec<String>>>);

    impl Canceller {
        fn calls(&self) -> Vec<String> {
            self.0.borrow().clone()
        }
    }

    impl RunCancel for Canceller {
        fn cancel(&self, run_id: &str) -> Result<Value, CloudError> {
            self.0.borrow_mut().push(run_id.to_owned());
            Ok(json!({}))
        }
    }

    #[test]
    fn place_cloud_first_skips_placement_while_sign_in_hold_is_active() {
        let rig = Overflow::new();
        rig.push_base();
        let _ready = rig.queue_task("blocked-cloud-first", TaskKind::Implement, true);
        rig.api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_first: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        rig.api
            .config
            .cloud_dispatch_hold
            .record("cloud_sign_in_required");
        let empty = BTreeSet::new();
        let placed = rig
            .executor
            .inner()
            .place_cloud_first(&empty, &empty, &empty);
        assert!(placed.is_empty());
    }

    #[test]
    fn cloud_first_tries_eligible_proposals_without_a_local_load_hold_or_overflow_consent() {
        let rig = Overflow::new();
        rig.push_base();
        let ready = rig.queue_task("first", TaskKind::Implement, true);
        let manual = rig.queued_task("manual");
        let scout = rig.queue_task("scout", TaskKind::Investigate, true);
        let forced = rig.queue_task("forced", TaskKind::Implement, true);
        let ambiguous = rig.queue_task("ambiguous", TaskKind::Implement, true);
        let run_pass = || {
            rig.executor.inner().place_cloud_first(
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::from([forced.clone()]),
            )
        };
        assert!(run_pass().is_empty());
        rig.api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_first: Some(true),
                cloud_overflow_enabled: Some(false),
                ..SettingsPatch::default()
            })
            .unwrap();
        rig.api.store.set_cloud_overflow(PROJECT, false).unwrap();
        assert_eq!(
            run_pass(),
            BTreeSet::from([ready.clone(), ambiguous.clone()])
        );
        assert_eq!(
            rig.api
                .store
                .list_local_tasks()
                .unwrap()
                .into_iter()
                .map(|task| task.contract.id)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([manual.clone(), scout, forced.clone()])
        );
        rig.pass(rig.start, &[], &[]);
        assert!(rig.placement(&ready).is_some());
        let uploader = rig.submit(&ready, || Err(http("invalid_request")));
        assert_eq!(uploader.sent.borrow().len(), 1);
        assert!(rig.placement(&ready).is_none());
        rig.api
            .store
            .ensure_cloud_request(&ambiguous, &submit::new_request_id())
            .unwrap();
        rig.api
            .store
            .set_cloud_outcome_unknown(&ambiguous, true)
            .unwrap();
        rig.submit(&ambiguous, || Err(http("invalid_request")));
        assert!(rig.placement(&ambiguous).is_some());
        assert!(rig.api.store.cloud_outcome_unknown(&ambiguous).unwrap());
        assert!(run_pass().is_empty());
    }

    #[test]
    fn cloud_first_keeps_queued_messages_with_the_local_task() {
        let rig = Overflow::new();
        rig.push_base();
        rig.api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_first: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        let before = rig.queue_task("message-before-placement", TaskKind::Implement, true);
        let after = rig.queue_task("message-after-placement", TaskKind::Implement, true);
        let reserved = rig.queue_task("message-after-reservation", TaskKind::Implement, true);
        let queue_message = |id: &str| {
            rig.api.store.queue_task_message(
                id,
                id,
                "Use the new acceptance criteria.",
                MessageAuthor::User,
            )
        };
        queue_message(&before).unwrap();
        let empty = BTreeSet::new();
        assert_eq!(
            rig.executor
                .inner()
                .place_cloud_first(&empty, &empty, &empty),
            BTreeSet::from([after.clone(), reserved.clone()])
        );
        queue_message(&after).unwrap();
        let uploader = rig.submit(&after, || Ok(json!({"run_id": "unexpected"})));
        assert_eq!(uploader.sent.borrow().len(), 0);
        for id in [before, after] {
            assert!(rig.placement(&id).is_none());
            assert!(rig.api.store.has_undelivered_task_messages(&id).unwrap());
        }
        rig.api
            .store
            .ensure_cloud_request(&reserved, &submit::new_request_id())
            .unwrap();
        assert_eq!(
            WaitError::of(&queue_message(&reserved).unwrap_err()),
            Some(WaitError::CloudSubmitting)
        );
    }

    #[test]
    fn a_held_task_overflows_at_exactly_its_dwell_and_not_before() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("dwell");
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.pass(overflow.start, &[], &[]);
        overflow.pass(overflow.start + Duration::from_millis(119_999), &[], &[]);
        assert!(
            overflow.placement(&id).is_none(),
            "a hold just short of the dwell does not overflow"
        );
        overflow.pass(overflow.start + Duration::from_secs(120), &[], &[]);
        let placed = overflow
            .placement(&id)
            .expect("a hold of exactly the dwell overflows");
        assert_eq!(placed.base_commit, overflow.base);
        let reason: Value = serde_json::from_str(&placed.reason_json).unwrap();
        assert_eq!(reason["source"], "load");
        assert_eq!(reason["reason_code"], "cpu_over_threshold");
        assert_eq!(reason["held_ms"], 120_000);
        assert_eq!(overflow.count(&id, "placement.overflowed"), 1);
    }

    #[test]
    fn an_overflow_places_on_the_pinned_base_after_the_branch_moves() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("branch-moves");
        // Commit B lands on top of the pinned base A and origin/main advances to B.
        commit_empty(overflow.repository.path(), "commit B");
        let next = Repository::new(overflow.repository.path())
            .unwrap()
            .resolve_base_ref("HEAD")
            .unwrap();
        git(
            overflow.repository.path(),
            &["update-ref", "refs/remotes/origin/main", &next],
        );
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.pass(overflow.start, &[], &[]);
        overflow.pass(overflow.start + Duration::from_secs(120), &[], &[]);
        let placed = overflow
            .placement(&id)
            .expect("the overflowed task is placed");
        assert_eq!(
            placed.base_commit,
            overflow.base,
            "placement uses the pinned base A, not the advanced origin tip B"
        );
        let reason: Value = serde_json::from_str(&placed.reason_json).unwrap();
        assert_eq!(reason["source"], "load");
        assert_eq!(reason["reason_code"], "cpu_over_threshold");
    }

    #[test]
    fn an_overflow_with_no_pinned_base_is_refused_permanently() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = "no-pinned-base";
        let contract = TaskContract {
            cloud_overflow: Some(consent()),
            id: id.into(),
            project_id: PROJECT.into(),
            parent_id: None,
            objective: "Add a unit test.".into(),
            kind: TaskKind::Implement,
            agent: "codex".into(),
            dependencies: Vec::new(),
            verification: VerificationPolicy::None,
            delivery: DeliveryPolicy::PullRequest,
            autonomy: AutonomyPolicy::WorkspaceWrites,
            max_retries: 0,
            max_repairs: 0,
            model_selection: None,
            permission: Default::default(),
            work_item: None,
            execution_target: Some(ExecutionTarget::Local),
            title: None,
        };
        let assignment = TaskAssignment::provisional_in_place(
            AssignmentProfile::Standard,
            &contract,
        )
        .expect("an in-place assignment pins no base");
        overflow.api.store.create(&contract, &assignment).unwrap();
        overflow
            .api
            .store
            .transition(id, TaskEvent::Admit)
            .unwrap();
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.pass(overflow.start, &[], &[]);
        overflow.pass(overflow.start + Duration::from_secs(120), &[], &[]);
        assert!(
            overflow.placement(id).is_none(),
            "a task with no pinned base is not placed"
        );
        assert_eq!(
            overflow.payload(id, "placement.reverted")["refusal"],
            "no_pinned_base"
        );
        assert!(overflow
            .api
            .store
            .overflow_ineligible_tasks()
            .unwrap()
            .contains(id));
        overflow.pass(overflow.start + Duration::from_secs(240), &[], &[]);
        assert_eq!(
            overflow.count(id, "placement.reverted"),
            1,
            "an ineligible task is not checked again"
        );
    }

    #[test]
    fn a_placement_waits_for_the_owner_to_connect_and_is_not_uploaded() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("waits");
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        let disconnected = crate::api::cloud_source::GithubSource::Disconnected;
        overflow.pass_as(overflow.start, &[], &[], disconnected);
        overflow.pass_as(
            overflow.start + Duration::from_secs(120),
            &[],
            &[],
            disconnected,
        );
        assert!(
            overflow.placement(&id).is_none(),
            "a task whose owner is not connected is not placed"
        );
        let waits = overflow.api.store.placement_waits().unwrap();
        assert_eq!(
            waits.get(&id).map(String::as_str),
            Some("github_not_connected")
        );
    }

    #[test]
    fn a_placement_the_cloud_refuses_reverts_to_local_and_is_never_offered_again() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("refused");
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.place(&id);
        let uploader = overflow.submit(&id, || Err(http("invalid_request")));
        assert_eq!(
            uploader.sent.borrow().len(),
            1,
            "the placed task is sent once"
        );
        let task = overflow.api.store.get(&id).unwrap();
        assert_eq!(task.state, TaskState::Queued);
        assert!(
            overflow.placement(&id).is_none(),
            "the refused placement is reverted"
        );
        assert!(overflow
            .api
            .store
            .overflow_ineligible_tasks()
            .unwrap()
            .contains(&id));
        assert_eq!(overflow.api.store.cloud_request_uuid(&id).unwrap(), None);
        assert_eq!(
            overflow.payload(&id, "placement.reverted")["refusal"],
            "submit_rejected"
        );

        overflow.pass(overflow.start + Duration::from_secs(240), &[], &[]);
        assert_eq!(
            overflow.count(&id, "placement.overflowed"),
            1,
            "a refused task is never placed again"
        );
        assert_eq!(uploader.sent.borrow().len(), 1, "and is never sent again");
    }

    #[test]
    fn an_orphan_snapshot_from_the_current_placement_is_reused() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("current-placement");
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.place(&id);
        let archive = overflow._directory.path().join("orphan-source");
        std::fs::write(&archive, b"source").unwrap();
        let mut request = submit_request();
        request.task_id = id.clone();
        request.workflow_correlation = id.clone();
        request.request_uuid = Some(submit::new_request_id());
        request.model = "gemini-3.8-flash".into();
        let source = match &mut request.source {
            submit::SubmitSource::Bundle(source) => source,
            _ => unreachable!(),
        };
        source.archive_path = archive;
        source.archive_size = 6;
        source.archive_sha256 = format!("{:x}", <sha2::Sha256 as sha2::Digest>::digest(b"source"));
        let generation = overflow.api.store.cloud_placement_generation(&id).unwrap();
        assert!(generation.is_some());
        super::super::cloud::save_replay(
            &overflow.config.data_dir,
            overflow.repository.path(),
            &request,
            generation,
        )
        .unwrap();
        let sent = overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));
        assert_eq!(sent.sent.borrow()[0].request_uuid, request.request_uuid);
        assert_eq!(sent.artifacts.borrow()[0].0, b"source");
    }

    #[test]
    fn a_reverted_placement_never_reuses_its_orphan_snapshot() {
        for (code, move_base) in [
            ("github_not_connected", true),
            ("github_authorization_expired", false),
        ] {
            let overflow = Overflow::new();
            overflow.push_base();
            let id = overflow.queued_task("replacement");
            overflow.close_gate_until(overflow.start + Duration::from_secs(240));
            overflow.place(&id);
            let original_placement = overflow.placement(&id).unwrap();
            let first = if code == "github_not_connected" {
                overflow.submit(&id, || Err(http("github_not_connected")))
            } else {
                overflow.submit(&id, || Err(http("github_authorization_expired")))
            };
            let old_uuid = first.sent.borrow()[0].request_uuid.clone().unwrap();
            assert!(overflow.placement(&id).is_none());
            assert!(overflow
                .api
                .store
                .cloud_request_uuid(&id)
                .unwrap()
                .is_none());
            assert!(overflow
                .config
                .data_dir
                .join("cloud-submit-replay")
                .join(&id)
                .exists());
            if move_base {
                commit_empty(overflow.repository.path(), "new pushed base");
            }
            let next_base = Repository::new(overflow.repository.path())
                .unwrap()
                .resolve_base_ref("HEAD")
                .unwrap();
            git(
                overflow.repository.path(),
                &["update-ref", "refs/remotes/origin/main", &next_base],
            );
            let next = CloudPlacement {
                base_commit: next_base.clone(),
                reason_json: original_placement.reason_json,
            };
            assert!(overflow.api.store.place_on_cloud(&id, &next).unwrap());
            let replayed = overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));
            let sent = replayed.sent.borrow();
            let export = match &sent[0].source {
                submit::SubmitSource::Reference { export, .. } => export,
                _ => panic!("a placed task must use a reference"),
            };
            assert_eq!(export.base_sha, next_base);
            assert_ne!(sent[0].request_uuid.as_deref(), Some(old_uuid.as_str()));
        }
    }

    #[test]
    fn a_restart_keeps_one_placement_and_replays_the_stored_request_id() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("restart");
        let assert_task_view = |state: &str, cloud_run: &Value| {
            let task = overflow
                .api
                .dispatch("tasks.get", json!({"task_id": id}))
                .unwrap();
            let tasks = overflow.api.dispatch("tasks.list", Value::Null).unwrap();
            let listed = tasks
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["contract"]["id"].as_str() == Some(id.as_str()))
                .unwrap();
            for row in [&task, listed] {
                assert_eq!(row["state"], state);
                assert_eq!(row.get("cloud_run"), Some(cloud_run));
            }
        };
        assert_task_view("Queued", &Value::Null);

        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.place(&id);
        let queued = json!({
            "run_id": null,
            "started_at": null,
            "outcome_unknown": false,
            "orchestrator": "Global orchestrator",
        });
        assert_task_view("Queued", &queued);

        let lost = overflow.submit(&id, || Err(CloudError::NoAnswer));
        let minted = lost.sent.borrow()[0].request_uuid.clone().unwrap();
        assert_task_view(
            "Failed",
            &json!({
                "run_id": null,
                "started_at": null,
                "outcome_unknown": true,
                "orchestrator": "Global orchestrator",
            }),
        );
        overflow.api.store.retry_cloud_task(&id, "guard").unwrap();
        let again = CloudPlacement {
            base_commit: overflow.base.clone(),
            reason_json: "{}".to_owned(),
        };
        assert!(!overflow.api.store.place_on_cloud(&id, &again).unwrap());

        let uploader = overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));
        let sent = uploader.sent.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].request_uuid.as_deref(), Some(minted.as_str()));
        assert_eq!(uploader.artifacts.borrow()[0], lost.artifacts.borrow()[0]);
        assert_eq!(
            overflow.api.store.cloud_run_id(&id).unwrap().as_deref(),
            Some(RUN_ID)
        );
        let started = overflow
            .api
            .store
            .task_events_after(&id, 0, 100)
            .unwrap()
            .into_iter()
            .find(|event| event.payload["audit"] == "ExecutionStarted")
            .unwrap();
        let run = json!({
            "run_id": RUN_ID,
            "started_at": started.created_at,
            "outcome_unknown": false,
            "orchestrator": "Global orchestrator",
        });
        assert_task_view("Running", &run);
        overflow
            .api
            .store
            .record_cloud_candidate(&id, RUN_ID, &overflow.base)
            .unwrap();
        assert_task_view("Verifying", &run);
        overflow.api.store.cancel_verifying_task(&id).unwrap();
        assert_eq!(
            overflow
                .api
                .store
                .release_finished_cloud_requests(10)
                .unwrap(),
            1
        );
        assert_task_view("Cancelled", &run);
    }

    #[test]
    fn a_user_cancel_of_a_running_placed_task_reaches_the_cloud_cancel() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("cancel");
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.place(&id);
        overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Running
        );

        let canceller = Canceller::default();
        let requested = overflow
            .api
            .cancel_placed_task_with(&id, || Ok(canceller.clone()))
            .unwrap();
        assert!(requested, "a running placed task has a run to cancel");
        assert_eq!(canceller.calls(), [RUN_ID]);
        assert!(overflow.api.store.cloud_cancel_requested(&id).unwrap());
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Running,
            "the task settles when the cloud answers the cancel"
        );
    }

    struct Answering(fn() -> Result<Value, CloudError>);

    impl RunCancel for Answering {
        fn cancel(&self, _: &str) -> Result<Value, CloudError> {
            (self.0)()
        }
    }

    fn force_stop_placed(
        overflow: &Overflow,
        id: &str,
        key: &str,
        answer: fn() -> Result<Value, CloudError>,
    ) -> Value {
        overflow
            .api
            .force_stop_task_with(
                json!({"task_id": id, "idempotency_key": key}),
                Duration::ZERO,
                || Ok(Answering(answer)),
            )
            .unwrap()
    }

    #[test]
    fn review_only_overflow_returns_local_when_its_reference_could_publish() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queue_task_with_delivery(
            "review-only-overflow",
            TaskKind::Implement,
            false,
            DeliveryPolicy::LocalReview,
        );
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.place(&id);

        let uploader = overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));

        assert!(uploader.sent.borrow().is_empty());
        assert!(overflow.placement(&id).is_none());
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Queued
        );
    }

    #[test]
    fn review_only_cloud_first_returns_local_when_its_reference_could_publish() {
        let rig = Overflow::new();
        rig.push_base();
        let id = rig.queue_task_with_delivery(
            "review-only-cloud-first",
            TaskKind::Implement,
            true,
            DeliveryPolicy::LocalReview,
        );
        rig.api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_first: Some(true),
                ..SettingsPatch::default()
            })
            .unwrap();
        let empty = BTreeSet::new();
        let placed = rig
            .executor
            .inner()
            .place_cloud_first(&empty, &empty, &empty);
        assert!(placed.contains(&id));

        let uploader = rig.submit(&id, || Ok(json!({"run_id": RUN_ID})));

        assert!(uploader.sent.borrow().is_empty());
        assert!(rig.placement(&id).is_none());
        assert_eq!(rig.api.store.get(&id).unwrap().state, TaskState::Queued);
    }

    fn running_placed(name: &str) -> (Overflow, String) {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task(name);
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.place(&id);
        overflow.submit(&id, || Ok(json!({"run_id": RUN_ID})));
        (overflow, id)
    }

    #[test]
    fn force_stop_of_a_placed_task_settles_only_when_the_service_reports_cancelled() {
        let (overflow, id) = running_placed("force-stop-cancelled");

        let answer = force_stop_placed(&overflow, &id, "k1", || Ok(json!({"state": "cancelled"})));

        assert_eq!(answer["outcome"], json!({"proof": "cloud_cancelled"}));
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Cancelled
        );
    }

    #[test]
    fn force_stop_of_a_placed_task_the_service_is_still_stopping_stays_running() {
        let (overflow, id) = running_placed("force-stop-pending");

        let answer = force_stop_placed(&overflow, &id, "k1", || {
            Ok(json!({"state": "cancel_requested"}))
        });

        assert_eq!(
            answer["outcome"],
            json!({"proof": "unconfirmed", "reason": "cloud_stop_pending", "detail": "cancel_requested"})
        );
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Running
        );
        assert!(overflow.api.store.cloud_cancel_requested(&id).unwrap());
    }

    #[test]
    fn force_stop_waits_for_the_reconciler_to_confirm_the_same_run() {
        let (overflow, id) = running_placed("force-stop-delayed-confirmation");
        let store = &overflow.api.store;
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(3);
                while !store.cloud_cancel_requested(&id).unwrap() {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(5));
                }
                store
                    .cancel_placed_run(&id, RUN_ID, "cancelled by the user")
                    .unwrap();
            });
            let answer = overflow
                .api
                .force_stop_task_with(
                    json!({"task_id": id, "idempotency_key": "k1"}),
                    Duration::from_secs(3),
                    || Ok(Answering(|| Ok(json!({"state": "cancel_requested"})))),
                )
                .unwrap();
            assert_eq!(answer["outcome"], json!({"proof": "cloud_cancelled"}));
        });
        force_stop_test_sql(overflow._directory.path(), "DELETE FROM cloud_requests");
        assert!(store.placed_run_is_cancelled(&id, RUN_ID).unwrap());
    }

    #[test]
    fn cancellation_of_an_old_cloud_run_cannot_settle_its_replacement() {
        let (overflow, id) = running_placed("force-stop-replaced-run");
        let store = &overflow.api.store;
        store.request_placed_run_cancel(&id).unwrap();
        force_stop_test_sql(
            overflow._directory.path(),
            "UPDATE cloud_requests SET run_id = 'run_replacement'",
        );

        assert!(store
            .cancel_placed_run(&id, RUN_ID, "cancelled by the user")
            .is_err());
        assert!(!store.placed_run_is_cancelled(&id, RUN_ID).unwrap());
        assert_eq!(store.get(&id).unwrap().state, TaskState::Running);
    }

    #[test]
    fn force_stop_of_a_placed_task_the_service_cannot_be_reached_for_stays_running() {
        let (overflow, id) = running_placed("force-stop-unreachable");

        let answer = force_stop_placed(&overflow, &id, "k1", || Err(CloudError::NoAnswer));

        assert_eq!(answer["outcome"]["reason"], "cloud_unreachable");
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Running
        );
    }

    #[test]
    fn force_stop_of_a_running_placement_without_a_run_records_no_request() {
        let (overflow, id) = running_placed("force-stop-no-run");
        force_stop_test_sql(
            overflow._directory.path(),
            "UPDATE cloud_requests SET run_id = NULL",
        );

        let result = overflow.api.force_stop_task_with(
            json!({"task_id": id, "idempotency_key": "k1"}),
            Duration::ZERO,
            || -> Result<Answering, RpcError> { panic!("no run to contact") },
        );

        assert!(
            matches!(result, Err(RpcError::InvalidParamsDetail(detail)) if detail.contains("has not started"))
        );
        assert_eq!(overflow.count(&id, "task.force_stop_requested"), 0);
        assert!(!overflow.api.store.cloud_cancel_requested(&id).unwrap());
    }

    #[test]
    fn force_stop_does_not_persist_unrecognized_cloud_states_or_error_codes() {
        let (overflow, id) = running_placed("force-stop-untrusted-reply");

        let state = force_stop_placed(&overflow, &id, "k1", || {
            Ok(json!({"state": "unrecognized service text"}))
        });
        let error = force_stop_placed(&overflow, &id, "k2", || {
            Err(CloudError::Http {
                status: 400,
                code: "unrecognized service text".into(),
                message: "unrecognized service text".into(),
                retryable: false,
            })
        });

        assert_eq!(
            state["outcome"],
            json!({"proof": "unconfirmed", "reason": "cloud_stop_pending"})
        );
        assert_eq!(
            error["outcome"],
            json!({"proof": "unconfirmed", "reason": "cloud_unreachable"})
        );
        assert!(!json!(overflow.journal(&id))
            .to_string()
            .contains("unrecognized service text"));
    }

    #[test]
    fn force_stop_keeps_service_proof_when_local_settlement_fails() {
        let (overflow, id) = running_placed("force-stop-settlement-failed");
        force_stop_test_sql(
            overflow._directory.path(),
            "CREATE TRIGGER refuse_force_stop_settlement BEFORE UPDATE OF state ON tasks
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        );

        let answer = force_stop_placed(&overflow, &id, "k1", || Ok(json!({"state": "cancelled"})));

        assert_eq!(answer["outcome"], json!({"proof": "cloud_cancelled"}));
        assert_eq!(answer["audit_recorded"], true);
        assert_eq!(answer["task"]["state"], "Running");
        assert!(overflow.api.store.cloud_cancel_requested(&id).unwrap());
        assert_eq!(overflow.count(&id, "task.force_stop_proved"), 1);
    }

    #[test]
    fn force_stop_retries_a_missing_audit_outcome_without_reissuing_cancel() {
        let (overflow, id) = running_placed("force-stop-audit-retry");
        let directory = overflow._directory.path();
        force_stop_test_sql(
            directory,
            "CREATE TRIGGER refuse_force_stop_outcome BEFORE INSERT ON durable_events
             WHEN NEW.kind = 'task.force_stop_proved' BEGIN SELECT RAISE(ABORT, 'refused'); END",
        );

        let answer = force_stop_placed(&overflow, &id, "k1", || Ok(json!({"state": "cancelled"})));
        assert_eq!(answer["outcome"], json!({"proof": "cloud_cancelled"}));
        assert_eq!(answer["audit_recorded"], false);
        assert_eq!(overflow.count(&id, "task.force_stop_proved"), 0);

        force_stop_test_sql(directory, "DROP TRIGGER refuse_force_stop_outcome");
        let already_cancelled = || panic!("cancel was already confirmed");
        let retry = force_stop_placed(&overflow, &id, "k1", already_cancelled);
        assert_eq!(retry["outcome"], answer["outcome"]);
        assert_eq!(retry["audit_recorded"], true);
        assert_eq!(
            force_stop_placed(&overflow, &id, "k1", already_cancelled),
            retry
        );
        assert_eq!(overflow.count(&id, "task.force_stop_proved"), 1);
    }

    fn force_stop_test_sql(directory: &std::path::Path, statement: &'static str) {
        use sqlx::Connection;

        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let options = sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(directory.join("store.sqlite"));
                let mut connection = sqlx::SqliteConnection::connect_with(&options)
                    .await
                    .unwrap();
                sqlx::query(statement)
                    .execute(&mut connection)
                    .await
                    .unwrap();
            });
    }

    #[test]
    fn the_kill_switch_stops_new_placements() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("switched-off");
        overflow
            .api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_overflow_enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.pass(overflow.start, &[], &[]);
        overflow.pass(overflow.start + Duration::from_secs(120), &[], &[]);
        assert!(
            overflow.placement(&id).is_none(),
            "a switched-off daemon places nothing"
        );
        assert_eq!(overflow.count(&id, "placement.overflowed"), 0);
    }

    #[test]
    fn the_kill_switch_does_not_hold_a_placement_with_a_cloud_request() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("in-flight");
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.place(&id);
        // The first send is in flight: its request id is stored, and no run has started under it yet.
        let minted = submit::new_request_id();
        overflow
            .api
            .store
            .ensure_cloud_request(&id, &minted)
            .unwrap();
        overflow
            .api
            .store
            .update_orchestrator_settings(&SettingsPatch {
                cloud_overflow_enabled: Some(false),
                ..Default::default()
            })
            .unwrap();
        let spawned = Cell::new(0);
        let spawn =
            |_work: Box<dyn FnOnce() + Send>| -> std::io::Result<std::thread::JoinHandle<()>> {
                spawned.set(spawned.get() + 1);
                Err(std::io::Error::other("a dispatch test starts no worker"))
            };
        dispatch_cloud_queue(
            &overflow.api.store,
            &overflow.config,
            &|_settings: &OrchestratorSettings| false,
            &spawn,
        );
        assert_eq!(
            spawned.get(),
            1,
            "a placement that already has a cloud request keeps its dispatch"
        );
        assert_eq!(
            overflow.api.store.get(&id).unwrap().state,
            TaskState::Queued
        );
        assert!(overflow.placement(&id).is_some());
    }

    #[test]
    fn a_placement_waiting_for_a_cloud_run_does_not_start_after_the_kill_switch_goes_off() {
        let overflow = Overflow::new();
        overflow.push_base();
        let id = overflow.queued_task("waiting");
        overflow.close_gate_until(overflow.start + Duration::from_secs(120));
        overflow.place(&id);
        // Placed, with no cloud request yet, so the dispatch has not reached it.
        let spawned = Cell::new(0);
        let spawn =
            |_work: Box<dyn FnOnce() + Send>| -> std::io::Result<std::thread::JoinHandle<()>> {
                spawned.set(spawned.get() + 1);
                Err(std::io::Error::other("a dispatch test starts no worker"))
            };
        let dispatch = |enabled: bool| {
            overflow
                .api
                .store
                .update_orchestrator_settings(&SettingsPatch {
                    cloud_overflow_enabled: Some(enabled),
                    ..Default::default()
                })
                .unwrap();
            dispatch_cloud_queue(
                &overflow.api.store,
                &overflow.config,
                &|_settings: &OrchestratorSettings| false,
                &spawn,
            );
        };
        dispatch(false);
        assert_eq!(
            spawned.get(),
            0,
            "a placement with no request does not start while the switch is off"
        );
        dispatch(true);
        assert_eq!(
            spawned.get(),
            1,
            "the placement starts once the switch is back on"
        );
    }

    #[test]
    fn the_scheduler_caps_never_overflow_and_an_uncapped_task_does() {
        let overflow = Overflow::new();
        overflow.push_base();
        let global = overflow.queued_task("global-cap");
        let project = overflow.queued_task("project-cap");
        let open = overflow.queued_task("uncapped");
        let hold = MachineHold {
            cause: OverflowCause::CpuOverThreshold,
            observed: 96.0,
            limit: 90.0,
        };
        let admission = [
            (global.clone(), hold),
            (project.clone(), hold),
            (open.clone(), hold),
        ];
        let others = [
            TaskRejection {
                task_id: global.clone(),
                reason: RejectionReason::GlobalLimitReached,
            },
            TaskRejection {
                task_id: project.clone(),
                reason: RejectionReason::ProjectLimitReached,
            },
        ];
        overflow.pass(overflow.start, &admission, &others);
        overflow.pass(
            overflow.start + Duration::from_secs(120),
            &admission,
            &others,
        );
        assert!(
            overflow.placement(&global).is_none(),
            "a task under the global cap never overflows"
        );
        assert!(
            overflow.placement(&project).is_none(),
            "a task under the project cap never overflows"
        );
        assert!(
            overflow.placement(&open).is_some(),
            "the uncapped task overflows at the same pass"
        );
    }

    #[test]
    fn a_base_that_is_not_on_origin_keeps_the_task_local_for_good() {
        let overflow = Overflow::new();
        let id = overflow.queued_task("unpushed");
        overflow.close_gate_until(overflow.start + Duration::from_secs(240));
        overflow.pass(overflow.start, &[], &[]);
        overflow.pass(overflow.start + Duration::from_secs(120), &[], &[]);
        assert!(overflow.placement(&id).is_none());
        assert!(overflow
            .api
            .store
            .overflow_ineligible_tasks()
            .unwrap()
            .contains(&id));
        assert_eq!(
            overflow.payload(&id, "placement.reverted")["refusal"],
            "base_not_pushed"
        );
        overflow.pass(overflow.start + Duration::from_secs(240), &[], &[]);
        assert_eq!(
            overflow.count(&id, "placement.reverted"),
            1,
            "an ineligible task is not checked again"
        );
        assert!(overflow.placement(&id).is_none());
    }
}

/// An uploader whose `github_status` fails with `CloudError::Credentials`, reproducing an expired
/// `gcloud` sign-in on an explicit cloud task.
struct UnauthenticatedUploader;

impl Uploader for UnauthenticatedUploader {
    fn upload(&self, _request: &submit::SubmitRequest) -> Result<Value, CloudError> {
        panic!("upload must not run when gcloud sign-in is missing")
    }

    fn github_status(&self) -> Result<orchestrator_cloud::github::GrantStatus, CloudError> {
        Err(CloudError::Credentials(
            "gcloud auth print-identity-token failed: reauthentication required".to_owned(),
        ))
    }

    fn pause(&self, _: Duration) {}
}

#[test]
fn a_sign_in_required_refusal_records_hold_backs_off_and_reports_in_queue_snapshot() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);

    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(UnauthenticatedUploader));

    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(
        api.config.cloud_dispatch_hold.code(),
        Some("cloud_sign_in_required")
    );
    assert!(api.config.cloud_dispatch_hold.is_backing_off());

    // During backoff, dispatch_cloud_queue does not spawn another upload worker.
    let spawns = std::cell::Cell::new(0);
    dispatch_cloud_queue(&api.store, &api.config, &|_| false, &|_work| {
        spawns.set(spawns.get() + 1);
        Err(std::io::Error::other("must not spawn during backoff"))
    });
    assert_eq!(spawns.get(), 0);

    // queue.snapshot surfaces the wait reason alongside the queued cloud count.
    let snapshot = api.dispatch("queue.snapshot", json!({})).unwrap();
    assert_eq!(snapshot["cloud"]["queued"], 1);
    assert_eq!(snapshot["cloud"]["wait_reason"], "cloud_sign_in_required");

    // Once the backoff window elapses, dispatch probes again; a successful launch clears the hold.
    api.config.cloud_dispatch_hold.record_at(
        "cloud_sign_in_required",
        std::time::Instant::now() - crate::executor::CLOUD_DISPATCH_RETRY_BACKOFF,
    );
    assert!(!api.config.cloud_dispatch_hold.is_backing_off());
    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    submit_cloud_run_with(&api.store, &api.config, &id, || Ok(uploader.clone()));
    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Running);
    assert_eq!(api.config.cloud_dispatch_hold.code(), None);
    let after = api.dispatch("queue.snapshot", json!({})).unwrap();
    assert!(after["cloud"].get("wait_reason").is_none());
}

#[test]
fn a_stale_dispatch_sign_in_refusal_does_not_restore_a_verified_sign_in_hold() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    api.config
        .cloud_dispatch_hold
        .record("cloud_sign_in_required");

    submit_cloud_run_with(&api.store, &api.config, &id, || {
        assert_eq!(
            api.cloud_check_sign_in_with(|_| Ok(())).unwrap(),
            json!({"status": "signed_in"}),
        );
        Ok(UnauthenticatedUploader)
    });

    assert_eq!(api.store.get(&id).unwrap().state, TaskState::Queued);
    assert_eq!(api.config.cloud_dispatch_hold.code(), None);
}

#[test]
fn manual_cloud_submit_clears_cloud_dispatch_hold() {
    let (_repository, _directory, api) = granted_repository();
    api.submit_task(submit_params(Some("cloud"))).unwrap();
    let id = cloud_task_id(&api);
    api.config
        .cloud_dispatch_hold
        .record("cloud_sign_in_required");

    let uploader = Recorder::answering(|| Ok(json!({"run_id": RUN_ID})));
    let request: super::cloud::SubmitParams =
        serde_json::from_value(json!({"task_id": id})).unwrap();
    api.submit_cloud_run_for_task_with(&request, || Ok(uploader))
        .unwrap();

    assert_eq!(api.config.cloud_dispatch_hold.code(), None);
}

#[test]
fn cloud_check_sign_in_returns_not_configured_without_running_check() {
    let (_repository, _dir, mut api) = granted_repository();
    api.config.cloud.origin = None;
    let called = std::cell::Cell::new(false);
    let result = api
        .cloud_check_sign_in_with(|_| {
            called.set(true);
            Ok(())
        })
        .unwrap();
    assert!(!called.get());
    assert_eq!(result, json!({"status": "not_configured"}));
}

#[test]
fn cloud_check_sign_in_records_hold_and_returns_command_for_direct_and_invoker() {
    let (_repository, _dir, mut api) = granted_repository();
    api.config.cloud.invoker = None;
    let direct = api
        .cloud_check_sign_in_with(|_| Err(CloudError::Credentials("expired".to_owned())))
        .unwrap();
    assert_eq!(
        direct,
        json!({"status": "sign_in_required", "command": "gcloud auth login", "detail": "expired"})
    );
    assert_eq!(
        api.config.cloud_dispatch_hold.code(),
        Some("cloud_sign_in_required")
    );

    api.config.cloud.invoker = Some("invoker@project.iam.gserviceaccount.com".to_owned());
    let invoker = api
        .cloud_check_sign_in_with(|_| Err(CloudError::Credentials("expired".to_owned())))
        .unwrap();
    assert_eq!(invoker["status"], "sign_in_required");
    assert_eq!(invoker["detail"], "expired");
    if std::env::var_os("GOOGLE_APPLICATION_CREDENTIALS").is_none() {
        assert_eq!(invoker["command"], "gcloud auth application-default login");
    } else {
        assert!(invoker.get("command").is_none());
    }

    let missing_gcloud = api
        .cloud_check_sign_in_with(|_| {
            Err(CloudError::Credentials(
                "gcloud was not found; install the Google Cloud SDK".to_owned(),
            ))
        })
        .unwrap();
    assert_eq!(missing_gcloud["status"], "sign_in_required");
    assert!(missing_gcloud.get("command").is_none());
    assert_eq!(
        missing_gcloud["detail"],
        "gcloud was not found; install the Google Cloud SDK"
    );
}

#[test]
fn cloud_check_sign_in_clears_sign_in_hold_on_success_and_preserves_other_holds() {
    let (_repository, _dir, api) = granted_repository();
    api.config
        .cloud_dispatch_hold
        .record("cloud_sign_in_required");
    let ok = api.cloud_check_sign_in_with(|_| Ok(())).unwrap();
    assert_eq!(ok, json!({"status": "signed_in"}));
    assert_eq!(api.config.cloud_dispatch_hold.code(), None);

    api.config.cloud_dispatch_hold.record("github_unreachable");
    let ok_again = api.cloud_check_sign_in_with(|_| Ok(())).unwrap();
    assert_eq!(ok_again, json!({"status": "signed_in"}));
    assert_eq!(
        api.config.cloud_dispatch_hold.code(),
        Some("github_unreachable")
    );
}

#[test]
fn cloud_check_sign_in_reports_unreachable_without_setting_sign_in_hold() {
    let (_repository, _dir, api) = granted_repository();
    let result = api
        .cloud_check_sign_in_with(|_| Err(CloudError::NoAnswer))
        .unwrap();
    assert_eq!(result, json!({"status": "unreachable"}));
    assert_eq!(api.config.cloud_dispatch_hold.code(), None);
}

#[test]
fn cloud_check_sign_in_rejects_unexpected_params() {
    let (_repository, _dir, api) = granted_repository();
    let error = api
        .dispatch("cloud.check_sign_in", json!({"extra": true}))
        .unwrap_err();
    assert!(matches!(error, RpcError::InvalidParams));
}

#[test]
fn cloud_check_sign_in_conflicts_while_login_verification_is_in_flight() {
    let (_dir, mut api) = daemon();
    api.config.cloud = configured_cloud();
    api.config
        .cloud_dispatch_hold
        .record("cloud_sign_in_required");

    let result = api.cloud_login_with(
        false,
        |_| Ok(()),
        |_| {
            let checked = std::cell::Cell::new(false);
            assert_eq!(
                api.cloud_check_sign_in_with(|_| {
                    checked.set(true);
                    Err(CloudError::Credentials("still expired".to_owned()))
                }),
                Err(RpcError::Conflict),
            );
            assert!(!checked.get(), "a busy check must not inspect credentials");
            Ok(())
        },
    );

    assert_eq!(result, Ok(json!({"status": "signed_in"})));
    assert_eq!(api.config.cloud_dispatch_hold.code(), None);
}

#[test]
fn cloud_login_uses_daemon_credentials_and_verifies_before_releasing_the_gate() {
    let (_dir, mut api) = daemon();
    api.config.cloud = configured_cloud();
    let invoker = api.config.cloud.invoker.take();
    for (invoker, explicit_adc_override, expected_mode) in [
        (None, true, GcloudLoginMode::Cli),
        (invoker, false, GcloudLoginMode::ApplicationDefault),
    ] {
        api.config.cloud.invoker = invoker;
        api.config
            .cloud_dispatch_hold
            .record("cloud_sign_in_required");

        let launched = std::cell::Cell::new(false);
        let result = api.cloud_login_with(
            explicit_adc_override,
            |mode| {
                assert_eq!(mode, expected_mode);
                launched.set(true);
                Ok(())
            },
            |cloud| {
                assert!(launched.get(), "verification must follow login");
                assert_eq!(cloud.invoker, api.config.cloud.invoker);
                assert_eq!(
                    api.cloud_login_with(
                        explicit_adc_override,
                        |_| panic!("a concurrent login must not launch"),
                        |_| panic!("a concurrent login must not verify"),
                    ),
                    Err(RpcError::Conflict),
                );
                Ok(())
            },
        );

        assert_eq!(result, Ok(json!({"status": "signed_in"})));
        assert_eq!(api.config.cloud_dispatch_hold.code(), None);
    }
}

#[test]
fn cloud_login_refuses_overridden_adc_and_invalid_requests_without_launching() {
    let (_dir, mut api) = daemon();
    api.config.cloud = configured_cloud();
    let launch = |_| -> Result<(), GcloudLoginError> { panic!("a refused login must not launch") };
    let verify =
        |_: &CloudConfig| -> Result<(), CloudError> { panic!("a refused login must not verify") };
    assert_eq!(
        api.dispatch("cloud.login", json!({"command": "other"})),
        Err(RpcError::InvalidParams),
    );
    assert_eq!(
        api.cloud_login_with(true, launch, verify),
        Err(RpcError::InvalidParamsDetail(
            "cloud_login_explicit_adc".to_owned()
        )),
    );

    api.config.cloud.origin = None;
    assert_eq!(
        api.cloud_login_with(false, launch, verify),
        Err(RpcError::InvalidParamsDetail(
            "cloud_not_configured".to_owned()
        )),
    );
}

#[test]
fn cloud_login_failure_preserves_the_hold_without_verifying() {
    let (_dir, mut api) = daemon();
    api.config.cloud = configured_cloud();
    api.config
        .cloud_dispatch_hold
        .record("cloud_sign_in_required");

    let result = api.cloud_login_with(
        false,
        |_| Err(GcloudLoginError::TimedOut),
        |_| panic!("a failed login must not verify"),
    );

    assert_eq!(
        result,
        Err(RpcError::InvalidParamsDetail(
            "cloud_login_timed_out".to_owned()
        )),
    );
    assert_eq!(
        api.config.cloud_dispatch_hold.code(),
        Some("cloud_sign_in_required"),
    );
}
