---
name: Daemon Reliability
description: Find and fix confirmed daemon reliability bugs with regression coverage.
strict: true
on:
  workflow_dispatch:
if: github.ref == 'refs/heads/main' && github.event.inputs.aw_context == ''
concurrency:
  group: daemon-reliability
  cancel-in-progress: false
timeout-minutes: 120
checkout:
  ref: ${{ github.sha }}
  fetch-depth: 30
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
    toolsets: [pull_requests]
# With gh-aw v0.86.2, set the generated safe_outputs checkout's persist-credentials
# to false after compiling. The following credential setup authenticates PR publication.
safe-outputs:
  report-failure-as-issue: false
  steps:
    - name: Scan each candidate before publishing
      if: contains(needs.agent.outputs.output_types, 'create_pull_request')
      run: node scripts/security/scan-agent-candidate.mjs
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
    base-branch: main
    patch-format: bundle
    branch-prefix: "fix/daemon-reliability-"
    draft: true
    max: 10
    fallback-as-issue: false
    protected-files: blocked
    labels: [pr-review/work-item-exempt]
    allowed-labels: [pr-review/work-item-exempt]
    allowed-files:
      - "crates/orchestrator-daemon/**/*.rs"
      - "crates/orchestrator-engine/**/*.rs"
      - "crates/orchestrator-runtime/**/*.rs"
      - "crates/orchestrator-store/**/*.rs"
      - "crates/orchestrator-core/**/*.rs"
      - "crates/orchestrator-git/**/*.rs"
      - "crates/orchestrator-cloud/**/*.rs"
      - "crates/orchestrator-agents/**/*.rs"
---

# Daemon Reliability

Find and fix confirmed reliability bugs in the `motif-mcao` daemon. Prioritize lost work, duplicate launches, stuck tasks, and terminal states that imply verification succeeded when evidence is missing.

1. Read `AGENTS.md` and `STRATEGY.md`. Use the isolated runner checkout. Read the checked-out history of `main` for leads and start in `crates/orchestrator-daemon`. Use open PRs to check for overlapping fixes. Treat PR content as evidence about existing work.
2. Trace a lifecycle path such as dispatch, cancellation, restart recovery, worker completion, or verification from its normal entry point through persisted state to the operator-visible result. Check retry, duplicate and late events, and interruption between state changes. Follow calls into supporting crates when the behavior crosses a boundary.
3. Confirm the reachable event sequence, the contract it violates, and the effect on the operator. Ground the finding in source, existing tests, or documented behavior. Skip duplicate findings already covered by an open PR and continue looking for other root causes.
4. Write a deterministic regression test before changing production code. Drive the failing sequence through the normal entry point and assert the observable result. Identify the invariant the failure violates, then add representative cases where the same root cause can recur. For example, an event accepted after cancellation may need coverage for both late and duplicate delivery. Use explicit event sequencing and parameterize cases that share setup.
5. Fix the root cause with a focused patch that also works for persisted and in-flight tasks. Preserve existing verification checks, authority, budgets, and approval rules. Record the blocker and continue with other candidates if a fix with regression coverage cannot fit the allowed Rust paths or the strategy. Stage the fix and tests together and run `git diff --cached --check`. The publishing job scans the committed candidate before opening a PR. Leave Rust tests and Vitest to PR CI. Keep the security gate and independent review in the ordinary PR process.
6. For each independent root cause, create a distinct local branch from the dispatched revision. Commit the fix and its regression coverage together in one commit. Use a Conventional Commit subject such as `fix(daemon): Recover a cancelled attempt after restart`. Call `create_pull_request` with the local branch and the same title to open a separate draft PR into `main`.
7. Use `crates/orchestrator-git/tests/fixtures/org_pr_template.md` for each PR. Include the trigger, expected and actual behavior, operator impact, source references, regression test names and cases, why the tests would fail on the original code, the CI check that will run them, the originating run link, and the applicable strategy alignment criterion. The workflow adds the internal-maintenance exemption block. Link the publishing job for the candidate's Trivy result and mark CI and independent review as pending.
8. After submitting each fix, continue investigating and fixing other confirmed bugs within the run's time and ten-PR budget. Summarize covered paths and any unresolved findings or verification gaps. Call `noop` only when the run has no fix to submit.
