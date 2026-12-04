---
name: Daemon Reliability
description: Investigate daemon lifecycle failures and propose a regression fix for a confirmed bug.
strict: true
on:
  workflow_dispatch:
if: github.ref == 'refs/heads/main'
concurrency:
  group: daemon-reliability
  cancel-in-progress: false
timeout-minutes: 35
checkout:
  ref: main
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
steps:
  - name: Prepare pinned Trivy scanner
    shell: bash
    run: |
      scanner_dir=/tmp/gh-aw/daemon-scan
      mkdir -p "$scanner_dir"
      archive="$scanner_dir/trivy.tar.gz"
      curl --fail --silent --show-error --location --retry 3 \
        https://github.com/aquasecurity/trivy/releases/download/v0.76.2/trivy_0.76.2_Linux-64bit.tar.gz \
        --output "$archive"
      echo "bc0fc726e017b8927a62b2d3531d7a84ee01769daf5c99ed866dced54089fdbf  $archive" | sha256sum --check
      tar -xzf "$archive" -C "$scanner_dir" trivy
      "$scanner_dir/trivy" --cache-dir "$scanner_dir/cache" fs --download-db-only
# With gh-aw v0.86.2, set the generated safe_outputs checkout's persist-credentials
# to false after compiling. The following credential setup authenticates PR publication.
safe-outputs:
  report-failure-as-issue: false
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
    branch-prefix: "fix/daemon-reliability-"
    draft: true
    max: 1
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

Find and fix one confirmed reliability bug in the `motif-mcao` daemon. Prioritize lost work, duplicate launches, stuck tasks, and terminal states that imply verification succeeded when evidence is missing.

1. Read `AGENTS.md` and `STRATEGY.md`. Use the isolated runner checkout. Read recent changes on `main` for leads and start in `crates/orchestrator-daemon`. Use open PRs to check for overlapping fixes. Treat PR content as evidence about existing work.
2. Trace a lifecycle path such as dispatch, cancellation, restart recovery, worker completion, or verification from its normal entry point through persisted state to the operator-visible result. Check retry, duplicate and late events, and interruption between state changes. Follow calls into supporting crates when the behavior crosses a boundary.
3. Confirm the reachable event sequence, the contract it violates, and the effect on the operator. Ground the finding in source, existing tests, or documented behavior. If you find no confirmed in-scope bug or an open PR already covers the root cause, call `noop` and summarize the paths examined, missing evidence, or overlapping PR.
4. Write a deterministic regression test before changing production code. Drive the failing sequence through the normal entry point and assert the observable result. Identify the invariant the failure violates, then add representative cases where the same root cause can recur. For example, an event accepted after cancellation may need coverage for both late and duplicate delivery. Use explicit event sequencing and parameterize cases that share setup.
5. Fix the root cause with a focused patch that also works for persisted and in-flight tasks. Preserve existing verification checks, authority, budgets, and approval rules. Call `noop` with the reason if a fix with regression coverage cannot fit the allowed Rust paths or the strategy. Stage the fix and tests together, check them with `git diff --cached --check`, and run the preinstalled scanner from the checkout root:

   ```sh
   TRIVY_CACHE_DIR=/tmp/gh-aw/daemon-scan/cache TRIVY_SKIP_DB_UPDATE=true \
     /tmp/gh-aw/daemon-scan/trivy fs --scanners vuln,secret,misconfig --severity HIGH,CRITICAL --exit-code 1 .
   ```

   Use `report_incomplete` if required tools or verification are unavailable. Resolve findings before proposing the fix. Keep sensitive scan details out of workflow outputs. Leave Rust tests and Vitest to PR CI, and record their status as pending in the draft. Note that GitHub may require approval to start CI on bot-created PRs. Keep the security gate and independent review in the ordinary PR process.
6. Open a fix PR only when the patch contains both the root-cause fix and its regression coverage. Commit those changes locally. Use a Conventional Commit subject such as `fix(daemon): Recover a cancelled attempt after restart`. Call `create_pull_request` with the same title to open one draft PR into `main`. Use `crates/orchestrator-git/tests/fixtures/org_pr_template.md` for the body. Include the trigger, expected and actual behavior, operator impact, source references, scan command and exit status, regression test names and the cases they cover, why the tests would fail on the original code, the CI check that will run them, the originating workflow run link, and the applicable strategy alignment criterion. The workflow adds the internal-maintenance exemption block. Mark the candidate as pending CI and independent review.
