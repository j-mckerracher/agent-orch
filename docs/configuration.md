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

The daemon's socket path, `<data directory>/ipc/daemon.sock`, must be at most 107 bytes on Linux and 103 bytes on macOS and other Unix systems. The daemon checks the path when it starts, and the desktop app checks it before it connects. A data directory that makes the path longer is refused with a message that names the cause. The message gives the length and the limit in bytes, and it does not print the path.

### Factory reset

Use [Factory reset in Settings](settings.md#factory-reset) to clear both desktop
preferences and the default daemon profile. For a custom data directory, the
sidecar command below resets only the daemon profile. It does not clear native
desktop or WebView preferences.

Quit MCAO and stop its daemon and command-line runs before using the sidecar.
Run it as your usual account, not with administrator privileges or `sudo`:

```sh
orchestrator-daemon --factory-reset --data-dir /absolute/path/to/agent-orch
```

Reset removes local MCAO settings, records and working files. It refuses when a
task or its owner may still be active, a cloud run has not settled, or an MCAO
worktree cannot be proven safe to remove. If MCAO reports a verification or
conversation recovery record, open MCAO normally so the daemon can reconcile
the processes. Then quit and retry. Only Treehouse can remove an app-pool
worktree, and only when it is idle, clean and merged.

Reset also refuses a profile with SIEM export enabled, outstanding audit
delivery, or a previously allocated SIEM sequence. Draining and disabling an
existing SIEM chain does not make it safe to restart its sequence at zero.

Reset does not remove repositories, manual Treehouse pools, provider sign-ins,
signing keys configured for SIEM, or anything in the cloud. Check standalone
Cloud Work runs in Cloud before resetting. Local receipts cannot tell whether
those runs are still active. The reset profile does not automatically register
projects from your manual Treehouse pools. Register them again if needed.

The IPC directory stays in place for the daemon to manage. Reset removes known
Treehouse state files from the app's pool once Treehouse has removed all of its
worktrees. Unrecognized files and directories are not deleted. Reset does not
erase copies held elsewhere, such as operating-system backups.

When there was a store to archive, the command prints the path to an owner-only
`mcao-audit-reset-<unique>/audit.sqlite` next to the data directory. The archive
preserves audit evidence. It is not a backup of settings, tasks, conversations or worktrees and
cannot restore the app. Copy anything else you need before resetting. If reset
is interrupted during cleanup, retry the same command or start MCAO to finish
the confirmed cleanup. The daemon will not start if that cleanup
is still blocked. A completed reset starts with the usual first-run defaults.
Recovery handles interrupted processes. It does not guarantee recovery after
power loss or disk failure.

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

The desktop app starts the daemon, and the daemon inherits the app's environment. Set a variable in the environment that starts the app. Quitting with **Stop** ends the daemon at once. A daemon left running by **Keep running in the background** exits after about a minute of inactivity, so wait that long before relaunching to apply a change.

## Agent programs

MCAO finds `codex`, `claude`, and `copilot` on `PATH`. Set a variable to use another binary.

| Variable | Overrides |
| --- | --- |
| `AGENT_ORCH_CODEX_PROGRAM` | The Codex CLI |
| `AGENT_ORCH_CLAUDE_PROGRAM` | The Claude Code CLI |
| `AGENT_ORCH_COPILOT_PROGRAM` | The GitHub Copilot CLI |
| `AGENT_ORCH_PI_PROGRAM` | The Pi agent CLI |
| `AGENT_ORCH_GH_PROGRAM` | The `gh` CLI used for pull requests |

## GitHub access

The daemon never stores or asks for a GitHub token. It runs `gh` with the sign-in on this machine, so `gh auth status` decides what it can read. `AGENT_ORCH_GH_PROGRAM` names another `gh` binary. The daemon does not pass `GH_TOKEN` or `GITHUB_TOKEN` to `gh`.

Review feedback needs read access to the repository (its pull requests, reviews, review threads, and comments) and nothing more. The daemon reads each open pull request of a delivered task about every five minutes. A failed read backs off for up to 15 minutes, and a rate limit holds reads until its reset time. Cloud agents do not poll for feedback.

When `gh` is missing, not signed in, or lacks access, Review & Decisions shows the reason on that pull request instead of an empty list. The Review view lists the feedback of the repository chosen in its Repository filter, and of every repository under All repositories.

## Cloud runs

The `cloud.*` daemon methods talk to one motif-mcao-cloud service. They are user-only, so only the desktop app can call them, and they are refused until the daemon is configured. In the app, the **Cloud runs** panel on the **Agents** page submits a run, shows a run's status and log, and cancels a run. It lists only the runs submitted or opened by id in the current session.

In **Workspace**, turn on **Try cloud first** to try a cloud agent before a local agent for eligible implementation tasks proposed by any orchestrator. The switch starts off. The repository must allow cloud tasks, and the worker needs a pushed base commit it can clone through the owner's GitHub connection. Investigations and tasks submitted directly as local stay local. Ordinary GitHub reference runs require Pull Request delivery. Review-only tasks use the local queue for reference-only placement, or an existing permitted source-bundle route for an explicit cloud task. If the cloud cannot take a task and no run may have started, the normal local queue takes over. Changing the switch does not stop tasks already assigned to the cloud.

Release builds ship with no default cloud origin, bucket, target or toolchain profile: set the `AGENT_ORCH_CLOUD_*` variables yourself, and a daemon without `AGENT_ORCH_CLOUD_ORIGIN` reports `cloud.check_sign_in` as `not_configured`. Internal packaged builds opt in with `MCAO_DEV_CLOUD_DEFAULTS=1 npm run package:mac` (or `package:win` from `apps/desktop`), which enables the `dev-cloud-defaults` Cargo feature; such a build sets `AGENT_ORCH_CLOUD_ORIGIN`, `AGENT_ORCH_CLOUD_BUCKET`, `AGENT_ORCH_CLOUD_TARGET` and `AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE` for the daemon when the environment leaves them unset, with the origin and bucket pointing at the development cloud service and the toolchain profile at `standard`. Tag-triggered release builds refuse to run with `MCAO_DEV_CLOUD_DEFAULTS=1`, so a signed release never embeds the development cloud defaults. A value you set replaces the default, and an empty value reads as set, so `AGENT_ORCH_CLOUD_ORIGIN=""` turns the cloud off. The daemon reads these when it starts. A daemon that is already running keeps the values it started with, so to apply a change, quit the app and relaunch it. See [How variables reach the daemon](#how-variables-reach-the-daemon) for how a background daemon exits.

| Variable | Meaning |
| --- | --- |
| `AGENT_ORCH_CLOUD_ORIGIN` | The control API origin: `https://` and a host, with no path. Unset refuses every `cloud.*` call. |
| `AGENT_ORCH_CLOUD_INVOKER` | Optional. The invoker service account that the daemon mints an ID token for, with the origin as its audience. Set, each call mints the token as that account. Unset, each call mints the token from this machine's gcloud sign-in instead. |
| `AGENT_ORCH_GCLOUD` | The `gcloud` program the daemon uses for browser sign-in and, when no invoker is set, to mint the identity token. Unset, the daemon looks for `gcloud` on `PATH` (`gcloud.cmd` on Windows), then in the standard Google Cloud SDK folders. |
| `AGENT_ORCH_CLOUD_BUCKET` | The only storage bucket the daemon accepts in a signed upload or download URL. Unset refuses `cloud.submit`, `cloud.fetch`, `cloud.result_import` and `cloud.review_checkout` before anything is sent, so no run is created. |
| `AGENT_ORCH_CLOUD_TARGET` | The target every cloud run names. Unset or invalid refuses every cloud launch before anything is uploaded. |
| `AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE` | Optional. A set value is the toolchain profile every cloud run names, and an invalid value refuses every cloud launch before anything is uploaded. Unset, the daemon names `large` for a run whose commit has a `Cargo.toml`, `pom.xml`, `build.gradle`, `build.gradle.kts`, `*.csproj` or `*.sln` file, and `standard` otherwise. |
| `AGENT_ORCH_CLOUD_REFERENCE_DEPENDENCIES` | Set to `1` to prepare and upload a separate dependency archive for an explicit cloud task that uses a GitHub reference. The archive uses lockfiles from the pinned commit and goes to the configured cloud bucket. The source upload still contains only the task text. Unset or any other value leaves reference dependency uploads off. This setting does not apply to automatic placement or PR repairs. |
| `AGENT_ORCH_MAO_CLOUD` | The `mao-cloud` program that builds a run's dependency bundle. Unset runs `mao-cloud` from `PATH`. Used only by a run whose commit has a dependency lockfile: `Cargo.lock`, `package-lock.json`, `uv.lock` or `requirements*.txt`. |
| `AGENT_ORCH_MAO_CLOUD_TOOLCHAIN` | The `toolchain.json` of the `mao-cloud` install, passed to `mao-cloud prepare`. Required for a run that has a dependency lockfile: unset refuses that run before anything is uploaded. |
| `AGENT_ORCH_CLOUD_ATTRIBUTION` | `1` makes each cloud run name the home requester and its request id, so the worker writes `Task`, `Requester` and `Correlation-Id` trailers on the commit it returns. Unset or `0` leaves attribution off. Set `1` only after a motif-mcao-cloud controller that accepts those create fields is deployed: an older controller refuses the create. Any other value refuses every cloud launch before anything is uploaded. |
| `AGENT_ORCH_CLOUD_MAX_CONCURRENT_RUNS` | Project tasks the daemon scheduler can run in the cloud at once. Default 1000. Accepts 1 to 10000; any other value stops the daemon from starting. |
| `AGENT_ORCH_CLOUD_MAX_QUEUED_TASKS` | Cloud tasks waiting for a run slot. Default 100000. Accepts 1 to 1000000; any other value stops the daemon from starting. |

Standalone Cloud Work respects the daemon's dispatch pause. Its queue and running capacity come from the controller's shared owner and team limits, which count both repository and standalone runs across clients.

With `AGENT_ORCH_CLOUD_INVOKER` set, the daemon signs in with Application Default Credentials and needs no `gcloud` binary. It reads the file named by `GOOGLE_APPLICATION_CREDENTIALS`, else the file that `gcloud auth application-default login` wrote. Only `authorized_user` credentials work; a `service_account` key file is refused. With it unset, the daemon runs `gcloud auth print-identity-token --quiet` as the sign-in on this machine and reuses the token it prints for five minutes. gcloud refuses `--audiences` for a user account, so that token's audience is gcloud's own client ID, not the origin, and the control service must accept it. A missing or expired sign-in is reported as `cloud_sign_in_required`.

When the desktop shows **Cloud sign-in required**, click **gcloud login** and finish signing in in your browser. The app checks the credentials again when login finishes. If you configured `GOOGLE_APPLICATION_CREDENTIALS` for an invoker, renew that file instead. Browser sign-in updates the default credentials file, not your override.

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
