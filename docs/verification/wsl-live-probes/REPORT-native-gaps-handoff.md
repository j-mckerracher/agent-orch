# DPES-1462 handoff report: native probe gaps after PR 85

For the agent that continues this work on another machine. This covers PR #86. The DPES-1535 half is in PR #87, `docs/verification/wsl-open-folder/REPORT-handoff.md`. Raw numbers and hashes are in `evidence-native-gaps.md` next to this file. This report is the decisions, the state, and the traps.

## State

- PR #86 is open, mergeable, and has no CI runs. Branch `docs/DPES-1462-native-gap-evidence`, head `ee3154b4`, base `main` `418396eb`.
- DPES-1462 is **not complete**. AC4 (P1 survivor, then cleanup with `/proc/<pid>` removal) is unverified. The required P6 console observation is done, but by automation, not by a person.
- Nothing was done in Jira. Ticket keys are in PR titles only.
- The brief said `motif-mcao` and the Windows fork. The owner told me to treat `motif-mcao` as `agent-orch`, so everything went to `j-mckerracher/agent-orch`. If the real upstream is a different repo, these PRs need to move.

## What was done

1. Changed `apps/desktop/scripts/probe-wsl-adapter.ps1` (commits `bc5f6658`, `0d3924fa`):
   - P1 reads `/proc/<pid>` for existence, state letter, and command line. `alive` needs all three (state not `Z` or `X`). `gone` means `/proc/<pid>` is absent.
   - `cleanup.verified_gone` is `null`, with `verified_gone_basis` `not_measured_cleanup_did_not_run`, when cleanup did not run. The old default of `true` is gone.
   - `-HoldVm` keeps the distro Running with `wsl --exec /bin/sleep 900`.
   - `-Probe` selects P1 to P7. `-P6Cases` selects `create_no_window`, `create_new_console`, `detached_process`. Default `-P6Cases` is `create_no_window` and `detached_process`, as before.
   - P6 polls `EnumWindows` every 15 ms during each case and 1.5 s after. It records new visible top-level windows with process, class, title, and a taskbar-eligible flag. `create_new_console` is the positive control.
   - Metadata gains `git_head`, LF SHA-256 of the probe and child, `probes_selected`, `p6_cases`, `hold_vm`.
2. Fixed a bug in my own new check (`0d3924fa`). On a fresh VM, small pids repeat, and the `sh -c` doing the check can be the pid it is checking. Its command line contains `wsl-probe-child.mjs`, so it matched itself. The grep pattern is now `wsl-probe-child[.]mjs`. The first pass is kept in `results/native-gaps/first-pass-selfmatch-flaw/`. Do not count it.
3. Ran six canonical P1 runs (3 plain, 3 with `-HoldVm`) and three P6 runs. Results are in `results/native-gaps/`.
4. Reviewed the PR 85 survivor result independently. It is in `evidence-native-gaps.md`.
5. Posted a reply on PR 85 (issue comment 7932112108).

## Findings

| Question | Answer | Basis |
|---|---|---|
| Did a canonical P1 child survive the launcher stop? | No. 0 of 6 | `results/native-gaps/p1-*.json` |
| Was it a VM stop or a launcher stop? | Both end the child. With the VM held, `/proc/<pid>` was absent at 30 s in 3 of 3. Without it, the distro was stopped at 30 s in 3 of 3 | same |
| Did cleanup run? | Never, in a valid run | same |
| Was the child alive before the stop? | Yes, 6 of 6 (newly recorded) | `alive_before_stop` |
| `create_no_window`: any visible window or taskbar-eligible window? | None, 3 of 3 | `p6-visibility-*.json` |
| Can the watcher see a window? | Yes. `create_new_console` showed a Windows Terminal window, 3 of 3 | same |
| Is there a production WSL agent launcher on `main`? | No. The only `wsl.exe` use outside the probe is `open_path.rs` (a folder opener) | grep at `418396eb` |

