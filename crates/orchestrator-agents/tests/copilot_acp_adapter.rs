//! Copilot ACP adapter tests. Each test runs a fake `copilot --acp` child that
//! prints the lines of `script.txt` from its working directory, records every
//! stdin line to `stdin.log`, and exits when stdin closes.

use orchestrator_agents::modes::{self, ModeRequest};
use orchestrator_agents::usage::ContextOccupancy;
use orchestrator_agents::{
    AgentError, AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest, ApprovalDecision,
    CopilotAcpAdapter, CopilotAcpHandle, CopilotAdapter, ImageInput, InteractiveAgentHandle,
    ReportedCost, SteerOutcome, TurnControlSupport, TurnOutcome,
};
use orchestrator_core::cli_permission::CliGuardProjection;
use orchestrator_core::permission::PermissionLevel;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::LazyLock;
use uuid::Uuid;

const FAKE_SOURCE: &str = include_str!("fixtures/copilot_acp/fake_copilot.rs");

static FAKE: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
    let dir = tempfile::tempdir().expect("fake child directory");
    let source = dir.path().join("fake_copilot.rs");
    std::fs::write(&source, FAKE_SOURCE).expect("write fake child source");
    let status = std::process::Command::new("rustc")
        .args(["--edition", "2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(fake_path(dir.path()))
        .status()
        .expect("compile fake child");
    assert!(status.success(), "fake child compilation failed: {status}");
    dir
});

fn fake_path(directory: &std::path::Path) -> PathBuf {
    if cfg!(windows) {
        directory.join("fake_copilot.exe")
    } else {
        directory.join("fake_copilot")
    }
}

const INITIALIZE: &str = include_str!("fixtures/copilot_acp/initialize_result.json");
const SESSION_NEW: &str = include_str!("fixtures/copilot_acp/session_new_result.json");
const SESSION_LOAD_REQUEST: &str = include_str!("fixtures/copilot_acp/session_load_request.json");
const PERMISSION_EDIT: &str = include_str!("fixtures/copilot_acp/permission_request_edit.json");
const MESSAGE_CHUNK: &str = include_str!("fixtures/copilot_acp/update_message_chunk.json");
const TOOL_CALL: &str = include_str!("fixtures/copilot_acp/update_tool_call.json");
const TOOL_CALL_FAILED: &str = include_str!("fixtures/copilot_acp/update_tool_call_failed.json");
const PROMPT_END_TURN: &str = include_str!("fixtures/copilot_acp/prompt_result_end_turn.json");
// Synthetic ACP usage_update fixtures (not captured from live Copilot CLI frames).
const USAGE_UPDATE_SYNTHETIC_BASELINE: &str =
    include_str!("fixtures/copilot_acp/usage_update_synthetic_baseline.json");
const USAGE_UPDATE_SYNTHETIC_DELTA: &str =
    include_str!("fixtures/copilot_acp/usage_update_synthetic_delta.json");
const USAGE_UPDATE_SYNTHETIC_OTHER_SESSION: &str =
    include_str!("fixtures/copilot_acp/usage_update_synthetic_other_session.json");
const USAGE_UPDATE_SYNTHETIC_INVALID: &str =
    include_str!("fixtures/copilot_acp/usage_update_synthetic_invalid.json");
const USAGE_UPDATE_SYNTHETIC_REBASE: &str =
    include_str!("fixtures/copilot_acp/usage_update_synthetic_rebase.json");

const SESSION: &str = "01a1b721-1f91-7393-ae1d-6aace8e4646a";
const PLAN_MODE: &str = "https://agentclientprotocol.com/protocol/session-modes#plan";
// The spec records no set_config_option or set_mode result, so these are minimal acks.
const SET_CONFIG_ACK: &str = r#"{"jsonrpc":"2.0","id":3,"result":{}}"#;
const SET_MODE_ACK: &str = r#"{"jsonrpc":"2.0","id":4,"result":{}}"#;
const INITIALIZE_IMAGES_OFF: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{"promptCapabilities":{"image":false}}}}"#;
const SESSION_NEW_WITHOUT_PLAN: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"01a1b721-1f91-7393-ae1d-6aace8e4646a","modes":{"availableModes":[{"id":"https://agentclientprotocol.com/protocol/session-modes#agent"}]}}}"#;
const INITIALIZE_WITHOUT_LOAD: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}"#;
const THOUGHT_CHUNK: &str = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"01a1b721-1f91-7393-ae1d-6aace8e4646a","update":{"sessionUpdate":"agent_thought_chunk","content":{"type":"text","text":"Considering the edit."}}}}"#;
const UNKNOWN_UPDATE: &str = r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"01a1b721-1f91-7393-ae1d-6aace8e4646a","update":{"sessionUpdate":"future_update","payload":1}}}"#;

