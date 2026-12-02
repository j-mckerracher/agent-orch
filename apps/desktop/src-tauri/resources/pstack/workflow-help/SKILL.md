---
name: workflow-help
description: Guides users through pstack setup, invoking workflow-router, and picking the skill, playbook, or principle for a task.
disable-model-invocation: true
owner: mayo-sail
platform: agent-agnostic
domain: general
---

# Workflow help

## Model configuration locations

Read the bundled [model configuration format](.pstack/models.md) relative to this SKILL.md before interpreting model choices. It defines role names, value syntax, panel lists, aliases, and the budget format; it selects no models or budget.

In the instructions below, `.pstack/models.md` means the optional configuration relative to the consumer project's root. Read choices only from that project file. Never treat the bundled format contract as evidence that project configuration exists. A missing project file or role keeps the fallback specified below. Reading this skill creates no project configuration. Keep the installed contract read-only; only setup-model-roles writes the project file after confirming choices.

Answer the user's question about pstack, hand them a prompt they can send, and link the file the answer came from. For a help question, don't start the work. The user asked how, and a pstack run spends real tokens, so let them send the prompt.

A message that asks for work, such as "use pstack to fix this bug", is not a help question. Read [`workflow-router`](../workflow-router/SKILL.md), and do the work under it.

This file maps questions to the skills that hold the answers. Those skills own the details. Read the file you route to before you quote it, and trust it when it disagrees with this map. If the user cannot access the files directly, share the relevant content from the skill references.

## Find out what they need

Infer the need from the message and the conversation. A named situation, such as "which skill reviews a PR?", goes straight to its section. If the need is still unclear, ask one multiple-choice question with these options, then answer only the section they pick:

- Get set up
- Start a task with `/workflow-router`
- Pick a skill for a situation
- Fix a run that went wrong
- Make pstack my own

Check the state that changes the answer, and mention it only when it does:

- No `.pstack/models.md` means setup-model-roles hasn't run for this user, so every role uses its default model.
- No `verify-*` skill or other app harness in the project means agents have no scripted way to drive the app.

When the model rule is missing and it matters, ask whether the user wants to pick a model for each role and a reasoning budget now. It matters when the user is new, the question is about setup or cost, or the answer depends on which models run. Ask at most once per chat. If the need is also unclear, ask both questions together. Offer two choices:

- Now: direct them to setup-model-roles, and answer their question too.
- Later: answer their question, and add one line saying every role keeps its default model until they run setup-model-roles.

## Get set up

1. Activate pstack through your agent platform.
2. Run [`setup-model-roles`](../setup-model-roles/SKILL.md). It asks for a reasoning budget, maps a model to each role, and writes a configuration file. The configuration applies to new sessions.
3. Start a real task with workflow-router, a goal, and a check that can pass or fail.

Activating pstack changes nothing until the user invokes a skill. Only `setup-model-roles` loads from the user's words. Offer to word their first prompt with them, per [`references/prompting.md`](references/prompting.md).

If cost is the worry, say where the tokens go and how to spend fewer. pstack spends extra tokens on subagents and review panels. Rerun `setup-model-roles` and pick a smaller budget or cheaper models. A role set to `auto` or `inherit-parent` runs on the parent chat model, which saves tokens when the parent chat uses a cheaper model. A shorter panel list runs fewer subagents, one for each entry. Save workflow-router for work that needs rigor.

pstack is agent-agnostic. Its skills use the Agent Skills format and work across platforms (Claude Code, Codex, GitHub Copilot, etc.). Some features like persistent modes or local file access vary by platform.

## Start a task with workflow-router

workflow-router matches the task to a playbook, copies the playbook's steps into the todo list, and runs the other skills as the steps need them. A step it skips stays in the list as `skip: <reason>`. A good prompt states the goal and how to tell it's done. It doesn't list skills, because a hand-written sequence tends to drop or reorder steps the playbook would keep. Read [`references/prompting.md`](references/prompting.md) before you help word one.

Whether workflow-router stays active depends on how the user invokes it:

- Invoke workflow-router on a single message. It applies to that message.
- Activate workflow-router as a persistent mode (the method varies by platform). It stays active across turns until the user exits.
- Elsewhere, invoke workflow-router for each new task.

workflow-router already uses the `pstack:workflow-agent` subagent type for the subagents its playbook steps spawn. To get the same style from a subagent of your own, delegate to the `pstack:workflow-agent` subagent.

## Pick a skill

The default answer is workflow-router, which runs most of the others when its steps need them. Name a skill directly when the user wants more or less of something than the playbook gives. Read the skill before you recommend it, and give one example prompt.

