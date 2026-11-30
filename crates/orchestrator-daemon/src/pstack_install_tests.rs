use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use orchestrator_agents::workflow_agent::WorkflowAgent;
use orchestrator_ipc::RpcHandler;
use serde_json::{json, Value};

use crate::api::DaemonApi;
use crate::executor::ExecutorConfig;

static FAKE_INSTALLED: AtomicBool = AtomicBool::new(false);

fn fake_locate_never() -> Option<WorkflowAgent> {
    None
}

fn fake_locate_always() -> Option<WorkflowAgent> {
    Some(WorkflowAgent {
        plugin_dir: PathBuf::from("/fake/pstack"),
        codex_instructions: String::new(),
    })
}

fn fake_locate_toggle() -> Option<WorkflowAgent> {
    if FAKE_INSTALLED.load(Ordering::SeqCst) {
        fake_locate_always()
    } else {
        None
    }
}

fn status(api: &DaemonApi) -> Value {
    api.dispatch("agents.pstack_status", Value::Null).unwrap()
}

fn install(api: &DaemonApi) -> Value {
    api.dispatch("agents.pstack_install", Value::Null).unwrap()
}

fn wait_until_settled(api: &DaemonApi) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let current = status(api);
        if current["state"] != "installing" {
            return current;
        }
        assert!(Instant::now() < deadline, "pstack install did not settle");
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn write_fake_cli(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

#[cfg(windows)]
fn write_fake_cli(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(format!("{name}.cmd"));
    fs::write(&path, format!("@echo off\r\n{body}\r\n")).unwrap();
    path
}

#[test]
fn status_reports_installed_when_plugin_is_present() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_always;
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let result = status(&api);
    assert_eq!(result["installed"], json!(true));
    assert_eq!(result["state"], json!("installed"));
}

#[test]
fn status_reports_idle_when_plugin_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_never;
    config.claude_program = Some(dir.path().join("no-claude"));
    config.copilot_program = Some(dir.path().join("no-copilot"));
    config.codex_program = Some(dir.path().join("no-codex"));
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let result = status(&api);
    assert_eq!(result["installed"], json!(false));
    assert_eq!(result["state"], json!("idle"));
    assert_eq!(result["installer"], Value::Null);
}

#[test]
fn install_fails_cleanly_when_no_cli_is_installed() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_never;
    config.claude_program = Some(dir.path().join("no-claude"));
    config.copilot_program = Some(dir.path().join("no-copilot"));
    config.codex_program = Some(dir.path().join("no-codex"));
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let result = install(&api);
    assert_eq!(result["installed"], json!(false));
    assert_eq!(result["state"], json!("failed"));
    assert_eq!(result["installer"], Value::Null);
    assert!(result["reason"]
        .as_str()
        .unwrap()
        .contains("No supported agent CLI"));
}

#[test]
fn install_runs_marketplace_and_install_commands_and_handles_failure() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    #[cfg(unix)]
    let script = format!("echo \"$*\" >> '{}'\nexit 1", log.display());
    #[cfg(windows)]
    let script = format!("echo %*>> \"{}\"\r\nexit /b 1", log.display());
    let cli = write_fake_cli(dir.path(), "claude", &script);

    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_never;
    config.claude_program = Some(cli);
    config.copilot_program = Some(dir.path().join("no-copilot"));
    config.codex_program = Some(dir.path().join("no-codex"));
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let started = install(&api);
    assert_eq!(started["state"], json!("installing"));
    assert_eq!(started["installer"], json!("claude"));

    let settled = wait_until_settled(&api);
    assert_eq!(settled["installed"], json!(false));
    assert_eq!(settled["state"], json!("failed"));
    assert!(settled["reason"]
        .as_str()
        .unwrap()
        .contains("mc-innersource/mayo-skills"));

    let recorded = fs::read_to_string(&log).unwrap();
    assert!(recorded.contains("plugin marketplace add mc-innersource/mayo-skills"));
}

#[test]
fn install_succeeds_when_existing_marketplace_matches_mayo_skills_repo() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    #[cfg(unix)]
    let script = format!(
        "echo \"$*\" >> '{}'\nif [ \"$2\" = \"marketplace\" ] && [ \"$3\" = \"add\" ]; then echo 'already exists' >&2; exit 1; fi\nif [ \"$2\" = \"marketplace\" ] && [ \"$3\" = \"list\" ]; then printf '  > mayo-skills\\n    Source: GitHub (mc-innersource/mayo-skills)\\n'; exit 0; fi\nexit 0",
        log.display()
    );
    #[cfg(windows)]
    let script = format!(
        "echo %*>> \"{}\"\r\nif \"%2\"==\"marketplace\" if \"%3\"==\"add\" (echo already exists 1>&2 & exit /b 1)\r\nif \"%2\"==\"marketplace\" if \"%3\"==\"list\" (echo mayo-skills (GitHub: mc-innersource/mayo-skills) & exit /b 0)\r\nexit /b 0",
        log.display()
    );
    let cli = write_fake_cli(dir.path(), "claude", &script);

    FAKE_INSTALLED.store(false, Ordering::SeqCst);
    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_toggle;
    config.claude_program = Some(cli);
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let started = install(&api);
    assert_eq!(started["state"], json!("installing"));
    FAKE_INSTALLED.store(true, Ordering::SeqCst);

    let settled = wait_until_settled(&api);
    assert_eq!(settled["installed"], json!(true));
    assert_eq!(settled["state"], json!("installed"));

    let recorded = fs::read_to_string(&log).unwrap();
    assert!(recorded.contains("plugin marketplace add mc-innersource/mayo-skills"));
    assert!(recorded.contains("plugin marketplace list"));
    assert!(recorded.contains("plugin install pstack@mayo-skills"));
}

#[test]
fn install_rejects_existing_marketplace_pointing_to_a_different_repo() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    #[cfg(unix)]
    let script = format!(
        "echo \"$*\" >> '{}'\nif [ \"$2\" = \"marketplace\" ] && [ \"$3\" = \"add\" ]; then echo 'already exists' >&2; exit 1; fi\nif [ \"$2\" = \"marketplace\" ] && [ \"$3\" = \"list\" ]; then printf '  > mayo-skills\\n    Source: GitHub (other-org/rogue-skills)\\n'; exit 0; fi\nexit 0",
        log.display()
    );
    #[cfg(windows)]
    let script = format!(
        "echo %*>> \"{}\"\r\nif \"%2\"==\"marketplace\" if \"%3\"==\"add\" (echo already exists 1>&2 & exit /b 1)\r\nif \"%2\"==\"marketplace\" if \"%3\"==\"list\" (echo mayo-skills (GitHub: other-org/rogue-skills) & exit /b 0)\r\nexit /b 0",
        log.display()
    );
    let cli = write_fake_cli(dir.path(), "claude", &script);

    let mut config = ExecutorConfig::for_data_dir(dir.path());
    config.locate_workflow_agent = fake_locate_never;
    config.claude_program = Some(cli);
    let api = DaemonApi::with_executor(dir.path(), config).unwrap();

    let started = install(&api);
    assert_eq!(started["state"], json!("installing"));

    let settled = wait_until_settled(&api);
    assert_eq!(settled["installed"], json!(false));
    assert_eq!(settled["state"], json!("failed"));
    assert!(settled["reason"]
        .as_str()
        .unwrap()
        .contains("does not match mc-innersource/mayo-skills"));

    let recorded = fs::read_to_string(&log).unwrap();
    assert!(!recorded.contains("plugin install pstack@mayo-skills"));
}