/// Writes `script` as the fake child's stdout, one line per entry.
fn workdir(script: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("working directory");
    let lines: Vec<&str> = script.iter().map(|line| line.trim()).collect();
    std::fs::write(dir.path().join("script.txt"), lines.join("\n")).expect("script");
    dir
}

fn launch(dir: &tempfile::TempDir) -> AgentLaunchRequest {
    AgentLaunchRequest {
        program: fake_path(FAKE.path()),
        args: Vec::new(),
        working_dir: dir.path().to_path_buf(),
        git_guard: orchestrator_runtime::GitGuard::None,
    }
}

async fn spawn(
    dir: &tempfile::TempDir,
    resume: Option<String>,
) -> Result<CopilotAcpHandle, AgentError> {
    CopilotAcpAdapter
        .spawn_interactive(launch(dir), "gpt-5", resume)
        .await
}

/// Ends the child by closing stdin, then returns every frame it was sent.
async fn finish(mut handle: CopilotAcpHandle, dir: &tempfile::TempDir) -> Vec<Value> {
    handle.wait().await.expect("wait");
    std::fs::read_to_string(dir.path().join("stdin.log"))
        .expect("stdin.log")
        .lines()
        .map(|line| serde_json::from_str(line).expect("frame is JSON"))
        .collect()
}

fn frame(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture is JSON")
}

async fn started(handle: &mut CopilotAcpHandle) {
    let event = handle.next_event().await.expect("event");
    assert!(
        matches!(event, Some(AgentEvent::SessionStarted { .. })),
        "first event: {event:?}"
    );
}

async fn expect_event(handle: &mut CopilotAcpHandle) -> AgentEvent {
    handle
        .next_event()
        .await
        .expect("event")
        .expect("stream still open")
}

#[tokio::test]
async fn ac1_spawn_emits_one_session_started_first() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::SessionStarted {
            session_id: Uuid::parse_str(SESSION).expect("uuid"),
        }
    );
    handle.cancel().await.expect("cancel");
    // Nothing but the exit is left, so no second SessionStarted was queued.
    assert!(matches!(
        expect_event(&mut handle).await,
        AgentEvent::SessionExited { .. }
    ));
}

#[tokio::test]
async fn ac2_set_plan_mode_writes_mode_frame_and_refuses_when_absent() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK, SET_MODE_ACK]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    handle.set_plan_mode().await.expect("plan mode");
    let frames = finish(handle, &dir).await;
    assert_eq!(
        frames[3],
        json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_mode",
            "params": {"sessionId": SESSION, "modeId": PLAN_MODE}})
    );

    let dir = workdir(&[INITIALIZE, SESSION_NEW_WITHOUT_PLAN, SET_CONFIG_ACK]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    assert!(matches!(
        handle.set_plan_mode().await,
        Err(AgentError::Protocol(_))
    ));
    let frames = finish(handle, &dir).await;
    assert_eq!(frames.len(), 3, "a refused mode switch writes nothing");
}

#[tokio::test]
async fn ac3_edit_permission_is_approval_and_allow_once_is_written() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK, PERMISSION_EDIT]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    let AgentEvent::ApprovalRequested {
        approval_id,
        description,
    } = expect_event(&mut handle).await
    else {
        panic!("expected ApprovalRequested");
    };
    assert!(
        description.starts_with("edit: "),
        "description: {description}"
    );
    handle
        .respond_approval(approval_id, ApprovalDecision::Approve)
        .await
        .expect("respond");
    let frames = finish(handle, &dir).await;
    assert_eq!(
        frames[3],
        json!({"jsonrpc": "2.0", "id": 0,
            "result": {"outcome": {"outcome": "selected", "optionId": "allow_once"}}})
    );
}

#[tokio::test]
async fn ac4_deny_is_reject_once_and_allow_always_is_never_written() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK, PERMISSION_EDIT]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    let AgentEvent::ApprovalRequested { approval_id, .. } = expect_event(&mut handle).await else {
        panic!("expected ApprovalRequested");
    };
    handle
        .respond_approval(
            approval_id,
            ApprovalDecision::Deny {
                reason: "needs review".to_owned(),
            },
        )
        .await
        .expect("respond");
    let frames = finish(handle, &dir).await;
    assert_eq!(
        frames[3],
        json!({"jsonrpc": "2.0", "id": 0,
            "result": {"outcome": {"outcome": "selected", "optionId": "reject_once"}}})
    );
    assert!(frames
        .iter()
        .all(|frame| !frame.to_string().contains("allow_always")));
}

