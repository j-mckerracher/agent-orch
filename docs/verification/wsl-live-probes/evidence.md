# DPES-1462 WSL adapter native probe evidence

Raw measurements from live probes on a disposable WSL2 distro, run with the harness in `scripts/`. Values are recorded as measured. Inferences are marked `[INFERENCE]`. Console visibility is not verified.

Later runs of the current probe, including P1 survival, AC4, and P6 window visibility, are in `evidence-native-gaps.md`. Where the two differ, that file is newer.

## Layout

- `scripts/` holds the runners that produced the results. Each runner reuses lines 1 to 547 of `apps/desktop/scripts/probe-wsl-adapter.ps1` and adds one tail. To run one, copy that probe script and `wsl-probe-child.mjs` from `apps/desktop/scripts/` next to it. `run-p1-survivor.ps1` is built from the probe plus `tail-p1s.ps1`.
- `results/` holds one JSON file per run set.
- `downloads/` holds the upstream checksum files used to verify the rootfs and Node tarballs. The tarballs are not committed.

## Summary

| Probe | Result | Measured here |
|---|---|---|
| P1 EOF to child, direct form | EOF reaches the child. Child alive 5 s after EOF in 3 of 3 runs. EOF latency upper bound 213.5 to 233 ms | Yes, disposable distro |
| P1 survivor cleanup, survivor form | Child outlived its launcher and was alive at the 20 s check in 3 of 3 runs. `kill -9` cleanup verified in 3 of 3 | Yes, disposable distro, keepalive holds the VM up |
| P1 cleanup branch, direct form | Not entered in 6 of 6 runs. The guard ran after the launcher stop and found no live child | Yes, disposable distro |
| P3 idle, cold | p50 5065.8 ms (`/bin/true`) and 5395.7 ms (`node --version`). 5 samples each, every sample after 70 s idle | Yes |
| P3 idle, warm | Not measured | No |
| P6 `create_no_window` | `round_trip_match` true in the smoke run here. Recorded run on `Ubuntu` also true | Smoke run only |
| P6 console visibility | `pending_human_observation` | No, needs a person |
| P6 `detached_process` | Not rerun. Recorded run timed out with a round-trip mismatch | No |

## Scope

- The target is agent-orch. Probe code is on `main` at `8d385d39` (PR 84). The git blobs of `apps/desktop/scripts/probe-wsl-adapter.ps1` and `wsl-probe-child.mjs` hash the same as the copies the runners used. Five of the six artifacts record those hashes as `probe_script_sha256` and `child_script_sha256`. The P6 smoke artifact has no such keys. Windows working copies are CRLF (`core.autocrlf=true`) and hash differently (see Hashes).
- The full probe script was not run. Its P6 detached case takes about 15 minutes and timed out in the recorded run.
- Every run wrote to an explicit `-OutputPath`, so the committed `docs/verification/wsl-adapter-probe.json` was not overwritten.

## Environment

| Item | Value |
|---|---|
| Host | Windows 10.0.26200 x64, PowerShell 7.4.14 |
| WSL | 3.0.1.0, kernel 6.18.40.1-1 |
| Probe distro | `mcao-probe-noble`, disposable. Ubuntu 24.04.5 from the Canonical noble WSL rootfs, imported as WSL version 2. Kernel 6.18.40.1-microsoft-standard-WSL2. Runs as root. Node v22.17.0 at `/usr/local/bin/node` |
| Work distro | `Ubuntu`. Not used for probes, not exported, not started or stopped by this work, default unchanged. Stopped at the last check |
| Antivirus | `RealTimeProtectionEnabled=True` in survivor metadata |
| Rootfs | `downloads/noble-wsl-amd64.tar.gz` SHA-256 matches line 1 of `downloads/cdimage-SHA256SUMS`, which names the upstream file `noble-wsl-amd64.wsl`. The local name differs. GPG signature not checked |
| Node | `downloads/node-v22.17.0-linux-x64.tar.gz` SHA-256 matches line 17 of `downloads/node-SHASUMS256.txt` |

