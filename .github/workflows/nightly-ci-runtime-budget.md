---
name: Nightly CI Runtime Budget
description: Nightly audit that ensures all CI workflows complete within 5 minutes and opens a PR when optimizations are needed.
strict: true
on:
  schedule:
    # GitHub Actions cron uses UTC; 23:59 US Central is 04:59 UTC (CDT) and 05:59 UTC (CST).
    # Both fire and the workflow prompt gates execution on the current America/Chicago clock.
    - cron: "59 4 * * *"
    - cron: "59 5 * * *"
  workflow_dispatch:
concurrency:
  group: nightly-ci-runtime-budget
  cancel-in-progress: false
timeout-minutes: 45
permissions:
  actions: read
  contents: read
  issues: read
  pull-requests: read
  copilot-requests: write
network:
  allowed:
    - defaults
    - rust
    - node
tools:
  github:
    mode: gh-proxy
    toolsets: [repos, actions, issues, pull_requests]
  bash: ["*"]
safe-outputs:
  messages:
    body-header: |
      <!-- ai-pr-review:work-items:start -->
      ```yaml
      schema_version: "1.0"

      exemption:
        requested: true
        reason: internal-maintenance
      ```
      <!-- ai-pr-review:work-items:end -->
  create-pull-request:
    branch-prefix: "perf/nightly-ci-"
    draft: true
    labels: [pr-review/work-item-exempt]
    allowed-files:
      - "scripts/ci/*.mjs"
      - "scripts/ci/**/*.mjs"
      - "scripts/ci/*.ps1"
      - "scripts/ci/**/*.ps1"
      - "crates/**/*test*.rs"
      - "crates/*/tests/*.rs"
      - "crates/**/tests/**/*.rs"
      - "apps/desktop/**/*.test.ts"
      - "apps/desktop/**/*.test.tsx"
      - "apps/desktop/src-tauri/**/*test*.rs"
      - "apps/desktop/src-tauri/tests/*.rs"
      - "apps/desktop/src-tauri/tests/**/*.rs"
    excluded-files:
      - "scripts/ci/assignment-profile.mjs"
      - "scripts/ci/gates.mjs"
      - "scripts/ci/parse.mjs"
      - "scripts/ci/verdict.mjs"
      - "scripts/ci/macos-test-names.json"
      - "scripts/ci/windows-test-names.json"
      - "STRATEGY.md"
      - "AGENTS.md"
    protected-files: blocked
    if-no-changes: "ignore"
  create-issue:
    title-prefix: "[nightly-ci-budget] "
    labels: [ci, performance]
    max: 1
---

# Nightly CI Runtime Budget

Ensure every CI workflow in `${{ github.repository }}` completes within the **5-minute (300-second) runtime budget** without weakening any verification gate.

## Time-Window Gate (23:59 US Central)

Because GitHub Actions `schedule` runs in UTC and US Central shifts between CDT (`UTC-5`) and CST (`UTC-6`), two cron entries fire at `04:59 UTC` and `05:59 UTC`.

- If triggered by `schedule` (not `workflow_dispatch`), first run `TZ=America/Chicago date +%H:%M` in bash.
- Proceed only when the Central clock is between `23:55` and `00:20` (that is, `23:55`–`23:59` or `00:00`–`00:20`, accounting for GitHub Actions cron dispatch delay while rejecting the opposite CST/CDT slot at `22:59`–`23:20` or `00:59`–`01:20`).
- Outside `23:55`–`00:20` America/Chicago, immediately call `noop` with reason `Outside 23:59 America/Chicago window (DST offset slot)` and stop.

## Non-Negotiable Guardrails

