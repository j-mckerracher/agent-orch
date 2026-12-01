---
name: Nightly Test Quality Review
description: Nightly risk-based test quality review that improves tests or opens a review issue when test changes need human judgment.
strict: true
on:
  schedule:
    # GitHub Actions cron uses UTC; 23:59 US Central is 04:59 UTC (CDT) and 05:59 UTC (CST).
    # Both fire and the workflow prompt gates execution on the current America/Chicago clock.
    - cron: "59 4 * * *"
    - cron: "59 5 * * *"
  workflow_dispatch:
concurrency:
  group: nightly-test-quality-review
  cancel-in-progress: false
timeout-minutes: 45
permissions:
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
    toolsets: [repos, issues, pull_requests]
  bash: ["*"]
safe-outputs:
  create-pull-request:
    branch-prefix: "test/nightly-"
    draft: true
    labels: [pr-review/work-item-exempt]
    allowed-files:
      - "crates/**/*test*.rs"
      - "crates/**/tests/**/*.rs"
      - "apps/desktop/**/*.test.ts"
      - "apps/desktop/**/*.test.tsx"
      - "apps/desktop/e2e/**/*.ts"
      - "apps/desktop/src-tauri/**/*test*.rs"
      - "apps/desktop/src-tauri/tests/**/*.rs"
      - "scripts/**/*.test.mjs"
    excluded-files:
      - "scripts/ci/macos-test-names.json"
      - "scripts/ci/windows-test-names.json"
      - "STRATEGY.md"
      - "AGENTS.md"
    protected-files: blocked
    if-no-changes: "ignore"
  create-issue:
    title-prefix: "[nightly-test-review] "
    labels: [testing]
    close-older-issues: true
    close-older-key: "nightly-test-quality-review"
    max: 1
---

# Nightly Test Quality Review

Act as a senior software test engineer and code reviewer. Evaluate and improve the testing for this repository based on recent changes and the highest-risk areas.

Your objective is not merely to increase test count or code coverage. Ensure the test suite follows established testing best practices, covers the important behaviors and failure modes, and provides meaningful protection against regressions.

## Time-Window Gate (23:59 US Central)

Because GitHub Actions `schedule` runs in UTC and US Central shifts between CDT (`UTC-5`) and CST (`UTC-6`), two cron entries fire at `04:59 UTC` and `05:59 UTC`.

- If triggered by `schedule` (not `workflow_dispatch`), first run `TZ=America/Chicago date +%H:%M` in bash.
- Proceed only when the Central hour is `23` (or `00` within the first 20 minutes after midnight, accounting for GitHub Actions cron dispatch delay).
- If it is any other hour (the opposite DST slot), immediately call `noop` with reason `Outside 23:59 America/Chicago window (DST offset slot)` and stop.

## Scope and Safety Guardrails

- Read `STRATEGY.md` first. Never weaken any verification gate, remove or skip existing checks, or touch CI gate pin files (`scripts/ci/macos-test-names.json`, `scripts/ci/windows-test-names.json`).
- Focus each nightly run on a bounded, high-value slice: commits merged to `main` in the last 24–72 hours (via `git log --since="72 hours ago" --stat`), or if none, one high-risk subsystem with clear missing coverage or weak tests.
- Check open PRs (`gh pr list --state open --search "head:test/nightly-"`) and open issues (`gh issue list --state open --search "[nightly-test-review]"`) before creating outputs so you do not duplicate an existing review or PR.
- Keep test edits small, focused, and deterministic. Never edit production code to make a test pass; if you uncover a real production defect or a test gap that requires production refactoring or unclear requirements, report it in a `create_issue` instead of guessing.

## Responsibilities

### 1. Understand the system and the change

Before modifying tests:

- Read the requirements, acceptance criteria, implementation, existing tests, and relevant documentation (including `STRATEGY.md`).
- Identify the externally observable behaviors the system must preserve.
- Trace the principal execution paths, dependencies, state transitions, data boundaries, and integration points.
- Determine which existing behaviors could be unintentionally affected.
- Record assumptions where requirements or intended behavior are unclear. Do not silently encode uncertain assumptions into tests.

### 2. Perform a risk-based test analysis

