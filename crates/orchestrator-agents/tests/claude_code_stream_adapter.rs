//! Claude Code stream-json adapter tests (DPES-1181 acceptance criteria AC1-AC9 and the empty-plan
//! boundary). Each test runs a scripted child built from `fixtures/claude_stream/`, so no real
//! `claude` runs. The child records its argv and every stdin line, and the assertions read those files.

use orchestrator_agents::modes::{self, ModeRequest};
use orchestrator_agents::{
    AgentError, AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest, ApprovalDecision,
    ClaudeCodeAdapter, ClaudeCodeStreamAdapter, ClaudeCodeStreamHandle, ImageInput,
    InteractiveAgentHandle, ReportedCost, SteerOutcome, TurnControlSupport, TurnOutcome,
};
use orchestrator_core::cli_permission::CliGuardProjection;
use orchestrator_core::permission::PermissionLevel;
use serde_json::{json, Value};
use std::path::Path;
use std::process::Command;
use uuid::Uuid;

const FAKE_CHILD: &str = include_str!("fixtures/claude_stream/fake_stream_child.rs");
const INIT: &str = include_str!("fixtures/claude_stream/init.json");
const EXIT_PLAN_MODE: &str = include_str!("fixtures/claude_stream/exit_plan_mode_request.json");
const BASH_REQUEST: &str = include_str!("fixtures/claude_stream/bash_request.json");
const RESULT_SUCCESS: &str = include_str!("fixtures/claude_stream/result_success.json");
const RESULT_ERROR: &str = include_str!("fixtures/claude_stream/result_error.json");
const PLAN_REQUEST_ID: &str = "83a4e245-7f2a-4c1e-9b3d-5e6f7a8b9c0d";
const SESSION_ID: &str = "0c9f1d2e-3a4b-4c5d-8e6f-7a8b9c0d1e2f";
const DENY_REASON: &str = "Plan phase: read-only. Stop after the plan.";

/// Compiles the scripted child into a fresh temp directory and returns the directory with its
/// launch request. The directory is the child's working directory.
fn child(script: &str) -> (tempfile::TempDir, AgentLaunchRequest) {
    let dir = tempfile::tempdir().expect("temp dir");
    let source = dir.path().join("fake_stream_child.rs");
    let program = dir.path().join(if cfg!(windows) {
        "fake_stream_child.exe"
    } else {
        "fake_stream_child"
    });
    std::fs::write(&source, FAKE_CHILD).expect("write fake child source");
    std::fs::write(dir.path().join("script.jsonl"), script).expect("write script");
    let status = Command::new("rustc")
        .args(["--edition=2021", "-O"])
        .arg(&source)
        .arg("-o")
        .arg(&program)
        .status()
        .expect("compile fake child");
    assert!(status.success(), "fake child compilation failed: {status}");
    let request = AgentLaunchRequest {
        program,
        args: Vec::new(),
        working_dir: dir.path().to_path_buf(),
        git_guard: orchestrator_runtime::GitGuard::None,
    };
    (dir, request)
}

/// Every stdin line the child received, in order. Read only after `wait`, which closes stdin
/// and waits for the child to exit, so the log is complete.
fn stdin_lines(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("stdin.log"))
        .expect("child stdin log")
        .lines()
        .map(str::to_owned)
        .collect()
}

async fn next(handle: &mut ClaudeCodeStreamHandle) -> AgentEvent {
    handle
        .next_event()
        .await
        .expect("next event")
        .expect("event before stream end")
}

async fn session(script: &str) -> (tempfile::TempDir, ClaudeCodeStreamHandle) {
    let (dir, request) = child(script);
    let handle = ClaudeCodeStreamAdapter
        .spawn_interactive(request, None)
        .await
        .expect("spawn interactive session");
    (dir, handle)
}

fn deny(reason: &str) -> ApprovalDecision {
    ApprovalDecision::Deny {
        reason: reason.to_owned(),
    }
}