#[tokio::test]
async fn ac5_stream_updates_map_to_canonical_events() {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        MESSAGE_CHUNK,
        THOUGHT_CHUNK,
        TOOL_CALL,
        TOOL_CALL_FAILED,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "Planning the change.".to_owned(),
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::ThinkingDelta {
            text: "Considering the edit.".to_owned(),
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::ToolStarted {
            tool_id: "toolu_01".to_owned(),
            name: "read".to_owned(),
            summary: "Read calc.py".to_owned(),
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::ToolFinished {
            tool_id: "toolu_01".to_owned(),
            success: false,
            summary: "Plan mode does not permit changes outside session folder.".to_owned(),
        }
    );
    finish(handle, &dir).await;
}

/// Plan mode, then one prompt whose response is `prompt_result`. The prompt is request 5.
async fn turn_outcome_for(prompt_result: &str) -> AgentEvent {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        SET_MODE_ACK,
        prompt_result,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    handle.set_plan_mode().await.expect("plan mode");
    handle
        .send_turn("Add a docstring to calc.py", &[])
        .await
        .expect("send_turn");
    let event = expect_event(&mut handle).await;
    finish(handle, &dir).await;
    event
}

#[tokio::test]
async fn ac6_stop_reason_decides_turn_outcome() {
    assert_eq!(
        turn_outcome_for(PROMPT_END_TURN).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    assert_eq!(
        turn_outcome_for(r#"{"jsonrpc":"2.0","id":5,"result":{"stopReason":"cancelled"}}"#).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Interrupted,
        }
    );
    assert_eq!(
        turn_outcome_for(r#"{"jsonrpc":"2.0","id":5,"result":{"stopReason":"refusal"}}"#).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Failure,
        }
    );
}

#[tokio::test]
async fn ac7_resume_loads_session_when_advertised_and_refuses_without_it() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK]);
    let handle = spawn(&dir, Some(SESSION.to_owned())).await.expect("resume");
    let frames = finish(handle, &dir).await;
    let mut expected = frame(SESSION_LOAD_REQUEST);
    expected["params"]["cwd"] = json!(dir.path().to_string_lossy().into_owned());
    assert_eq!(frames[1], expected);
    assert!(frames.iter().all(|frame| frame["method"] != "session/new"));

    let dir = workdir(&[INITIALIZE_WITHOUT_LOAD]);
    let result = spawn(&dir, Some(SESSION.to_owned())).await;
    assert!(matches!(result, Err(AgentError::Unavailable(_))));
}

#[tokio::test]
async fn ac8_unknown_approval_id_is_refused_and_writes_nothing() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    let result = handle
        .respond_approval(Uuid::new_v4(), ApprovalDecision::Approve)
        .await;
    assert!(matches!(result, Err(AgentError::Protocol(_))));
    let frames = finish(handle, &dir).await;
    assert_eq!(frames.len(), 3, "only the three handshake frames");
}

#[tokio::test]
async fn ac9_unknown_session_update_is_skipped() {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        UNKNOWN_UPDATE,
        MESSAGE_CHUNK,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "Planning the change.".to_owned(),
        }
    );
    finish(handle, &dir).await;
}

#[tokio::test]
async fn prompt_error_response_finishes_turn_as_failure() {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32603,"message":"model unavailable"}}"#,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    handle.send_turn("hi", &[]).await.expect("send_turn");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Failure,
        }
    );
    finish(handle, &dir).await;
}

#[tokio::test]
async fn malformed_initialize_response_fails_spawn_with_a_protocol_error() {
    let dir = workdir(&["not json"]);
    assert!(matches!(
        spawn(&dir, None).await,
        Err(AgentError::Protocol(_))
    ));
}

#[tokio::test]
async fn session_new_result_without_a_session_id_fails_spawn() {
    let dir = workdir(&[
        INITIALIZE,
        r#"{"jsonrpc":"2.0","id":2,"result":{"modes":{"availableModes":[]}}}"#,
    ]);
    assert!(matches!(
        spawn(&dir, None).await,
        Err(AgentError::Protocol(_))
    ));
}

