# Getting started

This page takes you from a fresh install to a first chat and a first task. You need MCAO [installed](install.md). MCAO bundles the OMP agent harness, which can chat after you sign in to a model provider inside the app. Tasks cannot run on OMP yet: to run a task you also need `codex`, `claude`, or `copilot` installed and signed in.

## 1. Open the app

MCAO opens on the Orchestrator Workspace. The app starts its local daemon on demand, so there is nothing to launch separately. If the connection strip does not show Connected, see [Troubleshooting](troubleshooting.md#the-app-does-not-connect).

## 2. Register a repository

Open Repositories in the sidebar. Enter the path to the repository's folder on this computer, such as `/Users/you/code/my-repo`, and click Register. This is a folder path, not a web address (URL); clone the repository first if you do not have a copy. You can also click Add repository under Settings > Repositories.

Treehouse needs no registration. The daemon reads MCAO's own pool and your `~/.treehouse` when it starts and whenever the repository list is read, and registers the primary checkout that each treehouse slot was made from. A slot is a temporary worktree that treehouse deletes on return, so it is never a repository of its own. A repository you remove stays removed.

## 3. Chat with an agent

In the Orchestrator Workspace, pick a target (Global, or a repository). Open the **Model settings** chip and choose a **Harness**: OMP, Claude Code, Codex, or GitHub Copilot. With OMP, choose a **Provider** and click **Sign in** in the sign-in panel; the other harnesses use their own CLI's sign-in. The same panel has the model, effort, and permission level controls. Then type a message. See [Chat](chat.md).

## 4. Submit a task

Every task attempt runs as the pstack workflow agent, which MCAO bundles, so there is nothing to install.

Open the repository, scroll to New task, write an objective, pick an Agent (`codex`, `claude-code`, or `github-copilot`, or leave the Settings default), and click Create task. You can also ask the orchestrator for the work in chat. The task is queued and starts when the scheduler has capacity. See [Tasks](tasks.md).

## 5. Review the result

A finished task keeps its work in a separate worktree and branch. Review it in Review & Decisions, or in the repository's task page. The primary checkout is never modified while a task runs.

## Next steps

- [Choose a permission level](permission-levels.md)
- [Set repository defaults](project-defaults.md)
- [Set limits on running agents](settings.md#worker-limits)
- [Choose how much the orchestrator decides on its own](settings.md#agent-permissions)
- [Give the orchestrators standing instructions](settings.md#orchestrator-rules)
