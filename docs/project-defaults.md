# Repository defaults

Each repository has defaults that apply to its tasks. Edit them on the repository page's Defaults tab, under "Defaults for this repository", then click Save repository defaults.

## Open a repository's defaults

Use either of these paths:

- Click Repositories in the sidebar, click Open on the repository, then click the Defaults tab.
- Click Settings in the sidebar, choose Repositories, then click Defaults on the repository's row.

On the Repositories page, a filter box appears when more than 10 repositories are registered. It matches the repository name or any part of its path.

## Delivery mode

| Mode | What happens to a finished task |
| --- | --- |
| Review only (`local-only`) | It waits for your review on this machine. Nothing leaves it. |
| Pull request, run checks (`direct-pr`) | It is checked, then offered as a pull request. You open it yourself, except a cloud run's result: you approve it, and the app opens the pull request. |
| Pull request, full verification (`no-mistakes`) | Like `direct-pr`, but the repository needs checks and every one must pass first. |

## Who opens the pull request

On a repository whose delivery is a pull request, an implementation task opens its own pull request when its agent can keep working on it: Claude and Copilot at Auto or Full, and Codex at Full. The agent commits, pushes its branch, opens the pull request, and waits. MCAO watches the pull request and resumes the agent with what needs fixing ([Tasks](tasks.md)). Every other task keeps the old flow, in which MCAO opens the pull request after verification. The rule is not a setting. It does not apply to:

- review-only repositories (`local-only`), which never leave the machine;
- tasks that are not implementation tasks, or whose delivery is not a pull request;
- Codex at Auto, whose agent cannot be resumed at its level, and Restricted, which gives the worker no shell.

The agent never merges and never force-pushes. Its git and `gh` use the GitHub account that is active in `gh` on this machine, not a per-task account.

The gate above, the rules that let the agent push and open its pull request, and the merge and force-push denies land with the worker-owned pull request change (DPES-1108 part A). A build without that change keeps the old flow for every task.

## Base branch

The branch new task worktrees start from. Leave it empty to branch from the current checkout.

## Branch prefix

Task branches start with this prefix. Use letters, digits, `.`, `-`, `_`, and `/`, ending with `/`, up to 64 characters. It cannot start with `orchestrator/`.

Leave it empty to use the machine-wide prefix.

### Machine-wide prefix

Put the prefix on the first line of `config/branch-prefix` in the [data directory](configuration.md#data-directory), for example `team1/`. Without that file it is `moa/`.

## Checks

Checks are commands that must pass before a task is delivered. Enter one per line, up to 8. Each runs without a shell: the program and its arguments are split on spaces, and quotes and variables are not interpreted.

```text
cargo test --locked
npm test
```

When a repository has no saved checks, MCAO detects a default check command from its manifests. The Defaults tab fills it in for a repository that has never been saved, and when you switch to full verification. Nothing is saved until you click Save repository defaults, and you can keep the command, edit it, or add more.

A task's assignment profile decides which checks it runs. `standard` and `high-risk` tasks run all of them, and `docs-only` tasks run none. A `small` task runs only the checks marked focused, or all of them when none is marked. Set the marks with `focused_checks` in `projects.set_defaults`; each must be one of `checks`. A save without `focused_checks` keeps the marks whose checks are still configured.

A `docs-only` task's agent gets the lightweight brief: a short read, edit and read-back loop, with no plan file, sub-tasks or subagents. Every other profile gets the full brief, unchanged. The stored profile alone picks the brief, and the attempt records which template was selected.

## Merge method

Squash, Merge commit, or Rebase. This is the method used when a pull request is merged.

## Agent

The agent that runs a task that names none. Choose Codex, Claude Code, or GitHub Copilot, or leave it on Machine default to use the default provider under [Agent dispatch defaults](settings.md#agent-dispatch-defaults). Other agents cannot run tasks, and the daemon refuses to save them.

## Cloud overflow

**Allow cloud tasks** (`cloud_execution`) is on for repositories that inherit a pull request mode. The stock machine mode is **Pull request, run checks** (`direct-pr`). Saved repository settings stay as they are. Turn cloud tasks off here or under **Settings > Cloud > Repositories**. Choosing **Review only** (`local-only`) keeps cloud tasks off.

**Allow overflow to cloud** lets this repository's queued tasks run in the cloud when this machine is over its limits. The switch is on by default. It does not grant cloud execution: until **Allow cloud tasks** is on, the checkbox stays disabled and says why. The repository also needs a pull request delivery mode, `direct-pr` or `no-mistakes`. A review-only repository (`local-only`) never overflows.

The daemon setting **Overflow to cloud** must be on as well. See [Cloud overflow](cloud-overflow.md) for the rules and for where the operator sees overflow.

## Which default a task gets

A task's own choice comes first. A field the task leaves on Inherit takes the first layer that sets it:

1. The task's choice in the New task form.
2. This repository's delivery mode, checks, and agent, if the repository has saved defaults.
3. For the agent only: the Implement or Investigate role's choice under [Agent dispatch defaults](settings.md#agent-dispatch-defaults), if the repository names none.
4. The machine-wide default. It starts at **Pull request, run checks**, with no checks configured. For the agent, this is the default provider in Settings.

A repository with no saved defaults also lands by the machine-wide default: its pull requests are watched and merged as the machine's delivery mode says, with the default merge method. A repository's saved defaults replace the machine-wide default in full, landing included.

On upgrade, the old machine-wide **Review only** policy changes to **Pull request, run checks** if it had no checks. Any other machine policy stays as saved. Choose **Review only** on a repository's Defaults tab to keep its work on this machine.

A task in the [home directory](#the-home-directory) only reports: an inherited delivery there is ReportOnly with no checks, and an explicit delivery other than ReportOnly, or any verification command, is refused.

A work class that sets an agent counts as the task's own choice.

The daemon refuses to save repository defaults that are invalid, and says which rule failed. It never repeats back the branch prefix you entered.

The New task form shows the delivery, verification, and agent a task would get, and the layer that decides each. The task page shows the delivery, verification, and agent the task was given, under "Effective policy". The app does not edit the machine-wide default yet; it is saved by the daemon's `settings.set` (`policy_defaults`).

## Remaining

DPES-692 stays In Progress. Two items are not in this slice:

- The pstack playbook toggle (excluded).
- Editing the machine-wide layer in the app. It is not in the board text.

## The home directory

The [home directory](settings.md#home-directory) is a repository whose tasks run in its folder, with no worktree and nothing to review or land. These defaults do not apply to it, and its tasks take ReportOnly delivery only.

## When the form is locked

The form is read-only if the running daemon was not started by this app. Quit the app and choose **Stop** if it asks, then reopen it. Or let the running work finish and wait about a minute for the idle daemon to exit.