The recorded run (`docs/verification/wsl-adapter-probe.json`, timestamp `2026-12-21T19:04:44.1346131Z`, distro `Ubuntu`) ran the full probe. Its P1 `vm_clock_offset_ms` was 38. The disposable distro's offsets are near -122 s (see Clock offset). Different distro and image, so the numbers are not like-for-like.

## Hashes (SHA-256)

All hashes of files in this folder are over the LF git blob. The runs wrote the result files with CRLF line endings, so the raw bytes on the run host hash differently. With CRs stripped they equal the blob hashes. The raw Windows working copies of the probe scripts and the recorded artifact on `main` are CRLF for the same reason.

| File | SHA-256 |
|---|---|
| `apps/desktop/scripts/probe-wsl-adapter.ps1`, git blob. Same on `main` `8d385d39` and in the runners' copies | a179132e69d18460082bc444bcdb6ce59cbdb8283bea4204795672908cfe9556 |
| same file, CRLF working copy on `main` | 42e7cafa8606bb66ab186527ce450c7451620b5641144527f361a2b8b8dfdac7 |
| `apps/desktop/scripts/wsl-probe-child.mjs`, git blob. Same places | aaadff14687013680e8399203223042cd8f2f245e9d7924ab3018356ec808e5c |
| same file, CRLF working copy on `main` | 511b1375c6e741cae17f44a371a0b7a1133ef03a6499374a1520db6ca5ed4522 |
| `scripts/run-p1-keepalive.ps1` | a24c3e428340734cc4177355e07197eb5ea91b99c0a1f8c314dce7c096710d51 |
| `scripts/run-p1-graceful.ps1` | d17f0cf4c31cef9d1f8a71a3aa93a31b13319f42a8e447626e34776a46467862 |
| `scripts/run-p1-survivor-attempt1.ps1` | 971f1815ce1744edafca4cb57ce7302d0126bd7a3479b7b7a9628c18d63c7a1d |
| `scripts/run-p1-survivor.ps1` | f9a765edc0fc3f4010105df2994376f9e21f4e3988a5a63c6987e06c7af17df2 |
| `scripts/tail-p1s.ps1` | 0db555506f99a80c93a3bb580da2e67ae4fed0b5338292fd60c63dc9a5c6be09 |
| `scripts/run-p3-idle.ps1` | 8411361fcf6b84aab044f416d0bac93e30ed57af09ecdd7167eed87c91d82960 |
| `scripts/run-p6-create-only.ps1` | 732e7bad300baefebb95e2c6f5bff9e540b39749a94889ecfc9f2d07f9ca5d74 |
| `results/p1-keepalive.json` | 3ea6f38f416c95765b32fc97183a2a63b3ddc507689acf039da58485041c0bef |
| `results/p1-graceful-eof.json` | 908e0f630eb45dc5c55e76d9a1a741c232b1a74f4e5a5eb412388ea021f718a1 |
| `results/p1-survivor-attempt1.json` | 72b508b6c185ece7a5df7519dea2d65aa350ef28d7dd3c029485ac12a2cc8776 |
| `results/p1-survivor.json` | d8461041a84eb070381e41bab65ef892cc046fb04a45a61800a1d06d2683e806 |
| `results/p3-idle.json` | e209b943fa1834cee855b936ac6c7e4dfe0d1af24fafd88c9e2ca994c8d3077b |
| `results/p6-create-only-smoke.json` | 65f0a78f910405840f88ec8adc80a4a7976f28377d9e44c7e38e3b86b8cf38b5 |
| `downloads/noble-wsl-amd64.tar.gz` | 718edad2d6f95d9ac739daf5b31a70d7f8054eae5a89beb9adafe726ad77fc4f |
| `downloads/node-v22.17.0-linux-x64.tar.gz` | 0fa01328a0f3d10800623f7107fbcd654a60ec178fab1ef5b9779e94e0419e1a |
| `docs/verification/wsl-adapter-probe.json` (recorded run), git blob | a99fefbffa2d0c481463dddc372da14f4642832d641b2b9e2f47877864bb5d25 |
| same file, CRLF working copy in a second Windows checkout | 8b3638be99e789de89c86879f2ea37c2c6acefef78db962e2b3b42efd811c29b |
| same file, CRLF working copy on `main` | 7d5e83c848aed2ec9c58efcc2bf52da953652cc35f3387afadd6800999daf5f3 |

