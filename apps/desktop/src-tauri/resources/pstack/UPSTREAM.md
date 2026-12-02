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

## Vendored in motif-mcao

- **Source repo:** `mc-innersource/mayo-skills` (`skills/engineering/pstack/`)
- **Vendored commit:** `d1fba1cbd805fea03eda5fdb86145e7382ee58ca` (2026-12-01)
- **Bundle path:** `apps/desktop/src-tauri/resources/pstack/` (staged to `pstack/` via `apps/desktop/src-tauri/tauri.bundle.conf.json`)
- **MCAO-local patches (preserve on re-sync):**
  1. `workflow-router/SKILL.md`: intake trigger to freeze a verbatim numbered requirements list from the user's request and clarifications.
  2. `workflow-router/playbooks/opening-a-pr.md`: pre-PR **Delivery audit** mapping `git diff <base>...HEAD` back to every requested item, plus MCAO worker brief precedence.
  3. `adversarial-review/SKILL.md`: derive Step 2 Intent from the user's original request and clarifications rather than solely from the diff.
  4. `agents/workflow-agent.md`, `workflow-router/playbooks/shipping.md`, `workflow-router/playbooks/worktree-cleanup.md`: MCAO worker brief precedence (respect allocated checkout, no merges, require explicit human approval for destructive deletions).

## Re-syncing from mayo-skills

Copy `skills/engineering/pstack/` from `mc-innersource/mayo-skills` into `apps/desktop/src-tauri/resources/pstack/`, update the vendored commit SHA above, and re-apply or verify any MCAO-local patches listed above that have not yet been upstreamed.
## Attribution

pstack is authored by Lauren Tan and licensed under the MIT License. See LICENSE for the full text.
