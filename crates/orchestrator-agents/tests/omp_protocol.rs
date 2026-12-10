//! OMP-specific protocol edge-case tests and opt-in live test against real `omp`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::LazyLock;

use orchestrator_agents::omp::LoginProgress;
use orchestrator_agents::{
    AgentEvent, AgentExit, AgentHandle, AgentLaunchRequest, ApprovalDecision, ImageInput,
    InteractiveAgentHandle, OmpAdapter, OmpMode, TurnOutcome,
};
use serde_json::{json, Value};
use tempfile::TempDir;

static FAKE_OMP: LazyLock<(TempDir, PathBuf)> = LazyLock::new(|| {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = dir.path().join("fake_omp_child.rs");
    let bin = dir.path().join(if cfg!(windows) {
        "fake_omp_child.exe"
    } else {
        "fake_omp_child"
    });
    std::fs::write(&src, include_str!("fixtures/omp/fake_omp_child.rs")).expect("write");
    let status = Command::new("rustc")
        .args(["--edition=2021", "-O"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .status()
        .expect("rustc");
    assert!(status.success());
    (dir, bin)
});

#[tokio::test]
async fn non_terminal_agent_end_does_not_finish_turn_and_prompt_result_false_does() {
    let dir = tempfile::tempdir().expect("dir");
    let turn1 = [
        json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "part1"}}).to_string(),
        json!({"type": "agent_end", "isTerminal": false, "aborted": false}).to_string(),
        json!({"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "part2"}}).to_string(),
        json!({"type": "agent_end", "isTerminal": true, "aborted": false}).to_string(),
    ]
    .join("\n");
    let turn2 =
        json!({"type": "prompt_result", "agentInvoked": false, "isError": false}).to_string();
    std::fs::write(
        dir.path().join("script.jsonl"),
        format!("{turn1}\n---\n{turn2}"),
    )
    .unwrap();

    let mut handle = OmpAdapter::with_program(FAKE_OMP.1.clone())
        .spawn_interactive(AgentLaunchRequest {
            program: FAKE_OMP.1.clone(),
            args: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            git_guard: orchestrator_runtime::GitGuard::None,
        })
        .await
        .expect("spawn");

    assert!(matches!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::SessionStarted { .. })
    ));

    handle.send_turn("first", &[]).await.expect("turn 1");
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::MessageDelta {
            text: "part1".to_owned()
        })
    );
    // isTerminal: false must be skipped so part2 arrives before TurnFinished.
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::MessageDelta {
            text: "part2".to_owned()
        })
    );
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        })
    );

    // Turn 2 ends via prompt_result{agentInvoked:false}.
    handle.send_turn("/help", &[]).await.expect("turn 2");
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        })
    );

    let exit = handle.wait().await.expect("wait");
    assert!(matches!(exit, AgentExit::Completed { code: Some(0), .. }));
}

#[tokio::test]
async fn distinguishes_provider_certificate_errors_before_the_agent_finishes() {
    let dir = tempfile::tempdir().expect("dir");
    let mut message = json!({
        "role": "assistant",
        "stopReason": "stop",
        "errorMessage": "TLS certificate verification failed for provider.example"
    });
    let successful_message = json!({"type": "message_end", "message": message});
    message["stopReason"] = json!("error");
    let failed_message = json!({"type": "message_end", "message": message});
    std::fs::write(
        dir.path().join("script.jsonl"),
        format!(
            "{successful_message}\n{}\n---\n{failed_message}\n{}",
            json!({"type": "agent_end", "isTerminal": true}),
            json!({"type": "agent_end", "isTerminal": false}),
        ),
    )
    .unwrap();

    let mut handle = OmpAdapter::with_program(FAKE_OMP.1.clone())
        .spawn_interactive(AgentLaunchRequest {
            program: FAKE_OMP.1.clone(),
            args: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            git_guard: orchestrator_runtime::GitGuard::None,
        })
        .await
        .expect("spawn");

    assert!(matches!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::SessionStarted { .. })
    ));
    handle.send_turn("Reply normally", &[]).await.unwrap();
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        })
    );
    handle.send_turn("Check the queue", &[]).await.unwrap();
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::ProviderCertificateError)
    );
    handle.cancel().await.unwrap();
}