- Read `STRATEGY.md` first. Never weaken any verification gate, remove or skip tests or checks, drop required platforms, or edit gate-policy/verdict files (`scripts/ci/assignment-profile.mjs`, `scripts/ci/gates.mjs`, `scripts/ci/parse.mjs`, `scripts/ci/verdict.mjs`, `scripts/ci/macos-test-names.json`, `scripts/ci/windows-test-names.json`), test-runner configs (`apps/desktop/vitest.config.*`), or package manifests (`Cargo.toml`, `apps/desktop/package.json`).
- Speed up CI by eliminating real waste: parallelizing or sharding work, **splitting test sets or gate groups that take longer than 5 minutes into smaller parallel sets** (e.g., splitting `JOBS` in `scripts/ci/windows-jobs.mjs` and updating its tests, or partitioning large test binaries/suites while keeping every test running), caching or reusing build artifacts, removing redundant work, reducing unnecessary setup overhead, and fixing genuinely slow tests (sleeps, polling loops, repeated fixture setup, oversized inputs, unparallelized runners).
- Never split `MACOS_JOBS` legs into more legs (DPES-1370). macOS minutes are the most expensive in the organization, and every leg pays for its own runner start, checkout and build, so the legs were merged on purpose. A macOS leg is within budget while it finishes inside its 30-minute timeout. For a slow macOS leg, speed up the tests it runs or report it in a `create_issue`.
- Do not edit `.github/workflows/*.yml`, `apps/desktop/vitest.config.*`, `Cargo.toml`, `apps/desktop/package.json`, or gate-policy scripts directly in a PR. When an optimization or test-set split requires changes in those files (for example, adding matrix/job entries in `.github/workflows/*.yml` or tuning runner/manifest config), open a `create_issue` with the exact timing data and the complete split plan/diff for a human to apply (when the workflow dynamically consumes a list such as `JOBS` from `scripts/ci/windows-jobs.mjs`, split it directly in `scripts/ci/` and open a PR).
- Check open PRs (`gh pr list --state open --search "head:perf/nightly-ci-"`) and open issues (`gh issue list --state open --search "[nightly-ci-budget]"`) before creating outputs so you do not duplicate an existing optimization PR or report.

## Workflow

### 1. Measure Recent CI Wall-Clock Durations

Inspect the last 24–72 hours of completed runs across all CI workflows (including `ci.yml`, `lint.yml`, `audit.yml`, `security.yml`, `policy.yml`, `pr-validate.yml`, `catalog-validate.yml`) on `main` and recent PRs via `gh run list` and `gh api`:

- Compute end-to-end workflow wall-clock duration and per-job / per-step durations for every workflow that exceeded **5 minutes (300 seconds)** (excluding queue wait time where distinguishable, and noting queue wait separately).
- If every CI workflow completed within 5 minutes across recent runs, call `noop` with a brief summary of the observed max durations and stop.

### 2. Identify the Highest-Leverage Bottleneck

For workflows exceeding 5 minutes:

- Drill into the slowest critical-path job(s) and step(s) using `gh run view <run-id> --json jobs` and job logs.
- Distinguish **code/script/test bottlenecks** (slow tests, serial runners in `scripts/ci/`, unsharded test batches, redundant builds, slow Vitest/Cargo config) from **workflow YAML bottlenecks** (`.github/workflows/*.yml` job topology, missing caches, runner sizing).
- When a single test set, gate group, or shard exceeds 5 minutes and cannot be brought under 5 minutes by fixing slow tests alone, **split it into smaller parallel test sets** sized so each shard finishes well under 5 minutes (preserving every test, every prerequisite gate order, and the aggregator verdict).
- Pick one bounded, high-impact optimization or test-split slice per nightly run so the resulting PR stays focused and reviewable.

### 3. Implement and Verify (When Fixable Inside Allowed Paths)

When the bottleneck can be improved inside the allowed files (`scripts/ci/`, test suites, test/build config):

- Implement the smallest change that materially reduces critical-path runtime while preserving every existing assertion, test name, and verification gate.
- Run targeted checks for the touched files (e.g., `node --test "scripts/**/*.test.mjs"` for harness scripts, or targeted crate/test commands) and record the exact commands and before/after timings in the PR body.
- Do not leave untracked scratch files behind.

## Safe Outputs

Choose the narrowest outcome that matches what you found:

- **Open a draft PR (`create_pull_request`)** when you implemented a verified optimization inside the allowed paths.
  - Use Conventional Commits for commits and PR title: `perf(ci): <Short description>` (capital letter after colon, no trailing period, no Jira key).
  - Build the PR body from the org template at `crates/orchestrator-git/tests/fixtures/org_pr_template.md` (drop `<details>` and HTML comments; start at `## Summary`). `safe-outputs.messages.body-header` prepends the `internal-maintenance` exemption block automatically; include `## Ticket` noting the exemption, a timing breakdown table (workflow, job, step, observed duration vs. 5-minute budget), exact commands and before/after timings under `## Testing`, `N/A` under `## Workflow Runs (AI Agents only)`, which `STRATEGY.md` alignment criterion the change meets, and check all required checkboxes.
- **Open a report issue (`create_issue`)** when a CI workflow exceeds 5 minutes and the bottleneck requires changes outside the allowed paths (such as `.github/workflows/*.yml`, runner sizing, or architectural changes). Include the timing breakdown table, critical-path analysis, and a concrete recommended diff/plan.
- **Call `noop`** with a brief reason when outside the 23:59 America/Chicago window, when all CI workflows are within the 5-minute budget, or when an existing open PR/issue already covers the same bottleneck.