## P1 EOF and survivor cleanup

The child, `wsl-probe-child.mjs`, logs `started` with its pid first and prints `{"pid":N}` to stdout. On stdin EOF it logs `stdin_end` and `stdin_close`, and it does not exit. It logs `sigterm` on SIGTERM and `timeout_exit` at 35 s. No run's log contains either.

The direct form, used by the kill-based and graceful runners, is `wsl --exec node <child> --log <log>`, with no shell. The survivor form, used by `run-p1-survivor.ps1`, is `wsl --exec sh -c 'setsid node <child> --log <log> </dev/null >/dev/null 2>&1 & p=$!; ...'`. Its launcher waits up to 5 s for the log to become non-empty, records `alive_at_launcher_exit` with `kill -0 $p`, then exits.

The kill-based, graceful, and survivor runners each held a keepalive, `wsl --exec /bin/sleep 900`, for the whole run, then ran `wsl --terminate`. The distro was Running at every recorded check in those runs, so the keepalive held the VM up. The VM stop itself was not tested.

### Kill-based, direct form (3 runs)

| Run | Child pid | VM clock offset ms | Child alive at 30 s | Distro Running at 30 s | Child log | Cleanup attempted |
|---|---|---|---|---|---|---|
| 1 | 432 | -122267 | false | true | `started` | false |
| 2 | 492 | -122282 | false | true | `started` | false |
| 3 | 547 | -122220 | false | true | `started` | false |

- The runner stops the launcher with `Stop-Process -Force` at `kill_ts_ms`, then waits 30 s. The child is dead at 30 s in 3 of 3 runs. Its log stops at `started`, with no `stdin_end`, `sigterm`, or `timeout_exit`.
- The child's liveness was not checked before the stop. [INFERENCE] the launcher stop ends the child. The mechanism is not tested.
- The `finally` block then runs the cleanup guard. The guard requires Running and a live child, so it finds the child dead, and `attempted` false follows. The cleanup branch was not exercised.
- `verified_gone` is `true` here from the runner's default (`run-p1-keepalive.ps1:371`), not from a measurement.

### Graceful EOF, direct form (3 runs)

| Run | Child pid | VM clock offset ms | Offset uncertainty ms | EOF latency ms (point) | EOF latency upper bound ms | Child alive 5 s after EOF | Child log | Cleanup attempted |
|---|---|---|---|---|---|---|---|---|
| 1 | 439 | -122235 | 261.5 | -38 | 223.5 | true | `started`, `stdin_end`, `stdin_close` | false |
| 2 | 483 | -122279 | 247 | -14 | 233 | true | same | false |
| 3 | 531 | -122280 | 225.5 | -12 | 213.5 | true | same | false |

- The upper bound is the point estimate plus the uncertainty. The point estimates are slightly negative, which is not physical, so the upper bound is the usable figure, 213.5 to 233 ms.
- The host closes stdin with `StandardInput.Close()`. The child logs `stdin_end` and `stdin_close`, and is alive 5 s later in 3 of 3 runs. EOF reaches the child, and the child does not exit on EOF.
- The clock offset is sampled at the midpoint of a `date` exec, about half a round trip (225 to 262 ms) before the close. That gap is the uncertainty. The 5 s sleep follows the close and is not part of the EOF calculation.
- `attempted` false in 3 of 3. `finally` stops the launcher, then the guard tests distro Running and child alive (`run-p1-graceful.ps1` from line 596). The two terms were not recorded separately. The keepalive held the distro Running, so [INFERENCE] the child was already dead at the guard, after being alive 5 s after EOF.
- `verified_gone` is `true` here from the runner's default (`run-p1-graceful.ps1:598`), not from a measurement.

