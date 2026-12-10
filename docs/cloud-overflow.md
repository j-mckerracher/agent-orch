# Cloud overflow

Cloud overflow moves a queued local task to the cloud when this machine stays over a limit. The task then runs in the cloud instead of waiting here. The page covers when a task moves, what leaves the machine, how results come back, and where to see the state. The settings are described in [Settings](settings.md#cloud-overflow), the repository switch in [Repository defaults](project-defaults.md#cloud-overflow), and the gate details in [Host metrics](host-metrics.md#cloud-overflow).

## When a task moves

A queued local task moves when all of these are true:

- The machine is held for the wait. The hold has one of four causes. CPU, memory or disk is over its limit, or running agents are at the limit. A closed machine load gate is a hold on CPU, memory or disk, so it counts too.
- Both switches are on, and the task has its consent. See [Who may move a task](#who-may-move-a-task).
- The task passes the [repository check](#repository-check).
- The cloud has a free run slot.

The wait is `cloud_overflow.after_seconds`. It is 120 seconds by default, and it cannot be set below 30. The wait starts on the first scheduling pass that holds the task. One pass without a hold keeps the wait running. Two passes in a row without a hold start it again.

A moved task first shows in the queue as queued for the cloud. It cannot start on this machine. When the cloud has room, the daemon submits it, and the run starts there.

If the machine clears its limits before the daemon submits the task, the daemon returns the task to the local queue. After a cloud request exists, the run stays in the cloud.

## Who may move a task

Overflow has two switches, and both are on by default. No task waits for its own approval.

- The daemon setting **Overflow to cloud** (`cloud_overflow.enabled`). Turning it off is the kill switch.
- The repository setting **Allow overflow to cloud**.

The repository also needs cloud execution on, and a pull request delivery mode, `direct-pr` or `no-mistakes`. Cloud execution is the repository's `cloud_execution` setting. Turn it on with **Allow cloud tasks** under **Settings > Cloud**, or on the repository's Defaults tab just above **Allow overflow to cloud**. Until it is on, the **Allow overflow to cloud** switch on the repository's Defaults tab stays disabled. A review-only repository (`local-only`) never overflows. The home directory never overflows either.

The daemon sets a task's consent when it proposes the task. It sets that consent only while both switches are on and cloud execution is granted, so a task proposed while a switch was off cannot move later. The wiring that sets consent is not in place yet, so no task moves yet. See [Known gaps](#known-gaps).

The following tasks never move:

- Investigate tasks. They never run in the cloud.
- Tasks waiting for an answer.
- Tasks you start with **Force start**. Force start skips the worker limits and the machine limits.
- Tasks held by **Max concurrent workers** or **Max workers per repository**. Dependencies, approvals and other scheduler holds do not move a task either.

## Repository check

The daemon checks the repository when a held task reaches the end of its wait. The check needs three things:

- `origin` is a GitHub repository.
- The base branch resolves to a commit.
- That commit is on `origin`, as far as this checkout last fetched.

If a check fails, the task stays local for good. Nothing in the daemon clears that state. Push the base branch, then fetch from `origin`, before a held task reaches the end of its wait. If the check cannot be read, for example because git fails, the daemon checks again on a later pass.

If the cloud refuses a placed task before any run starts, the task returns to the local queue and does not overflow again.

## What is sent

An overflow sends the origin repository reference, the pushed base commit, and the task's objective. It sends no acceptance text, no working-tree or untracked files, no uncommitted changes, no commits that exist only on this machine, and no secrets or environment variables. Each run also sends the task's ID, the cloud agent, model and thinking level, the cloud target and toolchain profile, and the runtime limit. The toolchain profile is `AGENT_ORCH_CLOUD_TOOLCHAIN_PROFILE` when the daemon sets it, otherwise it is derived from the pinned commit's tree; see [Configuration](configuration.md#cloud-runs). A placed task names its source by commit reference, which carries no dependency bundle, so a tree with a dependency lockfile starts its run without one; the daemon logs `cloud_bundle_not_sent` when that happens. With `AGENT_ORCH_CLOUD_ATTRIBUTION=1` it also names the home requester, the identity the imported commits are stamped with. Attribution is off by default. Placement needs a GitHub origin and a base commit that the origin contains, as far as this checkout last fetched; otherwise the task stays local. Before it sends the task text, the submit refuses text that matches a known secret pattern.

## Which agent runs a moved task

The cloud runs the harness `pi`, with the model `gemini-3.8-flash` and the thinking level `medium`:

| Setting | Value |
| --- | --- |
| Agent (`cloud_overflow.agent`) | `pi` |
| Model (`cloud_overflow.model`) | `gemini-3.8-flash` |
| Thinking (`cloud_overflow.thinking`) | `medium` |

Settings shows the harness as its raw id, `pi`, beside the model, and `settings get` prints all three values. The three values are read-only. They come from the build: `CLOUD_HARNESSES[0]`, `CLOUD_MODELS[0]`, and the standing thinking level in `CloudOverflowConsent::standing` in `crates/orchestrator-core/src/contract.rs`.

The queue marks each moved task with the agent, model and thinking level that run it.

## Results come home through review

When a cloud run finishes, the daemon imports its result into the repository as a review branch. The result becomes the task's candidate for review. Nothing is merged, and nothing is applied to your current branch.

The daemon opens a pull request for the result only after an approval for it is granted.

## Reason lines

The desktop and the CLI show a reason line for each placed task. Both build the same text from the reason the daemon stores. The line starts with a prefix that depends on the task's state:

- Running: `Running in the cloud because` (followed by a space and the body)
- Queued: `Queued for the cloud because` (followed by a space and the body)
- Any other state: `Placed on the cloud because` (followed by a space and the body)

The body depends on the reason code:

| Reason code | Body |
| --- | --- |
| `cpu_over_threshold` | `CPU {observed}% is over the {limit}% limit` |
| `memory_over_threshold` | `memory {observed}% is over the {limit}% limit` |
| `disk_over_threshold` | `disk {observed}% is over the {limit}% limit` |
| `running_agents_at_limit` | `running agents are at the limit of {limit} ({observed} running)` |
| Any other code | `this machine is over its limits` |

Percent values round to the nearest whole number. The line then adds the time held. Under one minute, the time reads `45s`. From one minute on, it reads `1m 0s` or `2m 10s`. For example:

```text
Running in the cloud because CPU 97% is over the 90% limit. Held 2m 10s.
```

If the reason is missing or cannot be read, the line reads `Placed on the cloud; the reason was not recorded.`

## Where to see it

On the desktop:

- The queue shows each placed task with its reason line. Task rows show its placement.
- **Settings > Cloud** has a section titled **When this machine is over its limits**. It holds the **Overflow to cloud** switch and the **Wait before overflow (seconds)** field. Above it, **Repositories** holds each repository's **Allow cloud tasks** switch.
- The repository's Defaults tab holds **Allow cloud tasks** and **Allow overflow to cloud**.

The desktop marks only the tasks that overflow placed. A task you submit directly to the cloud has no desktop badge.

From the command line:

- `orchestrator-cli settings get` prints `cloud_overflow.enabled`, `cloud_overflow.after_seconds`, `cloud_overflow.agent`, `cloud_overflow.model` and `cloud_overflow.thinking`.
- `orchestrator-cli settings set cloud_overflow.enabled true|false` turns the daemon switch on or off.
- `orchestrator-cli settings set cloud_overflow.after_seconds <seconds>` sets the wait. Use a whole number of 30 or more.
- `orchestrator-cli tasks --placement cloud` lists the tasks that overflow placed on the cloud, and the tasks you submit to the cloud directly. `orchestrator-cli tasks --placement local` lists the rest. Each row shows a placement column.
- `orchestrator-cli inspect <task-id>` prints `placement: cloud` for either kind of cloud task. For a task that overflow placed, it also prints the reason line.

The queue fields are described in [Queue snapshot](queue-snapshot.md#cloud-placement).

## Kill switch

Turn **Overflow to cloud** off, or run `orchestrator-cli settings set cloud_overflow.enabled false`. The daemon reads the switch on each scheduling pass. From the next pass on, no new placement is made, and a placed task with no cloud request row yet waits too, so a placement made before the switch went off starts no run after it. A placed task that already has a cloud request row keeps running, because a run may already exist for it.

## Known gaps

- Live proof on the cloud is still pending (S7).
- The SIEM export does not map the placement records, `placement.overflowed` and `placement.reverted`, yet. The mapping waits on S8 and on the contract owner.
- The clone path depends on the GitHub user-token work.
- A placed run needs the cloud to clone the pushed commit from GitHub; that path is not yet proven end to end.
- The daemon does not yet record consent when a task is proposed, so no task moves yet.
