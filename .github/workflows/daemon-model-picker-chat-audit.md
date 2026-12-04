---
name: Daemon Model Picker and Chat Audit
description: Measure how model catalog discovery affects daemon chat progress and memory.
strict: true
on:
  workflow_dispatch:
if: github.ref == 'refs/heads/main' && inputs.aw_context == ''
concurrency:
  group: daemon-model-picker-chat-audit
  cancel-in-progress: false
timeout-minutes: 45
checkout:
  fetch-depth: 0
permissions:
  contents: read
  copilot-requests: write
engine: copilot
network:
  allowed:
    - defaults
    - rust
tools:
  bash: ["*"]
safe-outputs:
  report-failure-as-issue: false
  report-incomplete:
    create-issue: false
  upload-artifact:
    max-uploads: 1
    retention-days: 14
    max-size-bytes: 5242880
    allowed-paths:
      - "daemon-model-picker-chat-audit/**"
---

# Daemon Model Picker and Chat Audit

Audit daemon reliability, chat latency, and memory when model-picker catalog discovery overlaps interactive chat. Read
`AGENTS.md` and `STRATEGY.md` first. Keep the investigation on these two paths and the resources they share. Use
synthetic requests and fixtures in an isolated daemon state directory on this Actions runner. Keep any instrumentation
temporary and the tracked checkout clean. Recommend fixes in the report.

## Trace the reported stall

Start from the source at the dispatched commit and the original diffs. Use `git log -p` and inspect `14d1999f` as a
lead. Establish whether the historical change separated processes, avoided waiting on a catalog refresh, or addressed
another dependency. Trace the current catalog request and chat submission from their daemon entry points to the
provider and chat stream. Identify the shared caches, locks, queues, transports, and child lifetimes that can affect
both. Use existing fake-provider fixtures and catalog tests where applicable.

## Measure chat progress and cleanup

- Run both paths through the normal daemon entry points. Use a fake provider that signals when discovery reaches
  an explicit barrier, waits for release, and answers chat immediately. Use an isolated state directory for a cold
  cache and prime the real catalog path for a warm cache. Compare chat alone against chat with discovery held in
  each cache state. Keep the requested provider and model comparable. If a cold cache lacks required model data,
  record that precondition and how the daemon handles it.
- Capture monotonic timestamps for discovery reaching the barrier, chat acceptance, provider receipt of chat, the
  first chat response observed by the caller, and discovery release and exit. Record whether the first response
  arrives while discovery is still held. Bound the wait so a stall leaves a reproducible trace and the harness
  can clean up. Use repeated runs under the same conditions and report sample counts and latency differences.
  If chat waits, use the trace and source to pinpoint the wait or state what could not be attributed.
- Repeat picker refresh and exercise an applicable timeout or cancellation path. Use `ps` or Linux `/proc` to
  sample the daemon and its child processes. Record the sampling interval, PIDs, per-process peak sampled RSS,
  and post-cleanup RSS where the process is still alive. Record child exit or survival and distinguish retained
  growth across cycles from a transient peak. Clean up the harness and its children on success or failure.

## Publish evidence

Write `report.md` in the directory
`$RUNNER_TEMP/gh-aw/safeoutputs/upload-artifacts/daemon-model-picker-chat-audit/` with the revision, runner and
toolchain, exact commands, scenarios, and findings. This staging directory is carried to the safe-outputs job.
For each finding give the triggering condition, user-visible impact, code location, and supporting trace or measurement.
Recommend the smallest supported correction and quantify its tradeoffs where measured. Include a CI regression check
design that holds discovery and asserts receipt of the first chat response before releasing the barrier. Document which
scenarios passed and which historical claims or runtime behaviors remain unknown.

Put the reproduction fixture and sanitized raw event, memory, and process records alongside the report. Include only
files needed to reproduce or verify the audit. Call `upload_artifact` with the staging-relative path
`daemon-model-picker-chat-audit` even when no defect is found. If the build or harness prevents a measurement, include the exact
blocker and available evidence in the artifact and call `report_incomplete`. Use `noop` with the reason if an audit
cannot apply because the model discovery or chat entry point has been removed.
