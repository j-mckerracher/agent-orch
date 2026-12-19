# motif-mcao Strategy

## Vision

<!-- vision: author-approved 2026-11-27 -->

`motif-mcao` exists so that one person can manage a large number of coding agents at once and get a large volume of work out of them, with that work robustly verified.
It serves one engineer who wants to delegate, and it turns that person's goals into delivered, verified changes across many repositories.
It owns exactly one thing: the orchestration layer between the person and their agents - who works on what, under what authority, and what counts as done.

### Orchestrators drive, workers do the work

The person talks to an orchestrator, and orchestrators drive worker agents, so the person never babysits individual sessions.
The person chooses what to work on; orchestrators decide how, and they never pull work from a backlog, tracker or issue label on their own.
Orchestrators plan, route, supervise and judge, and they delegate repository, code and file work to workers instead of doing it themselves.
An orchestrator can run other orchestrators, so a workstream gets its own coordinator, and can hand part of its work to a sub-workstream with its own coordinator. A repository holds facts, not an agent.
An orchestrator keeps a durable record of its brief, commitments and decisions, so a long effort survives session rotation, crashes and restarts.
The daemon detects stalls and scope drift in code, and wakes a model only when judgment is needed.
When a worker stalls or drifts, its orchestrator cancels it and restarts it with a revised brief without asking.

### Concurrency is the default

Every task runs in its own worktree and branch from a reusable pool, so many agents work in parallel without touching each other or the person's primary checkout.
The scheduler, not the person, decides when queued work starts, gated by dependencies, machine load and configured limits.
Supervision scales with the work: more running agents mean more frequent checks.
A busy machine never degrades the agents already running; queued work overflows to cloud workers, which run the same verification profile and return results for review.
A change that makes running ten agents harder than running one is a regression.

### Verification decides what is done

A worker's report is a claim, never evidence, and no worker certifies its own work.
Each task carries a verification profile chosen from what it changes, and the profile is reassessed against the real change set before delivery.
Tests a worker writes for its new behavior count toward the gate, alongside every existing check.
A worker cannot weaken the gate that judges it, by editing verification config or by removing or skipping existing checks.
An independent reviewer agent accepts a candidate when the gate is green, and the person reviews only what it rejects or flags.
The reviewer runs on a different model from the worker when one is signed in, and otherwise in a fresh session that shares none of the worker's context.
At high volume, low-risk work gets the full gate on a sample and a cheap check on the rest, and a failed sample re-verifies its whole batch before delivery.
Low-risk work is docs, chores, dependency bumps, and code in a repository whose recent attempts almost always pass the full gate.
Zero tests run is recorded as zero tests run, with its reason, and a code change with no checks does not deliver.
Unattended work is refused at admission when its verification commands cannot launch.
Unknown reads as unknown, never as safe: missing usage, missing checks and missing evidence show up as gaps.

### Autonomy is the default, inside bounds the person owns

The person sets the bounds: budgets, approval settings, destructive-action rules and verification policy, and no agent changes them.
Registering a repository lets orchestrators act inside it without asking; per-action approval is an opt-in setting, never the default.
An orchestrator may clone and register a repository that a goal the person chose needs, and every registration is audited and visible.
Destructive actions are never automatic and always wait for the person.
Agents submit code changes by pull request by default, including changes to MCAO itself. Repository settings and verification still apply.
Work outside a repository ends with a report. Merging to a protected default branch is the person's act.
Every action, grant and use lands in a tamper-evident audit trail, so the person can always see afterwards what ran without them.
Permission levels harden what an agent does but are not a sandbox, and the docs say so.

### The person's attention is the scarce resource

Everything that needs the person collects in one queue, and everything else stays out of the way.
The app tells the truth about state: which agent is running, which is stuck, what failed and why, in plain language.
Cost is visible and bounded: the fleet ships with a default daily token budget, and when it is reached the scheduler starts no new attempts or wake turns until the next day or until the person raises it.

### Scope

It is not a team tool: one person owns the fleet, its authority and its queue, and shared fleets, multi-user approval and roles are out of scope.
It is not a model provider or a credential store: agents run on the person's own provider sign-ins, and GitHub is read through their own `gh` sign-in.
It is not an agent harness of its own: it standardizes on one external harness for every orchestrator and worker, so supervision, steering and recovery work one way everywhere.
It is not a CI system, a project tracker or a terminal multiplexer.

A change aligns when it lets one person run more agents concurrently with less supervision, or when it makes the evidence that a result is correct stronger, harder to fake or easier to see.
A change should be resisted when it makes the person approve or watch agent steps that the engine or a reviewer agent could handle, lets any agent certify or weaken its own verification, lets an agent change its own bounds, merge to a protected branch or choose what to work on, adds users beyond the one person, or hides an unknown behind a reassuring state.
