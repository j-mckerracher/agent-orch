//! GitHub Copilot CLI adapter (DPES-1105): one `copilot -p` process per run,
//! translated from the CLI's JSONL stream into the canonical event vocabulary.
//!
//! Verified against Copilot CLI [`PINNED_VERSION`]. Every run:
//! - passes its prompt as one argument (`--prompt=<text>`) and never through a
//!   shell;
//! - leaves the CLI's command sandbox off (no `--sandbox`), as the CLI does by
//!   default. The adapter neither probes for that sandbox nor gates on it;
//! - starts from the shared environment baseline, with no provider variable,
//!   so no GitHub token reaches the child;
//! - passes `--max-ai-credits` only when the caller turns the credit cap on (a
//!   soft cap, see [`AI_CREDIT_CAP`]);
//! - passes a widening flag only at the Full level, which the user chose, and
//!   passes a model or effort only when the caller names one (see
//!   [`CopilotAdapter::selection_args`]; [`CopilotAdapter::sign_in_check_args`]
//!   names its own model).
//!
//! The worktree is source isolation, not a sandbox. Built-in file edits are not
//! OS-sandboxed (Copilot's own sandbox help says so), so the write rule is
//! enforced by the CLI's permission layer on a best-effort basis.
//!
//! Task policy and result interpretation stay in the engine. A run completes
//! only on the provider's own `result`, and sign-in facts are kept by
//! [`crate::copilot_sign_in`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use orchestrator_core::cli_permission::CliGuardProjection;
use orchestrator_core::mcp_server::McpServerRecord;
use orchestrator_core::permission::PermissionLevel;
use orchestrator_runtime::{ChildSupervisor, LaunchRequest, SupervisionEvent, SupervisorError};
use uuid::Uuid;

use crate::contract::{
    AgentAdapter, AgentCapabilities, AgentError, AgentEvent, AgentExit, AgentHandle, AgentKind,
    AgentLaunchRequest, Result, StderrText,
};
use crate::copilot_parser::CopilotParser;
use crate::copilot_sign_in::{record_for_exit, SignInRecord};
use crate::copilot_usage::read_usage;
use crate::mcp_wiring::{copilot_mcp_allow_rules, copilot_mcp_config_json, McpWiring};
use crate::modes::ResolvedMode;
use crate::routing::RoutableAdapter;
use crate::task_session::TaskFlags;
use crate::usage::UsageReport;
use crate::workflow_agent::{WorkflowAgent, COPILOT_AGENT_ID};
use orchestrator_runtime::process_tree::RunMarker;

/// The wire id of this adapter family, as the daemon and the catalog name it.
pub const COPILOT_AGENT: &str = "github-copilot";
/// The explicit routing model, distinct from the ACP catalog's `auto`.
pub const FUSION_MODEL: &str = "fusion";
pub(crate) const DEFAULT_FUSION_TIER: &str = "standard";
/// The CLI argument used for a Fusion routing tier.
pub const FUSION_TIER_FLAG: &str = "--fusion-tier";
pub(crate) const FUSION_TIERS: [&str; 3] = [DEFAULT_FUSION_TIER, "high", "max"];
/// The one CLI version this adapter has been verified against.
pub const PINNED_VERSION: &str = "1.0.109";
/// The cheapest documented model, used only by the explicit sign-in check.
pub const SIGN_IN_MODEL: &str = "claude-haiku-4.5";
const SIGN_IN_PROMPT: &str = "Reply with the single word OK.";
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// The `--max-ai-credits` value passed when the credit cap is on, in credits. 30
/// is the minimum the CLI accepts. The cap is soft: one response can exceed it.
/// The user has not chosen this value (DPES-1105 O2). The cap is off by default.
pub const AI_CREDIT_CAP: &str = "30";

/// The version on the first line of `copilot --version`
/// (`GitHub Copilot CLI 1.0.109.`), without the trailing period.
pub fn parse_copilot_version(first_line: &str) -> Option<String> {
    let token = first_line
        .split_whitespace()
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()))?
        .trim_end_matches('.');
    let well_formed = token.len() <= 32
        && token.starts_with(|c: char| c.is_ascii_digit())
        && token.chars().all(|c| c.is_ascii_digit() || c == '.');
    well_formed.then(|| token.to_owned())
}

/// Runs `copilot --version` under the supervisor and returns its version.
/// Bounded by `limit`; a probe that is still running is cancelled.
pub(crate) async fn probe_version(
    program: &Path,
    limit: Duration,
) -> std::result::Result<String, String> {
    read_version(program, limit, &["--version"])
        .await
        .map_err(|error| match error {
            VersionReadError::Rejected(code) => {
                format!("copilot --version exited with code {code}")
            }
            VersionReadError::Unconfirmed(detail) => detail,
        })
}

