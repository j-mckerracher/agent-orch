//! OMP argv construction from `OmpLaunch` and `ResolvedMode`.

use orchestrator_core::permission::PermissionLevel;

use crate::omp::{OmpLaunch, OmpMode};

/// Read-only tool list enforced at `PermissionLevel::Restricted`. OMP 19.4.0 has no `ls` tool and
/// exits at startup on it as unknown, so it is not listed.
pub const RESTRICTED_TOOLS: &str = "read,grep,find";

/// YAML written to `<data>/omp/auto-v1.yml` for `PermissionLevel::Auto`.
/// Restricts tools without claiming OS-level sandboxing.
pub const AUTO_V1_CONFIG_YAML: &str = "\
tools:
  approval:
    bash: allow
    browser: deny
    computer: deny
    eval: deny
";

/// Build the argv passed to the OMP executable.
/// Always passes `--approval-mode` because OMP's default is `yolo`.
pub fn build_argv(launch: &OmpLaunch) -> Vec<String> {
    let mut args = Vec::new();
    args.push("--mode".to_owned());
    args.push(match launch.mode {
        OmpMode::Rpc => "rpc".to_owned(),
        OmpMode::RpcUi => "rpc-ui".to_owned(),
    });

    match launch.resolved_mode.tier {
        PermissionLevel::Restricted => {
            args.push("--approval-mode".to_owned());
            args.push("always-ask".to_owned());
            args.push("--tools".to_owned());
            args.push(RESTRICTED_TOOLS.to_owned());
        }
        PermissionLevel::Extended => {
            args.push("--approval-mode".to_owned());
            args.push("write".to_owned());
        }
        PermissionLevel::Auto => {
            args.push("--approval-mode".to_owned());
            args.push("write".to_owned());
            if let Some(config_path) = &launch.auto_config_path {
                args.push("--config".to_owned());
                args.push(config_path.to_string_lossy().into_owned());
            }
        }
        PermissionLevel::Full => {
            args.push("--approval-mode".to_owned());
            args.push("yolo".to_owned());
        }
    }

    for config_path in &launch.extra_config_paths {
        args.push("--config".to_owned());
        args.push(config_path.to_string_lossy().into_owned());
    }

    if let Some(servers) = launch
        .only_mcp
        .as_deref()
        .filter(|servers| !servers.is_empty())
    {
        args.push("--only-mcp".to_owned());
        args.push(servers.to_owned());
    }

    for flag in &launch.resolved_mode.flags {
        args.push((*flag).to_owned());
    }

    if let Some(model) = launch.model.as_deref().filter(|m| !m.is_empty()) {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }

    if let Some(thinking) = launch.thinking.as_deref().filter(|t| !t.is_empty()) {
        args.push("--thinking".to_owned());
        args.push(thinking.to_owned());
    }

    if let Some(session) = &launch.session {
        args.push("--session-dir".to_owned());
        args.push(session.session_dir.to_string_lossy().into_owned());
        if let Some(resume_id) = session
            .resume_session_id
            .as_deref()
            .filter(|r| !r.is_empty())
        {
            args.push("--resume".to_owned());
            args.push(resume_id.to_owned());
        }
    }

    if let Some(prompt_path) = &launch.append_system_prompt {
        args.push("--append-system-prompt".to_owned());
        args.push(prompt_path.to_string_lossy().into_owned());
    }

    args
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::modes::{resolve, ModeRequest};
    use crate::omp::{OmpSession, OmpSource};

    fn sample_launch(level: PermissionLevel, mode: OmpMode) -> OmpLaunch {
        OmpLaunch {
            program: PathBuf::from("/bundled/omp"),
            source: OmpSource::Bundled,
            model: Some("anthropic/claude-sonnet-4-5".to_owned()),
            thinking: Some("medium".to_owned()),
            mode,
            resolved_mode: resolve("omp", &ModeRequest::Legacy(level)).expect("omp mode"),
            session: Some(OmpSession {
                session_dir: PathBuf::from("/data/omp-sessions/task-1"),
                resume_session_id: Some("01950000-0000-7000-8000-000000000001".to_owned()),
            }),
            auto_config_path: Some(PathBuf::from("/data/omp/auto-v1.yml")),
            extra_config_paths: Vec::new(),
            only_mcp: None,
            append_system_prompt: Some(PathBuf::from("/staged/agent.md")),
        }
    }

    #[test]
    fn restricted_passes_always_ask_and_readonly_tools() {
        let argv = build_argv(&sample_launch(PermissionLevel::Restricted, OmpMode::Rpc));
        assert_eq!(
            argv,
            vec![
                "--mode",
                "rpc",
                "--approval-mode",
                "always-ask",
                "--tools",
                "read,grep,find",
                "--model",
                "anthropic/claude-sonnet-4-5",
                "--thinking",
                "medium",
                "--session-dir",
                "/data/omp-sessions/task-1",
                "--resume",
                "01950000-0000-7000-8000-000000000001",
                "--append-system-prompt",
                "/staged/agent.md",
            ]
        );
    }

    #[test]
    fn extended_passes_write_without_auto_config() {
        let argv = build_argv(&sample_launch(PermissionLevel::Extended, OmpMode::RpcUi));
        assert!(argv.starts_with(&[
            "--mode".to_owned(),
            "rpc-ui".to_owned(),
            "--approval-mode".to_owned(),
            "write".to_owned(),
        ]));
        assert!(!argv.iter().any(|a| a == "--config"));
    }

    #[test]
    fn auto_passes_write_and_auto_config() {
        let argv = build_argv(&sample_launch(PermissionLevel::Auto, OmpMode::Rpc));
        assert!(argv.starts_with(&[
            "--mode".to_owned(),
            "rpc".to_owned(),
            "--approval-mode".to_owned(),
            "write".to_owned(),
            "--config".to_owned(),
            "/data/omp/auto-v1.yml".to_owned(),
        ]));
    }

    #[test]
    fn full_passes_yolo() {
        let argv = build_argv(&sample_launch(PermissionLevel::Full, OmpMode::Rpc));
        assert!(argv.starts_with(&[
            "--mode".to_owned(),
            "rpc".to_owned(),
            "--approval-mode".to_owned(),
            "yolo".to_owned(),
        ]));
    }

    #[test]
    fn mcp_config_and_allowlist_are_emitted_only_when_configured() {
        let mut launch = sample_launch(PermissionLevel::Restricted, OmpMode::Rpc);
        assert!(!build_argv(&launch)
            .iter()
            .any(|arg| arg == "--only-mcp" || arg == "/turn/mcp-overlay.yml"));

        launch.extra_config_paths = vec![PathBuf::from("/turn/mcp-overlay.yml")];
        launch.only_mcp = Some("mcao".to_owned());
        let argv = build_argv(&launch);
        assert!(argv
            .windows(2)
            .any(|args| args == ["--config", "/turn/mcp-overlay.yml"]));
        assert!(argv
            .windows(2)
            .any(|args| args == ["--only-mcp", "mcao"]));
    }

    #[test]
    fn extra_config_paths_are_repeatable() {
        let mut launch = sample_launch(PermissionLevel::Auto, OmpMode::Rpc);
        launch.extra_config_paths = vec![
            PathBuf::from("/turn/one.yml"),
            PathBuf::from("/turn/two.yml"),
        ];
        let argv = build_argv(&launch);
        let paths = argv
            .windows(2)
            .filter(|args| args[0] == "--config")
            .map(|args| args[1].as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            paths,
            ["/data/omp/auto-v1.yml", "/turn/one.yml", "/turn/two.yml"]
        );
    }
}
