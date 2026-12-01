---
name: Docs Sync
description: Keep repository documentation up to date after a PR merges into main by opening a PR when documentation changes are needed.
strict: true
on:
  pull_request_target:
    types: [closed]
    branches: [main]
  workflow_dispatch:
if: github.event_name == 'workflow_dispatch' || (github.event.pull_request.merged == true && !startsWith(github.event.pull_request.head.ref, 'docs/'))
concurrency:
  group: docs-sync-main
  queue: max
checkout:
  ref: main
permissions:
  contents: read
  pull-requests: read
  copilot-requests: write
network:
  allowed:
    - defaults
tools:
  github:
    mode: gh-proxy
    toolsets: [repos, pull_requests]
  bash: [git, rg, find, ls, wc, cat, head, tail, sed, awk, jq]
safe-outputs:
  messages:
    body-header: |
      <!-- ai-pr-review:work-items:start -->
      ```yaml
      schema_version: "1.0"

      exemption:
        requested: true
        reason: documentation-only
      ```
      <!-- ai-pr-review:work-items:end -->
  create-pull-request:
    branch-prefix: "docs/"
    draft: false
    labels: [pr-review/work-item-exempt]
    allowed-files:
      - "README.md"
      - "docs/*.md"
      - "docs/**/*.md"
      - "apps/**/README.md"
      - "crates/**/README.md"
    excluded-files:
      - "docs/evidence/**"
      - "docs/changelog.md"
      - "STRATEGY.md"
      - "AGENTS.md"
    protected-files:
      policy: blocked
      exclude:
        - "README.md"
    if-no-changes: "ignore"
---

# Documentation Sync

Ensure repository documentation accurately reflects the codebase after a pull request merges into `main`.

## Trigger Context

{{#if github.event.pull_request.number}}
A pull request was merged into `main`: PR #${{ github.event.pull_request.number }} (${{ github.repository }}).
Sanitized PR context:
${{ steps.sanitized.outputs.text }}
{{#else}}
Manual run triggered via `workflow_dispatch` on ${{ github.repository }}. Audit the latest commits on `main` against current documentation.
{{#endif}}

## Instructions

1. **Skip self-loops.** The trigger condition already skips PRs from `docs/` branches (this workflow's own PRs). If the merged PR is otherwise a docs-only PR (only touches `*.md` files), call `noop` with a brief explanation and stop.
2. **Inspect the merged change.**
   - For PR merge runs, inspect the merged PR via `gh pr view` and `gh pr diff`.
   - For manual `workflow_dispatch` runs (the checkout is shallow), inspect recent commits on `main` via the GitHub API (`gh api "repos/${{ github.repository }}/commits?sha=main&per_page=5"` and `gh api "repos/${{ github.repository }}/commits/<sha>"`) to see changed files and diffs.
   - Identify what behavior, CLI flags, RPC methods, settings, environment variables, CI gates, build steps, architecture, or file paths changed.
3. **Audit affected documentation.** Check `README.md`, `docs/README.md`, and every relevant file under `docs/` (excluding `docs/evidence/**` and `docs/changelog.md`, which are historical/generated records) plus any affected crate/app `README.md`. Verify every documented claim, command, path, config key, and cross-link against the current code on `main`.
4. **Edit only what drifted.** Update stale or missing documentation to match the code as it exists on `main`:
   - Keep prose concise and factual; match the style of surrounding docs.
   - Follow `.github/linters/.markdown-lint.yml` (standard markdownlint rules; keep links valid and headings structured).
   - Never edit `STRATEGY.md`, `AGENTS.md`, `docs/evidence/**`, `docs/changelog.md`, or non-documentation files.
   - Do not rewrite unrelated sections or invent features not present in code.
5. **Check for an existing open docs-sync PR.** Before creating a new PR, run `gh pr list --state open --search "head:docs/"` to see if an open docs-sync PR already covers these exact changes. If it already covers them, call `noop`.
6. **Commit and open a pull request only if you made real documentation updates.**
   - Use Conventional Commits for every commit subject: `docs: <Short description>` or `docs(<scope>): <Short description>` (capital letter after colon, imperative mood, no trailing period, no Jira key).
   - Use the `create_pull_request` safe output with a matching Conventional Commits title (`docs: <Short description>`, capital letter after colon, no Jira key).
   - Build the PR body from the complete organization template at `crates/orchestrator-git/tests/fixtures/org_pr_template.md` (drop the leading `<details>` instructions block and HTML comments; start at `## Summary`). Note that the marked `ai-pr-review:work-items` exemption YAML block is automatically prepended by `safe-outputs.messages.body-header` so HTML comment markers survive sanitization; still include `## Ticket` noting the `documentation-only` exemption, fill in `## Summary`, `## Plan/Rationale`, `## Type of Change` (check ``- [x] `docs` - documentation only``), `## Changes`, `## Testing`, `## Workflow Runs (AI Agents only)` (`N/A`), `## Key Decisions (AI Agents only)`, and check every required item in `### Required for all PRs:` and `### AI Agent PRs:`.

## Safe Outputs

- Use `create_pull_request` when documentation updates are needed.
- Use `noop` with a brief reason when the merged PR requires no documentation changes, is already docs-only, or is already covered by an open docs PR.
