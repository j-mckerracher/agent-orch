# DPES-1535 Open WSL folder, native evidence

Raw values from `run-live.ps1` on native Windows with a real `wsl.exe` and a real `explorer.exe`. The distro is the disposable `mcao-probe-noble`. The `Ubuntu` distro was `Stopped` before and after every run, and no run started it. Inferences are marked `[INFERENCE]`.

## Result

| Check | Result |
|---|---|
| Pinned distro is the one used | Yes. Explorer opened `\\wsl.localhost\mcao-probe-noble\...` in 9 of 9 opens (3 runs, 3 cases) |
| Path with spaces | Explorer's location was `file://wsl.localhost/mcao-probe-noble/root/mcao%20home/proj%20one`, title `proj one`, in 6 of 6 |
| Stopped distro | The open started the distro and succeeded in 6 of 6, 3.6 to 5.5 s end to end |
| Pinned home with no target | Explorer opened `.../root/mcao%20home`, title `mcao home`, in 3 of 3 |
| Cold translation time | 3001 to 5481 ms over 30 samples in three runs, each after `wsl --terminate`. Warm 231 to 585 ms over 30 samples |
| Shell syntax in a path | `$(touch /root/INJECTED)` reached `wslpath` as text, and the marker file did not exist afterwards, in 3 of 3 runs |
| Bound | Set to 30 s from the measured maximum, 5.5 s. See [Timeout](#timeout) |

## Identity

| Item | Value |
|---|---|
| Base | `main` at `418396eb` |
| Code head for the final run | `0658a53f`, branch `feat/DPES-1535-open-wsl-folder-action`. The PR head adds only this folder's evidence on top |
| Earlier runs | `72467d34` (bound still 60 s) and `c9de8f3e` (bound 30 s, comment differs from `0658a53f`). Kept as measured |
| Runner, LF SHA-256 | `19cf9280a2ed54f3dd8f2facc4f60dab6fedf11ef9b468a0cd9a6e7711f76b4c`. Same blob in all three runs |
| Host | Windows 10.0.26200.8655 x64, PowerShell 7.4.14, WSL 3.0.1.0, kernel 6.18.40.1-1 |
| Distro | `mcao-probe-noble`, Ubuntu 24.04.5 LTS, WSL 2 |

## What the runner does

1. Refuses any distro but `mcao-probe-noble`, and refuses to run if `%LOCALAPPDATA%\agent-orch\wsl-distro.json` already exists. It writes a pin there, `{"distro":"mcao-probe-noble","home":"/root/mcao home"}`, and removes it at the end. `pin_file_removed` is true in all three artifacts.
2. Runs the ignored `live_open_wsl_folder` test, which calls `open_wsl_folder_at`, the function behind the Tauri command. That is the production path: pin load, containment check, `wsl.exe --exec wslpath -w`, then `explorer.exe`.
3. Reads the Explorer window the open produced through `Shell.Application` (`LocationURL`, `LocationName`), then closes that window. `new_explorer_windows` lists windows that were not there before the open.
4. Cases: stopped distro with a spaced path, running distro with the same path, stopped distro with no target. Then 10 cold and 10 warm translation samples with the ignored `live_translation_elapsed` test, then the shell-syntax path.

The Explorer destination is read from Explorer's own window state, not from the UNC string the code built. No person watched the screen.

## Open cases

Final run, `results/live-0658a53f.json`.

| Case | Distro Running before | Result | End-to-end ms | Explorer location | Title |
|---|---|---|---|---|---|
| stopped, `/root/mcao home/proj one` | false | ok | 3680 | `file://wsl.localhost/mcao-probe-noble/root/mcao%20home/proj%20one` | proj one |
| running, `/root/mcao home/proj one` | true | ok | 319 | same | proj one |
| stopped, pinned home | false | ok | 3600 | `file://wsl.localhost/mcao-probe-noble/root/mcao%20home` | mcao home |

The other two runs show the same locations and titles. Their open times were 5511 / 678 / 5151 ms (`72467d34`) and 3810 / 353 / 3848 ms (`c9de8f3e`).

## Timeout

`to_windows_path` was timed directly, with a 300 s bound so no sample could be cut off.

| Run | Cold min / max ms (n = 10) | Warm min / max ms (n = 10) |
|---|---|---|
| `72467d34` | 4615 / 5481 | 472 / 585 |
| `c9de8f3e` | 3029 / 4074 | 242 / 287 |
| `0658a53f` | 3001 / 3701 | 231 / 301 |

- The slowest cold translation was 5.5 s. No sample came near a stall.
- The old bound was 60 s, labelled unmeasured. The new bound is 30 s, about 5x the maximum. It is one host and one disposable distro, so a slower or busier host can exceed it. The bound is a constant, `COLD_START_TIMEOUT`. [INFERENCE] a stuck `wsl.exe` now costs a person 30 s instead of 60 s.
- Run-to-run spread is about 1.5 s on the cold median (about 3.3 s against about 4.8 s). The cause was not found.
- The timeout path itself is covered by the existing `bounded_run_refuses_oversized_output_and_times_out` unit test, not by a live stall.
- The P3 numbers (5065.8 ms `/bin/true`) were not reused. These are `wslpath` timings.

## Shell syntax in a path

Before this change the argv was `wsl.exe --distribution D -- wslpath -w <path>`. The `--` form runs the command through the distro's shell. Observed by hand, once, with the old argv shape from a shell on the host, on the disposable distro:

- `wsl -d mcao-probe-noble -- wslpath -w '/root/a$HOME'` printed `\\wsl.localhost\mcao-probe-noble\root\a\root`. `$HOME` was expanded.
- `wsl -d mcao-probe-noble -- wslpath -w '/root/$(touch /root/INJECTED)'` created `/root/INJECTED` in the distro. `ls /root` showed it.
- With `--exec`, the same two paths printed back literally and `INJECTED2` was not created.

The path check only requires the pinned-home prefix, no `..`, and no control characters, so `$`, backticks, and `;` passed it. The argv now uses `--exec`. The runner repeats the `$(touch ...)` case on the shipped code: `marker_exists_after` false in 3 of 3 runs, and the translation returned `\\wsl.localhost\mcao-probe-noble\root\mcao home\$(touch \root\INJECTED)`. The by-hand pre-change run is a transcript, not an artifact.

## Not checked

- The packaged desktop app. The button, startup text, and error states are tested in jsdom with a mocked host call. No Tauri window was driven, so the click-to-Explorer path through the real webview is untested.
- A live stall to the 30 s bound, and a live failure for each error code. Only `wsl_timed_out` is exercised in the UI test, and the host codes come from unit tests.
- Whether a window is visible and focused. The runner reads Explorer's window list.
- Symlinks under the pinned home, a pinned home of `/`, and mapped drives. Containment is still lexical.
- Non-ASCII paths, and distro names with spaces.
- Other hosts, and other distros.
- The DPES-1535 specification file. It is not in the repo or on this machine. The behavior follows PR 83's recorded decisions and the brief.

## Hashes (SHA-256 of the LF blob)

| File | SHA-256 |
|---|---|
| `run-live.ps1` | 19cf9280a2ed54f3dd8f2facc4f60dab6fedf11ef9b468a0cd9a6e7711f76b4c |
| `results/live-72467d34.json` | 7a501d2a9cfdc42b9694a57f4916bc99d86158012755ebb5b624ac42c47261f5 |
| `results/live-c9de8f3e.json` | 38166a9bcbd034ebe253894724c01b4ff2c5dbf9625ad2ab208c21a2e65116d2 |
| `results/live-0658a53f.json` | 3afe660fa7efe11de1b74027c5baafee530d331c0c909160457a99844acf31f0 |

## Logs and the first attempt

`logs/` holds the command output for the checks in the PR body: `cargo-test-0658a53f.log` (13 passed, 2 ignored, exit 0), `clippy-c9de8f3e.log` (exit 0, 2 warnings in files this change does not touch; run before a comment-only commit), and `vitest-settings-native-0658a53f.log` (36 files, 479 tests). `pre-fix-shell-expansion-transcript.txt` is the by-hand run described under Shell syntax in a path, transcribed from the terminal.

The first live run failed. The runner could not parse the test's output, because the ignored test printed a Rust `Ok(())` and not JSON. The runner's `finally` removed the pin and left the distro stopped. A stray Explorer window from that run was closed by hand. Its partial artifact was overwritten by the next run and is not kept. The test output and the runner were fixed in `72467d34`, and `results/live-72467d34.json` is the first complete run.

| Log | SHA-256 |
|---|---|
| `logs/cargo-test-0658a53f.log` | e403c5ba56541de44aced467201647899c9b3cf3b86518421c7bd8284737fdb9 |
| `logs/clippy-c9de8f3e.log` | b56e117a5f5869121daf092a92ca9979c9ec5de4525351d930c0a4465fd928e1 |
| `logs/pre-fix-shell-expansion-transcript.txt` | aa78ba5551b56fdf3b51b5c71a39e553eef9f742d66d6169a950c8697ed19a1f |
| `logs/vitest-settings-native-0658a53f.log` | c111008cbc9c5b3522ff01ac6b126278399edc8b094f006ea059f6818ad8f596 |