| The user wants to | Skill |
|---|---|
| Do any non-trivial task with rigor | [`workflow-router`](../workflow-router/SKILL.md) |
| Know how code works now, or where new code should live | [`explain-code`](../explain-code/SKILL.md) |
| Understand a change or subsystem, explained plainly | [`teach`](../teach/SKILL.md) |
| Catch up on their own recent work on a topic | [`recall-my-work`](../recall-my-work/SKILL.md) |
| Catch up on everything in this chat since their last message, with enough context to decide each action item | [`chat-recap`](../chat-recap/SKILL.md) |
| Know what a small diff could break outside itself | [`blast-radius`](../blast-radius/SKILL.md) |
| Settle types and module shape before code that crosses a function boundary | [`architect`](../architect/SKILL.md) |
| Get several attempts at one brief, merged into the best one | [`best-of-n`](../best-of-n/SKILL.md) |
| Run parallel checks over slices, or race workers | [`parallel-workers`](../parallel-workers/SKILL.md) |
| Have different models review a diff and try to break it | [`adversarial-review`](../adversarial-review/SKILL.md) |
| Fix a bug test-first when a cheap local test exists | [`tdd`](../tdd/SKILL.md) |
| Clean AI tells out of prose | [`remove-ai-tells`](../remove-ai-tells/SKILL.md) |
| Hear the last reply again in plain words | [`plain-english`](../plain-english/SKILL.md) |
| Vet a performance number before reporting or acting on it | [`benchmark-checklist`](../benchmark-checklist/SKILL.md) |
| Run a large or cross-cutting change, or one to review after stepping away | [`design-playbook`](../design-playbook/SKILL.md) |
| Pick a model for each role and a reasoning budget | [`setup-model-roles`](../setup-model-roles/SKILL.md) |
| Stop agents from repeating the same mistakes in this repo | [`prevent-repeat-mistakes`](../prevent-repeat-mistakes/SKILL.md) |
| Find their way around pstack | `workflow-help` |

If a skill directory next to this one is missing from the table, read its frontmatter and route by its description. The `principle-*` directories are covered under principles below.

Close calls:

- `explain-code` explains what the code does. `teach` runs it and explains the result plainly.
- `best-of-n` gives every worker the same brief and merges the best parts. `parallel-workers` splits work into slices or a race and returns one report.
- `architect` implements right after it settles the design. Add "with checkpoint" to review the design before it writes code.
- `adversarial-review` reviews the diff. `blast-radius` looks for breakage outside the diff and proves the one fact that makes the change safe.
- `recall-my-work` rebuilds context across recent sessions. `chat-recap` covers only this chat since the user's last message.
- `design-playbook` designs one rigorous run. The Orchestrate playbook runs a program that spans days and many PRs. The Autonomous run playbook drives one task to a finish condition.

Not in pstack:

- Loop mechanics and skill authoring are platform-specific; some platforms provide built-in tools for these.
- pstack has no `orchestrate` skill. Orchestrate is a workflow-router playbook. If the slash menu shows it, another plugin provides it.

## Playbooks and principles

Playbooks are step lists inside workflow-router, not skills. Inside workflow-router, describing the task picks one, and these phrases name one directly:

- "babysit this pr" or "check on pr 123" runs Babysit. It drives the PR to merge-ready and stops there. It doesn't merge unless the user asks to merge, land, or ship.
- "land the stack" runs Shipping.
- "full autopilot on this queue" runs Autopilot-full. "stack them, don't ship" runs Autopilot-stack.
- "run the eval playbook" runs Eval.

The Playbooks section of [`workflow-router`](../workflow-router/SKILL.md) lists every playbook and when it applies.

For work that spans phases or stacked PRs, asking workflow-router for a plan runs the [Multi-phase plan playbook](../workflow-router/playbooks/multi-phase-plan.md), which writes the plan and doesn't implement it. For a design question, the Prototype playbook or `architect` settles it in code first.

Principles are one-rule skills that `/workflow-router` reads and cites in its replies. The user rarely invokes one. They steer with the names instead, as in "apply prove it works. show me the real output." Typing `/principle-<name>` still loads one on demand.

## Fix a run that went wrong

| Symptom | Fix |
|---|---|
| The mode stopped applying after a few turns | Start workflow-router again for each new task. |
| A question got treated as the next step of the last task | Say "new task", or say the turn doesn't need the mode. |
| A new model choice had no effect | The configuration from `setup-model-roles` applies to new sessions. Start one. |
| Runs cost more than expected | See the cost paragraph under Get set up. |
| A skill didn't load on its own | Only `setup-model-roles` loads from the user's words. The others load when the user invokes them or when workflow-router runs them, and it doesn't run every skill. |
| Parallel agents overwrote each other | Give each agent its own worktree, or run them as isolated workers where supported by the platform. |
| A repeating check never finished | The check needs a condition that can pass or fail, not a duration. |
| The reply claims success from a green build | Ask for the real command, flow, stored value, or profile. That's the prove-it-works principle. |

For a run that drifts, [`references/prompting.md`](references/prompting.md) has one-line steers.

## Make pstack my own

- Invoke workflow-router with "write a skill for <workflow>" to run the authoring playbook. The eval playbook tests a skill change blind.
- Fix a misbehaving skill in its own PR, not inside the feature work where it went wrong.


## Reply

Lead with the answer. Give at most one example prompt in a code block, adapted from [`references/recipes.md`](references/recipes.md) when one fits, then the link to that file. Keep it short unless the user asked for the whole map.
