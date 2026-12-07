//! Daemon tests for operator steering (DPES-1095): one writer per session, observers that
//! cannot steer, and refusals that say what happened. Each test opens the steer route the
//! executor opens when an agent starts, and plays the session monitor by hand.

use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};

use super::*;
use crate::steer::{SteerAnswer, SteerRequest, MAX_STEER_BYTES};
use orchestrator_agents::SteerDisposition;
use orchestrator_core::contract::{
    AutonomyPolicy, DeliveryPolicy, TaskContract, TaskKind, VerificationPolicy,
};
use orchestrator_core::records::Project;
use orchestrator_core::task::{Attempt, Session, SessionState};
use orchestrator_diagnostics::Diagnostics;
use serde_json::json;

const WRITER: u64 = 1;
const OBSERVER: u64 = 2;
const SESSION: &str = "session-1";

fn new_api() -> (tempfile::TempDir, DaemonApi) {
    let directory = tempfile::tempdir().unwrap();
    let api = DaemonApi::new(directory.path()).unwrap();
    (directory, api)
}

/// One task whose only session runs on `adapter`, in the state the executor leaves it in.
fn running_session(api: &DaemonApi, adapter: &str) -> String {
    let task_id = "task-1";
    api.store
        .register_project(&Project {
            id: "project-1".into(),
            root_path: "/private/project-root".into(),
            settings: json!({}),
        })
        .unwrap();
    let contract = TaskContract {
        cloud_overflow: None,
        id: task_id.into(),
        project_id: "project-1".into(),
        parent_id: None,
        objective: "Steer a running session".into(),
        kind: TaskKind::Implement,
        agent: adapter.into(),
        dependencies: Vec::new(),
        verification: VerificationPolicy::None,
        delivery: DeliveryPolicy::ReportOnly,
        autonomy: AutonomyPolicy::WorkspaceWrites,
        max_retries: 0,
        max_repairs: 0,
        model_selection: None,
        permission: Default::default(),
        work_item: None,
        execution_target: Some(orchestrator_core::contract::ExecutionTarget::Local),
        title: None,
    };
    api.store
        .create(&contract, &crate::base_resolver::test_assignment(&contract))
        .unwrap();
    api.store.transition(task_id, TaskEvent::Admit).unwrap();
    api.store
        .add_attempt(
            task_id,
            &Attempt {
                id: "attempt-1".into(),
                task_id: task_id.into(),
                attempt_number: 1,
                state: AttemptState::Pending,
                failure_reason: None,
                summary: None,
                changed_files: None,
            },
        )
        .unwrap();
    api.store
        .transition(task_id, TaskEvent::ExecutionStarted)
        .unwrap();
    api.store
        .update_attempt_state(task_id, "attempt-1", AttemptState::Running)
        .unwrap();
    api.store
        .add_session(
            task_id,
            &Session {
                id: SESSION.into(),
                attempt_id: "attempt-1".into(),
                adapter: adapter.into(),
                state: SessionState::Spawning,
            },
        )
        .unwrap();
    api.store
        .update_session_state(task_id, SESSION, SessionState::Running)
        .unwrap();
    task_id.to_owned()
}

/// Opens the steer route the executor opens when the agent starts. The receiver plays the
/// session monitor and must stay alive while the route is in use.
fn open_route(api: &DaemonApi, agent: &str, accepts: bool) -> Receiver<SteerRequest> {
    api.config.steer.register(SESSION, agent, accepts)
}

/// A monitor that answers the next steer with `answer` and returns the message it received.
fn answer_next(inbox: Receiver<SteerRequest>, answer: SteerAnswer) -> JoinHandle<String> {
    thread::spawn(move || {
        let request = inbox.recv().unwrap();
        let message = request.message.clone();
        request.reply.send(answer).unwrap();
        message
    })
}

/// Calls a sessions method over `connection`, or with no connection at all.
fn invoke(
    api: &DaemonApi,
    method: &str,
    params: Value,
    connection: Option<u64>,
) -> Result<Value, RpcError> {
    let context = match connection {
        Some(id) => CallContext::NONE.with_connection(id),
        None => CallContext::NONE,
    };
    api.dispatch_in(method, params, &context)
}

fn attach_as(api: &DaemonApi, task: &str, connection: u64) -> Result<Value, RpcError> {
    invoke(
        api,
        "sessions.attach",
        json!({"task_id": task, "session_id": SESSION}),
        Some(connection),
    )
}

fn detach_as(api: &DaemonApi, task: &str, connection: u64) -> Result<Value, RpcError> {
    invoke(
        api,
        "sessions.detach",
        json!({"task_id": task, "session_id": SESSION}),
        Some(connection),
    )
}

fn steer_as(
    api: &DaemonApi,
    task: &str,
    connection: Option<u64>,
    message: &str,
) -> Result<Value, RpcError> {
    invoke(
        api,
        "sessions.steer",
        json!({"task_id": task, "session_id": SESSION, "message": message}),
        connection,
    )
}

fn refusal(result: Result<Value, RpcError>) -> RpcError {
    result.expect_err("the daemon should refuse this call")
}

#[test]
fn the_first_attach_takes_the_writer_claim_and_a_second_connection_only_observes() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let _inbox = open_route(&api, "pi", true);
    assert_eq!(attach_as(&api, &task, WRITER).unwrap()["writer"], true);
    assert_eq!(
        attach_as(&api, &task, OBSERVER).unwrap()["writer"],
        false,
        "a second connection observes; that is not an error"
    );
}

