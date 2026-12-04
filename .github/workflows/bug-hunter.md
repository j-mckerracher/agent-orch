---
name: MCAO Bug Hunter
description: Investigate a reproducible software bug in MCAO and publish evidence and a regression test plan.
strict: true
on:
  workflow_dispatch:
if: github.ref == 'refs/heads/main' && inputs.aw_context == ''
concurrency:
  group: mcao-bug-hunter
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
    - node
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
      - "bug-hunter/**"
---

# MCAO Bug Hunter

Investigate a reproducible software defect anywhere in MCAO. Read `AGENTS.md` and `STRATEGY.md` first. Use the dispatched
revision, recent changes, and existing tests to choose one behavior with a plausible user-visible failure. Consider the
desktop UI, daemon, scheduler, persistence, and worker lifecycle. Follow the behavior across component boundaries when
needed. Use synthetic inputs and isolated state on the Actions runner. Keep instrumentation and fixtures temporary and
the tracked checkout clean.

## Reproduce the behavior

1. Identify the expected behavior from a contract, test, or normal entry point. Trace the path from the user's action
   or triggering event to the observable result. Choose the smallest reproduction that can distinguish expected from
   actual behavior.
2. Exercise the failure through the normal entry point using existing test utilities or synthetic fixtures. Compare it
   with a control case and repeat the run when timing or resource use matters. Use explicit event ordering for races.
   Bound the run and clean up any harness processes and state.
3. Record the revision, environment, exact commands, and observed outcomes. Collect the relevant evidence for the bug,
   such as a state transition trace, timing comparison, or resource sample. Label findings as confirmed or unconfirmed
   based on the evidence.

For example, to investigate whether model discovery stalls chat, hold discovery at a barrier with a fake provider and
compare when the caller receives the first chat response with and without discovery in flight. Compare cold and warm
caches if cache state affects the result. Sample memory and child process lifetimes when the suspected defect involves
resource growth or cleanup.

## Publish evidence

Write `report.md` under `$RUNNER_TEMP/gh-aw/safeoutputs/upload-artifacts/bug-hunter/`. For each confirmed bug, include the
trigger, expected and actual behavior, user impact, relevant source locations, and evidence. Recommend a focused fix
and a deterministic regression check for the original failure and representative cases that share its root cause.
Record the paths investigated, checks run, and any gaps in coverage. Include the reproduction fixture and the sanitized
records needed to verify the result.

Call `upload_artifact` with the staging-relative path `bug-hunter`, including when the investigation finds no
confirmed defect. If necessary tooling or data is unavailable, include the blocker and available evidence in the
artifact and call `report_incomplete`.
