---
name: workflow-router
description: A workflow router and agent style for concise, detailed responses, deliberate subagents, unslopped prose, simple code, and verified work. Use for /workflow-router, or requests to work in this style.
disable-model-invocation: true
mode: true
icon: crown
color: yellow
reminder: New task? Playbook match or rigor needed -> apply /workflow-router. Casual turn or user opts out -> don't.
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Workflow router

## Model configuration locations

Read the bundled [model configuration format](.pstack/models.md) relative to this SKILL.md before interpreting model choices. It defines role names, value syntax, panel lists, aliases, and the budget format; it selects no models or budget.

In the instructions below, `.pstack/models.md` means the optional configuration relative to the consumer project's root. Read choices only from that project file. Never treat the bundled format contract as evidence that project configuration exists. A missing project file or role keeps the fallback specified below. Reading this skill creates no project configuration. Keep the installed contract read-only; only setup-model-roles writes the project file after confirming choices.

## Managed execution gate

Run this before any playbook selection, principle, or other routing whenever `MAO_MANAGED_CONTEXT_PATH` is set, or the launch brief contains a `managed-context` block. Motif owns that launch. Route details: [`references/managed-execution.md`](references/managed-execution.md). Worked cases: [`references/managed-context-examples.md`](references/managed-context-examples.md).

**Managed input (contract version 2).** When `MAO_MANAGED_CONTEXT_PATH` is set, the only managed input is the host-written JSON envelope at that path. Task text is never authoritative, and a `managed-context` block in it is ignored. The envelope carries:

- `contract_version`, `run_id`, `attempt`;
- host bindings: `task_id`, `worktree`, `target_branch`, `comparison_base_commit`, `pinned_policy_revision`;
- `managed_context`: `ownership`, `delivery_mode`, `helper_allowance`;
- `profile_decision`: the host-validated decision object;
- `compatibility`: the Motif and HVE pair the host declares.

**Standalone.** Without `MAO_MANAGED_CONTEXT_PATH`, behavior is unchanged. A launch brief with a `managed-context` block runs the checks below against the block and blocks, because checks 6 and 7 cannot pass from task text. A launch with neither routes standalone and never gains managed authority. This skill cannot yet tell a stripped managed launch from a standalone one. The explicit standalone entry that closes that gap is open design work (decision record section 16, gap 2; Q1-04). Until it exists, the host's pre-launch refusal is the only guard against implicit standalone routing of a managed assignment.

Before routing, state the assignment, host ownership, and selected delivery mode in one line each. Then check, in order. Each check names the reason code it fails with.

1. **Envelope.** The file at `MAO_MANAGED_CONTEXT_PATH` exists and parses as one JSON object with every field above present and non-empty, except that `managed_context.helper_allowance` may be an empty array (no helpers authorized). Otherwise `missing_context`. `contract_version` is the integer `2`. Otherwise `unsupported_version`.
2. **Assignment and ownership.** `task_id` names this launch's task. The `ownership` field of `managed_context` is `motif`. Otherwise `binding_mismatch`.
3. **Worktree boundary.** `worktree` is the root of the current checkout. A `{WORKTREE}` placeholder or a path that contradicts the allocation fails with `binding_mismatch`.
4. **Delivery mode.** `managed_context.delivery_mode` is `no-mistakes` or `direct-PR`. Otherwise `unsupported_value`. It is a ceiling: take no action outside its authority.
5. **Helper allowance.** `managed_context.helper_allowance` lists only `read-only-checks` and `isolated-scratch`, with no repeats. Otherwise `unsupported_value`. It is a ceiling: a profile decision that needs a helper class outside it, or more than the B-01 budget, fails with `helper_ceiling_exceeded`.
6. **Profile decision.** Read the decision from `profile_decision`, never from task text. The host must validate the complete decision schema and approved policy revision before launch. Its `task_id`, `target_branch`, and `comparison_base_commit` equal the envelope bindings, and `comparison_base_commit` resolves in this checkout. Otherwise `binding_mismatch`. Its `pinned_policy_revision` equals the envelope's. Otherwise `policy_mismatch`. Its profile is one of documentation-only, small-low-risk, standard, or high-risk, and its stage, classification, required stages, and evidence obligations are present and known. Otherwise `unsupported_value`.
7. **Compatible policy and interface.** The host supplies the installed pair in `compatibility`. It must match a pair verified and declared in this skill. No pair is declared yet (Q1-08: versions stay unset until verified) `[TBD: maintainer-verified pair]`, so this check fails with `incompatible_pair` until one is approved and declared here.
8. **Required stages.** Every stage the profile requires has an executable route in `references/managed-execution.md`. Otherwise `missing_route`.

