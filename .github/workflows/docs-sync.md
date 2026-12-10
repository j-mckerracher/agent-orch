---
name: Docs Sync
description: Audit documentation against recent changes on main and open a PR when updates are needed.
strict: true
on:
  workflow_dispatch:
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
# With gh-aw v0.86.2, set the generated safe_outputs checkout's persist-credentials
# to false after compiling. The following credential setup authenticates PR publication.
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

Audit recent commits on `main` against current documentation in `${{ github.repository }}`.

## Instructions

1. **Inspect recent changes.** The checkout is shallow, so use the GitHub API to inspect the latest five commits on `main` and their diffs: `gh api "repos/${{ github.repository }}/commits?sha=main&per_page=5"` and `gh api "repos/${{ github.repository }}/commits/<sha>"`.
   - Identify what behavior, CLI flags, RPC methods, settings, environment variables, CI gates, build steps, architecture, or file paths changed.
2. **Audit affected documentation.** Check `README.md`, `docs/README.md`, and every relevant file under `docs/` (excluding `docs/evidence/**` and `docs/changelog.md`, which are historical/generated records) plus any affected crate/app `README.md`. Verify every documented claim, command, path, config key, and cross-link against the current code on `main`.
3. **Edit only what drifted.** Update stale or missing documentation to match the code as it exists on `main`:
   - Keep prose concise and factual; match the style of surrounding docs.
   - Follow `.github/linters/.markdown-lint.yml` (standard markdownlint rules; keep links valid and headings structured).
   - Never edit `STRATEGY.md`, `AGENTS.md`, `docs/evidence/**`, `docs/changelog.md`, or non-documentation files.
   - Do not rewrite unrelated sections or invent features not present in code.
4. **Check for an existing open docs-sync PR.** Before creating a new PR, run `gh pr list --state open --search "head:docs/"` to see if an open docs-sync PR already covers these exact changes. If it already covers them, call `noop`.
5. **Commit and open a pull request only if you made real documentation updates.**
   - Use Conventional Commits for every commit subject: `docs: <Short description>` or `docs(<scope>): <Short description>` (capital letter after colon, imperative mood, no trailing period, no Jira key).
   - Use the `create_pull_request` safe output with a matching Conventional Commits title (`docs: <Short description>`, capital letter after colon, no Jira key).
   - Build the PR body from the complete organization template at `crates/orchestrator-git/tests/fixtures/org_pr_template.md` (drop the leading `<details>` instructions block and HTML comments; start at `## Summary`). Note that the marked `ai-pr-review:work-items` exemption YAML block is automatically prepended by `safe-outputs.messages.body-header` so HTML comment markers survive sanitization; still include `## Ticket` noting the `documentation-only` exemption, fill in `## Summary`, `## Plan/Rationale`, `## Type of Change` (check ``- [x] `docs` - documentation only``), `## Changes`, `## Testing`, `## Workflow Runs (AI Agents only)` (`N/A`), `## Key Decisions (AI Agents only)`, and check every required item in `### Required for all PRs:` and `### AI Agent PRs:`.

## Safe Outputs

- Use `create_pull_request` when documentation updates are needed.
- Use `noop` with a brief reason when the audit finds no documentation updates or an open docs PR already covers them.