#[tokio::test]
async fn permission_request_without_an_integer_id_fails_the_exit_after_a_completed_turn() {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        r#"{"jsonrpc":"2.0","method":"session/request_permission","params":{"toolCall":{"toolCallId":"toolu_02","kind":"edit","title":"Edit file"}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}"#,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    handle.send_turn("edit", &[]).await.expect("send_turn");
    assert!(matches!(
        expect_event(&mut handle).await,
        AgentEvent::ProtocolError { .. }
    ));
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    assert!(matches!(handle.wait().await, Ok(AgentExit::Failed { .. })));
}

#[tokio::test]
async fn interrupt_sends_cancel_notification_and_steer_is_unsupported() {
    let dir = workdir(&[
        INITIALIZE,
        SESSION_NEW,
        SET_CONFIG_ACK,
        r#"{"jsonrpc":"2.0","id":4,"result":{"stopReason":"cancelled"}}"#,
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    assert_eq!(handle.turn_control(), TurnControlSupport::NativeInterrupt);
    started(&mut handle).await;
    assert!(matches!(
        handle.interrupt_turn().await,
        Err(AgentError::Protocol(_))
    ));
    assert!(matches!(
        handle.steer_turn("idle").await,
        Err(AgentError::Protocol(_))
    ));

    handle.send_turn("start", &[]).await.expect("send_turn");
    assert_eq!(
        handle.steer_turn("redirect").await.expect("steer"),
        SteerOutcome::Unsupported
    );
    handle.interrupt_turn().await.expect("interrupt");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Interrupted,
        }
    );
    assert!(matches!(
        handle.interrupt_turn().await,
        Err(AgentError::Protocol(_))
    ));
    let frames = finish(handle, &dir).await;
    let cancel = frames
        .iter()
        .find(|frame| frame["method"] == "session/cancel")
        .expect("session/cancel notification");
    assert!(cancel.get("id").is_none());
    assert_eq!(
        *cancel,
        json!({
            "jsonrpc": "2.0",
            "method": "session/cancel",
            "params": {"sessionId": SESSION},
        })
    );
}

/// Joins reply blocks into a `script.txt` in a fresh directory. Block 0 prints at startup, and
/// each later block is the reply to one frame the adapter writes (see fake_copilot.rs).
fn reactive(blocks: Vec<Vec<String>>) -> tempfile::TempDir {
    let mut lines: Vec<String> = Vec::new();
    for (index, block) in blocks.into_iter().enumerate() {
        if index > 0 {
            lines.push("---".to_owned());
        }
        lines.extend(block.into_iter().map(|line| line.trim().to_owned()));
    }
    let dir = tempfile::tempdir().expect("working directory");
    std::fs::write(dir.path().join("script.txt"), lines.join("\n")).expect("script");
    dir
}

async fn spawn_with_args(
    dir: &tempfile::TempDir,
    args: Vec<String>,
) -> Result<CopilotAcpHandle, AgentError> {
    let mut request = launch(dir);
    request.args = args;
    CopilotAcpAdapter
        .spawn_interactive(request, "gpt-5", None)
        .await
}

/// The argv a Copilot session launches with at `level`, with `scratch` as its write folder.
fn session_argv(level: PermissionLevel, scratch: &std::path::Path) -> Vec<String> {
    let mode = modes::resolve("github-copilot", &ModeRequest::Legacy(level)).expect("copilot mode");
    CopilotAdapter::args_for_session(&mode, scratch, &CliGuardProjection::default())
        .expect("session argv")
}

fn recorded_argv(dir: &tempfile::TempDir) -> Vec<String> {
    std::fs::read_to_string(dir.path().join("argv.txt"))
        .expect("argv log")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn chunk(text: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": SESSION,
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}},
        },
    })
    .to_string()
}

fn counts(input: u64, output: u64, cache_read: u64, cache_write: u64) -> Value {
    json!({
        "inputTokens": input,
        "outputTokens": output,
        "totalTokens": input + output,
        "cachedReadTokens": cache_read,
        "cachedWriteTokens": cache_write,
    })
}

fn prompt_result(id: u64, usage: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": "end_turn", "usage": usage}})
        .to_string()
}

#[tokio::test]
async fn session_id_names_the_acp_session_for_state_cleanup() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK]);
    let handle = spawn(&dir, None).await.expect("spawn");
    assert_eq!(handle.session_id(), SESSION);
    finish(handle, &dir).await;
}