#[test]
fn only_the_writer_steers_and_an_observer_never_reaches_the_agent() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    attach_as(&api, &task, OBSERVER).unwrap();
    let observer = refusal(steer_as(&api, &task, Some(OBSERVER), "stop"));
    assert!(matches!(observer, RpcError::SteerNotWriter), "{observer:?}");
    let anonymous = refusal(steer_as(&api, &task, None, "stop"));
    assert!(matches!(anonymous, RpcError::Forbidden), "{anonymous:?}");
    assert!(
        inbox.try_recv().is_err(),
        "a refused steer must not reach the monitor"
    );
    let monitor = answer_next(inbox, SteerAnswer::Delivered(SteerDisposition::Handled));
    let sent = steer_as(&api, &task, Some(WRITER), "stop").unwrap();
    assert_eq!(sent["disposition"], "handled");
    assert_eq!(monitor.join().unwrap(), "stop");
}

#[test]
fn a_detach_releases_only_the_holders_claim() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let _inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    detach_as(&api, &task, OBSERVER).unwrap();
    assert_eq!(
        attach_as(&api, &task, OBSERVER).unwrap()["writer"],
        false,
        "a non-holder's detach changes nothing"
    );
    detach_as(&api, &task, WRITER).unwrap();
    assert_eq!(attach_as(&api, &task, OBSERVER).unwrap()["writer"], true);
}

#[test]
fn a_closed_connection_releases_its_claim() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let _inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    api.connection_closed(WRITER);
    assert_eq!(attach_as(&api, &task, OBSERVER).unwrap()["writer"], true);
}

#[test]
fn a_harness_without_operator_input_is_refused_by_name() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "codex");
    let _inbox = open_route(&api, "codex", false);
    let attach_refusal = refusal(attach_as(&api, &task, WRITER));
    assert!(
        matches!(&attach_refusal, RpcError::SteerRefused(reason)
            if reason == "Steering is supported only for Pi sessions. This session runs codex."),
        "{attach_refusal:?}"
    );
    let steer_refusal = refusal(steer_as(&api, &task, Some(WRITER), "stop"));
    assert!(
        matches!(&steer_refusal, RpcError::SteerRefused(reason) if reason.contains("runs codex")),
        "{steer_refusal:?}"
    );
}

#[test]
fn a_refused_steer_is_an_error_and_never_reported_as_queued() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    let monitor = answer_next(inbox, SteerAnswer::Refused("no open turn".to_owned()));
    let error = refusal(steer_as(&api, &task, Some(WRITER), "stop"));
    assert!(
        matches!(&error, RpcError::SteerRefused(reason) if reason == "no open turn"),
        "{error:?}"
    );
    assert_eq!(monitor.join().unwrap(), "stop");
}

#[test]
fn a_steer_the_monitor_drops_without_an_answer_is_unconfirmed() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    // Dropping the request drops its reply channel: the message may or may not have reached Pi.
    let monitor = thread::spawn(move || drop(inbox.recv().unwrap()));
    let error = refusal(steer_as(&api, &task, Some(WRITER), "stop"));
    assert!(matches!(error, RpcError::SteerUnconfirmed), "{error:?}");
    monitor.join().unwrap();
}

#[test]
fn a_session_without_a_running_agent_refuses_attach_and_steer() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let attach_error = refusal(attach_as(&api, &task, WRITER));
    assert!(
        matches!(&attach_error, RpcError::SteerRefused(reason) if reason == "the session is not running"),
        "{attach_error:?}"
    );
    let steer_error = refusal(steer_as(&api, &task, Some(WRITER), "stop"));
    assert!(
        matches!(&steer_error, RpcError::SteerRefused(reason) if reason == "the session is not running"),
        "{steer_error:?}"
    );
}

#[test]
fn an_invalid_steer_is_rejected_before_anything_reaches_the_agent() {
    let (_dir, api) = new_api();
    let task = running_session(&api, "pi");
    let inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    let blank = refusal(steer_as(&api, &task, Some(WRITER), " \n"));
    assert!(
        matches!(blank, RpcError::InvalidParamsDetail(_)),
        "{blank:?}"
    );
    let oversized = "x".repeat(MAX_STEER_BYTES + 1);
    let too_long = refusal(steer_as(&api, &task, Some(WRITER), &oversized));
    assert!(
        matches!(too_long, RpcError::InvalidParamsDetail(_)),
        "{too_long:?}"
    );
    assert!(
        inbox.try_recv().is_err(),
        "an invalid steer must not reach the monitor"
    );
}

#[test]
fn the_audit_records_ids_and_outcome_but_never_the_message() {
    let (_dir, mut api) = new_api();
    api.config.diagnostics = Diagnostics::memory();
    let task = running_session(&api, "pi");
    let inbox = open_route(&api, "pi", true);
    attach_as(&api, &task, WRITER).unwrap();
    let monitor = answer_next(inbox, SteerAnswer::Delivered(SteerDisposition::Queued));
    steer_as(&api, &task, Some(WRITER), "private operator words").unwrap();
    monitor.join().unwrap();
    let lines = api.config.diagnostics.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("session_steer") && line.contains("queued")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .all(|line| !line.contains("private operator words")),
        "{lines:?}"
    );
}