#[tokio::test]
async fn init_frame_yields_session_started() {
    let (_dir, mut handle) = session(INIT).await;
    let AgentEvent::SessionStarted { session_id } = next(&mut handle).await else {
        panic!("expected SessionStarted");
    };
    assert_eq!(session_id, Uuid::parse_str(SESSION_ID).unwrap());
}

#[tokio::test]
async fn exit_plan_mode_proposes_plan_and_denies_once_on_the_wire() {
    let (dir, mut handle) = session(&format!("{INIT}{EXIT_PLAN_MODE}")).await;
    next(&mut handle).await;
    let AgentEvent::PlanProposed { approval_id, plan } = next(&mut handle).await else {
        panic!("expected PlanProposed");
    };
    assert_eq!(plan, "# Fix add()\n\n1. Edit calc.py");

    // Approve is refused before any state change, so the id is still answerable with Deny.
    assert!(handle
        .respond_approval(approval_id, ApprovalDecision::Approve)
        .await
        .is_err());
    handle
        .respond_approval(approval_id, deny(DENY_REASON))
        .await
        .expect("deny accepted");
    assert!(
        handle
            .respond_approval(approval_id, deny(DENY_REASON))
            .await
            .is_err(),
        "an approval id is answerable once"
    );
    handle.wait().await.expect("wait");

    let lines = stdin_lines(dir.path());
    assert_eq!(lines.len(), 2, "init then one deny: {lines:?}");
    assert_eq!(
        lines[1],
        format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{PLAN_REQUEST_ID}","response":{{"behavior":"deny","message":"{DENY_REASON}"}}}}}}"#
        )
    );
}

#[tokio::test]
async fn deny_reason_is_json_escaped() {
    let (dir, mut handle) = session(&format!("{INIT}{EXIT_PLAN_MODE}")).await;
    next(&mut handle).await;
    let AgentEvent::PlanProposed { approval_id, .. } = next(&mut handle).await else {
        panic!("expected PlanProposed");
    };
    handle
        .respond_approval(approval_id, deny("Say \"stop\"\nnow"))
        .await
        .expect("deny accepted");
    handle.wait().await.expect("wait");

    assert_eq!(
        stdin_lines(dir.path())[1],
        format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":"{PLAN_REQUEST_ID}","response":{{"behavior":"deny","message":"Say \"stop\"\nnow"}}}}}}"#
        )
    );
}

#[tokio::test]
async fn bash_request_surfaces_as_approval_with_tool_prefix() {
    let (_dir, mut handle) = session(&format!("{INIT}{BASH_REQUEST}")).await;
    next(&mut handle).await;
    let AgentEvent::ApprovalRequested { description, .. } = next(&mut handle).await else {
        panic!("expected ApprovalRequested");
    };
    assert!(
        description.starts_with("Bash: "),
        "description: {description}"
    );
    handle.wait().await.expect("wait");
}

#[tokio::test]
async fn result_frames_map_to_turn_outcome() {
    let (_dir, mut handle) = session(RESULT_SUCCESS).await;
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );
    handle.wait().await.expect("wait");

    let (_dir, mut handle) = session(RESULT_ERROR).await;
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Failure
        }
    );
    handle.wait().await.expect("wait");
}

#[tokio::test]
async fn second_turn_is_refused_while_one_is_running() {
    let (dir, mut handle) = session(INIT).await;
    next(&mut handle).await;
    handle.send_turn("first", &[]).await.expect("first turn");
    assert!(matches!(
        handle.send_turn("second", &[]).await,
        Err(orchestrator_agents::AgentError::Protocol(message)) if message == "turn still running"
    ));
    handle.wait().await.expect("wait");

    let lines = stdin_lines(dir.path());
    assert_eq!(lines.len(), 2, "init then one user frame: {lines:?}");
    let frame: Value = serde_json::from_str(&lines[1]).expect("user frame JSON");
    assert_eq!(
        frame,
        json!({
            "type": "user",
            "message": {"role": "user", "content": "first"},
            "parent_tool_use_id": null,
            "session_id": "",
        })
    );
}

