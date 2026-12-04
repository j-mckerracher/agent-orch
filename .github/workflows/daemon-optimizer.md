---
name: Daemon Speed and Memory Optimizer
description: Profile daemon workloads, implement measured speed and memory improvements, and publish the evidence.
strict: true
on:
  workflow_dispatch:
if: github.ref == 'refs/heads/main' && github.event.inputs.aw_context == ''
concurrency:
  group: daemon-optimizer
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
    - rust
tools:
  bash: ["*"]
  github:
    mode: gh-proxy
    toolsets: [pull_requests]
# With gh-aw v0.86.2, set the generated safe_outputs checkout's persist-credentials
# to false after compiling. The following credential setup authenticates PR publication.
safe-outputs:
  report-failure-as-issue: false
  steps:
    - name: Scan the exact candidate before publishing
      if: contains(needs.agent.outputs.output_types, 'create_pull_request')
      run: node scripts/security/scan-agent-candidate.mjs
  report-incomplete:
    create-issue: false
  upload-artifact:
    max-uploads: 1
    retention-days: 14
    allowed-paths:
      - "daemon-optimizer/**"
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
    branch-prefix: "perf/daemon-optimizer-"
    draft: true
    max: 1
    fallback-as-issue: false
    protected-files: blocked
    labels: [pr-review/work-item-exempt]
    allowed-labels: [pr-review/work-item-exempt]
    allowed-files:
      - "crates/orchestrator-daemon/**/*.rs"
      - "crates/orchestrator-agents/**/*.rs"
      - "crates/orchestrator-cloud/**/*.rs"
      - "crates/orchestrator-core/**/*.rs"
      - "crates/orchestrator-diagnostics/**/*.rs"
      - "crates/orchestrator-engine/**/*.rs"
      - "crates/orchestrator-git/**/*.rs"
      - "crates/orchestrator-host-metrics/**/*.rs"
      - "crates/orchestrator-ipc/**/*.rs"
      - "crates/orchestrator-local-usage/**/*.rs"
      - "crates/orchestrator-private-fs/**/*.rs"
      - "crates/orchestrator-runtime/**/*.rs"
      - "crates/orchestrator-store/**/*.rs"
---

# Daemon Speed and Memory Optimizer

Find and implement every verified opportunity to reduce the daemon's latency, CPU time, or memory use within this run.
Read `AGENTS.md` and `STRATEGY.md`. Start at `crates/orchestrator-daemon`. Follow work into supporting crates when a
daemon workload exercises them. Use synthetic state and local fake agents. Check open PRs for overlapping changes.

## Establish a baseline

Inventory the daemon's entry points, long-lived tasks, queues, caches and child processes. Select representative
workloads covering idle operation, startup and recovery, concurrent agent scheduling, persistence, IPC, chat and
streaming, catalog refresh, cancellation, and cleanup where applicable. Model discovery overlapping chat is one
workload. Record coverage and any paths the runner cannot exercise.

Build the dispatched revision and each candidate with the same release settings, toolchain, lockfile, and external
Cargo target directory. Reuse existing benchmarks or drive the real entry points with a repeatable harness.
Use identical fixtures, concurrency and cache state. Warm up and repeat each comparison to expose run-to-run noise.
Measure latency or throughput and CPU alongside peak and post-cleanup resident memory. Sample children separately.
Use CPU sampling or counters and an allocation profiler when available. Fall back to monotonic timings, process CPU
time, allocation counts where available, and Linux process memory samples. Record sampling limitations.

## Apply the Rust Performance Book guidance offline

These notes summarize Nicholas Nethercote's [General Tips](https://nnethercote.github.io/perf-book/general-tips.html).
Use them directly from this workflow. Profile release builds and spend complexity where the profile shows a cost.
Consider better algorithms, data layouts, and fewer calls before tuning individual instructions. Defer unnecessary
work. Measure case frequencies before specializing for short collections or common branches. Check whether repeated
values admit a compact representation and whether lookup locality justifies a bounded cache. Use complementary
profilers to investigate cache misses or branch behavior when relevant. Small gains can accumulate. Explain unusual
code with the measurement that justified it.

## Optimize and remeasure

1. Keep a list of opportunities tied to observed costs. Inspect repeated allocations, cloning, serialization, polling,
   contention, repeated I/O, and retained buffers where profiles point to them. Prioritize by measured impact and
   work through the entire list. Finding or fixing one hotspot is not a stopping condition.
2. For each candidate, make the smallest effective change and compare it to its immediate baseline. Exercise normal,
   concurrent and cleanup paths. Preserve contracts, ordering, correctness, verification, and resource limits.
   Keep reproducible improvements, including small cumulative gains, and discard experiments within measurement
   noise or with unacceptable regressions. Record both speed and memory tradeoffs.
3. Profile the combined patch against the original baseline. Follow newly exposed hotspots and repeat until the
   measured workloads yield no further supported changes or the run budget approaches its limit. Reserve time to
   publish results. Identify every untested or unfinished candidate and its next experiment if coverage is partial.

## Submit improvements and evidence

- Put the report, runnable reproduction harness and sanitized measurements under
  `$RUNNER_TEMP/gh-aw/safeoutputs/upload-artifacts/daemon-optimizer/`. Record SHAs, toolchain, exact commands,
  workloads, sample counts, distributions, per-change deltas and the combined result. Call `upload_artifact` with
  staging-relative path `daemon-optimizer` even if no improvement survives verification.
- Group all retained improvements and their regression coverage into one commit directly on the dispatched revision.
  Check the staged diff and use a Conventional Commit subject beginning with `perf(daemon):`. Call
  `create_pull_request` once for the combined patch. Follow `crates/orchestrator-git/tests/fixtures/org_pr_template.md`.
  Link the run, artifact, and publisher's Trivy scan. Include the per-change evidence, correctness checks, strategy
  alignment and remaining coverage gaps. The publishing job scans the exact candidate before opening its draft PR.
  Leave acceptance to independent review and PR CI.
- With no verified changes, publish the findings without opening a PR. If infrastructure prevents useful profiling,
  upload partial evidence and call `report_incomplete` with the blocker.
