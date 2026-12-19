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

## Pull request watch

A landing pass runs on a background thread every two seconds. Each pass does three things, in order:

1. It checks the pull requests that agents report. A reported pull request is adopted only when it matches the task's branch, base, and commit (see [Tasks](tasks.md#task-states)). An adopted pull request is then watched like one you opened by hand.
2. It ends the waits whose pull request merged or closed while the task waited for something else.
3. It reads the watched pull requests: the ones you open by hand for finished tasks, the ones an agent opened that are still open, and the pushed branch of an implement task that has none of these yet. Reads run every two minutes while a pull request is open and every ten minutes when none is. A read pass makes at most twenty GitHub calls, and the adoption check at most five claims. A failing read backs off, up to fifteen minutes. A rate limit pauses every GitHub caller.

A watched pull request's own lifecycle moves apart from its task's. It is `active` while MCAO reads it, `capped` once a resume cap stops it until you answer, `stopped` once you stop it by hand, and `ended` once the pull request merges or closes. Stopping a watch leaves the task's own state untouched.

The watch never opens, closes, comments on, or merges a pull request. A merge ends the task's wait in success and returns its worktree to the pool. A close ends the wait in failure and asks you what to do with the work. The branch of a merged pull request is deleted only when it still points at the merged commit. Nothing else is deleted.

## Pull request events resume the worker

A worker that opened its pull request and ended its turn is parked as waiting. While it waits, a watch pass runs about every two minutes for each such pull request. It reads the checks of the head, whether the head merges, and the review feedback, including the worker's own posts. When it finds a failed check, a conflict, or new review text, it queues one message for the worker and wakes the scheduler. The scheduler then resumes the same agent session through the usual caps and load gate. The agent fixes the listed events, pushes, replies to the comments it addressed, and ends its turn, so it waits again. A merge or a close ends the wait as before. The watch itself never writes to the forge, and it never starts an agent.

Two caps bound those resumes: a failing check resumes the worker at most three times in a row, and a pull request at most ten times in all. At a cap MCAO queues nothing and asks you under Needs your decision. See [Tasks](tasks.md) and [Settings](settings.md#pull-request-resume-caps).

## Automatic wakes and heartbeats

The wake scheduler ticks every two seconds to turn task events, coordinator reports, and periodic checks into wake turns. Beyond running-work checks, Global runs an open-work heartbeat every 15 minutes (configurable) while any task, proposal, question, routed request, or pull request needs attention, and every 60 minutes (configurable) when idle. Each wake runs at the conversation's stored composer selection (`conversations.set_composer`) with the user's standing authority, while recording actor `wake` on proposal approvals and `wake_turn` on created tasks so wake actions remain auditable. Rate caps, `work_paused`, monitoring mode Off, the load gate, `UserWord` cards, and the web-content guard still bound every wake.

### When a request waits for repository approval

Approving `project.register` lets MCAO add the folder you reviewed. The desktop shows **Added** only after the action ran and the daemon's repository list confirms the folder. If the daemon reports the repository is absent, the card says **Not listed**. If the desktop cannot confirm the folder, it says **Registration unconfirmed**. Registration does not mean a worker started or a change passed verification.

Once the approved registration or workstream declaration (`workstream.add_repository`) runs, the daemon records one `action_approved` wake for the proposing conversation. It waits for the proposing turn to end and checks that the repository is still available. If the turn already started the task there, no extra wake is needed. Approving a task directly starts no extra wake either.

The orchestrator gets your original request and steering messages even if they have left recent chat history. It should delegate only the remaining work or ask for clarification. You do not need to repeat the request. Existing permissions, checks and budgets still apply.

The daemon picks up unfinished approvals and pending wakes after a restart. It does not replay registrations completed before the upgrade. A work pause, a spent wake budget or an unavailable agent delays the reply. A failed or empty reply gets one retry if repeating the turn is safe. Stopping a continuation prevents an automatic retry. If monitoring is off, the request has multiple possible origins, the original turn read untrusted content or the daemon cannot safely retry, the conversation tells you what to check or how to continue.

## Provider access

MCAO makes no direct calls to a model provider and has no credential store. The agent CLIs talk to their own providers with your own sign-in.

## What agents can access

Agents run as your OS account, so a permission level hardens what they do but is not a sandbox. See [Permission levels](permission-levels.md). The threat model is in the [security document](security.md).

## Usage numbers

The AI usage display shows estimates from local Claude Code, Codex, and Copilot data, read by a pinned `codeburn` reader. See [Usage ledger](usage-ledger.md) and [codeburn](third-party/codeburn.md).

## Source layout

The engine is a Cargo workspace under `crates/`. The desktop app is in `apps/desktop`. The architecture and crate roles are in the [technical implementation plan](technical-implementation-plan.md).
