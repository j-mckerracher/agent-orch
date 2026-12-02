---
name: best-of-n
description: "Spawn N parallel candidates at the same task, pick a base, graft the strongest parts of the losers into it. Use when one attempt at a non-trivial artifact would lock in the wrong shape."
disable-model-invocation: true
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Best of N

## Model configuration locations

Read the bundled [model configuration format](.pstack/models.md) relative to this SKILL.md before interpreting model choices. It defines role names, value syntax, panel lists, aliases, and the budget format; it selects no models or budget.

In the instructions below, `.pstack/models.md` means the optional configuration relative to the consumer project's root. Read choices only from that project file. Never treat the bundled format contract as evidence that project configuration exists. A missing project file or role keeps the fallback specified below. Reading this skill creates no project configuration. Keep the installed contract read-only; only setup-model-roles writes the project file after confirming choices.

Open a todolist with one entry per phase (Frame, Fan out, Cross-judge, Pick, Graft, Verify) before launching anything.

## Phase A: Frame

Every candidate gets the same prompt, so the prompt is the contract.

1. State the artifact each candidate is producing.
2. Derive the rubric, 3-6 concrete gradeable criteria for what success looks like on *this* task. It is the picker's tool in Phase D. Candidates only see the task.
3. Pick the runners. Use the `best-of-n runners` line in `.pstack/models.md` if it exists. If the configuration or that line is missing, ask the user which models are available and default to one each of different models/reasoning levels when you can. An `auto` or `inherit-parent` entry in this line or the cross-judge line means the parent model (omit specifying a model for it when spawning subagents). If a configured entry is not available, run that seat on an available model of the same family and say so. With no family match, use the highest-reasoning model available. Spawn more runners when the run covers multiple design directions. Use the same model N times when the work is generation-bound rather than judgment-sensitive.
4. Give each candidate its own output location (a git worktree where possible, otherwise `/tmp/arena-<slug>/candidate-<n>/`), per the **separate-before-serializing-shared-state** principle skill. Under a managed-context launch, never create a git worktree; use only a fresh scratch directory outside the worker checkout, per step 5.
5. Under a managed-context launch, read the bundled helper policy before any candidate or cross-judge invocation. Open `references/managed-execution.md` relative to this SKILL.md. Its required managed gate and context examples are bundled beside it. Apply its Helpers section to every candidate and to the cross-judge: one scoped assignment each, writes only to the fresh scratch directory, no nested delegation, the budget it sets, its capability gating, and its denied-request rule. If any policy file cannot be read, do not delegate. Spawn no candidate and no cross-judge, report the missing policy as a keyed `blocked` through the host status channel, and stop.

## Phase B: Fan out

Delegate to all N subagents in one message, running them in parallel in the background where the platform supports it. Each gets the task, the path to the shared grounding, its own output path, and instructions to produce the artifact and a short rationale naming the alternatives it considered and what it rejected.

If a candidate produces no output, proceed with N-1 and note the dropout.

## Phase C: Cross-judge

After all Phase B candidates complete, choose one model from the `best-of-n cross-judge pool` line in `.pstack/models.md` if it exists. If the configuration or that line is missing, ask the user for available models and choose one from a different family than the parent if possible. Delegate to one read-only judge subagent on that model. It sees the rubric and the candidates by path label, scores each criterion, and recommends a base with rationale. It runs in parallel with your reading in Phase D. Don't spawn it while candidates are still writing.

## Phase D: Pick a base

Read every candidate end to end before picking. Score each against the rubric criterion by criterion, not on holistic feel, and compare with the cross-judge. Agreement on the base confirms the pick. Disagreement means one of you is biased or the rubric was ambiguous. Read both rationales before deciding.

Pick the base a future maintainer can extend most easily without breaking invariants. When two feel tied, prefer the cleaner boundary or smaller API, per the smallest-change principle.

## Phase E: Graft

Walk each losing candidate once more for what is worth porting into the base, usually one or two things per candidate, not most of it. Fold each graft in by hand, per the **redesign-from-first-principles** principle skill, so the result stays coherent under one mental model. Don't paste mechanically.

If the candidates converge on one shape, that is strong agreement. Note it and ship the consensus shape. No graft is needed. If they wildly diverge, Phase A was under-specified. Reframe and re-run rather than averaging the divergence.

## Phase F: Verify

Verify the synthesized artifact like any other output, per the **prove-it-works** principle skill. If verification finds a problem the best-of-n run missed, either Phase A was wrong (re-frame and re-run) or a candidate caught it and you missed the graft (go back to Phase E). Don't paper over it.

## Outputs

One synthesized artifact, with a short synthesis note alongside naming the base and why, the cross-judge's verdict, each graft with its source candidate, what was rejected and why, any convergence or dropouts, and the verification result.
