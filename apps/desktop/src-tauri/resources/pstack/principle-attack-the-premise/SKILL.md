---
name: principle-attack-the-premise
description: "Apply when two or more fixes that share one premise have failed the same gate. State the premise as a falsifiable statement, name an alternative explanation, and run an observation whose predicted result differs between them before writing another fix that assumes the premise."
disable-model-invocation: true
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Attack the Premise

When two or more fixes that share one premise have failed the same gate, suspect the premise, not the fixes.

**Why:** Each failure under a shared premise is evidence about the premise. A fix written on top of the premise cannot test it.

**Pattern:**
- **State the premise as a falsifiable statement.** The premise is the one sentence every failed fix assumed. Write it so an observation could show it false. "On restart, the service loads its settings file from the repo mount" can be checked. "Config handling is broken" cannot.
- **Name at least one alternative explanation.** An alternative would also produce the failed gate and differs from the premise. Write it next to the premise.
- **State the differing predictions, then choose a discriminating observation.** For the premise and each alternative, write what the observation should show. Choose an observation on which the predictions differ, and write the predictions down before running it.
- **Run the observation.** Where the environment supports it, write the observation as a rerunnable check per [Build Reusable Tools](../principle-build-reusable-tools/SKILL.md) and keep its actual output. Where it cannot run, say why and what is missing.
- **Act on the result.**
  - Evidence contradicts the premise: stop reusing it. Revise the explanation, then write the next fix against the revised explanation.
  - Evidence supports the premise over the alternatives: record bounded support. Name what the observation covers and what it does not. Do not claim absolute proof.
  - Observation inconclusive or unavailable: report the evidence gap. Do not describe the premise as established or disproved. Name the observation that would close the gap.

**Stop:**
- Do not write the next fix until the premise is stated as a falsifiable statement, at least one alternative is named, and the predictions are written down.
- Do not keep reusing a premise that the evidence contradicts.

**Conditional: imbalance across actors.** Apply this only when the hypothesis concerns an imbalance across actors, such as workers, nodes, shards, or clients. A premise about anything else does not need a census.
- **Take a census before the next fix.** Count the imbalance per actor. Write the census as a rerunnable script per [Build Reusable Tools](../principle-build-reusable-tools/SKILL.md). The census shows which actors hold the imbalance, not how large it is.
- **Read the skew.** If the same few actors hold most of the imbalance on every run, something assigns them that role. Find what assigns the role. That assignment is the next "why" per [Fix Root Causes](../principle-fix-root-causes/SKILL.md).
- **Remove the asymmetry when the assignment is the cause**, per [Make the Smallest Change](../principle-make-the-smallest-change/SKILL.md). Rotate the role between actors, randomize the assignment, or move the role, so no actor holds it on every run. A return path, a shared pool, a batched hand-off, or a periodic rebalance leaves the assignment in place and adds work on every run.
- **Limit the conclusion.** An even census tests only the specific imbalance hypothesis it was designed for. It does not disprove the premise for other hypotheses. An uneven census supports the imbalance claim. It does not name the cause until the skew step finds the assignment.

This principle is distinct from [Redesign from First Principles](../principle-redesign-from-first-principles/SKILL.md), which rebuilds a design around a new requirement. It questions a fact the current design assumes.
