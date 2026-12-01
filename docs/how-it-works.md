# How it works

You only need this page to debug a problem or to understand what MCAO touches on your machine.

## The pieces

| Piece | Role |
| --- | --- |
| Desktop app | A Tauri window with a React frontend. It starts the daemon on demand and never stops it. |
| Daemon (`orchestrator-daemon`) | Runs agents, schedules tasks, and stores state in SQLite. |
| Agent CLIs | `codex`, `claude`, and `copilot`, started as child processes. |
| CLI client (`orchestrator-cli`) | Runs one Codex task without the daemon. See [Command-line client](cli.md). |

## How the app talks to the daemon

The app uses JSON-RPC 2.0 over a local socket (`ipc/daemon.sock`) or a named pipe on Windows. Each connection starts with a handshake that checks the token in `daemon.token`. Closing the window does not stop agent work.

## What a task touches

Each task gets its own worktree and its own branch. The worktrees come from a pool that the bundled [treehouse](third-party/treehouse.md) tool keeps under `worktrees/`. A pool slot goes back to the pool when its task is landed or archived, and the next task reuses it at the commit it needs. Your primary checkout is read-only to MCAO. A candidate is only delivered after the steps its delivery mode requires. A folder that is not a Git repository has no worktree and stays report-only.

## Pull request watch

A landing pass runs on a background thread every two seconds. Each pass does three things, in order:

1. It checks the pull requests that agents report. A reported pull request is adopted only when it matches the task's branch, base, and commit (see [Tasks](tasks.md#task-states)). An adopted pull request is then watched like one you opened by hand.
2. It ends the waits whose pull request merged or closed while the task waited for something else.
3. It reads the watched pull requests: the ones you open by hand for finished tasks, and the ones an agent opened and that the task is still waiting for, or running again for. Reads run every two minutes while a pull request is open and every ten minutes when none is. A read pass makes at most twenty GitHub calls, and the adoption check at most five claims. A failing read backs off, up to fifteen minutes. A rate limit pauses every GitHub caller.

The watch never opens, closes, comments on, or merges a pull request. A merge ends the task's wait in success and returns its worktree to the pool. A close ends the wait in failure and asks you what to do with the work. The branch of a merged pull request is deleted only when it still points at the merged commit. Nothing else is deleted.

## Pull request events resume the worker

A worker that opened its pull request and ended its turn is parked as waiting. While it waits, a watch pass runs about every two minutes for each such pull request. It reads the checks of the head, whether the head merges, and the review feedback, including the worker's own posts. When it finds a failed check, a conflict, or new review text, it queues one message for the worker and wakes the scheduler. The scheduler then resumes the same agent session through the usual caps and load gate. The agent fixes the listed events, pushes, replies to the comments it addressed, and ends its turn, so it waits again. A merge or a close ends the wait as before. The watch itself never writes to the forge, and it never starts an agent.


Two caps bound those resumes: a failing check resumes the worker at most three times in a row, and a pull request at most ten times in all. At a cap MCAO queues nothing and asks you under Needs your decision. See [Tasks](tasks.md) and [Settings](settings.md#pull-request-resume-caps).

## Provider access

MCAO makes no direct calls to a model provider and has no credential store. The agent CLIs talk to their own providers with your own sign-in.

## What agents can access

Agents run as your OS account, so a permission level hardens what they do but is not a sandbox. See [Permission levels](permission-levels.md). The threat model is in the [security document](security.md).

## Usage numbers

The AI usage display shows estimates from local Claude Code, Codex, and Copilot data, read by a pinned `codeburn` reader. See [Usage ledger](usage-ledger.md) and [codeburn](third-party/codeburn.md).

## Source layout

The engine is a Cargo workspace under `crates/`. The desktop app is in `apps/desktop`. The architecture and crate roles are in the [technical implementation plan](technical-implementation-plan.md).
