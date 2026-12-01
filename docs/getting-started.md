# Getting started

This page takes you from a fresh install to a first chat and a first task. You need MCAO [installed](install.md). MCAO bundles the OMP agent harness, which can chat after you sign in to a model provider inside the app. Tasks cannot run on OMP yet: to run a task you also need `codex`, `claude`, or `copilot` installed and signed in, and the pstack plugin.

## 1. Open the app

MCAO opens on the Orchestrator Workspace. The app starts its local daemon on demand, so there is nothing to launch separately. If the connection strip does not show Connected, see [Troubleshooting](troubleshooting.md#the-app-does-not-connect).

## 2. Register a repository

Open Projects in the sidebar. Enter the absolute path of a Git repository, such as `/path/to/repository`, and click Register. You can also click Add repository under Settings > Repositories.

Treehouse needs no registration. The daemon reads MCAO's own pool and your `~/.treehouse` when it starts and whenever the project list is read, and registers the primary checkout that each treehouse slot was made from. A slot is a temporary worktree that treehouse deletes on return, so it is never a project of its own. A project you remove stays removed.

## 3. Chat with an agent

In the Orchestrator Workspace, pick a target (Global, or a project). Open the **Model settings** chip and choose a **Harness**: OMP, Claude Code, Codex, or GitHub Copilot. With OMP, choose a **Provider** and click **Sign in** in the sign-in panel; the other harnesses use their own CLI's sign-in. The same panel has the model, effort, and permission level controls. Then type a message. See [Chat](chat.md).

## 4. Submit a task

Every task attempt runs as the pstack workflow agent and does not start without it. Open **Settings > Agents** and click **Install pstack plugin** once; it installs through `claude`, `copilot`, or `codex`. See [Install the pstack plugin](install.md#install-the-pstack-plugin).

Open the project, scroll to New task, write an objective, pick an Agent (`codex`, `claude-code`, or `github-copilot`, or leave the Settings default), and click Submit. You can also ask the orchestrator for the work in chat. The task is queued and starts when the scheduler has capacity. See [Tasks](tasks.md).

## 5. Review the result

A finished task keeps its work in a separate worktree and branch. Review it in Review & Decisions, or in the project's task page. The primary checkout is never modified while a task runs.

## Next steps

- [Choose a permission level](permission-levels.md)
- [Set project defaults](project-defaults.md)
- [Set limits on running agents](settings.md#worker-limits)
- [Choose how much the orchestrator decides on its own](settings.md#agent-permissions)
- [Give the orchestrators standing instructions](settings.md#orchestrator-rules)