### Survivor cleanup, survivor form (3 runs, `results/p1-survivor.json`)

After the launcher returns, the host waits 1 s, then polls the log up to 15 times at 1 s for `started`. It sleeps 20 s, then checks distro Running and the logged pid. If the child is alive, it runs `kill -9` and waits up to 5 s for the pid to clear. `finally` removes `/var/tmp/mcao-wsl-probe`. About 21 s separate launcher return from the check. Not timed.

| Run | Child pid | Launcher exit | `alive_at_launcher_exit` | `started` at poll | Distro Running at 20 s | Child alive at 20 s | Cleanup attempted | `kill -9` exit | `verified_gone` | `stdin_end` minus `started`, ms |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | 415 | 0 | 1 | 1 | true | true | true | 0 | true | 2 |
| 2 | 476 | 0 | 1 | 1 | true | true | true | 0 | true | 3 |
| 3 | 544 | 0 | 1 | 1 | true | true | true | 0 | true | 2 |

- `error` is null in all 3 runs.
- The child outlived its launcher in 3 of 3 runs and was alive at the check. The cleanup branch ran in 3 of 3 runs, and `kill -9` cleared the child. This is the first run of the cleanup branch.
- `verified_gone` reads `/proc/<pid>/cmdline` for `wsl-probe-child.mjs`. A zombie reads as gone, so reaping is not checked.
- The survivor form differs from the direct form in three ways at once. It uses `sh -c` with `setsid`, sends stdio to `/dev/null`, and has the launcher wait for `started`. Stdin from `/dev/null` gives the child EOF at start, unlike the direct runs. Which factor keeps the child alive is not isolated.
- `alive_at_launcher_exit` uses `$!`, which is not checked against the logged pid. Under `sh -c`, `setsid` probably does not fork, so `$!` is likely the node pid. [INFERENCE]
- `started` was already in the log at the first poll in all 3 runs. The 5 s wait cap is not recorded, so whether the cap ever ended a wait is unknown.
- Deviation from the plan. The plan had the launcher exit at once. Attempt 1 did that and produced no child (below). Attempt 2 waits for `started` before exiting.
- The same agent wrote this harness, changed it after attempt 1 failed, and read its result. A person should review `results/p1-survivor.json` and `scripts/tail-p1s.ps1` before this counts as evidence.

### Attempt 1, failed (kept as evidence)

`results/p1-survivor-attempt1.json` and `scripts/run-p1-survivor-attempt1.ps1`. The launcher exited at once. In all 3 runs the child never logged `started` within 15 s (`error` "child did not log started within 15 s"). `linux_pid` is null and cleanup was not attempted.

Diagnostic, with keepalive `wsl --exec /bin/sleep 120` running. A launcher `wsl --exec /bin/sh -c 'setsid node ... --log .../orphan.jsonl </dev/null >.../orphan-out.txt 2>&1 &'` exited 0. Three seconds later neither file existed and no child was in `/proc`. [INFERENCE] the launcher exit tore down the background job before its redirections ran. Untested. Attempt 2 waits for `started` before exiting, and its child survived. That fits this reading but does not prove it.

### What P1 establishes

