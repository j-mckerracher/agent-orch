# DPES-1462 P1 and AC4 at current main

Ten more canonical P1 runs, from `main` at `2ef1ebec`, after PRs 86 and 87 merged. Only P1 was run. P3, P6, and the other probes were not repeated. This adds to `evidence-native-gaps.md` and does not replace it. Values are as measured. Inferences are marked `[INFERENCE]`. No work distro was started, stopped, or read. `Ubuntu` was `Stopped` at the start of the runs and at the last check.

## Result

| Item | Result |
|---|---|
| AC4, P1 survivor then cleanup with `/proc/<pid>` removal | **Still unverified.** 0 of 10 new runs had a child alive at 30 s. Counting the six in `evidence-native-gaps.md`, 0 of 16 |
| Child alive before the launcher stop | 10 of 10 |
| Cleanup ran | 0 of 10. `cleanup.verified_gone` is `null`, basis `not_measured_cleanup_did_not_run`, in all 10. Nothing here counts as a removal measurement |
| EOF upper bound | Unchanged and still qualified. See [Clock offset](#clock-offset) |
| P6 visibility | Not repeated. PR 86's three runs and positive controls stand, with their limits. No human observation is needed |
| `detached_process` | Not run. The earlier timeout stands |

## Identity

| Item | Value |
|---|---|
| Upstream checkout | `j-mckerracher/agent-orch` `main` at `2ef1ebeceda05a3a7950eafa3f10458bf5cb5078`, the exact `git_head` in every artifact. The brief's `motif-mcao` is read as this repo. The Motif commits it names (`ff9f8d0a`, `00dadd27`) are not reachable from here, so I could not compare them to this tree |
| Probe, LF SHA-256 | `0fe1284195cd055044c1526b2e328cdb08f6542430339f368f45ceda500602b9` (`apps/desktop/scripts/probe-wsl-adapter.ps1`). PR 85 used `a179132e...`. The difference is the PR 86 change |
| Child, LF SHA-256 | `aaadff14687013680e8399203223042cd8f2f245e9d7924ab3018356ec808e5c` (`wsl-probe-child.mjs`), the same blob as PR 85 |
| Host | Windows 10.0.26200 x64 (Windows 11), `wsl --version` reports Windows 10.0.26200.8655, PowerShell 7.4.14 |
| WSL | 3.0.1.0, kernel 6.18.40.1-1, WSLg 1.0.79 |
| Distro | `mcao-probe-noble`, WSL 2, Ubuntu 24.04.5 LTS, kernel 6.18.40.1-microsoft-standard-WSL2, Node v22.17.0, root |
| Antivirus | `RealTimeProtectionEnabled=True` |
| Load | A release build of the desktop app ran on the same host during the runs. P1's 30 s check does not depend on latency |

## Production launcher

No production WSL agent launcher was found.

- `agent-orch` at `2ef1ebec`. Every file outside `docs/` that mentions WSL: `apps/desktop/src-tauri/src/open_path.rs` (`wsl.exe ... wslpath`, then `explorer.exe`, a folder opener), `lib.rs`, `build.rs`, `capabilities/default.json`, the generated permission file, the frontend files for the Open WSL folder action, and the probe scripts. None starts an agent in WSL.
- `apps/desktop/src-tauri/src/firstmate_link.rs` spawns a bundled `firstmate-adapter` sidecar as a Windows child. It has no WSL call. `docs/design/adr-firstmate-backend-cutover.md` says the adapter will run inside WSL2 on Windows. That is a design statement, not a call site.
- `firstmate`, local clone of `kunchenguid/firstmate`, `main` at `ed7ea46a` (17 Dec). It runs inside WSL and only reads WSL state. It has no Windows-side launcher. I did not fetch it, so a newer remote may differ.

The tested shape, `wsl --distribution D --exec node <child> --log <log>` with the launcher stopped by `Stop-Process -Force`, is a **fixture**. It says nothing about production parity.

## P1 canonical, direct form, 10 runs

Runs `canonical-N` had no VM hold. Runs `holdvm-N` held the distro Running with `wsl --exec /bin/sleep 900`. Artifacts are in `results/native-gaps-2ef1ebec/`.

| Run | Child pid | Alive before stop | Distro Running at 30 s | `/proc/<pid>` at 30 s | Log events | Cleanup ran |
|---|---|---|---|---|---|---|
| canonical-1 | 412 | true | false | not read, distro stopped | `started` | false |
| canonical-2 | 422 | true | false | not read | `started` | false |
| canonical-3 | 483 | true | false | not read | `started` | false |
| canonical-4 | 512 | true | false | not read | `started` | false |
| canonical-5 | 508 | true | false | not read | `started` | false |
| holdvm-1 | 501 | true | true | absent | `started` | false |
| holdvm-2 | 413 | true | true | absent | `started` | false |
| holdvm-3 | 438 | true | true | absent | `started` | false |
| holdvm-4 | 434 | true | true | absent | `started` | false |
| holdvm-5 | 442 | true | true | absent | `started`, `stdin_end` | false |

- `error` is null in all ten.
- With the VM held, `/proc/<pid>` is absent, so the child is gone, not a zombie. The launcher stop ended it in 5 of 5 while the distro stayed Running. Without the hold the distro was stopped at 30 s in 5 of 5.
- Conditions under which no survivor occurred: one host, one distro, the direct `--exec` launch, the launcher stopped by a forced kill with the stdin pipe still open, a 30 s wait. [INFERENCE] the WSL relay teardown ends the child. Not tested. The time between the stop and the child's death was not measured.
- Only `holdvm-5` logged `stdin_end`. The child saw EOF and was still gone by 30 s. It did not exit on EOF, so the stop, not EOF, ended it. [INFERENCE]

AC4 needs a launch shape in which the same fixture child survives the stop. The canonical path has none, so the gap stays open. The altered survivor variant stays separate, below.

## Clock offset

`vm_clock_offset_ms` was -121663 to -122348 in all ten runs. In `holdvm-5` the raw log shows `started` at 1797905193719 and `stdin_end` at 1797905317166 on the VM clock. The host's kill time was 1797905317147. So `stdin_end` is 19 ms after the kill on raw timestamps. The sampled offset of -122167 ms turns that into an `eof_latency_ms` of 122186. [INFERENCE] the VM clock stepped forward about 122 s between the offset sample and the EOF. If so, the offset assumption fails in this run and neither number is a latency.

The EOF upper bound of 213.5 to 233 ms from PR 85 stays qualified, as it was. Its point estimates were slightly negative and are not latencies. This run adds a case where the offset method breaks, so treat any figure from it as an upper bound only if no step occurred, which these artifacts cannot show for PR 85.

## Independent review of the survivor result

Added to the review in `evidence-native-gaps.md`.

- The runner `scripts/run-p1-survivor.ps1` is lines 1 to 547 of `apps/desktop/scripts/probe-wsl-adapter.ps1` at `8d385d39`, a blank line, and `scripts/tail-p1s.ps1`. I checked the 547 lines byte for byte after stripping CRs. `run-p1-graceful.ps1`, `run-p1-keepalive.ps1`, and `run-p1-survivor-attempt1.ps1` share the same first 547 lines.
- The survivor shape changed the launcher (`sh -c`, `setsid`), the stdio (`/dev/null`), the launcher lifetime (waits for `started`), and the check time (20 s). Its removal check read the command line only, so a zombie reads as gone and reaping is unchecked.
- It does not verify AC4 and is not folded in. The new probe's `/proc/<pid>` check was not run against it.

## Not checked

- A launch shape the adapter uses, since none exists.
- Survivor `/proc/<pid>` removal and reaping for the altered variant.
- When the child dies after the stop.
- The cause of the clock step.
- Other hosts and other distros.

## Hashes (SHA-256 of the LF blob)

| File | SHA-256 |
|---|---|
| `results/native-gaps-2ef1ebec/p1-canonical-1.json` | 348ecb4daf7f25d37a13a809369886165dfd2e97c33a5fb79755a98ee72491db |
| `results/native-gaps-2ef1ebec/p1-canonical-2.json` | c70dec4bf416b0269d55d497dfe3e40deca87b19e2997390dcd2b9635f8d0bfd |
| `results/native-gaps-2ef1ebec/p1-canonical-3.json` | f2d8fa5040e0fa0c3b27dc2f23fce5d61a8d06ab58c5ce23fe86c382f851c8c3 |
| `results/native-gaps-2ef1ebec/p1-canonical-4.json` | fd981c71770e58af1de09820ec6f362b23aba9db3588864d604e5d7a8b2c747f |
| `results/native-gaps-2ef1ebec/p1-canonical-5.json` | 4aadab91088900f6a929514fb8527845736ec0ccb03dbb5e41189f3cbad7b278 |
| `results/native-gaps-2ef1ebec/p1-holdvm-1.json` | c1088c616d9fa4bdc9923e72a160c787bb09e2ec8c4f20a2af2e39c8de69fe98 |
| `results/native-gaps-2ef1ebec/p1-holdvm-2.json` | 718741f4d0955f51b165a3fdf413405a094ce123ca549a4e8643743b42227005 |
| `results/native-gaps-2ef1ebec/p1-holdvm-3.json` | c13fdd4966fd3368c3dc1297c07cc2032a580c0f52f691de82218ef81a35a968 |
| `results/native-gaps-2ef1ebec/p1-holdvm-4.json` | 6e9fa9bbcbfac385f4d79f40266179e45957d36b9fcbb1515fdf9ca662938ea7 |
| `results/native-gaps-2ef1ebec/p1-holdvm-5.json` | cf2780d16f54649dd9967c29fb6281653acc6b7b02e4d2a59fc38ca3b8b895e3 |
| `results/native-gaps-2ef1ebec/p1-run.log` | ad6a70c2cf058ce6d02ba20cf57de372a724f29338101873dacd35abf1e418d9 |
