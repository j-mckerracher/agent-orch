# How it works

You only need this page to debug a problem or to understand what MCAO touches on your machine.

## The pieces

| Piece | Role |
| --- | --- |
| Desktop app | A Tauri window with a React frontend. It starts the daemon on demand, and quitting the app can stop it (see [Quitting](#quitting)). |
| Daemon (`orchestrator-daemon`) | Runs agents, schedules tasks, and stores state in SQLite. |
| Agent CLIs | `codex`, `claude`, and `copilot`, started as child processes. |
| CLI client (`orchestrator-cli`) | Runs one Codex task without the daemon. See [Command-line client](cli.md). |

## How the app talks to the daemon

The app uses JSON-RPC 2.0 over a local socket (`ipc/daemon.sock`) or a named pipe on Windows. Each connection starts with a handshake that checks the token in `daemon.token`. Closing a window only closes its connections, so agent work continues. On Windows, closing the last window is a quit (see below).

## Quitting

Quitting the app (Cmd+Q, the menu or Dock Quit, or closing the last window on Windows) asks first when work is running. The dialog offers three answers:

- **Stop N tasks and quit** is the default. The daemon stops, which ends every agent it started, including detached processes those agents left behind. Each interrupted attempt is marked failed and its worktree is kept. The app waits up to about 30 seconds for the daemon to release its data-directory lock. If the lock is still held, MCAO sends SIGTERM (`TerminateProcess` on Windows) only when the holder is verified to be the daemon this app started. A command-line run or any other holder is never signalled. If the daemon still holds the lock, MCAO stays open and asks again.
- **Keep running in the background** quits the app and leaves the daemon and its agents working. Reopening the app reconnects to them.
- **Cancel** keeps the app open.

The count covers local tasks only. Cloud tasks, and work started from the command line, are not stopped by Stop and keep running.

With no work running, the app quits and the daemon stops without asking. On macOS, closing the last window keeps the app and the daemon running, as before.

A stopped daemon kills each agent's whole process tree. It handles SIGTERM, SIGINT and SIGHUP by stopping cleanly, and logs `daemon_stop`. On Windows the daemon runs with no console, so console control events never reach it; the agents' Job Objects kill their trees when the daemon exits.

This reverses the earlier design, in which quitting never stopped the daemon.

## What a task touches

Each task gets its own worktree and its own branch. The worktrees come from a pool that the bundled [treehouse](third-party/treehouse.md) tool keeps under `worktrees/`. A pool slot goes back to the pool when its task is landed or archived, and the next task reuses it at the commit it needs. Your primary checkout is read-only to MCAO. A candidate is only delivered after the steps its delivery mode requires. A folder that is not a Git repository has no worktree and stays report-only.

## Provider access

MCAO makes no direct calls to a model provider and has no credential store. The agent CLIs talk to their own providers with your own sign-in.

## What agents can access

Agents run as your OS account, so a permission level hardens what they do but is not a sandbox. See [Permission levels](permission-levels.md). The threat model is in the [security document](security.md).

## Usage numbers

The AI usage display shows estimates from local Claude Code, Codex, and Copilot data, read by a pinned `codeburn` reader. See [Usage ledger](usage-ledger.md) and [codeburn](third-party/codeburn.md).

## Source layout

The engine is a Cargo workspace under `crates/`. The desktop app is in `apps/desktop`. The architecture and crate roles are in the [technical implementation plan](technical-implementation-plan.md).
