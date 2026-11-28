<!-- Verbatim copy of mc-innersource/.github PULL_REQUEST_TEMPLATE.md, fetched 2026-11-28. Only these two comment lines are ours. -->
<!-- markdownlint-disable MD026 MD033 -->
<details>
<summary>Instructions for AI Agents</summary>

<!-- ai-pr-review:pr-metadata:start -->
```yaml
schema_version: "1.0"
title_format: "type(scope)!: Description"
allowed_types: [feat, fix, update, docs, style, refactor, perf, test, build, ci, chore, upgrade, revert]
breaking_change: "append ! after type, e.g. feat!: ..."
scope: optional
description_case: sentence
```
<!-- ai-pr-review:pr-metadata:end -->

**PR title:** `type(scope): Description`. Description starts with a capital letter. If `primary.provider` is `jira`, include the Jira key: `type(scope): PROJ-123 - Description`.

**Allowed types:** `feat` `fix` `update` `docs` `style` `refactor` `perf` `test` `build` `ci` `chore` `upgrade` `revert`. Append `!` for breaking changes, e.g. `feat!: ...`

**Workflow Runs:** Link every CI/CD run triggered during implementation in the Workflow Runs section, not just the final green run. Example: `https://github.com/{org}/{repo}/actions/runs/{run-id}`. If run links are not available at PR creation time, update the section once runs complete.

**Key decisions:** Document implementation decisions and tradeoffs in the Key decisions section before requesting review. Include rationale for chosen approach, alternatives considered, and any assumptions made.

**Work-item fallback:** If no ticket ID was provided, use Option B in the YAML block with the closest matching reason (`documentation-only`, `typo-only`, `internal-maintenance`, `emergency-hotfix`, or `automated-dependency-update`). Do not invent a ticket ID.

**Required sections (author content in each):**

- Summary
- Ticket link: paste the human-readable URL in the Ticket section
- Work-item YAML block: fill in provider, id, url in the block between the `ai-pr-review:work-items` markers. The AI reviewer reads only that block, not the link above it.
- Plan/Rationale
- Type of Change: check the matching box
- Changes
- Testing
- Workflow Runs (AI Agents only)
- Key Decisions (AI Agents only)
- AI Agent PRs

**Optional (include only if applicable):**

- Breaking Changes and Migration Notes: required if the PR title uses `!`
- Screenshots: required for UI changes
- Reviewer Focus

</details>

## Summary
<!-- One to three sentences: what changed, why the change was made, and what is explicitly out of scope for this PR. -->

## Ticket
<!-- Paste a human-readable link here for reviewers (ADO, Jira, or GitHub issue). ServiceNow: include link for reference only.
     Fill in the YAML block below. The AI reviewer reads only that block - a link alone is not sufficient.
     provider: azure_devops | jira | github
     id: bare identifier only - e.g. PROJ-123 (Jira), 1234567 (Azure DevOps), or 42 (GitHub issue)
     url: full https link to the work item
     No work item: delete the primary block, uncomment the exemption block, and have a maintainer apply the pr-review/work-item-exempt label.
     Leave the opening and closing ``` fences in place.
-->
<!-- ai-pr-review:work-items:start -->
```yaml
schema_version: "1.0"

# Fill in all three fields. provider: azure_devops | jira | github
primary:
  provider:
  id:
  url:

