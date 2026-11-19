# Tasks

A task is one unit of agent work that runs in its own Git worktree and branch. Your primary checkout is not changed while it runs.

## Submit a task

Open a project and use the New task form. Fill in Objective, pick the Agent (`codex` or `claude-code`), and click Submit. The task is queued and starts when the scheduler has capacity.

## Form fields

| Field | Options | Meaning |
| --- | --- | --- |
| Kind | Implement, Investigate | Implement writes code in the worktree. Investigate is read-only research that produces a report. |
| Verification | Inherit, None, Commands | Inherit is the default and takes the project's or machine's checks. With Commands, one command per line runs against the finished work. |
| Delivery | Inherit, ReportOnly, LocalReview, PullRequest | Inherit is the default and takes the project's or machine's delivery. ReportOnly never merges code. LocalReview waits for your authorization. PullRequest pushes a branch and opens a pull request. |
| Autonomy | WorkspaceWrites, ApprovalRequired | WorkspaceWrites lets the agent write inside the worktree. ApprovalRequired needs approval for consequential actions. |
| Max retries, Max repairs | numbers | Bounds on re-running a failed task and repairing a failed verification. |

Parent task and Dependencies are optional task IDs. A task waits until its dependencies finish.

See [Project defaults](project-defaults.md#which-default-a-task-gets) for which layer decides an Inherit field.

## Attach a work item

The New task form can start from a work item. Paste the work item text, a Jira key such as `DPES-673`, or a GitHub issue reference such as `owner/repo#12`, and click Read work item. MCAO shows the source, title, ask, and numbered acceptance criteria. A bare key or reference is recorded as the source and title only; MCAO does not fetch it from Jira or GitHub.

Submit stays disabled until you confirm every acceptance criterion. A criterion marked drafted was drafted by MCAO rather than taken from the work item; confirm it too. Nothing is confirmed for you. Click Discard work item to submit the task without one.

## Tasks from the global orchestrator

A task the global orchestrator proposes joins the "Global tasks" workstream, which is made the first time it is needed. It joins another workstream only when you name that workstream. If it is not clear which project a task belongs to, the task runs in the [home directory](settings.md#home-directory) when you have set one. A task in the home directory runs in that folder itself, not in a worktree, and only reports.

## Task states

A task moves through Created, Queued, Running, and Verifying. It ends as Succeeded, Failed, VerificationFailed, or Canceled. Verifying runs the checks on the candidate and settles to Succeeded or VerificationFailed. Canceling a Verifying task ends it as Canceled at once.

## Machine load

New tasks wait while the machine is busy, and running tasks are never stopped. At most two tasks run at once, and at most two per project. Change the load limits in [Settings](settings.md#machine-load-limits).

## Archive finished tasks

A task that Succeeded, Failed, VerificationFailed, or Canceled can be archived. Archiving hides it from the task lists and from its workstream, and keeps its attempts, sessions, and timeline. Archive one task from its page or from the workstream table, or archive every finished task at once from the Workstreams view. Archived tasks are not restored from the desktop app. A task that is still queued or running cannot be archived.

## Review and retry

Open the task to see attempts, sessions, and the timeline. Click Review candidate when the task has a pending approval. A Failed or VerificationFailed task can be retried from its page.

## Workflow agent

Every task attempt runs as the pstack `workflow-agent` (Codex, Claude Code and GitHub Copilot, at every permission level). MCAO finds the plugin under `~/.claude/plugins`. If it is missing, the attempt records a warning and runs without it.

## Where the work lives

Task worktrees are in `worktrees/` inside the [data directory](configuration.md#data-directory). Task branches start with a prefix, `moa/` by default. See [Project defaults](project-defaults.md#branch-prefix).

## Run a task from the terminal

The [command-line client](cli.md) runs one Codex task without the desktop app.
