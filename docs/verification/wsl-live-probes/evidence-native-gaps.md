# DPES-1462 native probe gaps after PR 85

Newer P1 runs from `main` at `2ef1ebec` are in `evidence-p1-main-2ef1ebec.md`.

New runs of the current probe on the disposable distro. They add to `evidence.md` and do not replace it. Values are as measured. Inferences are marked `[INFERENCE]`. No work distro was started, stopped, read, or exported. The `Ubuntu` distro was `Stopped` at the start and at the end.

## Result

| Item | Result |
|---|---|
| AC4, P1 survivor then cleanup | **Unverified.** No canonical P1 run had a child that survived the launcher stop. Cleanup never ran in a valid run, so there is no `/proc/<pid>` removal to show |
| P1 survival, canonical direct form | Child alive before the stop in 6 of 6 runs. Gone at the 30 s check in 6 of 6 runs |
| P6 `create_no_window` | Round trip true in 3 of 3. No new visible top-level window in 3 of 3. No taskbar-eligible window in 3 of 3 |
| P6 positive control, `create_new_console` | Window seen in 3 of 3, taskbar-eligible in 3 of 3. The watcher can see a console that does appear |
| P6 `detached_process` | Not run. The earlier timeout stays as recorded. A bounded run needs the scope confirmed first |
| Warm P3 | Not measured. No downstream decision here needs it |

## Identity