#[tokio::test]
async fn non_json_line_is_a_protocol_error_and_parsing_continues() {
    // The middle line is valid JSON with no `is_error` field, so it is a schema violation.
    // The next valid result must still parse.
    let script = format!(
        "not json\n{}{RESULT_SUCCESS}",
        r#"{"type":"result","subtype":"success"}"#.to_owned() + "\n"
    );
    let (_dir, mut handle) = session(&script).await;
    assert!(matches!(
        next(&mut handle).await,
        AgentEvent::ProtocolError { .. }
    ));
    assert!(matches!(
        next(&mut handle).await,
        AgentEvent::ProtocolError { .. }
    ));
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );
    handle.wait().await.expect("wait");
}

#[tokio::test]
async fn malformed_result_ends_the_turn_so_the_next_turn_can_start() {
    // `result` without `is_error` is a schema violation. The turn still ended, so a follow-up
    // turn must be accepted, not refused as "turn still running".
    let script = format!("{INIT}{}\n", r#"{"type":"result","subtype":"success"}"#);
    let (dir, mut handle) = session(&script).await;
    next(&mut handle).await;
    handle.send_turn("first", &[]).await.expect("first turn");
    assert!(matches!(
        next(&mut handle).await,
        AgentEvent::ProtocolError { .. }
    ));
    handle
        .send_turn("second", &[])
        .await
        .expect("second turn after a malformed result");
    handle.wait().await.expect("wait");
    assert_eq!(stdin_lines(dir.path()).len(), 3, "init and two user frames");
}

#[tokio::test]
async fn argv_is_fixed_and_resume_is_appended_last() {
    let session_id = Uuid::parse_str(SESSION_ID).unwrap();
    let base = [
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
        "plan",
        "--setting-sources=",
    ];

    for (resume, expected) in [
        (None, base.to_vec()),
        (
            Some(session_id),
            [&base[..], &["--resume", SESSION_ID]].concat(),
        ),
    ] {
        let (dir, mut request) = child(INIT);
        // Caller args are ignored: the adapter owns argv.
        request.args = vec!["-p".to_owned(), "ignored".to_owned()];
        let mut handle = ClaudeCodeStreamAdapter
            .spawn_interactive(request, resume)
            .await
            .expect("spawn");
        next(&mut handle).await;
        handle.wait().await.expect("wait");

        let argv = std::fs::read_to_string(dir.path().join("argv.txt")).expect("argv log");
        assert_eq!(argv.lines().collect::<Vec<_>>(), expected);
        assert!(!argv.lines().any(|arg| arg == "-p"));
    }
}

#[tokio::test]
async fn caller_args_launch_verbatim_and_resume_is_appended_last() {
    let session_id = Uuid::parse_str(SESSION_ID).unwrap();
    let caller = ["--input-format", "stream-json", "--caller-sentinel"];

    for (resume, expected) in [
        (None, caller.to_vec()),
        (
            Some(session_id),
            [&caller[..], &["--resume", SESSION_ID]].concat(),
        ),
    ] {
        let (dir, mut request) = child(INIT);
        request.args = caller.iter().map(|arg| (*arg).to_owned()).collect();
        let mut handle = ClaudeCodeStreamAdapter
            .spawn_interactive_with_args(request, resume)
            .await
            .expect("spawn");
        next(&mut handle).await;
        handle.wait().await.expect("wait");

        let argv = std::fs::read_to_string(dir.path().join("argv.txt")).expect("argv log");
        assert_eq!(argv.lines().collect::<Vec<_>>(), expected);
    }
}

#[tokio::test]
async fn unknown_approval_id_is_refused_and_writes_nothing() {
    let (dir, mut handle) = session(&format!("{INIT}{EXIT_PLAN_MODE}")).await;
    next(&mut handle).await;
    next(&mut handle).await;
    assert!(matches!(
        handle
            .respond_approval(Uuid::new_v4(), deny(DENY_REASON))
            .await,
        Err(orchestrator_agents::AgentError::Protocol(_))
    ));
    handle.wait().await.expect("wait");
    assert_eq!(stdin_lines(dir.path()).len(), 1, "only the init frame");
}

#[tokio::test]
async fn empty_plan_is_a_protocol_error_and_writes_nothing() {
    let empty_plan = r#"{"type":"control_request","request_id":"r-empty","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":""}}}"#;
    let (dir, mut handle) = session(&format!("{INIT}{empty_plan}\n")).await;
    next(&mut handle).await;
    assert!(matches!(
        next(&mut handle).await,
        AgentEvent::ProtocolError { .. }
    ));
    let AgentExit::Failed { .. } = handle.wait().await.expect("wait") else {
        panic!("a protocol violation fails the session");
    };
    assert_eq!(stdin_lines(dir.path()).len(), 1, "only the init frame");
}

#[tokio::test]
async fn blank_stdout_lines_produce_no_events() {
    let (_dir, mut handle) = session(&format!("\n   \n{INIT}\n\n{RESULT_SUCCESS}\n")).await;
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::SessionStarted {
            session_id: Uuid::parse_str(SESSION_ID).expect("session uuid"),
        }
    );
    handle.send_turn("go", &[]).await.expect("send_turn");
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    handle.wait().await.expect("wait");
}