#[tokio::test]
async fn assisted_session_sets_allow_all_config_option_to_auto() {
    let set_permissions_ack = r#"{"jsonrpc":"2.0","id":4,"result":{}}"#;
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK, set_permissions_ack]);
    let argv = session_argv(PermissionLevel::Auto, dir.path());
    assert!(!argv.iter().any(|arg| arg == "--assisted-approval"));
    let mut request = launch(&dir);
    request.args = argv.clone();
    let handle = CopilotAcpAdapter
        .spawn_interactive_with_permissions(request, "gpt-5", None, true)
        .await
        .expect("assisted spawn");
    let sent = finish(handle, &dir).await;
    assert_eq!(recorded_argv(&dir), argv);
    assert_eq!(sent.len(), 4, "initialize, session/new, model, allow_all");
    assert_eq!(sent[3]["method"], "session/set_config_option");
    assert_eq!(
        sent[3]["params"],
        json!({"sessionId": SESSION, "configId": "allow_all", "value": "auto"})
    );
}

#[tokio::test]
async fn early_exit_sanitizes_and_preserves_stderr_across_stdout_frames() {
    // Built at runtime so secret scanners never see a credential-shaped literal in git history.
    let secret = ["tok", "_live_", "aBcDeFgHiJkLmNoPqRsTuVwXyZ0123"].concat();
    let dir = reactive(vec![
        vec![],
        vec![
            format!("stderr:launch rejected with {secret}"),
            chunk("interleaved notification"),
            "exit!".to_owned(),
        ],
    ]);
    std::fs::write(dir.path().join("exit_code"), "1").expect("exit_code");
    let err = match spawn(&dir, None).await {
        Ok(_) => panic!("expected early-exit protocol error"),
        Err(err) => err,
    };
    let text = err.to_string();
    assert!(
        text.contains("copilot --acp exited before answering initialize"),
        "{text}"
    );
    assert!(text.contains("launch rejected with [REDACTED]"), "{text}");
    assert!(!text.contains(&secret), "{text}");
}

/// Each level's session argv runs two prompts on one child, and the child records that argv.
#[tokio::test]
async fn level_argv_runs_two_prompts_on_one_process() {
    for level in [PermissionLevel::Restricted, PermissionLevel::Auto] {
        let dir = reactive(vec![
            vec![],
            vec![INITIALIZE.to_owned()],
            vec![SESSION_NEW.to_owned()],
            vec![SET_CONFIG_ACK.to_owned()],
            vec![chunk("one"), prompt_result(4, counts(120, 9, 80, 5))],
            vec![chunk("two"), prompt_result(5, counts(40, 3, 0, 0))],
        ]);
        let argv = session_argv(level, dir.path());
        let mut handle = spawn_with_args(&dir, argv.clone()).await.expect("spawn");
        started(&mut handle).await;

        handle.send_turn("first", &[]).await.expect("first prompt");
        assert_eq!(
            expect_event(&mut handle).await,
            AgentEvent::MessageDelta {
                text: "one".to_owned()
            }
        );
        assert_eq!(
            expect_event(&mut handle).await,
            AgentEvent::TurnFinished {
                outcome: TurnOutcome::Success
            }
        );
        handle
            .send_turn("second", &[])
            .await
            .expect("second prompt");
        assert_eq!(
            expect_event(&mut handle).await,
            AgentEvent::MessageDelta {
                text: "two".to_owned()
            }
        );
        assert_eq!(
            expect_event(&mut handle).await,
            AgentEvent::TurnFinished {
                outcome: TurnOutcome::Success
            }
        );

        assert_eq!(recorded_argv(&dir), argv, "{level:?}");
        assert_eq!(
            finish(handle, &dir).await.len(),
            5,
            "three handshake requests, then one per prompt"
        );
    }
}

/// Each prompt's usage is taken once, under its own receipt key.
#[tokio::test]
async fn each_prompt_reports_its_own_usage() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![chunk("one"), prompt_result(4, counts(120, 9, 80, 5))],
        vec![chunk("two"), prompt_result(5, counts(40, 3, 0, 0))],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    let first = handle.take_usage();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].receipt_key, "prompt:4");
    assert_eq!(first[0].input_tokens, Some(120));
    assert_eq!(first[0].output_tokens, Some(9));
    assert_eq!(first[0].cache_read_tokens, Some(80));
    assert_eq!(first[0].cache_write_tokens, Some(5));

    handle
        .send_turn("second", &[])
        .await
        .expect("second prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    let second = handle.take_usage();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].receipt_key, "prompt:5");
    assert_eq!(second[0].input_tokens, Some(40));
    assert!(handle.take_usage().is_empty());
    finish(handle, &dir).await;
}