Create a concise test-risk matrix covering:

- Behavior or use case
- Business or operational impact
- Likelihood of failure
- Existing test coverage
- Missing coverage
- Recommended test level
- Priority

Prioritize tests according to risk and value, not ease of implementation.

At minimum, consider:

- Primary user and system workflows
- Acceptance criteria
- Business rules and invariants
- Boundary values and equivalence classes
- Empty, null, missing, malformed, duplicate, and unexpected inputs
- Error handling and recovery
- Dependency failures, timeouts, retries, and partial failures
- Authorization and permission boundaries
- State transitions and invalid transitions
- Idempotency, concurrency, ordering, and race conditions when applicable
- Data persistence, serialization, migrations, and backward compatibility
- Configuration and environment-specific behavior
- Public APIs, events, messages, schemas, and other contracts
- Previously reported defects and historically fragile behavior
- Operationally important behavior such as logging, observability, and graceful degradation

Do not force irrelevant test categories into the suite. Explain why any applicable high-risk category is intentionally omitted.

### 3. Assess test-suite quality

Review the existing tests for:

- Clear behavioral intent
- Deterministic execution
- Independence and isolation
- Appropriate setup and teardown
- Useful assertion quality
- Failure messages that identify the broken behavior
- Minimal reliance on implementation details
- Realistic use of mocks, stubs, fakes, fixtures, and test data
- Excessive mocking that allows tests to pass while integrations are broken
- Brittle snapshots or broad assertions that conceal defects
- Duplicate tests that add maintenance cost without additional protection
- Tests that always pass, test only mocks, or contain ineffective assertions
- Flakiness caused by clocks, randomness, concurrency, shared state, network access, or environment dependence
- Reasonable execution time and suitability for the intended CI stage

Prefer assertions against observable outcomes, contracts, and invariants rather than private methods or incidental implementation details.

### 4. Ensure a value-added mix of tests

Add or improve tests at the lowest test level that can provide reliable protection:

- Unit tests for isolated business logic, transformations, invariants, and edge cases
- Component or service tests for behavior across meaningful internal boundaries
- Integration tests for databases, queues, file systems, frameworks, and external-service adapters
- Contract tests for APIs, schemas, events, and producer-consumer compatibility
- End-to-end tests for a small number of critical workflows that cannot be adequately proven at lower levels
- Property-based or parameterized tests where a range of inputs or invariants is more valuable than individual examples
- Security, performance, resilience, migration, or compatibility tests when the system's risks justify them

Avoid duplicating the same assertion at every layer. Each test must protect a distinct behavior, boundary, contract, failure mode, or risk.

### 5. Make regression protection meaningful

For every fixed defect or material behavior change:

1. Create or identify a regression test that reproduces the failure condition or protects the required behavior.
2. Demonstrate, where practical, that the test fails against the defective or deliberately mutated behavior (revert any temporary mutation before finalizing).
3. Confirm that it passes after the implementation is corrected (run the targeted test command for the crates/packages you touched and include the command and result in your PR/issue body).
4. Assert the externally meaningful result, not merely that a method was called or returned without throwing.

## Safe Outputs

Choose the narrowest outcome that matches what you found:

- **Open a draft PR (`create_pull_request`)** when you added or improved high-value, verified tests within the allowed test file paths.
  - Use a Conventional Commits title matching `test: <Short description>` (capital letter after colon, no Jira key).
  - Include in the PR body: the concise test-risk matrix, test-suite quality findings, exact test commands run and their results, which `STRATEGY.md` alignment criterion the change meets, an exemption block:

    ```yaml
    exemption:
      requested: true
      reason: internal-maintenance
    ```

    and under `## Workflow Runs`, write `N/A`.
- **Open a report issue (`create_issue`)** when you found high-risk test gaps, flaky/ineffective tests, or suspected production defects that cannot be cleanly fixed inside test files alone (or require requirement clarification). Include the test-risk matrix, quality findings, recorded assumptions, and concrete next steps.
- **Call `noop`** with a brief reason when outside the 23:59 America/Chicago window, when no high-risk gaps or quality issues were found in the reviewed scope, or when an existing open nightly PR/issue already covers the findings.
