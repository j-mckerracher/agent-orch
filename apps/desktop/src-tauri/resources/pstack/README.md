# MC pstack

The skills published here [mayo-skills/skills/engineering/pstack](https://github.com/mc-innersource/mayo-skills/tree/main/skills/engineering/pstack) are designed to enable high velocity engineering. It is a starter set of agent skills and one routing agent for planning, building, reviewing and verifying engineering work. The skills are adapted from [pstack](https://github.com/cursor/plugins/tree/main/pstack) 0.15.17 (MIT, by Lauren Tan) and packaged as a Claude Code plugin.

- **42 skills** and **1 agent** (`pstack:workflow-agent`), under `skills/engineering/pstack/`.
- Start with `workflow-help` (ask it how to use the pack) or `workflow-router` (it picks a playbook for your task).

## Install

The pack is Tier 1 in the registry (DPES-1104), so the registry installer installs a pstack skill without
`--include-experimental`, for Claude Code only. This example installs one skill for your user:

```bash
node registry/install.js --skill plain-english --agent claude-code --scope user --yes
```

A registry install gives a single skill directory, not the sibling skills or the agent. Use the plugin install
for `workflow-router` and for skills that route to others, such as `workflow-help`.

The marketplace route is the plugin install, which also gives you `pstack:workflow-agent` and works in
Copilot CLI and Codex CLI. Add the Mayo skills marketplace, then install the plugin:

```text
/plugin marketplace add mc-innersource/mayo-skills
/plugin install pstack@mayo-skills
```

The same steps work from a terminal:

```bash
claude plugin marketplace add mc-innersource/mayo-skills
claude plugin install pstack@mayo-skills
```

- The repository is private. Claude Code uses your machine's git credentials (SSH first, then HTTPS), so `gh auth login` and `gh auth setup-git` are enough.
- Add the marketplace from the repository (GitHub or a local clone), not from a raw URL. The plugin's relative `source` does not resolve from a bare `marketplace.json` URL.
- After installing, skills appear as `/pstack:<skill>`, for example `/pstack:workflow-router`. The short form `/<skill>` also works when no other command has that name.

### GitHub Copilot CLI

Copilot CLI reads the same `.claude-plugin/` manifests:

```bash
copilot plugin marketplace add mc-innersource/mayo-skills
copilot plugin install pstack@mayo-skills
```

All 42 skills and `pstack:workflow-agent` load. Copilot caches marketplace installs, so reinstall to pick up a new version.

### Codex CLI

Codex also reads the same manifests:

```bash
codex plugin marketplace add mc-innersource/mayo-skills
codex plugin add pstack@mayo-skills
```

Start a new session after installing. Skills are namespaced `pstack:<skill>`.

Codex plugins cannot ship agents, so the plugin's `agents/workflow-agent.md` is ignored. To get the routing agent, copy the Codex version into your personal agents folder:

```bash
mkdir -p ~/.codex/agents
cp ~/.codex/plugins/cache/mayo-skills/pstack/*/codex/agents/workflow-agent.toml ~/.codex/agents/
```

If installing from a repo clone instead, copy `skills/engineering/pstack/codex/agents/workflow-agent.toml` from the clone root.

The Codex agent is registered as `pstack:workflow-agent`, the same name the skills delegate to. Without it, `workflow-router` playbooks that delegate to the agent fail to resolve the agent type.

## What is in the pack

### Start here

| Skill | Use it to |
| --- | --- |
| `workflow-help` | Ask how the pack works and which skill fits your task |
| `workflow-router` | Match a task to a playbook (bug fix, feature, refactor, babysit a PR, orchestrate a project) and follow it |
| `setup-model-roles` | Choose which model each role uses, saved to `.pstack/models.md` |

### Understand

| Skill | Use it to |
| --- | --- |
| `explain-code` | Explain how code works before you change it |
| `teach` | Explain a body of work so you actually understand it |
| `recall-my-work` | Rebuild your recent working context across chats |
| `chat-recap` | Catch up on everything in the current chat since your last message |
| `plain-english` | Restate the last message without jargon |

### Design

| Skill | Use it to |
| --- | --- |
| `architect` | Sketch types, signatures and module structure before code |
| `design-playbook` | Design an auditable playbook for large or cross-cutting work |
| `best-of-n` | Run several attempts at one task and combine the best parts |

### Review and verify

| Skill | Use it to |
| --- | --- |
| `adversarial-review` | Review a change with several independent reviewers |
| `blast-radius` | Find what a change could break outside the diff |
| `benchmark-checklist` | Vet a performance measurement before you report it |
| `tdd` | Reproduce a bug with a failing test, then fix it |
| `parallel-workers` | Fan out workers on independent slices and merge one report |

### Quality

| Skill | Use it to |
| --- | --- |
| `prevent-repeat-mistakes` | Make mistakes agents keep repeating impossible to repeat |
| `remove-ai-tells` | Cut AI tells from writing |

### Principles

`workflow-router` reads these as it works. You can also load one directly: `principle-attack-the-premise`, `principle-boundary-discipline`, `principle-build-reusable-tools`, `principle-data-structures-first`, `principle-encode-lessons-in-structure`, `principle-exhaust-the-design-space`, `principle-experience-first`, `principle-explain-the-number`, `principle-fix-root-causes`, `principle-guard-the-context-window`, `principle-make-operations-idempotent`, `principle-make-the-smallest-change`, `principle-migrate-callers-then-delete-legacy-apis`, `principle-minimize-reader-load`, `principle-model-the-domain`, `principle-never-block-on-the-human`, `principle-outcome-oriented-execution`, `principle-prove-it-works`, `principle-redesign-from-first-principles`, `principle-separate-before-serializing-shared-state`, `principle-sequence-verifiable-units`, `principle-subtract-before-you-add`, `principle-test-behavior-not-implementation`, `principle-type-system-discipline`.

### Agent

`pstack:workflow-agent` is the routing target for `workflow-router`. The bare name `workflow-agent` does not resolve when you delegate. Several playbooks delegate work to it, and it reads the `workflow-router` skill in full before it starts.

## Model roles

Skills that fan out work (`best-of-n`, `parallel-workers`, `adversarial-review`, `explain-code`, `architect`) read a model per role from `.pstack/models.md` in your project. Run `setup-model-roles` to create it. If the file or a role line is missing, those skills use the parent chat's model.

### Panels and seats

Some skills run several models on one task. Each model run is a seat. `best-of-n` runs candidate seats and a judge seat, and `adversarial-review` runs reviewer seats. The rules below are the host panel contract, [docs/panel-receipts.md](https://github.com/mc-innersource/motif-hve-multi-agent-orchestrator/blob/dc7418a4f5a0b5cef870889dd010986c394130d9/docs/panel-receipts.md) in `motif-hve-multi-agent-orchestrator`, pinned to the commit that merged it (pull request 73). This pack does not include the host scripts.

**Status in this pack.** The host contract has landed, but the skills here do not apply it yet. This pack reads no `model-capabilities.md` file and writes no seat records. Their own fallback text differs from the host rules. `best-of-n` (`SKILL.md` line 20) and `adversarial-review` (`SKILL.md` line 34) say to run an unavailable seat on an available model of the same family and say so, and otherwise to use the highest-reasoning model available. The host contract never assigns a seat a different model and refuses a differing resolved model without a reason. The canonical HVE half of this work is held under DPES-780, so the skills keep their current text. Read the rules below as the host contract's behavior, not as what these skills do today.

To trace one seat in a host record, follow it through four stages. Configuration is the role line in `.pstack/models.md`. Resolution is `resolved_model` or an `unresolved` reason. Execution is `outcome`, observed identity, and `output`. Synthesis is the coverage gaps and the diversity claim.

**Seat fields.** A seat has twelve fields, tab-separated in the host seats file, in this order: `seat_id`, `role`, `seat_kind`, `judges`, `requested_model`, `resolved_model`, `outcome`, `observed_model`, `observed_family`, `evidence`, `reason`, `output`. An empty field is written as `-`.

**Seat kinds.** The host format defines two seat kinds, `candidate` and `judge`. A `judge` seat judges one other seat, named in `judges`, and is separate from that seat. A `candidate` seat has `-` in `judges`. The host contract defines no seat kind for reviewers, and this pack does not map `adversarial-review` reviewers onto either kind, so the examples do not show reviewer seats as host records.

**Resolution.** A seat keeps its requested model only when the capability source, a `model-capabilities.md` file, has an entry for that model with `nested` and `available` both `true`. Otherwise the seat is `unresolved`, and its `reason` names the cause. A seat is never assigned a different model, and no seat is dropped. A resolved model that differs from the requested model needs a `reason`. Without one, the seat is refused as a silent fallback.

**Execution and identity.** Requested, resolved, and observed identity are separate fields and are never merged. An observed family is never inferred from a model or source name. A completed seat cannot have an `unresolved` model. An unresolved seat needs a `reason` and cannot complete. A failed seat needs a `reason`.

**Coverage.** A seat that did not complete is named as a coverage gap, with its outcome and reason. Completed outputs stay listed beside the gap. A role can declare a minimum number of completed seats. A panel below any declared minimum, or with any failed seat, reports `incomplete`.

**Judges and diversity.** A judge in the same family as the seat it judges is reduced diversity. A judge with unknown identity is not proven separate. A panel makes only the diversity claim its completed seats support:

- No completed seats: `none`.
- A completed seat with unknown identity: `unknown`, with no diversity claim.
- One model across several contexts: independent contexts, with no cross-family claim.
- Several families, each with evidence: cross-family.
- One family across several models or seats: reduced diversity.

A single-family panel is reported as reduced diversity, not as failed.

The `best-of-n` and `adversarial-review` examples under `example/` show these fields in illustrative output. No model ran in them. They show the shape of a trace, not evidence that the host behaves as shown, and not evidence that the skills apply these rules.

## Layout

```text
pstack/
├── .claude-plugin/plugin.json   # plugin manifest: lists each skill folder
├── agents/workflow-agent.md     # the plugin's agent (Claude Code, Copilot CLI)
├── codex/agents/workflow-agent.toml  # Codex version; copy to ~/.codex/agents/
├── <skill-name>/                # one skill: SKILL.md, example/, and optional references/ and playbooks/
├── LICENSE                      # MIT, from upstream pstack
├── UPSTREAM.md                  # where the pack came from and how it differs
└── README.md
```

Each skill follows the canonical root layout from [ADR-002](../../../docs/decisions/ADR-002-canonical-skill-package-and-installer.md) and carries `owner`, `platform` and `domain` frontmatter. The plugin manifest lists each `<skill-name>/claude-code` folder explicitly, so adding a skill means adding its folder to `.claude-plugin/plugin.json`. The agent loads from the default `agents/` directory and uses the `background` frontmatter field.

## Known limits

- **Plugin install only.** `platform: agent-agnostic` describes the skill text, not where it installs. The plugin
  installs in Claude Code, Copilot CLI and Codex CLI. The registry installer supports only Claude Code for this pack
  (every skill declares only `claude-code`) and has no Codex or GitHub Copilot install path for it.
  `pstack:workflow-agent` exists only with the plugin install.
- **Codex needs a manual agent step.** Codex plugins cannot ship agents, so copy `codex/agents/workflow-agent.toml`
  yourself (see above).
- **Playbooks assume subagents and background work.** The wording is platform-neutral, but how well a playbook runs
  depends on what your agent platform supports.
- **Registry installs copy the skill directory only.** `registry/install.js` copies each skill's whole directory, but
  not pack-level files such as `agents/`, `codex/`, or the plugin manifest. Install the plugin to get
  `pstack:workflow-agent` and the full pack.

## Attribution

Adapted from pstack by Lauren Tan, licensed under the MIT License (see [LICENSE](LICENSE)). [UPSTREAM.md](UPSTREAM.md) lists what was removed, renamed or changed.