#[tokio::test]
async fn empty_deny_reason_writes_an_empty_message() {
    let (dir, mut handle) = session(&format!("{INIT}{EXIT_PLAN_MODE}")).await;
    next(&mut handle).await;
    let AgentEvent::PlanProposed { approval_id, .. } = next(&mut handle).await else {
        panic!("expected PlanProposed");
    };
    handle
        .respond_approval(approval_id, deny(""))
        .await
        .expect("empty deny accepted");
    handle.wait().await.expect("wait");

    let lines = stdin_lines(dir.path());
    assert_eq!(lines.len(), 2, "init then one deny: {lines:?}");
    assert!(
        lines[1].ends_with(r#""response":{"behavior":"deny","message":""}}}"#),
        "{}",
        lines[1]
    );
}

#[tokio::test]
async fn interrupt_and_steer_send_wire_frames_and_refuse_when_idle() {
    let (dir, mut handle) = session(&format!("{INIT}{RESULT_SUCCESS}")).await;
    assert_eq!(handle.turn_control(), TurnControlSupport::NativeSteer);
    next(&mut handle).await;
    assert!(matches!(
        handle.interrupt_turn().await,
        Err(AgentError::Protocol(_))
    ));
    assert!(matches!(
        handle.steer_turn("idle").await,
        Err(AgentError::Protocol(_))
    ));

    handle.send_turn("first", &[]).await.expect("send_turn");
    assert_eq!(
        handle.steer_turn("adjust course").await.expect("steer"),
        SteerOutcome::Native
    );
    handle.interrupt_turn().await.expect("interrupt");
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success,
        }
    );
    assert!(matches!(
        handle.interrupt_turn().await,
        Err(AgentError::Protocol(_))
    ));
    handle.wait().await.expect("wait");

    let frames: Vec<Value> = stdin_lines(dir.path())
        .iter()
        .map(|line| serde_json::from_str(line).expect("json frame"))
        .collect();
    assert_eq!(frames.len(), 4);
    assert_eq!(
        frames[2],
        json!({
            "type": "user",
            "message": {"role": "user", "content": "adjust course"},
            "parent_tool_use_id": null,
            "session_id": "",
        })
    );
    assert_eq!(frames[3]["type"], "control_request");
    assert_eq!(frames[3]["request"]["subtype"], "interrupt");
    assert!(frames[3]["request_id"]
        .as_str()
        .is_some_and(|id| !id.is_empty()));
}