/// Copilot validates the tier flag before printing its version. This checks the installed
/// parser without a prompt, since some releases support the option but omit it from help.
pub(crate) async fn supports_fusion(program: &Path, limit: Duration) -> Option<bool> {
    match read_version(
        program,
        limit,
        &[
            "--no-auto-update",
            "--model",
            FUSION_MODEL,
            FUSION_TIER_FLAG,
            DEFAULT_FUSION_TIER,
            "--version",
        ],
    )
    .await
    {
        Ok(_) => Some(true),
        Err(VersionReadError::Rejected(_)) => Some(false),
        Err(VersionReadError::Unconfirmed(_)) => None,
    }
}

enum VersionReadError {
    Rejected(i32),
    Unconfirmed(String),
}

async fn read_version(
    program: &Path,
    limit: Duration,
    args: &[&str],
) -> std::result::Result<String, VersionReadError> {
    let mut supervisor = ChildSupervisor::launch(&LaunchRequest {
        git_guard: orchestrator_runtime::GitGuard::None,
        program: program.to_path_buf(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        working_dir: std::env::temp_dir(),
        env_names: Vec::new(),
    })
    .map_err(|error| VersionReadError::Unconfirmed(error.to_string()))?;
    let mut first_line: Option<String> = None;
    let finished = tokio::time::timeout(limit, async {
        loop {
            match supervisor.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    first_line.get_or_insert(line);
                }
                Some(SupervisionEvent::StderrLine(_)) => {}
                Some(SupervisionEvent::Exited { code, .. }) => return code,
                None => return None,
            }
        }
    })
    .await;
    match finished {
        Ok(Some(0)) => first_line
            .as_deref()
            .and_then(parse_copilot_version)
            .ok_or_else(|| {
                VersionReadError::Unconfirmed("copilot --version printed no version".to_owned())
            }),
        Ok(Some(code)) => Err(VersionReadError::Rejected(code)),
        Ok(None) => Err(VersionReadError::Unconfirmed(
            "copilot --version exited with code none".to_owned(),
        )),
        Err(_) => {
            supervisor.cancel().await;
            Err(VersionReadError::Unconfirmed(
                "copilot --version timed out".to_owned(),
            ))
        }
    }
}

/// The name prefix of a run's directory, so a sweep can find the runs a daemon left behind.
pub const RUN_DIR_PREFIX: &str = "run-";

/// One run's private directory: an empty working directory for runs that must
/// not see a repository, and the usage file the CLI writes at session end. The
/// whole directory is removed when the run's handle drops.
#[derive(Debug)]
pub struct CopilotRun {
    root: PathBuf,
}

