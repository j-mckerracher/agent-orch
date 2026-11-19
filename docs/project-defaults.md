# Project defaults

Each project has defaults that apply to its tasks. Edit them on the project page under "Defaults for this project", then click Save project defaults.

## Delivery mode

| Mode | What happens to a finished task |
| --- | --- |
| Review only (`local-only`) | It waits for your review on this machine. Nothing leaves it. |
| Pull request, run checks (`direct-pr`) | It is checked, then offered as a pull request you open yourself. |
| Pull request, full verification (`no-mistakes`) | Like `direct-pr`, but the project needs checks and every one must pass first. |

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

## Merge method

Squash, Merge commit, or Rebase. This is the method used when a pull request is merged.

## Which default a task gets

A task's own choice comes first. A field the task leaves on Inherit takes the first layer that sets it:

1. The task's choice in the New task form.
2. This project's delivery mode and checks, if the project has saved defaults.
3. The machine-wide default, if one is saved. Without one, a task is review only, with no checks.

A project with no saved defaults also lands by the machine-wide default: its pull requests are watched and merged as the machine's delivery mode says, with the default merge method. A project's saved defaults replace the machine-wide default in full, landing included.

A task in the [home directory](#the-home-directory) only reports: an inherited delivery there is ReportOnly with no checks, and an explicit delivery other than ReportOnly, or any verification command, is refused.

The New task form shows the delivery and verification a task would get, and the layer that decides each. The app does not edit the machine-wide default yet; it is saved by the daemon's `settings.set` (`policy_defaults`).

## Remaining

DPES-692 stays In Progress. Two items are not in this slice:

- The pstack playbook toggle (excluded) and agent defaults (deferred).
- Editing the machine-wide layer in the app. It is not in the board text.

## The home directory

The [home directory](settings.md#home-directory) is a project whose tasks run in its folder, with no worktree and nothing to review or land. These defaults do not apply to it, and its tasks take ReportOnly delivery only.

## When the form is locked

The form is read-only if the running daemon was not started by this app. Close the app and reopen it once the daemon has stopped, about a minute after running work finishes.
