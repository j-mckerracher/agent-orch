# Troubleshooting

Find your symptom below. The daemon log is `daemon.log` in the [data directory](configuration.md#data-directory), and it has secrets redacted.

## The app does not connect

The connection strip shows the state: Offline, Connecting..., Disconnected, Daemon unavailable, Authentication failed, or Incompatible version or capability. Click Refresh / reconnect first. If that fails, read the end of `daemon.log`.

### Daemon unavailable

The app could not start the daemon. A release build runs the `orchestrator-daemon` binary bundled beside the app. For a development build, set `AGENT_ORCH_DAEMON_BIN` ([Build from source](build-from-source.md#run-the-desktop-app-in-development)).

### Authentication failed or incompatible version

The app and the running daemon disagree on the token or the version. Quit the app and choose **Stop** if it asks, then reopen it. If you chose **Keep running in the background**, wait about a minute for the idle daemon to exit before reopening.

## A chat gets no reply

The message shows a failure reason. These are the common ones:

| Message | Fix |
| --- | --- |
| Orchestrator runtime unavailable | No agent CLI could be launched. Install one, or set `AGENT_ORCH_*_PROGRAM` ([Configuration](configuration.md#agent-programs)). |
| The chosen agent is not signed in | Sign in to the CLI. For Copilot, run `copilot login`. |
| The orchestrator could not verify the model provider's TLS certificate | If your network inspects TLS, use the approved CA bundle for the process that launches MCAO. For OMP, set `NODE_EXTRA_CA_CERTS` to that bundle before launching MCAO, or choose a different model. Keep TLS verification enabled. |
| The orchestrator took too long to answer | Raise `AGENT_ORCH_CONVERSATION_TIMEOUT_MS`. |
| The orchestrator runtime is not pinned to a version | Add the version to `AGENT_ORCH_CONVERSATION_PINS`. |
| This permission level is not available for chat | Choose another level. Extended is not available for chat. |

## An agent is missing from the picker

The picker lists agents the daemon can launch. Check that the CLI (`codex`, `claude`, or `copilot`) is on `PATH` for the process that started the app. Or point MCAO at it with `AGENT_ORCH_CODEX_PROGRAM`, `AGENT_ORCH_CLAUDE_PROGRAM`, or `AGENT_ORCH_COPILOT_PROGRAM`.

On Windows, background catalog probes run without opening a console window.

## A task fails because the bundled pstack plugin is missing

Every task attempt runs as the pstack workflow agent, which ships inside the app. If an attempt fails with `cannot_start` and says the plugin is missing, this copy of MCAO is incomplete, so reinstall it from [Install](install.md).

## A task stays queued

The scheduler runs at most as many tasks as **Max concurrent workers** allows, and at most **Max workers per repository** in one repository (10 and 10 by default; see [worker limits](settings.md#worker-limits)). Raise them under **Settings > Limits**. New tasks also wait while the machine is over a [load limit](settings.md#machine-load-limits). Raise a limit to 100 to turn that check off.

## A proposed task fails as invalid

The card shows `invalid` with a reason, and the orchestrator's reply repeats it. The reason names the rule that refused the task and the next step, such as the repository to fix. Read it on the card in Review, or in the reply. It stays with the card, so it is still there after a restart.

A task for a repository whose folder is gone is refused when the card is made, and the reason names the repository as `folder (p-xxxxxxxx)`. Fix that repository (see the next section), then propose the task again.

## Repositories show as missing or not a Git repository

Settings > Repositories flags a repository whose folder is gone as "Folder missing" and a folder that is no longer a Git repository as "Not a Git repository". Tasks are refused for those rows. Temporary linked worktrees stay registered in the daemon and are hidden from Settings > Repositories.

To fix a flagged repository:

1. Register the real checkout: enter its path under Manage repositories, or run `agent-orch run --repo <checkout>` from it.
2. Remove the flagged repository in Settings > Repositories, with its Delete action or the bulk "Remove all missing repositories" button.

Removing a repository only archives it. Its task history stays.

## Settings or approvals are locked

The running daemon was not started by this app, so the app cannot approve for it. Quit the app and choose **Stop** if it asks, then reopen it. Or let the running work finish and wait about a minute for the idle daemon to exit.

## A CLI command says the data lock is busy

Another process, such as the daemon, holds the data directory. The CLI waits about 2 seconds. Quit the app (choose **Stop** if it asks) or use a different `--data-dir`.

## The CLI refuses to write under the checkout

The data directory must be outside the repository you run against. Pass a `--data-dir` elsewhere.

## macOS or Windows blocks the first launch

The installers are unsigned. Follow [Install](install.md#first-launch-of-an-unsigned-build).