/// A permission request the caller does not expect is denied, and the next prompt still runs.
#[tokio::test]
async fn unexpected_permission_request_is_denied_and_the_session_continues() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![PERMISSION_EDIT.to_owned()],
        vec![prompt_result(4, counts(10, 1, 0, 0))],
        vec![chunk("two"), prompt_result(5, counts(10, 1, 0, 0))],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first prompt");
    let AgentEvent::ApprovalRequested { approval_id, .. } = expect_event(&mut handle).await else {
        panic!("expected an approval request");
    };
    handle
        .respond_approval(
            approval_id,
            ApprovalDecision::Deny {
                reason: "not in this session".to_owned(),
            },
        )
        .await
        .expect("deny accepted");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );

    handle
        .send_turn("second", &[])
        .await
        .expect("second prompt");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "two".to_owned()
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );

    let frames = finish(handle, &dir).await;
    assert_eq!(
        frames.len(),
        6,
        "handshake, prompt, deny, prompt: {frames:?}"
    );
    assert_eq!(
        frames[4],
        json!({
            "jsonrpc": "2.0",
            "id": 0,
            "result": {"outcome": {"outcome": "selected", "optionId": "reject_once"}},
        })
    );
}

#[tokio::test]
async fn a_prompt_with_images_sends_the_image_block_after_the_text() {
    let dir = workdir(&[INITIALIZE, SESSION_NEW, SET_CONFIG_ACK]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    let image = ImageInput {
        mime_type: "image/png".to_owned(),
        data: b"foo".to_vec(),
    };
    handle.send_turn("look", &[image]).await.expect("send_turn");
    let frames = finish(handle, &dir).await;
    let prompt = frames.last().expect("prompt frame");
    assert_eq!(prompt["method"], "session/prompt");
    assert_eq!(
        prompt["params"]["prompt"],
        json!([
            {"type": "text", "text": "look"},
            {"type": "image", "mimeType": "image/png", "data": "Zm9v"},
        ])
    );
}

#[tokio::test]
async fn images_are_refused_before_any_write_when_the_session_does_not_advertise_them() {
    for initialize in [INITIALIZE_WITHOUT_LOAD, INITIALIZE_IMAGES_OFF] {
        let dir = workdir(&[initialize, SESSION_NEW, SET_CONFIG_ACK]);
        let mut handle = spawn(&dir, None).await.expect("spawn");
        started(&mut handle).await;
        let image = ImageInput {
            mime_type: "image/png".to_owned(),
            data: b"foo".to_vec(),
        };
        let refused = handle.send_turn("look", &[image]).await;
        assert!(
            matches!(&refused, Err(AgentError::ImagesUnsupported(reason)) if reason.contains("image")),
            "{refused:?}"
        );
        handle
            .send_turn("plain", &[])
            .await
            .expect("a text prompt still goes");
        let frames = finish(handle, &dir).await;
        let prompts: Vec<&Value> = frames
            .iter()
            .filter(|frame| frame["method"] == "session/prompt")
            .collect();
        assert_eq!(prompts.len(), 1, "{frames:?}");
        assert_eq!(
            prompts[0]["params"]["prompt"],
            json!([{"type": "text", "text": "plain"}])
        );
    }
}

/// Synthetic usage_update frames (not captured from live Copilot CLI) update occupancy and attach
/// proven spend deltas to the turn's prompt receipt, without emitting AgentEvents.
#[tokio::test]
async fn synthetic_usage_update_tracks_occupancy_and_cost_deltas_alongside_prompt_receipts() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
            // Sent between prompts, so it bounds the spend of the next turn.
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("gap"),
        ],
        vec![
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("two"),
            prompt_result(5, counts(40, 3, 0, 0)),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    assert_eq!(handle.context_occupancy(), None);

    handle.send_turn("first", &[]).await.expect("first prompt");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "one".to_owned(),
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    // The gap chunk is read after the baseline, so the occupancy below is the baseline's.
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "gap".to_owned(),
        }
    );
    assert_eq!(
        handle.context_occupancy(),
        Some(ContextOccupancy {
            used: 12_000,
            size: 100_000,
        })
    );
    let first = handle.take_usage();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].receipt_key, "prompt:4");
    assert_eq!(first[0].input_tokens, Some(120));
    assert_eq!(first[0].output_tokens, Some(9));
    assert_eq!(first[0].cache_read_tokens, Some(80));
    assert_eq!(first[0].cache_write_tokens, Some(5));
    assert_eq!(first[0].cost, None);

    // Sending the next prompt clears the previous turn's occupancy before any update arrives.
    handle
        .send_turn("second", &[])
        .await
        .expect("second prompt");
    assert_eq!(handle.context_occupancy(), None);
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "two".to_owned(),
        }
    );
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    assert_eq!(
        handle.context_occupancy(),
        Some(ContextOccupancy {
            used: 48_000,
            size: 100_000,
        })
    );
    let second = handle.take_usage();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].receipt_key, "prompt:5");
    assert_eq!(second[0].input_tokens, Some(40));
    assert_eq!(second[0].output_tokens, Some(3));
    assert_eq!(
        second[0].cost,
        Some(ReportedCost {
            nanos: 75_000_000,
            currency: "USD".to_owned(),
        })
    );
    finish(handle, &dir).await;
}

