# MCAO: Mayo Clinic Agent Orchestrator

MCAO is a desktop app and a local daemon that run coding agents on your machine. You talk to an orchestrator, the orchestrator hands work to worker agents, and each task runs in its own Git worktree and branch while you review the results.

MCAO makes no direct calls to a model provider and keeps no credentials of its own. Agents run on your own sign-ins: the bundled OMP harness, or the `codex`, `claude`, and `copilot` CLIs you installed.

## Unsigned alpha builds

The macOS and Windows installers are not code-signed, so the OS warns on first launch. See [Install](docs/install.md#first-launch-of-an-unsigned-build) for the steps.

## Set up MCAO

Follow these steps in order the first time. Each step links to the full page.

### 1. Check the prerequisites

- macOS on Apple Silicon, or Windows x64.
- To run tasks: at least one of `codex`, `claude`, or `copilot` installed, on `PATH`, and signed in. The bundled OMP harness can chat, but it cannot run tasks yet.
- Nothing to install for the pstack workflow agent that runs each task: MCAO bundles it.
- The GitHub CLI (`gh`), signed in with an account that can read `mc-innersource` repositories. MCAO uses it for app updates and for pull requests.

### 2. Install the app

Download the installer from the [releases page](https://github.com/mc-innersource/motif-mcao/releases) and follow [Install](docs/install.md). The first launch of an unsigned build needs one extra click; that page shows where.

### 3. Open the app

MCAO opens on the Orchestrator Workspace and starts its daemon on demand. The connection strip should read Connected. If it does not, see [Troubleshooting](docs/troubleshooting.md#the-app-does-not-connect).

### 4. Choose a harness and sign in

In the Workspace, open the **Model settings** chip above the message box and choose a **Harness**: OMP, Claude Code, Codex, or GitHub Copilot.

- **OMP** (bundled): choose a **Provider**, then click **Sign in** in the sign-in panel and finish in the browser. OMP keeps the credentials, not MCAO.
- **Claude Code, Codex, GitHub Copilot**: these use their own CLI's sign-in, so sign in from a terminal first.

See [Chat](docs/chat.md).

### 5. Register a repository

Open **Repositories** in the sidebar, or **Settings > Repositories**, and add the path to a Git repository's folder on this machine (a folder path, not a URL). Registering a repository lets the orchestrators act inside it. Your primary checkout is never changed while a task runs. See [Getting started](docs/getting-started.md#2-register-a-repository).

### 6. Set limits on running agents

The scheduler decides when queued work starts. These settings bound how much runs at once and how much the orchestrators spend.

| Setting | Where | Default | What it does |
| --- | --- | --- | --- |
| Max concurrent workers | Settings > Limits | 10 (1 to 64) | How many tasks run at once, across all repositories. Extra tasks wait in the queue. |
| Max workers per repository | Settings > Limits | 10 (1 to 64) | How many tasks run at once in one repository. |
| Machine load limits | Settings > Limits | CPU 80 %, Memory 85 %, Disk 90 % | New tasks wait while the machine is busier than this. Running tasks are never stopped. 100 turns a check off. |
| Checks on running work | Settings > Limits | Every 10 minutes with one task, faster with more; flag a task after 120 minutes | How often the orchestrator wakes to check progress, and when a long-running task is flagged. |
| Automatic replies | Settings > Limits | 20 per hour, 160 per day, no token budget | Caps the updates the orchestrators write without being asked. Each one uses tokens. |
| Live orchestrator sessions | Settings > Storage | 4 at most, stopped after 30 idle minutes | How many orchestrator sessions stay running at the same time. |
| Pull request resume caps | `settings.set` on the daemon only | 3 per failing check, 10 per pull request | How many times MCAO resumes a worker for CI failures and review comments before it asks you. |

Details: [Settings](docs/settings.md#worker-limits).

### 8. Set how the orchestrators make decisions

These controls are in **Settings > Agent Permissions**. They decide how often you are asked.

- **How orchestrators handle worker questions**: what happens when a worker stops to ask a question.
  - **Always ask me** (default): every question comes to you in Review & Decisions.
  - **Escalate judgment calls**: orchestrators answer simple factual questions and pass judgment calls up to you.
  - **Decide when confident**: orchestrators answer when they have the context; you get only what they cannot answer.
  - **Always decide and log**: orchestrators answer every question and log each answer with its reason; you are never asked.
- **Let the orchestrator act on its own** (on by default): the orchestrator starts and retries tasks, messages waiting tasks, organizes workstreams, and routes work to a workstream without a card, creating one first when no workstream fits. A top-level workstream can also split off its own sub-workstream without a card, moving unstarted work into it. A repository coordinator that existed before DPES-1108 keeps starting the tasks for work already routed to it. Cancelling, revising or discarding a task, merging, removing a repository, holding a decision, and saving a preference always wait for you.
- **Default worker permission** (Auto): the [permission level](docs/permission-levels.md) a task starts at when nobody chooses one.
- **Run pull-request tasks without asking** and **Run full-permission tasks without asking** (both off): let the orchestrator start a task that ends in a pull request, or a task at the Full level, without an approval card. A task that is both needs both switches. A task at the Extended level, or one with a work item attached, always waits for a card.
- **Automatically create GitHub pull requests when workers finish** (off): pushes a finished task's branch and opens its pull request.
- **CLI permissions**: `gh`, `az`, `gcloud`, `aws`, `kubectl`, and `terraform` are blocked below Full until you allow them (Codex does not enforce these blocks). Click **Allow CLI**, choose the CLI, **All repositories (machine)** or **One repository**, and a duration from 1 hour to Forever (30 days by default). Revoke it on the same page.
- **Standing approvals**: let the orchestrator run chosen kinds of action without asking, inside limits on repository, time, count, and tokens that you set. Unattended merges are a separate opt-in.

Two more controls are outside Settings:

- **Monitoring** (the chip on the Workspace): On, Quiet (no notifications), Away (quiet, with a summary when you return), or Off (no automatic replies).
- **Pause new dispatch** (the top bar): the orchestrators assign no new work and the scheduler launches no queued task until you click **Resume dispatch**.

Details: [Settings](docs/settings.md#agent-permissions).

### 9. Give the orchestrators standing instructions

Open **Settings > Orchestrator**.

- **Orchestrator rules**: free text that every global, workstream, and repository orchestrator follows on every turn, such as "Always delegate code edits to workers. Prefer small, focused pull requests." A message of yours can override a rule for that conversation.
- **Preferences**: short key and value entries, such as "keep pull requests small". The orchestrators follow them unless your message says otherwise. A preference never approves an action for you.
- **Standing brief** (on the Orchestrator page): the goals, constraints, and current plan of one conversation. The orchestrator keeps it current, and you can edit it.

Details: [Settings](docs/settings.md#orchestrator-rules).

### 10. Run your first task

Ask the orchestrator for work in the Workspace, or open the repository and submit a task from **New task**. Review the result in **Review & Decisions**. See [Getting started](docs/getting-started.md) and [Tasks](docs/tasks.md).

To find any setting quickly, type in **Find a setting** at the top of Settings.

## What you can do

| I want to... | Read |
| --- | --- |
| Install MCAO and get past the unsigned-build prompts | [Install](docs/install.md) |
| Register a repository and run my first task | [Getting started](docs/getting-started.md) |
| Chat with an agent and choose its permission level | [Chat](docs/chat.md), [Permission levels](docs/permission-levels.md) |
| Run background tasks and review their work | [Tasks](docs/tasks.md), [Repository defaults](docs/project-defaults.md) |
| Tune limits, approvals, and orchestrator behavior | [Settings](docs/settings.md) |
| Run a task from the terminal | [Command-line client](docs/cli.md) |
| Point MCAO at a different agent binary or data folder | [Configuration](docs/configuration.md) |
| Fix a problem | [Troubleshooting](docs/troubleshooting.md) |
| Build from source or contribute | [Build from source](docs/build-from-source.md), [Contributing](docs/contributing.md) |

The full list of pages is in the [documentation index](docs/README.md).

## Status

- Releases are manual, unsigned, and marked as prereleases.
- Windows behavior of Copilot and permission levels is not verified.
- The bundled OMP harness answers chat only; tasks need `codex`, `claude`, or `copilot`.
- The Workstreams and Review views show placeholder data in places.

## License

MIT, as declared in [`Cargo.toml`](Cargo.toml).