impl CopilotRun {
    /// Creates a fresh run directory under `parent`.
    pub fn create(parent: &Path) -> std::io::Result<Self> {
        let root = parent.join(format!("{RUN_DIR_PREFIX}{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(root.join("cwd"))?;
        Ok(Self { root })
    }

    /// The empty working directory. It is never a user's repository.
    pub fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    /// Where the CLI writes its usage JSON. Outside the working directory.
    pub fn usage_file(&self) -> PathBuf {
        self.root.join("usage.json")
    }
}

impl Drop for CopilotRun {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// The Copilot CLI adapter.
#[derive(Debug, Clone, Default)]
pub struct CopilotAdapter {
    /// Executable to launch. `None` means `copilot`, resolved against PATH.
    program: Option<PathBuf>,
}

impl CopilotAdapter {
    /// Launch `copilot`, resolved against PATH.
    pub fn new() -> Self {
        Self { program: None }
    }

    /// Use an explicit executable path.
    pub fn with_program(mut self, program: impl Into<PathBuf>) -> Self {
        self.program = Some(program.into());
        self
    }

    fn program(&self) -> PathBuf {
        self.program
            .clone()
            .unwrap_or_else(|| PathBuf::from("copilot"))
    }

    /// Locate the executable: an explicit path is checked as-is; a bare name
    /// is resolved against PATH (`.exe`, then `.cmd`, on Windows).
    pub fn locate(&self) -> Option<PathBuf> {
        crate::locate::locate_program(&self.program())
    }

    /// Arguments for a text-only conversation turn at `level`, or `None` when
    /// this adapter has no mapping for it (Extended, in PR A). The run reads
    /// only its own empty directory, `scratch`.
    ///
    /// Restricted can neither write, run a command, fetch a URL nor use memory.
    /// Auto can write under `scratch`, and a shell request goes to the judge
    /// (`--assisted-approval`). Git push is denied by rule. Full passes
    /// `--allow-all`, the user's per-turn choice.
    pub fn conversation_args(
        mode: &ResolvedMode,
        prompt: &str,
        usage_file: &Path,
        scratch: &Path,
        credit_cap: bool,
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        let mut args = base_args(prompt, usage_file, scratch, mode.tier, credit_cap);
        args.extend(chat_level_flags(mode, scratch, cli_guard)?);
        Some(args)
    }

    /// Arguments for one long-lived `copilot --acp` session at `mode`'s level, or `None` for Full
    /// and Extended, which have no session profile. Prompts travel over ACP, so there is no prompt
    /// argument. `scratch` is the folder Auto writes in, so it must be the directory the session
    /// launches in. `--assisted-approval` is omitted because `copilot --acp` rejects it; Auto
    /// enables Assisted mode over ACP via `session/set_config_option` (`allow_all` = `auto`).
    pub fn args_for_session(
        mode: &ResolvedMode,
        scratch: &Path,
        cli_guard: &CliGuardProjection,
    ) -> Option<Vec<String>> {
        let mut args = vec!["--acp".to_owned()];
        args.extend(common_run_flags(mode.tier));
        match mode.tier {
            PermissionLevel::Restricted => args.extend(restricted_flags()),
            PermissionLevel::Auto => args.extend(conversation_auto_tool_flags(scratch, cli_guard)),
            PermissionLevel::Extended | PermissionLevel::Full => return None,
        }
        args.extend(mode.flags.iter().map(|flag| (*flag).to_owned()));
        Some(args)
    }

    /// Arguments for a task run in `worktree` at `level`. Every level writes only
    /// under the worktree and has no URL or memory tool. Restricted has no shell.
    /// Extended allows shell only for read-only git commands, and an unmatched
    /// shell request is denied in `-p` with no judge. Auto sends a shell request
    /// with no allow rule to the judge, and denies `git push`, `git remote`, `git credential`
    /// and `git config` by rule. Full passes
    /// `--allow-all`, the user's per-task choice.
    ///
    /// A worker that owns its pull request (`task`) swaps `git push` for the merge and
    /// force-push rules, and those hold at Full too (DPES-1108).
    ///
    /// `agent`, when given, adds its plugin dir and runs it as the workflow
    /// agent at every level.
    #[allow(clippy::too_many_arguments)]
    pub fn task_args(
        objective: &str,
        usage_file: &Path,
        worktree: &Path,
        level: PermissionLevel,
        credit_cap: bool,
        agent: Option<&WorkflowAgent>,
        cli_guard: &CliGuardProjection,
        task: TaskFlags,
        external: &[McpServerRecord],
    ) -> Vec<String> {
        let write_rule = format!("write({}/**)", path_text(worktree));
        let flags = match level {
            PermissionLevel::Restricted => {
                let mut flags = pairs(&[
                    ("--allow-tool", "read"),
                    ("--allow-tool", write_rule.as_str()),
                ]);
                flags.extend(pairs(&[
                    ("--deny-tool", "shell"),
                    ("--deny-tool", "url"),
                    ("--deny-tool", "memory"),
                ]));
                flags
            }
            PermissionLevel::Extended => pairs(&[
                ("--allow-tool", "read"),
                ("--allow-tool", write_rule.as_str()),
                ("--allow-tool", "shell(git status)"),
                ("--allow-tool", "shell(git diff)"),
                ("--allow-tool", "shell(git log)"),
                ("--allow-tool", "shell(git show)"),
                ("--deny-tool", "url"),
                ("--deny-tool", "memory"),
            ]),
            PermissionLevel::Auto => {
                let mut flags = auto_flags(worktree, cli_guard, task);
                flags.extend(pairs(&[
                    ("--deny-tool", "shell(git remote)"),
                    ("--deny-tool", "shell(git credential)"),
                    ("--deny-tool", "shell(git config)"),
                ]));
                flags
            }
            PermissionLevel::Full => {
                let mut flags = vec!["--allow-all".to_owned()];
                if task.owns_pull_request || task.babysit {
                    for rule in OWNER_SHELL_DENIALS {
                        flags.extend(["--deny-tool".to_owned(), rule.to_owned()]);
                    }
                }
                if task.babysit {
                    flags.extend(pairs(&[("--deny-tool", "shell(git push)")]));
                }
                for cli in &cli_guard.denied_clis {
                    flags.extend(["--deny-tool".to_owned(), format!("shell({cli}:*)")]);
                }
                flags
            }
        };
        let mut args = base_args(objective, usage_file, worktree, level, credit_cap);
        args.extend(flags);
        args.extend(Self::mcp_args(None, external));
        if let Some(agent) = agent {
            let plugin_dir = path_text(&agent.plugin_dir);
            args.extend(pairs(&[
                ("--add-dir", plugin_dir.as_str()),
                ("--agent", COPILOT_AGENT_ID),
            ]));
        }
        args
    }

    /// The flags for a catalog-validated model and effort. Fusion uses a routing tier instead
    /// of reasoning effort. A run with no choice keeps the user's Copilot settings.
    pub fn selection_args(model: Option<&str>, effort: Option<&str>) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(model) = model {
            args.extend(["--model".to_owned(), model.to_owned()]);
        }
        if model == Some(FUSION_MODEL) {
            args.extend([
                FUSION_TIER_FLAG.to_owned(),
                effort.unwrap_or(DEFAULT_FUSION_TIER).to_owned(),
            ]);
        } else if let Some(effort) = effort {
            args.extend(["--reasoning-effort".to_owned(), effort.to_owned()]);
        }
        args
    }

    /// The flags that give a run its MCP servers: the server config and one allow rule per tool
    /// or server, because `-p` denies any tool no rule allows. Empty when there are no servers.
    pub fn mcp_args(internal: Option<&McpWiring>, external: &[McpServerRecord]) -> Vec<String> {
        let Some(config) = copilot_mcp_config_json(internal, external) else {
            return Vec::new();
        };
        let mut args = vec!["--additional-mcp-config".to_owned(), config];
        for rule in copilot_mcp_allow_rules(internal, external) {
            args.extend(["--allow-tool".to_owned(), rule]);
        }
        args
    }

    /// The Restricted conversation arguments plus the model of the explicit sign-in check.
    pub fn sign_in_check_args(usage_file: &Path, scratch: &Path, credit_cap: bool) -> Vec<String> {
        let mut args = base_args(
            SIGN_IN_PROMPT,
            usage_file,
            scratch,
            PermissionLevel::Restricted,
            credit_cap,
        );
        args.extend(restricted_flags());
        args.extend(["--model".to_owned(), SIGN_IN_MODEL.to_owned()]);
        args
    }

    /// Launches `request` through the supervisor. `run` (when given) lives as
    /// long as the handle.
    pub async fn spawn_run(
        &self,
        request: AgentLaunchRequest,
        run: Option<CopilotRun>,
    ) -> Result<Box<dyn AgentHandle>> {
        Ok(Box::new(spawn_copilot_handle(request, run)?))
    }

    /// Runs the one explicit sign-in check: one call on [`SIGN_IN_MODEL`] in a
    /// fresh run directory under `parent`, bounded by `limit`. The result says
    /// what the call established, plus the usage it reported. A check that
    /// cannot run returns an unrecorded [`SignInRecord::refused`].
    pub async fn sign_in_check(
        &self,
        parent: &Path,
        limit: Duration,
        credit_cap: bool,
    ) -> SignInRecord {
        let Some(program) = self.locate() else {
            return SignInRecord::refused(format!("the {COPILOT_AGENT} executable was not found"));
        };
        if let Err(error) = self.detect().await {
            return SignInRecord::refused(error.to_string());
        }
        let run = match CopilotRun::create(parent) {
            Ok(run) => run,
            Err(error) => {
                return SignInRecord::refused(format!(
                    "the check's run directory could not be created: {error}"
                ))
            }
        };
        let usage_file = run.usage_file();
        let working_dir = run.cwd();
        let args = Self::sign_in_check_args(&usage_file, &working_dir, credit_cap);
        use crate::cli_compat::{CompatibilityCache, CompatibilityError, Executable};
        let Ok(executable) = Executable::read(&program) else {
            return SignInRecord::refused(CompatibilityError::Unconfirmed.to_string());
        };
        let help = CompatibilityCache::default()
            .help(COPILOT_AGENT, &program, &executable, VERSION_TIMEOUT)
            .await;
        if let Err(error) = help
            .ok_or(CompatibilityError::Unconfirmed)
            .and_then(|help| help.check(COPILOT_AGENT, &args))
        {
            return SignInRecord::refused(error.to_string());
        }
        let request = AgentLaunchRequest {
            git_guard: orchestrator_runtime::GitGuard::None,
            program,
            args,
            working_dir,
        };
        let mut handle = match spawn_copilot_handle(request, Some(run)) {
            Ok(handle) => handle,
            Err(error) => return SignInRecord::refused(error.to_string()),
        };
        let now = crate::copilot_sign_in::now_ms();
        let waited = tokio::time::timeout(limit, handle.wait()).await;
        let warning = handle.warning();
        let mut record = match waited {
            Ok(Ok(exit)) => record_for_exit(&exit, warning, now),
            Ok(Err(error)) => SignInRecord::failed(error.to_string()),
            Err(_) => {
                let _ = handle.cancel().await;
                SignInRecord::failed("the sign-in check timed out".to_owned())
            }
        };
        let usage = read_usage(&usage_file);
        record.premium_requests = usage.as_ref().and_then(|usage| usage.premium_requests);
        record.ai_credits = usage.as_ref().and_then(|usage| usage.ai_credits);
        record
    }
}

/// Launches `request` through the supervisor. `run` (when given) lives as long
/// as the handle.
fn spawn_copilot_handle(
    request: AgentLaunchRequest,
    run: Option<CopilotRun>,
) -> Result<CopilotHandle> {
    let usage_pending = run.is_some() && !is_resumed_args(&request.args);
    let sup = ChildSupervisor::launch(&LaunchRequest {
        git_guard: request.git_guard,
        program: request.program,
        args: request.args,
        working_dir: request.working_dir,
        // The shared baseline only: Copilot takes no provider variable.
        env_names: Vec::new(),
    })?;
    Ok(CopilotHandle {
        sup,
        parser: CopilotParser::new(),
        cancelled: false,
        code: None,
        exited: false,
        usage_pending,
        run,
    })
}

/// True when the CLI arguments resume an existing Copilot session rather than
/// starting a fresh run. Resumed runs keep their existing accounting and do not
/// emit receipts from `--usage-output-file`.
fn is_resumed_args(args: &[String]) -> bool {
    args.iter()
        .any(|arg| arg == "--resume" || arg.starts_with("--resume=") || arg == "--continue")
}

/// Argument pairs in order: each flag followed by its value.
fn pairs(items: &[(&str, &str)]) -> Vec<String> {
    items
        .iter()
        .flat_map(|(flag, value)| [(*flag).to_owned(), (*value).to_owned()])
        .collect()
}

/// Flags every run carries below Full: the CLI reads no user instructions, starts no built-in MCP
/// server and gets no temp directory. Full keeps the user's own settings, as chosen per turn.
fn common_run_flags(level: PermissionLevel) -> Vec<String> {
    let keeps_restrictions = level != PermissionLevel::Full;
    let mut args: Vec<String> = ["--log-level", "none", "--no-auto-update", "--no-ask-user"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    if keeps_restrictions {
        args.push("--no-custom-instructions".to_owned());
    }
    args.push("--disable-builtin-mcps".to_owned());
    if keeps_restrictions {
        args.push("--disallow-temp-dir".to_owned());
    }
    args
}

/// The tier and work-mode flags of a chat run. One-shot turns and sessions share them.
fn chat_level_flags(
    mode: &ResolvedMode,
    scratch: &Path,
    cli_guard: &CliGuardProjection,
) -> Option<Vec<String>> {
    let mut flags = match mode.tier {
        PermissionLevel::Restricted => restricted_flags(),
        PermissionLevel::Auto => conversation_auto_flags(scratch, cli_guard),
        PermissionLevel::Full => vec!["--allow-all".to_owned()],
        PermissionLevel::Extended => return None,
    };
    flags.extend(mode.flags.iter().map(|flag| (*flag).to_owned()));
    Some(flags)
}

/// The Restricted flags for a conversation turn: read only, no write, shell,
/// URL or memory tool.
fn restricted_flags() -> Vec<String> {
    pairs(&[
        ("--allow-tool", "read"),
        ("--deny-tool", "write"),
        ("--deny-tool", "shell"),
        ("--deny-tool", "url"),
        ("--deny-tool", "memory"),
    ])
}

/// The Auto flags for a conversation turn. Reads, fetches a URL, and writes only under `scratch`.
/// A shell request with no allow rule goes to the judge. A `git push` shell command is denied by
/// rule. A task at Auto keeps the URL deny (see [`auto_flags`]).
fn conversation_auto_flags(scratch: &Path, cli_guard: &CliGuardProjection) -> Vec<String> {
    let mut args = vec!["--assisted-approval".to_owned()];
    args.extend(conversation_auto_tool_flags(scratch, cli_guard));
    args
}

/// The Auto allow/deny tool rules shared by one-shot chat turns and ACP sessions.
fn conversation_auto_tool_flags(scratch: &Path, cli_guard: &CliGuardProjection) -> Vec<String> {
    let write_rule = format!("write({}/**)", path_text(scratch));
    let mut args = pairs(&[
        ("--allow-tool", "read"),
        ("--allow-tool", write_rule.as_str()),
        ("--deny-tool", "memory"),
        ("--deny-tool", "shell(git push)"),
        ("--deny-tool", "shell(gh pr merge)"),
    ]);
    for cli in &cli_guard.denied_clis {
        args.push("--deny-tool".to_owned());
        args.push(format!("shell({cli}:*)"));
    }
    for cli in &cli_guard.allowed_clis {
        args.push("--allow-tool".to_owned());
        args.push(format!("shell({cli}:*)"));
    }
    args
}

/// What an owner of its pull request may not run: a merge, and a push that rewrites or deletes
/// history. Copilot matches a `shell(...)` rule against the command's leading words, so a force
/// flag placed after the remote, and `gh api` merges, cannot be named here; detection covers them.
const OWNER_SHELL_DENIALS: [&str; 5] = [
    "shell(gh pr merge)",
    "shell(git push --force)",
    "shell(git push -f)",
    "shell(git push --mirror)",
    "shell(git push --delete)",
];

/// The Auto flags for a task run. A task writes its result, so it gets no web access even at
/// Auto: the URL deny is kept here, and the chat set ([`conversation_auto_flags`]) drops it.
/// A worker that owns its pull request may push, so it loses the `git push` denial.
fn auto_flags(scratch: &Path, cli_guard: &CliGuardProjection, task: TaskFlags) -> Vec<String> {
    let write_rule = format!("write({}/**)", path_text(scratch));
    let mut args = vec!["--assisted-approval".to_owned()];
    args.extend(pairs(&[
        ("--allow-tool", "read"),
        ("--allow-tool", write_rule.as_str()),
        ("--deny-tool", "url"),
        ("--deny-tool", "memory"),
    ]));
    if task.owns_pull_request || task.babysit {
        for rule in OWNER_SHELL_DENIALS {
            args.extend(["--deny-tool".to_owned(), rule.to_owned()]);
        }
    }
    if !task.owns_pull_request {
        args.extend(pairs(&[("--deny-tool", "shell(git push)")]));
    }
    for cli in &cli_guard.denied_clis {
        args.push("--deny-tool".to_owned());
        args.push(format!("shell({cli}:*)"));
    }
    for cli in &cli_guard.allowed_clis {
        args.push("--allow-tool".to_owned());
        args.push(format!("shell({cli}:*)"));
    }
    args
}

/// The arguments every run shares. The prompt is one argument. Each
/// variadic `--allow-tool` and `--deny-tool` value list is followed by a flag,
/// so no tool name can be read as a positional argument.
///
/// Full drops `--no-custom-instructions` and `--disallow-temp-dir`, because
/// its user chose to load the user's own instructions and temp dir. Every other
/// level keeps both.
///
/// User hooks: the CLI also runs the user's own Copilot hooks from
/// `~/.copilot` during every run, as it does when the user runs Copilot by
/// hand. They are the user's commands under the user's account. The daemon
/// does not disable them, because the CLI has no flag for that and moving
/// `COPILOT_HOME` would break the stored login. A hook error shows as a warning
/// (see `copilot_parser`). Decision recorded in the PR.
fn base_args(
    prompt: &str,
    usage_file: &Path,
    cwd: &Path,
    level: PermissionLevel,
    credit_cap: bool,
) -> Vec<String> {
    let mut args = vec![format!("--prompt={prompt}")];
    args.extend(["--output-format", "json"].map(str::to_owned));
    args.extend(common_run_flags(level));
    args.push("--usage-output-file".to_owned());
    args.push(path_text(usage_file));
    args.extend(["-C".to_owned(), path_text(cwd)]);
    if credit_cap {
        args.extend(["--max-ai-credits".to_owned(), AI_CREDIT_CAP.to_owned()]);
    }
    args
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

struct CopilotHandle {
    sup: ChildSupervisor,
    parser: CopilotParser,
    cancelled: bool,
    /// Last observed process exit code, if any.
    code: Option<i32>,
    /// True once `SessionExited` has been emitted.
    exited: bool,
    /// True when the run's usage file should be read once the process has stopped: after an
    /// observed exit, or after a cancel, which stops the process before it returns. False for
    /// resumed runs, runs without a `CopilotRun`, or after the file was read.
    usage_pending: bool,
    /// Declared last, so the child is stopped before its directory is removed.
    run: Option<CopilotRun>,
}

#[async_trait]
impl AgentHandle for CopilotHandle {
    fn pid(&self) -> u32 {
        self.sup.pid()
    }
    fn run_marker(&self) -> Option<RunMarker> {
        Some(self.sup.run_marker())
    }

    fn try_exited(&self) -> std::io::Result<bool> {
        self.sup.try_exited()
    }

    async fn next_event(&mut self) -> Result<Option<AgentEvent>> {
        if let Some(event) = self.parser.take_pending() {
            return Ok(Some(event));
        }
        loop {
            match self.sup.next_event().await {
                Some(SupervisionEvent::StdoutLine(line)) => {
                    if let Some(event) = self.parser.feed(&line) {
                        return Ok(Some(event));
                    }
                }
                // Stderr is surfaced as its own event and never fails the protocol.
                Some(SupervisionEvent::StderrLine(line)) => {
                    return Ok(Some(AgentEvent::StderrLine {
                        text: StderrText(line),
                    }));
                }
                Some(SupervisionEvent::Exited { code, .. }) => {
                    self.code = code;
                    self.exited = true;
                    return Ok(Some(AgentEvent::SessionExited { exit_code: code }));
                }
                None => return Ok(None),
            }
        }
    }

    fn take_usage(&mut self) -> Vec<UsageReport> {
        // A cancel returns once the process is stopped, so its usage file is final by then.
        if !(self.exited || self.cancelled) || !self.usage_pending {
            return Vec::new();
        }
        self.usage_pending = false;
        let Some(run) = self.run.as_ref() else {
            return Vec::new();
        };
        read_usage(&run.usage_file())
            .map(|usage| usage.to_reports())
            .unwrap_or_default()
    }

    async fn cancel(&mut self) -> Result<()> {
        // A natural exit already observed is terminal; do not relabel it.
        if self.cancelled || self.exited {
            return Ok(());
        }
        self.cancelled = true;
        self.sup.cancel().await;
        Ok(())
    }

    async fn wait(&mut self) -> Result<AgentExit> {
        if self.exited {
            return Ok(self.outcome());
        }
        while let Some(event) = self.next_event().await? {
            if matches!(event, AgentEvent::SessionExited { .. }) {
                return Ok(self.outcome());
            }
        }
        Err(SupervisorError::NoExit.into())
    }
}

impl CopilotHandle {
    fn outcome(&self) -> AgentExit {
        terminal_outcome(self.cancelled, self.code, &self.parser)
    }
}

impl CopilotHandle {
    /// The sanitized error a hook reported during the run, if any. Shown as a
    /// warning when the run completed.
    fn warning(&self) -> Option<String> {
        self.parser.warning().map(str::to_owned)
    }
}

fn terminal_outcome(cancelled: bool, code: Option<i32>, parser: &CopilotParser) -> AgentExit {
    let last_message = parser.last_message().map(str::to_owned);
    if cancelled {
        return AgentExit::Cancelled { code, last_message };
    }
    if let Some(exit_code) = code.filter(|code| *code != 0) {
        let reason = match parser.failure() {
            Some(failure) => format!("agent exited with code {exit_code}; {failure}"),
            None => format!("agent exited with code {exit_code}"),
        };
        return AgentExit::Failed {
            code: Some(exit_code),
            reason: Some(reason),
        };
    }
    if parser.completed() {
        return AgentExit::Completed { code, last_message };
    }
    AgentExit::Failed {
        code,
        reason: Some(
            parser
                .failure()
                .unwrap_or_else(|| "the Copilot run ended without a result".to_owned()),
        ),
    }
}

#[async_trait]
impl AgentAdapter for CopilotAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::GithubCopilot
    }

    /// Checks that the executable exists and responds to a metadata probe.
    async fn detect(&self) -> Result<AgentCapabilities> {
        let program = self
            .locate()
            .ok_or_else(|| AgentError::NotFound(self.program().to_string_lossy().into_owned()))?;
        probe_version(&program, VERSION_TIMEOUT)
            .await
            .map_err(AgentError::Unavailable)?;
        Ok(self.capabilities())
    }

    async fn spawn(&self, request: AgentLaunchRequest) -> Result<Box<dyn AgentHandle>> {
        self.spawn_run(request, None).await
    }
}

impl RoutableAdapter for CopilotAdapter {
    fn capabilities(&self) -> AgentCapabilities {
        AgentCapabilities {
            streaming: true, // CopilotHandle::next_event feeds stdout to CopilotParser::feed.
            interactive_input: false, // AgentHandle exposes no input method.
            structured_output: true, // `--output-format json` is JSONL (copilot_parser.rs).
            cancellation: true, // CopilotHandle::cancel calls ChildSupervisor::cancel.
            session_resumption: false, // `--resume` and `--continue` are never passed.
            approvals: false, // Prompts are denied with `--no-ask-user` and deny rules.
            model_selection: true, // `selection_args` passes `--model` and `--reasoning-effort`.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_args_pass_the_server_config_and_one_allow_rule_per_tool() {
        let wiring = McpWiring {
            command: "/bin/daemon".into(),
            args: vec!["--mcp-relay".into()],
            env: vec![("MCAO_MCP_SECRET".into(), "abc".into())],
            propose: false,
        };
        assert_eq!(
            CopilotAdapter::mcp_args(Some(&wiring), &[]),
            vec![
                "--additional-mcp-config".to_owned(),
                copilot_mcp_config_json(Some(&wiring), &[]).unwrap(),
                "--allow-tool".to_owned(),
                "mcao(task_detail)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(session_events)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(task_report)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(tasks_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(projects_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(workstreams_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(reports_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(pulls_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(conversation_messages)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(pending_attention)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(recent_proposals)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(knowledge_list)".to_owned(),
                "--allow-tool".to_owned(),
                "mcao(knowledge_get)".to_owned(),
            ]
        );
    }

    #[test]
    fn task_args_run_external_servers_at_auto_and_full() {
        use orchestrator_core::mcp_server::{McpServerScope, McpTransport};
        let server = McpServerRecord {
            id: "id-jira".to_owned(),
            name: "jira".to_owned(),
            transport: McpTransport::Stdio {
                command: "/bin/jira".to_owned(),
                args: Vec::new(),
                env: Vec::new(),
            },
            scope: McpServerScope::Machine,
            enabled: true,
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        for level in [PermissionLevel::Auto, PermissionLevel::Full] {
            let argv = CopilotAdapter::task_args(
                "do it",
                Path::new("usage.json"),
                Path::new("worktree"),
                level,
                false,
                None,
                &CliGuardProjection::default(),
                TaskFlags::default(),
                std::slice::from_ref(&server),
            );
            assert!(
                argv.contains(&"--additional-mcp-config".to_owned()),
                "{level:?}"
            );
            assert!(
                argv.windows(2)
                    .any(|pair| pair[0] == "--allow-tool" && pair[1] == "jira"),
                "{level:?}"
            );
        }
    }

    #[test]
    fn the_first_line_of_the_version_output_is_the_version() {
        assert_eq!(
            parse_copilot_version("GitHub Copilot CLI 1.0.109."),
            Some("1.0.109".to_owned())
        );
        assert_eq!(
            parse_copilot_version("Copilot 1.0.108"),
            Some("1.0.108".to_owned())
        );
        assert_eq!(parse_copilot_version("no digits here"), None);
        assert_eq!(parse_copilot_version("GitHub Copilot CLI 1.0.1x9."), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_timed_out_fusion_probe_is_unconfirmed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("copilot");
        std::fs::write(&program, "#!/bin/sh\nexec sleep 30\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            supports_fusion(&program, Duration::from_millis(20)).await,
            None
        );
    }

    #[test]
    fn copilot_session_argv_per_level_is_exact() {
        use crate::modes::{resolve, ModeRequest};
        let scratch = Path::new("/scratch");
        let mode = |level| resolve(COPILOT_AGENT, &ModeRequest::Legacy(level)).unwrap();
        let guard = CliGuardProjection {
            denied_clis: vec!["gh".to_owned()],
            ..Default::default()
        };
        let session = |level| CopilotAdapter::args_for_session(&mode(level), scratch, &guard);
        let base = [
            "--acp",
            "--log-level",
            "none",
            "--no-auto-update",
            "--no-ask-user",
            "--no-custom-instructions",
            "--disable-builtin-mcps",
            "--disallow-temp-dir",
        ];
        assert_eq!(
            session(PermissionLevel::Restricted).unwrap(),
            [
                &base[..],
                &[
                    "--allow-tool",
                    "read",
                    "--deny-tool",
                    "write",
                    "--deny-tool",
                    "shell",
                    "--deny-tool",
                    "url",
                    "--deny-tool",
                    "memory",
                ],
            ]
            .concat()
        );
        assert_eq!(
            session(PermissionLevel::Auto).unwrap(),
            [
                &base[..],
                &[
                    "--allow-tool",
                    "read",
                    "--allow-tool",
                    "write(/scratch/**)",
                    "--deny-tool",
                    "memory",
                    "--deny-tool",
                    "shell(git push)",
                    "--deny-tool",
                    "shell(gh pr merge)",
                    "--deny-tool",
                    "shell(gh:*)",
                ],
            ]
            .concat()
        );
        assert_eq!(session(PermissionLevel::Full), None);
        // Extended has no mode to resolve, so its `None` is checked on a hand-built mode.
        let extended = ResolvedMode {
            tier: PermissionLevel::Extended,
            profile: String::new(),
            permission: "default",
            flags: Vec::new(),
        };
        assert_eq!(
            CopilotAdapter::args_for_session(&extended, scratch, &CliGuardProjection::default()),
            None
        );
    }
}