/// Synthetic usage_update frames for another session are ignored; an invalid frame for this
/// session clears occupancy and clears the cost baseline.
#[tokio::test]
async fn synthetic_usage_update_ignores_other_session_and_clears_on_invalid() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            USAGE_UPDATE_SYNTHETIC_OTHER_SESSION.to_owned(),
            chunk("one"),
            prompt_result(4, counts(10, 1, 0, 0)),
        ],
        vec![
            USAGE_UPDATE_SYNTHETIC_INVALID.to_owned(),
            chunk("two"),
            prompt_result(5, counts(10, 1, 0, 0)),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    assert_eq!(
        handle.context_occupancy(),
        Some(ContextOccupancy {
            used: 12_000,
            size: 100_000,
        })
    );
    let first = handle.take_usage();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].receipt_key, "prompt:4");

    handle
        .send_turn("second", &[])
        .await
        .expect("second prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    assert_eq!(handle.context_occupancy(), None);
    let second = handle.take_usage();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].receipt_key, "prompt:5");
    finish(handle, &dir).await;
}

/// Turn one has no baseline before its first sample, and turn two starts with a cost decrease, so
/// both turns are partial. A partial turn's spend is not recorded: its prompt receipts keep no cost,
/// and the summary estimates them from their tokens.
#[tokio::test]
async fn usage_update_rebase_drops_partial_turn_spend() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
        ],
        vec![
            USAGE_UPDATE_SYNTHETIC_REBASE.to_owned(),
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("two"),
            prompt_result(5, counts(40, 3, 0, 0)),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    let first = handle.take_usage();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].receipt_key, "prompt:4");
    assert_eq!(first[0].input_tokens, Some(120));
    assert_eq!(first[0].cost, None);

    handle
        .send_turn("second", &[])
        .await
        .expect("second prompt");
    expect_event(&mut handle).await;
    expect_event(&mut handle).await;
    let second = handle.take_usage();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].receipt_key, "prompt:5");
    assert_eq!(second[0].input_tokens, Some(40));
    assert_eq!(second[0].cost, None);
    finish(handle, &dir).await;
}

/// A silent turn leaves the next delta spanning two turns. Read during its prompt, that delta is
/// partial, so it is dropped and the turn keeps no cost.
#[tokio::test]
async fn a_delta_spanning_a_silent_turn_is_dropped_when_read_during_its_prompt() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
        ],
        vec![chunk("two"), prompt_result(5, counts(40, 3, 0, 0))],
        vec![
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("three"),
            prompt_result(6, counts(10, 1, 0, 0)),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    for prompt in ["first", "second", "third"] {
        handle.send_turn(prompt, &[]).await.expect("send_turn");
        expect_event(&mut handle).await;
        expect_event(&mut handle).await;
    }
    let reports = handle.take_usage();
    let keys: Vec<&str> = reports
        .iter()
        .map(|report| report.receipt_key.as_str())
        .collect();
    assert_eq!(keys, ["prompt:4", "prompt:5", "prompt:6"]);
    assert!(
        reports.iter().all(|report| report.cost.is_none()),
        "{reports:?}"
    );
    finish(handle, &dir).await;
}

