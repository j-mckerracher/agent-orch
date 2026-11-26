# Configuration

MCAO is configured with environment variables, a data directory, and the in-app [Settings](settings.md). Nothing needs configuring for a default install.

## Data directory

MCAO keeps its state in one folder. The default is `~/.local/share/agent-orch` on macOS and `%LOCALAPPDATA%\agent-orch` on Windows.

| Path | Contents |
| --- | --- |
| `store.sqlite` | Tasks, conversations, the orchestrator record and settings. Record retention trims it. |
| `worktrees/<repo>-<hash>/<slot>` | Git worktrees for tasks, pooled by the bundled treehouse tool. A slot is reused by a later task once its task is landed or archived. |
| `task-status/` | Status files for each task. Record retention removes the folders of pruned finished tasks. |
| `conversation-scratch/` | Working folders for orchestrator turns and sessions. A turn's folder is removed when the turn ends. A session's folder is removed when the session stops, and leftovers are swept at daemon start. |
| `copilot-runs/` | Working folders for one-shot GitHub Copilot runs, removed when each run ends. |
| `treehouse-home/` | Private home for the treehouse tool, with its `config.toml`. Treehouse never reads your own treehouse config or hooks. |
| `daemon.log` | Daemon output, rotated to `daemon.log.1` at 4 MiB |
| `daemon.token` | Local authentication token. Never share it. |
| `ipc/daemon.sock` | The daemon's local socket (a named pipe on Windows) |
| `config/branch-prefix` | Optional machine-wide task branch prefix |

### Change the data directory

Set `AGENT_ORCH_DATA_DIR` for the desktop app. Pass `--data-dir` to the [command-line client](cli.md) and to `orchestrator-daemon`.

## Record retention

Record retention sets how long conversations, agent activity, decisions and finished tasks are kept, and how large the database may grow. The settings are stored in the database with the other settings, not in environment variables, and you change them on the Storage page of [Settings](settings.md). The `retention` group replaces every field, so a client must send all eleven. A `null` means Forever, Never or Off, depending on the field.

```json
{
  "transcript_days": 90,
  "activity_days": 14,
  "decision_log_days": 180,
  "session_handoffs_keep": 5,
  "brief_versions_keep": 10,
  "finished_task_days": 90,
  "idle_deps_days": 7,
  "idle_worktree_days": 30,
  "database_cap_mb": 250,
  "max_live_sessions": 4,
  "session_idle_minutes": 30
}
```

| Key | Allowed values |
| --- | --- |
| `transcript_days` | `7`, `14`, `30`, `90`, `180`, `365`, or `null` |
| `activity_days` | `7`, `14`, `30`, `90` |
| `decision_log_days` | `30`, `90`, `180`, `365`, or `null` |
| `session_handoffs_keep` | `1`, `5`, `20` |
| `brief_versions_keep` | `1`, `10`, `50` |
| `finished_task_days` | `30`, `90`, `180`, `365`, or `null` |
| `idle_deps_days` | `1`, `7`, `30`, or `null` |
| `idle_worktree_days` | `7`, `30`, `90`, or `null` |
| `database_cap_mb` | `1` to `1000000`, or `null` |
| `max_live_sessions` | `1` to `16` |
| `session_idle_minutes` | `5` to `1440` |

## How variables reach the daemon

The desktop app starts the daemon, and the daemon inherits the app's environment. Set a variable in the environment that starts the app. The daemon exits after about a minute of inactivity, so quit the app and wait before relaunching to apply a change.

## Agent programs

MCAO finds `codex`, `claude`, and `copilot` on `PATH`. Set a variable to use another binary.

| Variable | Overrides |
| --- | --- |
| `AGENT_ORCH_CODEX_PROGRAM` | The Codex CLI |
| `AGENT_ORCH_CLAUDE_PROGRAM` | The Claude Code CLI |
| `AGENT_ORCH_COPILOT_PROGRAM` | The GitHub Copilot CLI |
| `AGENT_ORCH_PI_PROGRAM` | The Pi agent CLI |
| `AGENT_ORCH_GH_PROGRAM` | The `gh` CLI used for pull requests |

## Variables passed to agents

An agent process gets a short allowlist of your environment, not all of it. The allowlist covers `PATH`, `HOME`, locale, temp, proxy, and CA settings, plus the provider's own key variables.

### Forward more variables

List the names, comma separated:

```sh
AGENT_ORCH_ENV_PASSTHROUGH=MY_TOOLCHAIN_VAR,ANOTHER_VAR
```

Names that start with `AGENT_ORCH_` are never forwarded. Only names are logged, never values.

## Chat behavior

| Variable | Effect |
| --- | --- |
| `AGENT_ORCH_CONVERSATION_AGENT` | Restrict chat to `codex`, `claude-code`, or `github-copilot` |
| `AGENT_ORCH_CONVERSATION_MODEL` | Default model for chat |
| `AGENT_ORCH_CONVERSATION_EFFORT` | Default reasoning effort for chat |
| `AGENT_ORCH_CONVERSATION_PINS` | Extra trusted CLI versions, such as `codex@0.200.0,claude-code@2.2.0` |
| `AGENT_ORCH_CONVERSATION_TIMEOUT_MS` | Chat turn inactivity timeout in milliseconds (resets on agent activity). Default 180000, range 100 to 600000. |
| `AGENT_ORCH_COPILOT_CREDIT_CAP` | Set to `1` to pass `--max-ai-credits 30` to Copilot |

Version pins only control the chat's unverified-version warning. The daemon checks the installed CLI's command options for the requested operation and permission level. It does not send a prompt to check compatibility.

Direct task submissions check the installed CLI before queueing work. If the check refuses the submission, the daemon log names the missing option or says that the check could not confirm compatibility. The executor checks again before launch. If the CLI changed while the task was queued, the attempt records the refusal without starting the agent.

## Diagnostics

Set `AGENT_ORCH_TRACE_REQUESTS` to any value to log one line per daemon request to `daemon.log`. It records the method, request ID, duration, and outcome, never parameters or results.

## Development only

`AGENT_ORCH_DAEMON_BIN` names the daemon for a debug desktop build. `AGENT_ORCH_CODEBURN_BIN` names the usage reader in debug builds. `AGENT_ORCH_TREEHOUSE_PROGRAM` names the worktree tool in debug builds; without it, a debug build looks on `PATH`. Release builds ignore all three. See [Build from source](build-from-source.md) and [treehouse](third-party/treehouse.md).