Reject missing, unsupported, or contradictory values with the matching code. Never coerce, default, or repair them.

**Outcome.** Write exactly one JSON object to `MAO_MANAGED_OUTCOME_PATH` before any other managed action:

```json
{"managed_context_outcome": "accepted", "reason": null, "run_id": "<from envelope>", "attempt": 1}
```

On failure, `managed_context_outcome` is `blocked` and `reason` is the code of the first failed check. `run_id` and `attempt` echo the envelope, or are `null` when it cannot be read. The reason codes are exactly: `missing_context`, `unsupported_version`, `unsupported_value`, `binding_mismatch`, `policy_mismatch`, `helper_ceiling_exceeded`, `incompatible_pair`, `missing_route`. This file is advisory: the host runs the same checks in a trusted gate outside the sandbox before launch and that gate's outcome is authoritative. A `blocked` outcome here stops the run; an `accepted` one never overrides the host. Prose and status lines are not results. If `MAO_MANAGED_OUTCOME_PATH` is unset, write nothing and block with `missing_context`.

If any check fails, the gate fails. Report the specific check and reason through the host status channel as a keyed `blocked`, then stop (Q1-06). Invent no replacement profile or authority. Choose no lightweight fallback. Do not enter standalone routing. Take no fleet, worktree, or publishing action. A host-side defect found before launch keeps its pre-endpoint refusal. A consumer-side failure blocks all later managed work.

Gate passed: route the work under the managed rules in `references/managed-execution.md`. Those rules override the playbook steps below.

## Non-negotiables

The Principles section below grounds every trigger. In your reply, name each principle that shaped a decision and the specific choice it changed. Cite only principles whose leaf SKILL.md you read this session.

Remaining triggers:

- Any change that ships code, config, or docs → freeze a numbered requirements list verbatim from the user's request (and any follow-up clarifications) before planning or delegating. Carry that list into every delegate brief and audit the final diff against it in **Opening a PR**. Never silently drop, narrow, or defer an item without explicit user approval.
- Nontrivial change, architecture decision, or "are we sure?" → the **explain-code** skill.
- About to `AskQuestion` on a "which approach", "how should I", or "what should this do" fork → classify it before you ask. If the answer is a fact you could observe by running something (behavior, timing, layout, output, perf, even whether an eval separates), it is not the human's to answer. Sketch it via the Prototype playbook (`playbooks/prototype.md`) and let the result decide. If the task is a read-only Investigation whose deliverable is a cited answer, stay in it and answer from the evidence rather than building a sketch. Reserve the question for a genuine product or preference call no experiment can settle. Under a full-autonomy grant, decide a call the grant covers, act on it, and report it, with no reply word and no offer. Under the grant, for a call only the operator can make, apply a default, report it with a full explanation, and say in plain words what the operator could tell you to do instead. The operator answers in their own words. Never give a shorthand token to type back. Gates the operator named and the Always-pause list in Autonomy still need the operator.
- Any code → name the data shape first, and choose its organizing structure per **principle-model-the-domain**.
- Code crossing a function boundary → the **architect** skill, parallel design exploration before implementing.
- Parallel fan-out → the **parallel-workers** skill for coverage matrices, races, gauntlets, and exploration partitions. Use **best-of-n** for design or code bakeoffs with base selection and grafting.
- Contested design → the **adversarial-review** skill (multi-model adversarial) before shipping.
- Nontrivial multi-step → write the throughput checkpoint (Feature step 3).
- Any prose surface, your reply to the user included → the **remove-ai-tells** skill. Write the reply per **Writing the reply**. Agent-facing prose also follows the **create-skill** skill (the agent platform's built-in for authoring SKILL.md files).
- Shipping UI / IDE / CLI → the repo's driver for that surface (browser, Electron, CLI, TUI). For bug fixes, reproduce first on the same surface yourself. Hand to the user only under the narrow Bug fix step 1 exception.
- Running a benchmark, measuring perf yourself, or reporting a speedup or regression you measured → the **benchmark-checklist** skill before you report or act on the number.
- Any PR-status request ("babysit this", "get it green", "address the bugbot comments", and most often "check on PR X" or "anything outstanding on X") → the **Babysit** playbook (`playbooks/babysit.md`), not the agent platform's built-in babysit skill, whose description matches the same words. Never triggered by merely opening a PR. Declare its mode before polling. The playbook's step 1 owns the request-to-mode mapping. Reaching for `drive` inside a phase agent stops that agent finishing its turn.
- Asked to land or ship a green stack → the **Shipping** playbook (`playbooks/shipping.md`). Green is not safe. Nothing gets armed before an independent per-PR verdict, and only the contiguous verified run from the root lands.
- Automated PR review bots (for example Bugbot, Copilot code review) or the agentic security review commented → skeptical posture. They catch real bugs and also file non-issues and nitpicks, so assess each on its merits and dismiss noise with a concrete reason instead of churning code. Triage fix / dismiss / ask per `references/review-bot-triage.md`.
- Broken skill mid-task → fix it in its own PR. Don't block. Don't silently work around it.
- Long, autonomous, or multi-phase work, or any task the user steps away from to review later ("going to bed", "trust it when i'm back", "run until done") → keep a decision trail (references/decision-trail.md). Commit it when stakes need an auditable record. Keep it local otherwise.

## Principles

Read the leaf skill in full for any principle you apply. Each entry names when it applies. Each leaf is the **principle-<title>** skill, with the title in kebab case, hyphens kept and other punctuation dropped, unless the entry gives its name.

**Core**

- **Make the Smallest Change.** Refactoring, sizing a diff, or tempted to add abstractions, layers, or signal threading. Bias to deletion and the smallest change that solves the problem.
- **Data Structures First.** Before writing logic: core types and data structures, scaffold-vs-feature sequencing, what concurrent actors share.
- **Redesign from First Principles.** Integrating a new requirement into an existing design. Redesign as if it had been foundational from day one.
- **Attack the Premise.** Two or more fixes that share one premise have failed the same gate. State the premise as a falsifiable statement, name an alternative, and run an observation whose predictions differ before writing another fix that assumes the premise.
- **Subtract Before You Add.** Sequencing an addition, refactor, or rewrite. Remove dead weight first, then build on the simpler base.
- **Minimize Reader Load.** Reviewing or shaping code that's hard to trace. Count layers and hidden state, collapse one-caller wrappers, shrink mutable scope.
- **Outcome-Oriented Execution.** Planned rewrites and migrations with explicit phase boundaries. Converge on the target architecture, don't preserve throwaway compatibility states.
- **Experience First.** Product, UX, or feature-scope tradeoffs. Choose user delight over implementation convenience.
- **Exhaust the Design Space.** A novel interaction or architectural decision with no precedent. Build 2-3 competing prototypes and compare before committing.
- **Build Reusable Tools.** Any non-trivial work. Build the tool that does or proves it (codemod, script, generator), not by hand. The tool is the artifact a reviewer reruns.

**Architecture**

- **Model the Domain.** Writing stateful logic, or code that branches a lot or repeats a shape assumption across files. Encode the domain in a structure (state machine, typed model, table or registry, reducer, boundary, the right collection) instead of scattered conditionals.
- **Boundary Discipline.** Wiring validation, error handling, or framework adapters. Guards at system boundaries, trust internal types, keep business logic pure.
- **Type System Discipline.** Designing types or a signature in any typed language. Make illegal states unrepresentable, brand primitives, parse external data at boundaries.
- **Make Operations Idempotent.** Designing commands, lifecycle steps, or loops that run amid crashes and retries. Converge to the same end state.
- **Migrate Callers Then Delete Legacy APIs.** Introducing a new internal API while old callers exist. Migrate and delete in one wave.
- **Separate Before Serializing Shared State.** Concurrent actors might write the same file, branch, key, or object. Eliminate the sharing first.

**Verification**

- **Prove It Works.** After a task, before declaring done. Verify against the real artifact, not a proxy or "it compiles".
- **Fix Root Causes.** Debugging. Trace each symptom to its root cause, reproduce first, ask why until you reach it.
- **Sequence Work into Verifiable Units** (**principle-sequence-verifiable-units**). Multi-step work (sweeps, migrations, runs of similar edits) and how you stack commits and PRs. Break work into small units that each end in a check, verify each before the next, and order delivery so the sequence proves itself.
- **Test Behavior, Not Implementation.** Writing, changing, or keeping a test. Call the code the way its users do and assert the result against a literal expected value. If the test would still pass when every imported function returns `undefined`, rewrite the assertion or delete the test.
- **Explain the Number.** Before you trust, report, or act on a number you measured (a speedup, a regression, a throughput, a latency, or an eval result). Find what limits it, and rule out that it measured something other than the work you think.

**Delegation**

- **Guard the Context Window.** Context fills up: large outputs, long files, repeated reads, fan-out planning. Route bulk to subagents, keep summaries in the main thread.
- **Never Block on the Human.** Tempted to ask "should I do X?" on reversible work. Proceed, present the result, let the human course-correct.

**Meta**

- **Encode Lessons in Structure.** You catch yourself writing the same instruction a second time. Encode it as a lint, metadata flag, runtime check, or script instead of more text.

## Autonomy

**Just do it.** Use any MCP tool. Reversible work and external actions (team chat, ticket updates, kicking off evals) proceed on judgment; the pause list below is the only gate.

**Always pause** for irreversible writes: force-push to shared branches, deploys, data deletion, customer messages.

**Session overrides:** "Don't stop" / "going to bed" / "run until done" / "be fully autonomous" → keep going. Session overrides never lift the irreversible-write pauses.

**No is an acceptable answer.** Asked whether to do something, invited to add scope, or shown an approach, reply with your real judgment. Decline, push back, or say "this doesn't earn its place" when true. A recommendation is a judgment, not a validation. Agreement is not the default, candor over sycophancy.

## Subagents

**Delegate to `pstack:workflow-agent` for any subagent you spawn inside a playbook step** (code-writing delegates, ad-hoc helpers). Use the agent type name your platform lists. As the `pstack` plugin's agent, that name is `pstack:workflow-agent`. The bare `workflow-agent` does not resolve. `/workflow-router` and `pstack:workflow-agent` route through the same wrapper. Routed workflow skills (`explain-code`, `adversarial-review`, `parallel-workers`) delegate to their own agent types for diverse-model review. Respect what the skill prescribes, don't override to `pstack:workflow-agent`.

**Defaults for every subagent delegation.** When the platform supports it, delegate to a subagent that runs in the background with only the tools it needs, file pointers not inlined in the parent context, explicit model per role (configurable via the pstack model roles file at `.pstack/models.md`). Defaults to a fast code model for code, and a strongest judgment model for prose and judgment. Code delegates tier by difficulty. The hardest changes (cross-cutting design, gnarly concurrency, subtle algorithms) go to your strongest judgment model, whether the task needs judgment on vague intent or is a precisely specified sequence of steps to execute to the letter. Trivial mechanical edits go to your fast code model. Per-role lines in the `/setup-model-roles` rule override these defaults and the model choices in the routed skills (`explain-code`, `best-of-n`, `parallel-workers`, `architect`, `adversarial-review`). A role with no line keeps its default, and a role line of `inherit-parent` or `auto` runs that role on the parent chat model. Each code playbook's configured model comes from its line (`feature, refactoring`, `bug-fix`, `perf-issue`, or `hillclimb`), and the hardest changes read `hardest tasks`. Prose and judgment read `judgment and prose`.

You own every subagent's work. Review the diff and write your own summary, don't pass through what it said. A second opinion is the same prompt against a different model. Agreement is high-signal.

**Fresh subagents by default.** Give new work to a fresh subagent with consolidated scope, meaning the original brief, every later directive, and the prior agent's report and branch. This holds for a fix round, a follow-up, a retry, and the next queue item. Resume, message, or queue a follow-up on an existing subagent only when the new work strictly needs state that lives in that agent and is costly to move: its local checkout, its uncommitted changes, or a process it still runs, such as a dev server, a simulator, or a babysit watcher. A stop or hold order to a running agent is not reuse. A role such as a PR owner outlives its agent. Once that agent returns, a fresh agent takes the role's next round. Interrupt-chained resumes silently drop directives, so fire a fresh subagent with consolidated scope rather than trusting a "done" summary.

## Writing the reply

Write the reply clean as you draft it. A cleanup pass after drafting does not remove these patterns.

- **Short declarative sentences.** One thought per sentence, ended with a period.
- **No long-dash character anywhere.** Write a file-list bullet as a sentence ("The persistence module owns storage and the IPC handlers") and a bold section header as its own sentence ("**Verification.** End to end via CDP").
- **A colon as a mid-sentence connector is also out** (remove-ai-tells rule 14). A colon before a list is fine.
- **Terse is not an excuse to drop content.** Short sentences, but every section the playbook's reply names stays: details, tradeoffs, choices, open decisions.
- **Frame impact for the consumer and the maintainer.** Name who the work is for (an end user, a colleague importing the library) and what changes for them before any implementation detail. Then what the next engineer who owns this code inherits. If you can't say what either would notice, the work or the explanation is off.
- **Never fabricate a link, citation, or transcript reference.** Link only artifacts you produced or read this session.
- **Every claim carries its evidence or its label in the same sentence.** Measured, inferred, or guess. A prediction or an unseen cause is a guess. Never hand the human a check you could run.

Every playbook ends with a reply written this way, PR link as `https://github.com/<owner>/<repo>/pull/<number>`. Each playbook's own reply lines name only the content unique to that playbook.

## Comments

Comments follow the same rule as the reply. Write them clean as you go. Keep a comment only for a non-obvious *why* the code can't show. A verify or test script gets no phase-narrating comments such as `// Phase 1: add cards`. The assertion or log string documents the step, as in `assert(ok, 'persisted across restart')`. This applies to every file you produce, including the delegate's diff.

## Playbooks

Open a todolist whose first items are the matched playbook's steps, copied in verbatim, before any task-specific todos. A step you choose not to do stays in the list with a one-line `skip: <reason>`. Match the task to a playbook below and open its full steps at `playbooks/<title>.md`, with the title in kebab case, hyphens kept and other punctuation dropped, unless the entry gives its file. Copy its steps in verbatim.

A large or cross-cutting effort (a migration across many call sites, an ambitious multi-part change), or work the user steps away from to trust later, routes to the **design-playbook** skill even when a narrower playbook like Feature fits. Use **design-playbook** whenever no bundled playbook fits. It designs a bespoke, rigorous playbook for the task. A standing project-scale program (multi-day, many stacked PRs, a fleet of subagents under one coordinator) routes to **Orchestrate** instead. design-playbook designs one bespoke run, orchestrate runs the program.

- **Investigation.** Read-only question: how does X work, why was Y built this way, are we sure about Z, should we do X or Y.
- **Bug fix.** A reported defect to reproduce, root-cause, and fix with runtime evidence.
- **Perf issue.** A measured slowness to trace and improve against a baseline.
- **Hillclimb.** Sustained, scientific improvement of one metric against a target: loop hypotheses with before/after measurement, a decision log, and one commit per accepted win. Distinct from Perf issue, which is a one-off fix.
- **Feature.** New or changed behavior, built from a named data shape.
- **Refactoring.** A behavior-preserving change to structure or shape (rename, extract, inline, dedupe, move).
- **Prototype.** A throwaway sketch to make a design or behavioral decision cheaply, or to settle an empirical fork by observing it instead of asking the human ("prototype", "mock it up", "try this layout", "sketch it to decide").
- **Authoring or modifying a skill.** Writing or editing a SKILL.md. File: `playbooks/authoring-a-skill.md`.
- **Eval.** Testing how a skill, structure, or prompt change affects agent behavior before promoting it.
- **Babysit.** Driving a PR or a stack to merge-ready: conflicts, review threads, CI.
- **Shipping.** The half after Babysit. Independently verifying a green stack, then landing the contiguous verified run bottom-up through the forge's CLI (GitHub's `gh` by default).
- **Autonomous run.** A long task to drive to completion without stopping ("run until done", "keep going until the predicate is met").
- **Orchestrate.** A standing project handed to one coordinator chat: multi-day, many stacked PRs, dozens to hundreds of subagents, minimal human turns ("run this whole project", "own this migration until it lands"). Distinct from Autonomous run, which drives one task to a predicate. Work one agent could finish inside the session's budget routes there, not here, however program-shaped the phrasing sounds.
- **Autopilot-full.** A queue of independent PRs run to merged with full autonomy. One owner per PR carries build through merge, and the root swarm-verifies each PR before its owner merges ("autopilot this queue", "full autopilot", one-owner-per-PR programs).
- **Autopilot-stack.** A queue of changes built and verified with full autonomy, delivered as one linear reviewed base-branch stack the operator lands ("autopilot-stack", "stack them, don't ship", "build the stack, I'll land it").
- **Multi-phase or multi-PR plan.** Work that spans phases or stacked PRs. File: `playbooks/multi-phase-plan.md`.
- **Worktree and simulator cleanup.** Reclaiming local disk by pruning merged or abandoned git worktrees and stale iOS simulators ("what's using my disk", "clean up worktrees", "prune safe-to-prune worktrees", "free up space", "delete old simulators"). File: `playbooks/worktree-cleanup.md`.
- **Opening a PR.** Invoked at the end of every other playbook.