# No work item: delete primary block above, uncomment below, request pr-review/work-item-exempt label from a maintainer.
# Without that label the AI reviewer will flag this PR as non-compliant.
# exemption:
#   requested: true
#   reason:    # documentation-only | typo-only | internal-maintenance | emergency-hotfix | automated-dependency-update
```
<!-- ai-pr-review:work-items:end -->

## Plan/Rationale
<!-- What problem does this solve, and why is this the right approach?
    - Humans: explain intent, tradeoffs, and any non-obvious decisions.
    - AI agents: state the triggering instruction, assumptions made, alternatives considered, confidence level, and where human judgment is most needed.
    - Decisions made during implementation: document these as PR comments, not only here.
-->

## Type of Change

- [ ] `feat` - new feature or capability
- [ ] `fix` - bug fix
- [ ] `update` - enhancement to existing behavior
- [ ] `docs` - documentation only
- [ ] `style` - formatting, no logic change
- [ ] `refactor` - restructuring, no behavior change
- [ ] `perf` - performance improvement
- [ ] `test` - test changes only
- [ ] `build` - build system, CI, tooling
- [ ] `ci` - CI pipeline changes only
- [ ] `chore` - housekeeping, no functional change
- [ ] `upgrade` - dependency version bump
- [ ] `revert` - reverts a prior commit

> If this is a breaking change, append `!` to the type in the PR title (e.g. `feat!: ...`) and complete the Breaking Changes section below.

## Changes
<!-- Specific bulleted changes: what changed, not how. -->

-

## Testing
<!-- Steps to test and verify: unit tests, manual steps, or CI gate. If no tests apply, state why (e.g., documentation-only, covered by existing suite). -->

-

## Workflow Runs (AI Agents only)
<!-- AI Agents: Link every CI/CD run triggered during implementation, not just the final green run.
     If run links are not available at PR creation time, update this section once runs complete, or explain why there were no runs.
     If there was no AI assistance, use the exact text: N/A — no AI assistance
     Example: https://github.com/<org>/<repo>/actions/runs/<run-id>
-->

<details>
<summary>Show run links</summary>

-

</details>

## Key Decisions (AI Agents only)
<!-- AI Agents: Document key decisions and tradeoffs in this section before review is requested. Include rationale for the chosen approach, alternatives considered, and any assumptions made.
     If there was no AI assistance, use the exact text: N/A — no AI assistance
-->

-

## Breaking Changes & Migration Notes (if applicable)
<!-- If breaking: what breaks and how to migrate. Write "None" or "N/A" if not applicable. -->

## Screenshots (if applicable)
<!-- Required for UI and mobile changes. If not applicable, delete the table and write "None." -->

| Before | After |
|--------|-------|
|        |       |

## Reviewer Focus
<!-- Optional. Write "None" or "N/A" if not applicable.
     - Context reviewers should know.
     - Risks: what could go wrong or what remains uncertain.
     - Rollback: how to undo and when to escalate.
     - CODEOWNERS: sensitive paths have an approving review from the designated owner (if configured).
-->

## Checklist

### Required for all PRs:

- [ ] Self-review completed - diff read and verified against intent
- [ ] Changed files are consistent with the stated plan - unintended file changes flagged in Reviewer Focus
- [ ] PR title follows Conventional Commits format: `type(scope): Description` or `type!: Description` (enforced by PR Validate CI check); Jira work items require a Jira key in the title (e.g., `type(scope): PROJ-123 - Description`)
- [ ] Work-item block filled in (provider, id, url) - or exemption declared with reason and `pr-review/work-item-exempt` label applied
- [ ] No secrets, credentials, PHI, or PII included in code, comments, or logs
- [ ] Testing section completed: verification steps, CI gate, or explanation of why none apply

### If applicable:

<!-- Check each item when it applies to this PR AND the requirement has been met.
     If an item applies but is not complete, check it and note the gap in Reviewer Focus.
     Leave unchecked only if the item does not apply to this PR. -->

- [ ] Security scan: no new findings introduced
- [ ] Documentation updated
- [ ] Breaking change migration path documented in Breaking Changes section
- [ ] Rollback or escalation path documented in Reviewer Focus (required for breaking changes and high-risk deploys)
- [ ] Dependent PRs merged or linked (list URLs in Reviewer Focus)

### AI Agent PRs:

<!-- Required for every PR. For a PR with no AI assistance, write
     the exact text "N/A — no AI assistance" in both referenced sections before checking these items. -->

- [ ] Workflow Runs section completed with every AI-agent run linked, or marked `N/A`
- [ ] Key Decisions section completed with AI decisions and tradeoffs, or marked `N/A`

### UI Checks (if applicable):

<!-- Check each item when it applies to this PR AND the requirement has been met.
     If an item applies but is not complete, check it and note the gap in Reviewer Focus.
     Leave unchecked only if the item does not apply to this PR. -->

- [ ] Accessibility tested
- [ ] Cross-browser tested
- [ ] Mobile responsiveness tested
- [ ] Visual regression tested
- [ ] Skyway Design System usage: design tokens used when available
- [ ] Skyway Design System usage: web components used when available
- [ ] UI meets Mayo brand standards