#[tokio::test]
async fn rpc_ui_auto_cancels_non_confirm_dialogs_and_surfaces_confirm() {
    let dir = tempfile::tempdir().expect("dir");
    let turn1 = [
        json!({"type": "extension_ui_request", "id": "ui-select", "method": "select", "title": "Choose"}).to_string(),
        json!({"type": "extension_ui_request", "id": "ui-confirm", "method": "confirm", "title": "Allow edit?", "message": "Edit lib.rs"}).to_string(),
        json!({"type": "agent_end", "isTerminal": true, "aborted": false}).to_string(),
    ]
    .join("\n");
    std::fs::write(dir.path().join("script.jsonl"), turn1).unwrap();

    let mut handle = OmpAdapter::with_program(FAKE_OMP.1.clone())
        .spawn_interactive(AgentLaunchRequest {
            program: FAKE_OMP.1.clone(),
            args: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            git_guard: orchestrator_runtime::GitGuard::None,
        })
        .await
        .expect("spawn");

    let _ = handle.next_event().await.unwrap();
    handle.send_turn("go", &[]).await.unwrap();

    let ev = handle.next_event().await.unwrap().expect("approval");
    let AgentEvent::ApprovalRequested {
        approval_id,
        description,
    } = ev
    else {
        panic!("expected ApprovalRequested, got {ev:?}");
    };
    assert_eq!(description, "Edit lib.rs");
    handle
        .respond_approval(approval_id, ApprovalDecision::Approve)
        .await
        .unwrap();

    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        })
    );
    let _ = handle.wait().await.unwrap();

    let stdin_log = std::fs::read_to_string(dir.path().join("stdin.log")).unwrap();
    assert!(stdin_log.contains(r#""id":"ui-select""#) && stdin_log.contains(r#""cancelled":true"#));
    assert!(
        stdin_log.contains(r#""id":"ui-confirm""#) && stdin_log.contains(r#""confirmed":true"#)
    );
}

#[tokio::test]
async fn login_returns_the_open_url_then_the_correlated_response() {
    let dir = tempfile::tempdir().expect("dir");
    let mut handle = OmpAdapter::with_program(FAKE_OMP.1.clone())
        .spawn_interactive(AgentLaunchRequest {
            program: FAKE_OMP.1.clone(),
            args: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            git_guard: orchestrator_runtime::GitGuard::None,
        })
        .await
        .expect("spawn");

    let (id, progress) = handle.start_login("anthropic").await.expect("login");
    assert_eq!(
        progress,
        LoginProgress::Open {
            url: "https://auth.example.test/authorize".to_owned(),
            instructions: Some("Finish sign-in in your browser.".to_owned()),
        }
    );
    let response = handle.wait_for_response(&id).await.expect("response");
    assert!(response.success);
    assert_eq!(response.command, "login");
    let _ = handle.wait().await.unwrap();

    let stdin_log = std::fs::read_to_string(dir.path().join("stdin.log")).unwrap();
    assert!(stdin_log.contains(r#""providerId":"anthropic""#));
    assert!(stdin_log.contains(r#""type":"login""#));
    assert!(!stdin_log.contains("ui-login-code"), "the manual-code prompt is left open");
}

/// Opt-in live test against a real installed `omp` binary (`--ignored`).
/// Verifies version gate (>= 19.3.0), `ready` + `negotiate_protocol` v2 + `get_state` handshake,
/// and `get_login_providers` over real RPC without spending model credits.
#[tokio::test]
#[ignore = "requires local omp >= 19.3.0 installed on PATH or AGENT_ORCH_OMP_PROGRAM"]
async fn live_omp_handshake_and_login_providers() {
    let resolved = orchestrator_agents::omp::locate_omp().expect("omp binary must be installed");
    let adapter = OmpAdapter::with_program(resolved.program.clone());
    let dir = tempfile::tempdir().expect("dir");

    let version = adapter
        .check_version(dir.path())
        .await
        .expect("version >= 19.3.0");
    assert!(!version.is_empty());

    let mut handle = adapter
        .spawn_omp(
            AgentLaunchRequest {
                program: resolved.program,
                args: vec!["--approval-mode".to_owned(), "always-ask".to_owned()],
                working_dir: dir.path().to_path_buf(),
                git_guard: orchestrator_runtime::GitGuard::None,
            },
            OmpMode::RpcUi,
        )
        .await
        .expect("live omp handshake");

    let first = handle.next_event().await.expect("first event");
    assert!(
        matches!(first, Some(AgentEvent::SessionStarted { .. })),
        "expected SessionStarted from get_state, got {first:?}"
    );

    let providers_resp = handle
        .send_command(json!({ "type": "get_login_providers" }))
        .await
        .expect("get_login_providers");
    assert!(providers_resp.success, "response: {providers_resp:?}");
    let providers = orchestrator_agents::omp::parse_login_providers(
        providers_resp.data.as_ref().expect("providers data"),
    )
    .expect("parse login providers");
    assert!(
        !providers.is_empty(),
        "expected at least one login provider"
    );

    handle.cancel().await.expect("cancel");
    let _ = handle.wait().await;
}

#[tokio::test]
async fn a_turn_with_images_puts_them_on_the_prompt_frame() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(
        dir.path().join("script.jsonl"),
        json!({"type": "prompt_result", "agentInvoked": false, "isError": false}).to_string(),
    )
    .expect("script");
    let mut handle = OmpAdapter::with_program(FAKE_OMP.1.clone())
        .spawn_interactive(AgentLaunchRequest {
            program: FAKE_OMP.1.clone(),
            args: Vec::new(),
            working_dir: dir.path().to_path_buf(),
            git_guard: orchestrator_runtime::GitGuard::None,
        })
        .await
        .expect("spawn");
    assert!(matches!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::SessionStarted { .. })
    ));

    let image = ImageInput {
        mime_type: "image/png".to_owned(),
        data: b"foo".to_vec(),
    };
    handle.send_turn("look", &[image]).await.expect("turn");
    assert_eq!(
        handle.next_event().await.unwrap(),
        Some(AgentEvent::TurnFinished {
            outcome: TurnOutcome::Success
        })
    );

    let log = std::fs::read_to_string(dir.path().join("stdin.log")).expect("stdin log");
    let prompt: Value = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("frame is JSON"))
        .find(|frame| frame["type"] == "prompt")
        .expect("prompt frame");
    assert_eq!(prompt["message"], "look");
    assert_eq!(
        prompt["images"],
        json!([{"type": "image", "data": "Zm9v", "mimeType": "image/png"}])
    );
}