/// A process that exits mid-turn keeps that turn's spend only when the whole turn was observed.
/// Here turn three is partial, so its spend is dropped.
#[tokio::test]
async fn exit_mid_turn_drops_the_spend_of_a_partial_turn() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
        ],
        vec![chunk("two"), prompt_result(5, counts(40, 3, 0, 0))],
        vec![USAGE_UPDATE_SYNTHETIC_DELTA.to_owned()],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    for prompt in ["first", "second"] {
        handle.send_turn(prompt, &[]).await.expect("send_turn");
        expect_event(&mut handle).await;
        expect_event(&mut handle).await;
    }
    // Turn two sent no cost sample, so turn three is partial. The child exits before it answers.
    handle.send_turn("third", &[]).await.expect("send_turn");
    handle.wait().await.expect("wait");
    let reports = handle.take_usage();
    let keys: Vec<&str> = reports
        .iter()
        .map(|report| report.receipt_key.as_str())
        .collect();
    assert_eq!(keys, ["prompt:4", "prompt:5"]);
    assert!(
        reports.iter().all(|report| report.cost.is_none()),
        "{reports:?}"
    );
}

/// Cancelling a whole turn flushes its spend, so `take_usage` straight after `cancel` sees it.
#[tokio::test]
async fn cancel_mid_turn_reports_the_spend_of_a_whole_turn() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![
            SET_CONFIG_ACK.to_owned(),
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("warm"),
        ],
        vec![USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(), chunk("tail")],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    // The baseline is read before the turn starts, so the turn is observed whole.
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "warm".to_owned(),
        }
    );
    handle.send_turn("go", &[]).await.expect("send_turn");
    // The tail is read after the delta, so the delta is judged before the cancel.
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "tail".to_owned(),
        }
    );
    handle.cancel().await.expect("cancel");
    let reports = handle.take_usage();
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].receipt_key, "prompt:4:cost");
    assert_eq!(reports[0].input_tokens, None);
    assert_eq!(
        reports[0].cost,
        Some(ReportedCost {
            nanos: 75_000_000,
            currency: "USD".to_owned(),
        })
    );
}

/// A delta read between prompts is recorded only when the turn it belongs to was observed whole.
/// Turn three sent no cost sample, so this delta spans it and is dropped.
#[tokio::test]
async fn a_delta_read_between_prompts_is_dropped_when_it_spans_a_silent_turn() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
        ],
        vec![chunk("two"), prompt_result(5, counts(40, 3, 0, 0))],
        // The delta follows turn three's result, so it is read between prompts.
        vec![
            prompt_result(6, counts(10, 1, 0, 0)),
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("three"),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    for prompt in ["first", "second"] {
        handle.send_turn(prompt, &[]).await.expect("send_turn");
        expect_event(&mut handle).await;
        expect_event(&mut handle).await;
    }
    handle.send_turn("third", &[]).await.expect("send_turn");
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    // The chunk after the delta keeps the read going, so the delta is judged before this returns.
    assert_eq!(
        expect_event(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "three".to_owned(),
        }
    );
    let reports = handle.take_usage();
    let keys: Vec<&str> = reports
        .iter()
        .map(|report| report.receipt_key.as_str())
        .collect();
    assert_eq!(keys, ["prompt:4", "prompt:5", "prompt:6"]);
    assert!(
        reports.iter().all(|report| report.cost.is_none()),
        "{reports:?}"
    );
    finish(handle, &dir).await;
}

/// A sample taken mid-turn does not bound the next turn: its delta may span spend the first turn
/// made after that sample. Turn two is partial, so its delta is dropped.
#[tokio::test]
async fn a_mid_turn_sample_does_not_bound_the_next_turn() {
    let dir = reactive(vec![
        vec![],
        vec![INITIALIZE.to_owned()],
        vec![SESSION_NEW.to_owned()],
        vec![SET_CONFIG_ACK.to_owned()],
        vec![
            USAGE_UPDATE_SYNTHETIC_BASELINE.to_owned(),
            chunk("one"),
            prompt_result(4, counts(120, 9, 80, 5)),
        ],
        vec![
            USAGE_UPDATE_SYNTHETIC_DELTA.to_owned(),
            chunk("two"),
            prompt_result(5, counts(40, 3, 0, 0)),
        ],
    ]);
    let mut handle = spawn(&dir, None).await.expect("spawn");
    started(&mut handle).await;
    for prompt in ["first", "second"] {
        handle.send_turn(prompt, &[]).await.expect("send_turn");
        expect_event(&mut handle).await;
        expect_event(&mut handle).await;
    }
    let reports = handle.take_usage();
    let keys: Vec<&str> = reports
        .iter()
        .map(|report| report.receipt_key.as_str())
        .collect();
    assert_eq!(keys, ["prompt:4", "prompt:5"]);
    assert!(
        reports.iter().all(|report| report.cost.is_none()),
        "{reports:?}"
    );
    finish(handle, &dir).await;
}