| Item | Value |
|---|---|
| Upstream | `origin` of this checkout, `j-mckerracher/agent-orch`. The brief's `motif-mcao` is treated as this repo, by instruction |
| Base | `main` at `418396eb` (PR 85) |
| Probe head | `0d3924fa`, branch `docs/DPES-1462-native-gap-evidence`. `git_head` in every artifact |
| `apps/desktop/scripts/probe-wsl-adapter.ps1`, LF SHA-256 | `0fe1284195cd055044c1526b2e328cdb08f6542430339f368f45ceda500602b9`. Differs from the `a179132e...` copy PR 85 used. Changes are in [Probe changes](#probe-changes) |
| `apps/desktop/scripts/wsl-probe-child.mjs`, LF SHA-256 | `aaadff14687013680e8399203223042cd8f2f245e9d7924ab3018356ec808e5c`. Same as PR 85. The task text says the child differs. On this checkout it does not |
| Windows | 10.0.26200.8655 (from `wsl --version`), x64 |
| PowerShell | 7.4.14 |
| WSL | 3.0.1.0, kernel 6.18.40.1-1, WSLg 1.0.79 |
| Distro | `mcao-probe-noble`, WSL 2, Ubuntu 24.04.5 LTS, kernel 6.18.40.1-microsoft-standard-WSL2, runs as root |
| Node | v22.17.0 in the distro |
| Antivirus | `RealTimeProtectionEnabled=True` |

Production launcher. A search of `apps`, `crates`, `scripts`, and `utilities` at `418396eb` for `wsl.exe` finds only `apps/desktop/src-tauri/src/open_path.rs` (`wslpath` and `explorer.exe`, a folder opener) and the probe. No code launches an agent through WSL. The launch shape tested here, `wsl --distribution D --exec node <child> --log <log>` with the launcher stopped by `Stop-Process -Force`, is a **fixture**. It claims nothing about a production adapter.

## Probe changes

Made in this change so the runs record what the brief asks for. Commits `bc5f6658` and `0d3924fa`.

- P1 reads `/proc/<pid>`. `alive` needs the entry, a state other than `Z` or `X`, and the child's command line. `gone` is only `/proc/<pid>` absent. Fields: `alive_before_stop`, `child_state_at_30s`.
- `cleanup.verified_gone` is `null` with `verified_gone_basis` `not_measured_cleanup_did_not_run` when cleanup did not run. The old default of `true` is gone.
- `-HoldVm` holds the distro Running with `wsl --exec /bin/sleep 900` during P1. It separates a launcher stop from a VM stop.
- `-Probe` and `-P6Cases` select what runs. Metadata gains `git_head`, LF script hashes, and the selections.
- P6 polls `EnumWindows` every 15 ms while a case runs and for 1.5 s after the child exits. It records new visible top-level windows, their process, class, title, and whether the shell rule gives them a taskbar button (visible, not cloaked, no owner, and no `WS_EX_TOOLWINDOW` or has `WS_EX_APPWINDOW`). `create_new_console` is an opt-in positive control.

First pass, kept in `results/native-gaps/first-pass-selfmatch-flaw/`. `p1-canonical-1.json` there shows `cleanup.attempted` true, `kill` exit 1, `verified_gone` true. The child was not alive. The distro had stopped and restarted, and the fresh VM reused pid 412. The liveness check's own `sh -c` was pid 412, and its command line contains the child's file name. The pattern is now a bracket class that the script text cannot match. Do not count the first pass. The other five first-pass runs gave the same survival result as the rerun.

## P1 canonical, direct form

Six runs from the committed probe: `wsl --exec node <child> --log <log>`, a VM clock sample, `Stop-Process -Force` on the launcher, 30 s wait, then `/proc/<pid>` check, cleanup guard, scratch removal. `canonical` runs had no VM hold. `holdvm` runs held the distro with a sleep.

| Run | Child pid | Alive before stop | Distro Running at 30 s | `/proc/<pid>` at 30 s | Log events | Cleanup ran | `verified_gone` |
|---|---|---|---|---|---|---|---|
| canonical-1 | 423 | true | false | not read, distro stopped | `started` | false | null |
| canonical-2 | 469 | true | false | not read, distro stopped | `started` | false | null |
| canonical-3 | 486 | true | false | not read, distro stopped | `started` | false | null |
| holdvm-1 | 407 | true | true | absent | `started` | false | null |
| holdvm-2 | 416 | true | true | absent | `started` | false | null |
| holdvm-3 | 452 | true | true | absent | `started` | false | null |

- No run produced a child that was alive at 30 s. The AC4 precondition fails in 6 of 6, so cleanup was never exercised and no removal check exists.
- With the VM held, `/proc/<pid>` was absent at 30 s. That is not a zombie: the entry is gone. The launcher stop ended the child in 3 of 3 runs while the distro stayed Running. [INFERENCE] the relay teardown signals the session. The mechanism is not tested.
- Without the hold, the distro was not Running at 30 s in 3 of 3, so the child is gone with the VM.
- `error` is null in all six. The child never logged `stdin_end`, `sigterm`, or `timeout_exit`. Child liveness before the stop is now recorded, which closes that gap from `evidence.md`.

Conditions of the gap. One host, one distro, direct `--exec` launch, launcher stopped by a forced kill, stdin pipe open until then. The earlier survivor variant (below) is a different shape and is not evidence for this one.

AC4 stays unverified until a launch shape the adapter actually uses is found and shows a survivor. EOF latency stays an upper bound, 213.5 to 233 ms with the clock-offset caveat in `evidence.md`. Negative point estimates are not latencies.

## Independent review of the PR 85 survivor result

Read `results/p1-survivor.json` and `scripts/tail-p1s.ps1`. The runner is lines 1 to 547 of the probe plus that tail. The agent that wrote the harness did not do this review.

- The raw values match the table in `evidence.md`: pids 415, 476, 544, launcher exit 0, `alive_at_launcher_exit=1`, alive at the 20 s check, `kill -9` exit 0, `verified_gone` true, `error` null.
- The survivor shape differs from the canonical path in the launcher (`sh -c` with `setsid`), stdio (all to `/dev/null`), launcher lifetime (waits for `started`), and the check time (20 s, not 30 s). `stdin_end` is in each log because stdin is `/dev/null`. The factors were not isolated.
- `verified_gone` there is `cmdline` based. A zombie reads as gone. It is not the `/proc/<pid>` absent test required here. The pid in that run was alive and distinct from the checker's pid, so the self-match flaw above did not apply to its alive check.
- The runner defaulted `verified_gone` to `null`, not `true`. The two direct-form artifacts did default it to `true` when cleanup did not run. `p1-keepalive.json` and `p1-graceful-eof.json` `verified_gone` values are not measurements.
- Attempt 1 and its artifact stay as the failed first attempt. Its launcher exited at once and the child never logged `started`.
- Verdict: the survivor result is a design-candidate observation with a different shape and a weaker removal check. It does not verify AC4 and is not folded into the canonical result.

## P6 window and taskbar visibility

Three runs, each `create_no_window` then the `create_new_console` control, from the committed probe. Observation is automated. **No person watched the screen.** The session was the interactive desktop, session 1. This is `EnumWindows` polling, not a read of the taskbar. Taskbar eligibility is the shell's style rule applied to each window, an [INFERENCE] about the taskbar.

| Run | Case | Round trip | New visible windows | Taskbar-eligible |
|---|---|---|---|---|
| 1 | `create_no_window` | true, exit 0 | 0 | 0 |
| 1 | `create_new_console` | true, exit 0 | `WindowsTerminal` `CASCADIA_HOSTING_WINDOW_CLASS` "Terminal"; `wsl` `PseudoConsoleWindow` | 1 |
| 2 | `create_no_window` | true, exit 0 | 0 | 0 |
| 2 | `create_new_console` | true, exit 0 | same two | 1 |
| 3 | `create_no_window` | true, exit 0 | 0 | 0 |
| 3 | `create_new_console` | true, exit 0 | same two | 1 |

- The I/O result and the window result are separate fields. The round trip passed in all six. The window observation differs by flag.
- The control windows were first seen 436 to 602 ms after the case started and last seen 838 to 941 ms, so each lived at least 0.3 s. A 15 ms poll catches that. [INFERENCE] a `create_no_window` window shorter than the poll interval would be missed. None was seen in 3 runs.
- Default terminal on this host is Windows Terminal, which is why the control appears as a Terminal window.
- Not covered: a person's view, other hosts, a different default terminal, and `detached_process`. The recorded detached timeout stays. A separate bounded run of that case needs its scope confirmed before it runs.

## Hashes (SHA-256 of the LF blob)

| File | SHA-256 |
|---|---|
| `results/native-gaps/p1-canonical-1.json` | 90a7e5e63d8ad9b2794cb19442562291cde10549477c65ae33d86b887186ede1 |
| `results/native-gaps/p1-canonical-2.json` | 29c8951db64425cd55b96ac2c321367a34514ce06e799a25ba607d48e4a35df8 |
| `results/native-gaps/p1-canonical-3.json` | 5718b4ed46a65cb5d3f279e66d4f26872f899672eff0d74c9f22005d8756983e |
| `results/native-gaps/p1-holdvm-1.json` | 5940f1487a7627e22948d9ee14c0125fb276190fb91ec6c366798027db52e3c5 |
| `results/native-gaps/p1-holdvm-2.json` | 4637fe9b90984994ddc860544388bd23b0b44b6905b329dc52023795847f0f8b |
| `results/native-gaps/p1-holdvm-3.json` | b31e547a765003cda38175b3f4ded94c43726915c9259ae53bce607a67ed3ea6 |
| `results/native-gaps/p6-visibility-1.json` | 2dc2e384b47bc356361d9c9990fa651cd2ca0e6144bba2007d203a7e1faa954f |
| `results/native-gaps/p6-visibility-2.json` | f953e94cfb863434b040d1eef3c444e102b1785f858f95809f697ed3a4db5ce4 |
| `results/native-gaps/p6-visibility-3.json` | 48eb0afe8a39f976273d5d7f22ecdeb5c85af98850bc644459799736caa33e33 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-canonical-1.json` | d92bb809ec1a5e449e95239d49f046091d1a0feea85fccd8d19bde3a906d3360 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-canonical-2.json` | 87e637e8a6ba2ef2590d0f9603dfc1a52e11f3d625cf2cdf360d6cf5612c77a2 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-canonical-3.json` | f2d0b642322a07186ca18cebc565a0ae3ea7ad287de19693523d9acefa25ae44 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-holdvm-1.json` | ad5e4efb996ad7ce575f28ef70ad8ed7175d594be9ea08c4891fa8e440821af8 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-holdvm-2.json` | e6ad68d68ae96083eceabd7a19ce25e973b7bd1b1d3bd94174f3a62d8f86f6f3 |
| `results/native-gaps/first-pass-selfmatch-flaw/p1-holdvm-3.json` | 9a7105da1ee0b2f5b6cd9a00bc678c8daa1117eef38e30aa4edeef7e12c5080d |

## Not checked

- A launch shape the adapter uses, since none exists on `main`.
- Which factor keeps a survivor-form child alive, and survivor `/proc/<pid>` removal and reaping. The survivor variant was not rerun.
- `detached_process`.
- Human observation of the screen.
- Whether the launcher-stop mechanism is relay teardown.

## Smoke run and logs

- `results/native-gaps/smoke-p6-uncommitted.json` is the first P6 watcher run. It ran from an uncommitted tree on `418396eb` (its `git_head`) holding the edit later committed as `bc5f6658`, before the liveness fix. It showed the watcher sees the `create_new_console` window. The P6 code is the same in `0d3924fa`. It is not counted in the three-run table.
- `results/native-gaps/logs/p1-rerun-0d3924fa.log` is the console output of the six P1 reruns. The console output of the first pass was not saved. Its JSON artifacts are in `first-pass-selfmatch-flaw/`.
- Reading the first-pass `p1-canonical-1.json`: `cleanup.attempted` true, `kill` exit 1, `verified_gone` true, and `alive_at_30s` false with `child_state_at_30s` null.
- The PR text and the PR 85 reply are on GitHub: #86 and the comment on #85.

| File | SHA-256 |
|---|---|
| `results/native-gaps/smoke-p6-uncommitted.json` | 9269496bafbbaad2f982429b14383d6badebcdf58fdb28e9e629f177b59121ca |
| `results/native-gaps/logs/p1-rerun-0d3924fa.log` | c8d3c6f9f2a309e15e3fe9e91dbd9dc13d2fff195351419a2a4c4897bf02cc39 |