/// Joins reply blocks into a `script.jsonl`. Block 0 prints at startup, and each later block is the
/// reply to one frame the adapter writes (see fixtures/claude_stream/fake_stream_child.rs).
fn reactive(blocks: Vec<Vec<String>>) -> String {
    let mut lines: Vec<String> = Vec::new();
    for (index, block) in blocks.into_iter().enumerate() {
        if index > 0 {
            lines.push("---".to_owned());
        }
        lines.extend(block.into_iter().map(|line| line.trim().to_owned()));
    }
    lines.join("\n")
}

async fn session_with_args(
    script: &str,
    args: Vec<String>,
) -> (tempfile::TempDir, ClaudeCodeStreamHandle) {
    let (dir, mut request) = child(script);
    request.args = args;
    let handle = ClaudeCodeStreamAdapter
        .spawn_interactive_with_args(request, None)
        .await
        .expect("spawn interactive session");
    (dir, handle)
}

/// The argv the daemon launches a Claude session with at `level`.
fn session_argv(level: PermissionLevel) -> Vec<String> {
    let mode = modes::resolve("claude-code", &ModeRequest::Legacy(level)).expect("claude mode");
    ClaudeCodeAdapter::args_for_session(&mode, None, None, None, &CliGuardProjection::default())
        .expect("session argv")
}

fn recorded_argv(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("argv.txt"))
        .expect("argv log")
        .lines()
        .map(str::to_owned)
        .collect()
}

fn text_delta(text: &str) -> String {
    json!({
        "type": "stream_event",
        "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}},
    })
    .to_string()
}

#[tokio::test]
async fn a_crash_after_partial_output_does_not_report_a_previous_turns_limit() {
    let script = reactive(vec![
        vec![],
        vec![INIT.to_owned()],
        vec![r#"{"type":"result","subtype":"success","is_error":true,"result":"Usage limit reached"}"#.to_owned()],
        vec![text_delta("A partial reply about a spend limit")],
    ]);
    let (dir, mut handle) = session(&script).await;
    std::fs::write(dir.path().join("exit_code"), "1").unwrap();
    next(&mut handle).await;
    handle.send_turn("first", &[]).await.unwrap();
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Failure
        }
    );
    handle.send_turn("second", &[]).await.unwrap();
    assert_eq!(
        handle.wait().await.unwrap(),
        AgentExit::Failed {
            code: Some(1),
            reason: Some("agent exited with code 1".to_owned()),
        }
    );
}

/// A successful `result` carrying the usage Claude reports for one turn.
fn result_with_usage(text: &str, input: u64, cache_read: u64, cache_write: u64) -> String {
    result_with_cost(text, input, cache_read, cache_write, 0.01)
}

/// A successful `result` carrying one turn's usage. `total_cost_usd` is the session's running
/// total, which Claude reports on every result.
fn result_with_cost(
    text: &str,
    input: u64,
    cache_read: u64,
    cache_write: u64,
    total_cost_usd: f64,
) -> String {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "result": text,
        "total_cost_usd": total_cost_usd,
        "usage": {
            "input_tokens": input,
            "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write,
            "output_tokens": 7,
        },
        "modelUsage": {"claude-sonnet-4-6": {"inputTokens": input, "contextWindow": 200000}},
    })
    .to_string()
}

