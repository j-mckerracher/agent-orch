---
name: setup-model-roles
description: Configure which models pstack uses per role and at what reasoning budget. Detects your available models and writes a configuration file that overrides the skill defaults. Use for setup model roles, setup pstack, "configure pstack models", "pstack budget", or changing pstack's model choices.
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Setup model roles

## Model configuration locations

Read the bundled [model configuration format](.pstack/models.md) relative to this SKILL.md before interpreting model choices. It defines role names, value syntax, panel lists, aliases, and the budget format; it selects no models or budget.

In the instructions below, `.pstack/models.md` means the optional configuration relative to the consumer project's root. Read choices only from that project file. Never treat the bundled format contract as evidence that project configuration exists. A missing project file or role keeps the fallback specified below. Reading this skill creates no project configuration. Keep the installed contract read-only; only setup-model-roles writes the project file after confirming choices.

Save `.pstack/models.md`, a project-level configuration file that sets pstack's model per role. This file is read by pstack skills by explicit path reference.

## Steps

### 1. Detect available models

Enumerate the models you can pass to a subagent in this session. Ask the platform or the user to list available models. The role names you define stay the same across platforms, but the model IDs vary by platform (Claude Code, Codex, GitHub Copilot, etc.). Never use a real model ID you have not confirmed is available. The aliases `inherit-parent` and `auto` are always valid even though they are not detected model IDs.

### 2. Load current state

The default role-to-model mapping is the configuration shape shown in step 5 below. If `.pstack/models.md` already exists, read it and treat its `# budget` line and its role values as the current choices. Otherwise start from those defaults. A line whose role is not in step 5, such as `how critics`, is from a retired role. Drop it.

### 3. Budget, map, and confirm

**(a) Ask for a budget.** Prefer AskQuestion over free text. Offer these four options with these exact labels, and name the current budget when the rule records one. With no rule, say that `large` matches the skill defaults.

- `unlimited — max reasoning`
- `large — xhigh reasoning`
- `medium — high reasoning`
- `small — medium reasoning`

**(b) Apply it.** Build the working table from the skill defaults, and on a re-run keep any role you changed by alias (`inherit-parent`, `auto`). `unlimited`, `large`, `medium`, and `small` set the reasoning effort of every role, panel entries included, to max, xhigh, high, or medium. If a model in the result is not available, use the highest effort model of the same family that is available at or below the target, else mark the role as needing a choice. `inherit-parent` and `auto` do not change.

**(c) Show the roles and confirm.** Show every role with its model, marking any model not in the detected set as needing a choice. Also list each line step 2 dropped. Ask whether to accept as-is or change specific roles, offering the detected models plus `inherit-parent` and `auto` (both mean: this role runs on the parent chat model) as the options. Prefer AskQuestion over free text. For panel roles (best-of-n runners, architect runners, adversarial-review reviewers) the value is a list, and one subagent spawns per entry, alias entries included, so the list length sets the count. `best-of-n cross-judge pool` is also a list, but best-of-n selects one value from it whose model family differs from the parent's when possible. `parallel workers` is the default model for every worker unless a race or comparison assigns another model per arm.

### 4. Validate

Every model ID written must be in the detected set. `inherit-parent` and `auto` always pass. If a chosen model is not available, stop and ask again.

### 5. Save the configuration

Use the bundled format contract to validate the role names, values and budget syntax, then save the consumer project's `.pstack/models.md`, a plain Markdown file with a `# budget` line and one line per role, using the same labels workflow-router uses. Overwrite the whole file so re-runs stay idempotent. Shape:

```
# pstack model configuration. One line per role. Delete a line to fall back to the skill default.
# `inherit-parent` or `auto` as a value: the role runs on the parent chat model. Alias entries in a panel list still count toward its fan-out.
# budget: large (xhigh)
feature, refactoring: <model-id>
bug-fix: <model-id>
perf-issue: <model-id>
hillclimb: <model-id>
judgment and prose: <model-id>
hardest tasks: <model-id>
explain-code explorer: <model-id>
explain-code explainer: <model-id>
best-of-n runners: <model-id>, <model-id>
best-of-n cross-judge pool: <model-id>, <model-id>
parallel workers: <model-id>
architect runners: <model-id>, <model-id>
adversarial-review reviewers: <model-id>, <model-id>
```

### 6. Confirm

Tell the user the rule was written and that it applies to new sessions. Re-running this skill updates it.
