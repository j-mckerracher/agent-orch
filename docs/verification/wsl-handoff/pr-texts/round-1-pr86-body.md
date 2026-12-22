## Summary

- Reruns the current P1 and P6 probes on the disposable distro `mcao-probe-noble` and records the raw results in `docs/verification/wsl-live-probes/evidence-native-gaps.md`.
- AC4 stays **unverified**. In 6 of 6 canonical P1 runs the child was alive before the launcher stop and gone at 30 s, so cleanup never ran in a valid run and there is no `/proc/<pid>` removal to show.
- P6 `create_no_window`: round trip true and no new visible window or taskbar-eligible window in 3 of 3. A `create_new_console` positive control showed a window in 3 of 3, so the watcher can see one.
- Adds an independent review of the PR 85 survivor result. It does not verify AC4.
- Probe changes: `/proc/<pid>` liveness, `verified_gone` null when cleanup did not run, `-HoldVm`, `-Probe`, `-P6Cases`, an `EnumWindows` watcher in P6.

## STRATEGY.md criterion

Meets "makes the evidence that a result is correct stronger, harder to fake or easier to see". Removing the `verified_gone` default of `true` stops an unmeasured value reading as a pass. The window check replaces a step that would otherwise need a person to watch the screen, which STRATEGY.md lists as a thing the engine should handle. No resist criterion matches.

## Things to check

- The probe script differs from the PR 85 copy. Evidence was run from `0d3924fa`. The PR head adds only docs and results on top. The script blob is the same.
- The first pass had a self-match bug: on a fresh VM the liveness check's own `sh -c` took the child's pid and matched its file name. Its artifacts are kept in `results/native-gaps/first-pass-selfmatch-flaw/` and not counted. A `cleanup.attempted` true there is false.
- Window observation is automated. No person watched the screen. Taskbar eligibility is the shell style rule, not a read of the taskbar.
- No code launches an agent through WSL on `main`, so the launch shape is labelled a fixture.
- `detached_process` was not run. A bounded run needs its scope confirmed.
- Jira DPES-1462. The ticket is not complete on this evidence.

## Checks

- `pwsh` parse and run of the probe at `0d3924fa`: P1 six runs, P6 three runs plus one smoke, all exit 0.
- Distro `Ubuntu` stayed `Stopped`. Every WSL call named `mcao-probe-noble`.


## Handoff report

`docs/verification/wsl-live-probes/REPORT-native-gaps-handoff.md` has the state, findings, open decisions, what is not done, how to reproduce, and traps, for whoever continues on another machine.