/// One process answers two turns. Each reply prints only after its frame arrives, so the second
/// reply shows that the same child read the second frame.
#[tokio::test]
async fn level_argv_runs_two_turns_on_one_process() {
    for level in [PermissionLevel::Restricted, PermissionLevel::Auto] {
        let argv = session_argv(level);
        let script = reactive(vec![
            vec![],
            vec![INIT.to_owned()],
            vec![text_delta("one"), result_with_usage("one", 3, 1200, 40)],
            vec![text_delta("two"), result_with_usage("two", 5, 1500, 0)],
        ]);
        let (dir, mut handle) = session_with_args(&script, argv.clone()).await;
        let pid = handle.pid();
        assert!(matches!(
            next(&mut handle).await,
            AgentEvent::SessionStarted { .. }
        ));

        handle.send_turn("first", &[]).await.expect("first turn");
        assert_eq!(
            next(&mut handle).await,
            AgentEvent::MessageDelta {
                text: "one".to_owned()
            }
        );
        assert_eq!(
            next(&mut handle).await,
            AgentEvent::TurnFinished {
                outcome: TurnOutcome::Success
            }
        );
        handle.send_turn("second", &[]).await.expect("second turn");
        assert_eq!(
            next(&mut handle).await,
            AgentEvent::MessageDelta {
                text: "two".to_owned()
            }
        );
        assert_eq!(
            next(&mut handle).await,
            AgentEvent::TurnFinished {
                outcome: TurnOutcome::Success
            }
        );
        assert_eq!(handle.pid(), pid);
        handle.wait().await.expect("wait");

        assert_eq!(recorded_argv(dir.path()), argv, "{level:?}");
        assert_eq!(
            stdin_lines(dir.path()).len(),
            3,
            "init, then one frame per turn"
        );
    }
}

/// Each turn's usage is taken once under its own receipt key, and the context window is the one
/// the result's `modelUsage` names.
#[tokio::test]
async fn each_turn_reports_its_own_usage_and_the_context_window() {
    let script = reactive(vec![
        vec![],
        vec![INIT.to_owned()],
        vec![text_delta("one"), result_with_usage("one", 3, 1200, 40)],
        vec![text_delta("two"), result_with_usage("two", 5, 1500, 0)],
    ]);
    let (_dir, mut handle) = session_with_args(&script, session_argv(PermissionLevel::Auto)).await;
    next(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first turn");
    next(&mut handle).await;
    next(&mut handle).await;
    let first = handle.take_usage();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].receipt_key, "result:1");
    assert_eq!(first[0].model.as_deref(), Some("claude-sonnet-4-6"));
    assert_eq!(first[0].input_tokens, Some(3));
    assert_eq!(first[0].cache_read_tokens, Some(1200));
    assert_eq!(first[0].cache_write_tokens, Some(40));
    assert_eq!(first[0].output_tokens, Some(7));
    assert_eq!(first[0].cost, ReportedCost::from_usd(0.01));
    assert_eq!(handle.context_window(), Some(200_000));
    assert!(
        handle.take_usage().is_empty(),
        "taken usage is not reported twice"
    );

    handle.send_turn("second", &[]).await.expect("second turn");
    next(&mut handle).await;
    next(&mut handle).await;
    let second = handle.take_usage();
    assert_eq!(second.len(), 1, "{second:?}");
    assert_eq!(second[0].receipt_key, "result:2");
    assert_eq!(second[0].input_tokens, Some(5));
    assert_eq!(second[0].cache_read_tokens, Some(1500));
    handle.wait().await.expect("wait");
}

/// Claude reports `total_cost_usd` for the whole session on every result. A turn costs the rise
/// over the previous total. A total that falls means the CLI restarted its count, and a turn that
/// adds nothing has no cost.
#[tokio::test]
async fn each_turn_costs_the_rise_in_the_session_total() {
    let script = reactive(vec![
        vec![],
        vec![INIT.to_owned()],
        vec![text_delta("one"), result_with_cost("one", 3, 0, 0, 0.01)],
        vec![text_delta("two"), result_with_cost("two", 3, 0, 0, 0.025)],
        vec![
            text_delta("three"),
            result_with_cost("three", 3, 0, 0, 0.004),
        ],
        vec![text_delta("four"), result_with_cost("four", 3, 0, 0, 0.004)],
    ]);
    let (_dir, mut handle) = session_with_args(&script, session_argv(PermissionLevel::Auto)).await;
    next(&mut handle).await;

    let mut costs = Vec::new();
    for prompt in ["first", "second", "third", "fourth"] {
        handle.send_turn(prompt, &[]).await.expect("turn");
        next(&mut handle).await;
        next(&mut handle).await;
        costs.extend(handle.take_usage().into_iter().map(|report| report.cost));
    }
    assert_eq!(
        costs,
        [
            ReportedCost::from_usd(0.01),
            ReportedCost::from_usd(0.015),
            ReportedCost::from_usd(0.004),
            None,
        ]
    );
    handle.wait().await.expect("wait");
}