[INFERENCE] The launcher stop ends the child through the WSL relay tearing down the session. Not tested.

## Defects in earlier work

- `p1-keepalive.json` and `p1-graceful-eof.json` from PR 85 record `verified_gone: true` as a runner default when cleanup did not run. Those are not measurements. I did not edit them. PR 85's own notes already say this.
- The old liveness check used `grep -q wsl-probe-child.mjs` on a shell whose own command line contained that text. In PR 85's runs the checked pid was a real child pid on a long-running VM, so I do not think it changed a result. I did not prove that for every run.
- The brief said the child differs between the PR 85 runs and `main`. On this checkout the child blob is the same (`aaadff14687013680e8399203223042cd8f2f245e9d7924ab3018356ec808e5c`). The probe script blob is not, because of my change.

## Decisions waiting on the owner

1. **Detached run.** `detached_process` was not run. The earlier run timed out. The brief says to confirm scope before a separate bounded run. Per-case wait in the script is about 3 minutes worst case (120 s wait, 10 s, two 30 s joins). Ask whether to run one case.
2. **AC4.** It needs a launch shape the adapter really uses, and none exists on `main`. Options: wait for the adapter, or accept the survivor variant as a labelled design candidate. I did not fold it in.
3. **Human observation.** My P6 result is automated. If a person must watch, the steps are in `evidence.md`. Say so, and the automated check can stay as the control.
4. **Review thread.** None of PRs 83, 84, 85 has a review thread, only issue comments. There was nothing to resolve. If a thread exists somewhere else, I did not find it.

## Not done

- The survivor variant was not rerun with the `/proc/<pid>` check, so reaping and zombie state after `kill -9` are still unmeasured.
- Warm P3 (no downstream decision needs it).
- Which factor keeps a survivor-form child alive.
- The `-122 s` VM clock offset cause on the disposable distro. I did not look.

## Reproduce

Needs an interactive Windows 11 session (P6 needs a desktop), PowerShell 7, WSL 2, and a disposable distro with Node. The one used here is `mcao-probe-noble`, built from the Canonical noble WSL rootfs plus Node v22.17.0. The checksum files are in `downloads/`. Never use a work distro.

```powershell
cd apps/desktop/scripts
pwsh -NoProfile -Command "& ./probe-wsl-adapter.ps1 -Distro mcao-probe-noble -Probe P1 -OutputPath C:\tmp\p1.json"
pwsh -NoProfile -Command "& ./probe-wsl-adapter.ps1 -Distro mcao-probe-noble -Probe P1 -HoldVm -OutputPath C:\tmp\p1-hold.json"
pwsh -NoProfile -Command "& ./probe-wsl-adapter.ps1 -Distro mcao-probe-noble -Probe P6 -P6Cases create_no_window,create_new_console -OutputPath C:\tmp\p6.json"
```

Each P1 run takes about 50 s. Each P6 run with two cases takes about 25 s.

## Traps

- `pwsh -File script.ps1 -P6Cases a,b` passes `a,b` as one string and fails validation. Use `-Command "& ./script.ps1 ..."`.
- The probe writes LF. This checkout has `core.autocrlf=true`, so Windows working copies are CRLF. Hashes in the evidence are over the LF blob. Compare with `tr -d '\r' < file | sha256sum`.
- `wsl --terminate <distro>` stops one distro. Do not use `wsl --shutdown`, which would stop a work distro that shares the VM.
- A P1 plain run leaves the distro stopped or idling. A later `wsl --exec` starts it again, so check Running state before reading `/proc`.
- Evidence was run from `0d3924fa`. The PR head adds only docs and results. The probe script blob is the same.

## Files

- `evidence-native-gaps.md`: tables, identity, hashes, not-checked list.
- `results/native-gaps/`: nine run artifacts, the first-pass set, the smoke run, and the rerun log.
- `scripts/`, `results/`, `evidence.md`: PR 85's material, untouched except a pointer line at the top of `evidence.md`.
