# Upstream notes: pstack

This pack is adapted from pstack. pstack is a collection of reusable agent skills and one agent for high-quality, rigorous software engineering. Authored by [Lauren Tan](https://x.com/poteto).

**Upstream:** https://github.com/cursor/plugins/tree/main/pstack
**Version:** 0.15.17
**Copy date:** 2026-10-11
**License:** MIT (see LICENSE)

## What's included

- **42 skills** under `<name>/SKILL.md` (canonical root layout, ADR-002), each with `owner`, `platform`, and `domain` frontmatter and `example/` files.
- **1 agent:** `pstack:workflow-agent` (file `agents/workflow-agent.md`).

## How this copy differs from upstream

This is a modified copy, not a verbatim one.

- **Not vendored:** the upstream guide and README, the `comment-sicko` agent, and the skills `no-comments`, `why`, `reflect`, `show-me-your-work`, `typescript-best-practices`, `create-verification-skill`, `maintain-verification-skill`, `automate-me`, `technical-writing`, and `make-bot-ui`. Upstream's `poteto-mode/scripts/` helpers and five playbooks (trace forensics, session pickup, pause safely, visual parity, runtime forensics) are also omitted.
- **Renamed:** several skills have clearer names, for example `poteto-mode` is `workflow-router`, `how` is `explain-code`, and `arena` is `best-of-n`.
- **Platform-neutral wording:** Cursor-specific text was replaced, and model configuration moved to a plain `.pstack/models.md` file.
- **New file:** `workflow-router/references/decision-trail.md` replaces the format that `show-me-your-work` defined.

## Where things live

Everything sits in this pack folder, `skills/engineering/pstack/`: the skills, the agent, `LICENSE`, this file, the plugin manifest at `.claude-plugin/plugin.json`, and `README.md`. See `README.md` for install steps and the skill index.

## Re-syncing from upstream

Re-syncing needs a rename map from the upstream skill names to the names used here, plus a repeat of the removals above. Compare against upstream before copying anything over, and re-run the skill evaluator on every changed skill.

## Attribution

pstack is authored by Lauren Tan and licensed under the MIT License. See LICENSE for the full text.