/// A Restricted session asks for Bash, which no caller expected. The caller denies it, the same
/// child finishes that turn, and the next turn still runs.
#[tokio::test]
async fn unexpected_approval_is_denied_and_the_session_continues() {
    let script = reactive(vec![
        vec![],
        vec![INIT.to_owned()],
        vec![BASH_REQUEST.to_owned()],
        vec![result_with_usage("denied", 2, 0, 0)],
        vec![text_delta("after"), result_with_usage("after", 2, 0, 0)],
    ]);
    let (dir, mut handle) =
        session_with_args(&script, session_argv(PermissionLevel::Restricted)).await;
    next(&mut handle).await;

    handle.send_turn("first", &[]).await.expect("first turn");
    let AgentEvent::ApprovalRequested {
        approval_id,
        description,
    } = next(&mut handle).await
    else {
        panic!("expected an approval request");
    };
    assert!(description.starts_with("Bash: "), "{description}");
    handle
        .respond_approval(approval_id, deny("Restricted sessions do not run Bash."))
        .await
        .expect("deny accepted");
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );

    handle.send_turn("second", &[]).await.expect("second turn");
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::MessageDelta {
            text: "after".to_owned()
        }
    );
    assert_eq!(
        next(&mut handle).await,
        AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        }
    );
    handle.wait().await.expect("wait");

    let lines = stdin_lines(dir.path());
    assert_eq!(
        lines.len(),
        4,
        "init, first turn, deny, second turn: {lines:?}"
    );
    assert!(lines[2].contains(r#""behavior":"deny""#), "{}", lines[2]);
    assert!(
        lines[2].contains("b1f0c2d3-5a6b-4c7d-8e9f-0a1b2c3d4e5f"),
        "{}",
        lines[2]
    );
}

#[tokio::test]
async fn a_turn_with_images_sends_content_blocks_on_the_wire() {
    let (dir, mut handle) = session(INIT).await;
    next(&mut handle).await;
    let image = ImageInput {
        mime_type: "image/png".to_owned(),
        data: b"foo".to_vec(),
    };
    handle.send_turn("look", &[image]).await.expect("send_turn");
    handle.wait().await.expect("wait");
    let frame: Value = serde_json::from_str(&stdin_lines(dir.path())[1]).expect("user frame");
    assert_eq!(
        frame,
        json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "text", "text": "look"},
                {
                    "type": "image",
                    "source": {"type": "base64", "media_type": "image/png", "data": "Zm9v"},
                },
            ]},
            "parent_tool_use_id": null,
            "session_id": "",
        })
    );
}

#[tokio::test]
async fn one_shot_turn_with_images_writes_one_user_line_then_closes_stdin() {
    let (dir, mut request) = child("");
    let mode = modes::resolve(
        "claude-code",
        &ModeRequest::Legacy(PermissionLevel::Restricted),
    )
    .expect("mode");
    let image = ImageInput {
        mime_type: "image/png".to_owned(),
        data: b"foo".to_vec(),
    };
    let turn = ClaudeCodeAdapter::conversation_turn(
        &mode,
        "describe",
        &[image],
        None,
        None,
        None,
        None,
        &[],
        &CliGuardProjection::default(),
    )
    .expect("one-shot turn");
    request.args = turn.args.clone();
    let mut handle = ClaudeCodeAdapter::new()
        .spawn_turn(request, turn.stdin.as_deref())
        .await
        .expect("spawn");
    handle.wait().await.expect("wait");

    assert_eq!(
        stdin_lines(dir.path()),
        [turn.stdin.clone().expect("stdin frame")]
    );
    let argv = std::fs::read_to_string(dir.path().join("argv.txt")).expect("argv log");
    assert!(argv.lines().eq(turn.args.iter().map(String::as_str)));
}