1. EOF reaches the direct-form child, and the child stays alive. EOF latency upper bound 213.5 to 233 ms, with the clock caveat below.
2. A survivor-form child outlived its launcher in 3 of 3 runs, and `kill -9` cleaned it up in 3 of 3.
3. Direct-form children were dead 30 s after their launcher was stopped, in 3 of 3 kill-based runs. In the graceful runs the child was alive 5 s after EOF and the cleanup guard did not fire after the launcher stop. [INFERENCE] the stop ended them.
4. The recorded run found the distro not Running at 30 s, so no keepalive held it up, and the child was dead. That is the only VM-stop data point, and it is from another distro. [INFERENCE] the VM stop ended the child.
5. Not established. Which factor keeps survivor-form children alive, what happens to the disposable distro's children at a VM stop, and the adapter's own launch form.

### Clock offset

`vm_clock_offset_ms` is about -122 s in all six direct-form runs (kill-based and graceful). Survivor runs record no offset. The cause is not identified. The recorded run measured +38 ms on `Ubuntu`. The uncertainty bound assumes no clock step between the offset sample and the close.

## P3 idle, cold

Five pairs of `/bin/true` and `node --version`, 10 samples total, each sample after 70 s idle. The run took 769.66 s. `running_before` was false in 10 of 10 samples, and exit was 0 in 10 of 10.

| Command | p50 ms | max ms | Samples ms |
|---|---|---|---|
| `/bin/true` | 5065.8 | 5125.1 | 5035.6, 5072.5, 5065.8, 5125.1, 4880.9 |
| `node --version` | 5395.7 | 5762.9 | 5413.9, 5362.8, 5395.7, 5282.4, 5762.9 |

- Against the recorded run's cold p50s on `Ubuntu` (`terminate_then_true` 4435.9 ms, `terminate_then_node` 4646.6 ms), these are about 0.63 s and 0.75 s higher. Not like-for-like.
- A warm pass (distro kept running between samples) was not measured. The recorded run's `idle_node` p50 of 263.7 ms is not a valid idle sample, because `/bin/true` had already woken the distro. Its `idle_true` p50 was 2585.3 ms.

## P6 console visibility

The smoke run on the disposable distro used `scripts/run-p6-create-only.ps1` for `create_no_window` only. It recorded `spawn_ok` true, `round_trip_match` true, exit 0, stdout `ping`, and `visual_console_note` `pending_human_observation`. It shows the round trip, not window visibility.

The recorded run on `Ubuntu` gave `create_no_window` `round_trip_match` true with `timed_out` false. `detached_process` gave `round_trip_match` false with `timed_out` true. The detached case is not rerun here.

| Case | Round trip | Console window seen | Taskbar entry seen | Result |
|---|---|---|---|---|
| `create_no_window`, smoke, disposable distro | true | not observed | not observed | `pending_human_observation` |
| `create_no_window`, human run | pending | pending | pending | `pending_human_observation` |

Human steps for a person at the console.

1. Run `wsl.exe -l -v` and confirm `mcao-probe-noble` is listed. Use only that distro, never `Ubuntu`.
2. Open a visible PowerShell 7 window in `scripts`. Watch the screen and the taskbar while step 3 runs.
3. Run `pwsh -NoProfile -ExecutionPolicy Bypass -File .\run-p6-create-only.ps1 -Distro mcao-probe-noble -OutputPath ..\results\p6-create-only-human.json`.
4. Record any new console window or taskbar entry, with its title, how long it stayed, and the local time.
5. Record `spawn_ok` and `round_trip_match` from the JSON. Do not edit the JSON.
6. Do not run the detached case.

An automated window check (`EnumWindows` with `IsWindowVisible`) was considered and not built.

## Not checked

- rootfs GPG signature.
- Warm P3. Detached P6 (excluded by decision).
- Whether the -122 s offset is systematic. One disposable distro, one host.
- Whether `$!` equals node's pid under `sh -c`.
- Zombie reaping after `kill -9`.
- Whether the 5 s wait cap ended any survivor run.
- Which factor keeps survivor-form children alive.
- Survivor behavior without keepalive, and across a VM stop on the disposable distro.
- The mechanism by which the launcher stop ends direct-form children.
- The adapter's launch form. No WSL agent-launch code was located on agent-orch `main`.
