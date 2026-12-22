# DPES-1535 Open WSL folder in the packaged Windows app

App-level check of the Open WSL folder action. It is separate from the historical runner in `../evidence.md`, which called the host function from a test executable. Here a release build of the desktop app, unpacked from its Windows installer, was clicked on a disposable pinned WSL 2 distro. Values are as measured. Inferences are marked `[INFERENCE]`.

## Result

| Check | Result |
|---|---|
| Distro running, pinned home with a space | Explorer opened `file://wsl.localhost/mcao-probe-noble/root/mcao%20home`, title `mcao home`, in 6 of 6 passes |
| Distro stopped | The app showed the startup text within 38 ms and finished in 4.7 to 6.1 s. Explorer opened the same location in 6 of 6 |
| Controlled failure, pin file missing | Alert `No WSL distro is pinned. Create %LOCALAPPDATA%\agent-orch\wsl-distro.json ...`, button changed to `Try again`, no Explorer window, 6 of 6 |
| Retry after the failure | `Try again` opened the same location and the button went back to `Open WSL folder`, 6 of 6 |
| Saved home setting | Unchanged in 6 of 6. The `home_directory` and `updated_at` columns of the daemon's store were identical after the save, after the four clicks, and after the app was stopped |
| Unexplained | In the first pass (3 passes, 12 clicks), 2 clicks ended with an Explorer window at `Documents` and none at the WSL folder. Not reproduced in 24 later clicks or 38 spawner-only tries. Cause not found. See [Open observation](#open-observation) |
| Not met | A disposable Windows user profile or VM. See [Isolation](#isolation) |

## Identity

| Item | Value |
|---|---|
| Tested tree | `j-mckerracher/agent-orch` `main` at `2ef1ebeceda05a3a7950eafa3f10458bf5cb5078`, the merge of PR 87. `origin/main` was still this commit when the tests ran. The brief names Motif PR 2332 at `00dadd270c03c2fccdd2c39e0ae510ce65cc8008`. That commit is not reachable from here, so I did not check that the port matches this tree |
| Build command | `npm.cmd --prefix apps/desktop run package:win`, unchanged, from an isolated worktree of that commit. Environment only: `CARGO_TARGET_DIR=C:\Users\jmckerra\ct\dpes1535` and `PSModulePath` reset to the Windows PowerShell paths. See [Build](#build) |
| Installer | `MCAO_0.1.140_x64-setup.exe`, 173,535,362 bytes, SHA-256 `81fd5221e78c834091d86810f5e28190c24980eba46030e4e19054cb76fb9f02`. App version 0.1.140 |
| Host | Windows 10.0.26200 x64 (Windows 11), PowerShell 7.4.14, Node v22.20.0, 7-Zip 26.01 |
| WSL | 3.0.1.0, kernel 6.18.40.1-1 |
| Distro | `mcao-probe-noble`, WSL 2, Ubuntu 24.04.5 LTS. Pinned with `{"distro":"mcao-probe-noble","home":"/root/mcao home"}` |
| Runner head | The runner and driver are in this folder. The six passes ran from the working tree that this change commits, on top of `2ef1ebec` |

## Isolation

The brief asks for a disposable Windows user profile or VM. I could not provide either.

- The session has no administrator rights, so a local user cannot be created. Windows Sandbox has no WSL.
- This machine has MCAO 0.1.84 installed at `%LOCALAPPDATA%\MCAO`, with real data in `%LOCALAPPDATA%\agent-orch`. The installer for this build would install over it, because both use the product name `MCAO`.

What I did instead, and what each step protects:

- **The installer was never run.** `run-packaged.ps1` unpacks it with 7-Zip into a scratch folder. No registry key, Start menu entry, or install directory was written. After the passes the uninstall entry still reads 0.1.84 at the same location, and the install directory's modified time is 2 December.
- **The app ran with `AGENT_ORCH_DATA_DIR`, `LOCALAPPDATA`, and `APPDATA` pointed into the scratch folder.** The daemon's store, the WebView2 profile, and the WSL pin file all lived there. The daemon's pipe name is a hash of the data directory, so it is separate from an installed app's.
- The runner refuses to start if any `MCAO` process is running.
- After the passes, no file under the real `%LOCALAPPDATA%\agent-orch` was modified in the previous 3 hours, there was no real pin file, and the scratch folder was removed (`scratch_removed` true in 6 of 6). A scratch folder left by the first failed run was removed by hand.

What this does not cover: the installer itself, the installed-app path and its registry entries, and a clean profile's first-run state. `wsl.exe` ran with a redirected `LOCALAPPDATA`, and `wsl --list` worked under it (`wsl_under_redirected_localappdata` in each artifact). The operator's `.wslconfig`, if any, still applied.

## Build

Three attempts. The first used `C:\ct` as the cargo target and was refused, because that needs administrator rights (output only in the session, not kept). The second failed at `prepare-codeburn-sidecar`, with `bundled node.exe Authenticode status is , expected Valid` (`logs/package-win-attempt-2-authenticode-psmodulepath.log`). The cause is the shell's `PSModulePath`: it holds PowerShell 7 module paths, and Windows PowerShell 5.1, which the script calls, cannot load `Microsoft.PowerShell.Security` from them. With `PSModulePath` reset to the Windows PowerShell paths the same check returns `Valid`. The third attempt built (`logs/package-win-attempt-3-ok.log`, exit 0). No repo file was changed to get there. A person who builds from a PowerShell 7 shell will hit the second failure.

## How it was driven

`run-packaged.ps1` launches the unpacked `MCAO.exe` with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=9333`. `cdp-drive.mjs` attaches over that port and sends mouse input with `Input.dispatchMouseEvent`. It reads the button label, the status text, and the alert text every 25 ms from the click until the action settles. This is the DevTools input pipeline, not an operating-system pointer, and the port is something the runner turned on.

Explorer's destination is read from `Shell.Application`, the same way as in the historical runner: `LocationURL` and `LocationName` of the window the click produced. The saved home is read from the SQLite store with `read-store.mjs`, independent of the UI. `explorer_after_click_ms` is the time from the click to the first poll that saw the window. The polling interval is about 50 ms.

Each pass launches the app, saves a home directory (`...\saved home`, a folder with a space) through the Settings page, and pins the distro. It then clicks with the distro running, clicks after `wsl --terminate`, deletes the pin and clicks, restores the pin and clicks again, and stops the app.

## Durations

Six passes, from the click. `Settled` is when the app showed its final text. `Window` is when Explorer's window was first seen. Values are sorted.

| Scenario | Settled ms | Window ms |
|---|---|---|
| Distro running | 676, 678, 772, 781, 800, 1139 | 4337, 4661, 5120, 5344, 5614, 6654 |
| Distro stopped | 4716, 4956, 5045, 5421, 5519, 6132 | 7659, 7832, 8131, 8364, 8438, 9013 |
| Pin missing (failure) | 184, 186, 274, 302, 303, 324 | no window |
| Retry after the failure | 618, 663, 697, 701, 707, 731 | 3415, 3536, 3588, 3644, 3649, 3786 |

- The startup text, `Opening. Starting the Linux distro can take up to 30 seconds.`, was on screen 12 to 38 ms after every click, 24 of 24.
- Explorer's window came 2.8 to 5.5 s after the app said `Asked Explorer to open the folder`. The text already says that this means Explorer was started, and the gap shows why. The first click of a pass had the longest gap. The cause was not looked at.
- The stopped-distro times are a little above the historical runner's 3.0 to 5.5 s translation range, and within the 30 s bound, about 5x.
- Screenshots of the app window for pass 1 are in `results/pass-1/shots/`: before the click, during startup (`stopped-distro-app-opening.png`), and each end state. They show the app's contents only. `*-app-opening.png` is taken a moment after the text first appears, so for the fast cases it can already show the end state.

## Open observation

The first three passes (`results/first-pass-run1` to `run3`) used an earlier version of the runner. In `first-pass-run1`, the stopped-distro click and the retry click each ended with an Explorer window at `file:///C:/Users/jmckerra/OneDrive%20-%20purdue.edu/Documents` and no window at the WSL folder. The app reported `Asked Explorer to open the folder` both times, which is true: Explorer was started. `first-pass-run2` and `run3` were clean.

- It did not recur in passes 1 to 6 (24 clicks).
- `explorer-experiment/` repeats the spawn without the app. It terminates the distro, runs `wsl --exec wslpath -w`, then starts `explorer.exe "<unc>"` with the same environment allow-list. 12 tries started at once, 12 waited for the path to exist, and 14 with `LOCALAPPDATA` and `APPDATA` redirected. All 38 opened the WSL folder. The UNC path existed at the moment of the spawn in all of them.
- [INFERENCE] Either the window came from something else on this desktop, or Explorer fell back to `Documents` for a path it could not open at that moment. The data does not separate the two.
- If it is real, a person sees the wrong folder while the app reports success. The text hedges, so I did not change the product. Passes 1 to 6 also record the Explorer windows present before and after each click.

An even earlier run, `results/attempt-0-set-home-quoting-bug`, failed to save the home directory. The runner passed a path with a space to `node` unquoted, so the Home directory field kept a typed path of a folder that does not exist. That was a runner defect and is fixed. In the first three passes, a second launch of the app after killing the first showed `Authentication failed` on the Settings page. I did not investigate it. The final runner stops the app and reads the store, with no relaunch.

## Not checked

- The installer: install, upgrade over an existing install, uninstall.
- A disposable user profile or VM, and coexistence with an installed MCAO.
- An operating-system pointer click. The input came through DevTools.
- Window focus, foreground order, and multiple monitors.
- Explorer screenshots. `PrintWindow` did not draw the address bar, and the capture showed navigation entries from the operator's profile, so I did not keep any.
- Non-ASCII paths, distro names with spaces, a pinned home of `/`, symlinks under the home.
- Other hosts, other distros, and other WSL builds.
- The Motif port named in the brief, and the macOS and Linux builds.

## Files

- `run-packaged.ps1`, `cdp-drive.mjs`, `read-store.mjs`: the runner and its helpers.
- `results/pass-1` to `pass-6`: each pass's `packaged-result.json`, plus the per-click `*.json` and `*.err` the driver wrote. Pass 1 also has the app screenshots.
- `results/first-pass-run1` to `run3` and `results/attempt-0-set-home-quoting-bug`: earlier runs, kept as measured.
- `explorer-experiment/`: the throwaway spawner script and its three result sets.
- `logs/`: the build attempts, `npm ci`, and the console output of the runs.

## Hashes (SHA-256 of the LF blob)

| File | SHA-256 |
|---|---|
| `run-packaged.ps1` | afa7082dc1acbd307153ab39eb53e1452cf9cd01b8b6077d032bbad3341d4fd5 |
| `cdp-drive.mjs` | f12508a48332cf5b8165db7024d1f1d8b434ff8e3ce8e315a9e249435df72898 |
| `read-store.mjs` | e8b8a9655464650494ba603ff8dfa6babdb197492243aa5dc1803515a0c4740c |
| `results/pass-1/packaged-result.json` | 8fb90df07fcea5d9a9df554e423c6558fc0c9d0aaaf657c59f4c51aca2509fdf |
| `results/pass-2/packaged-result.json` | 6d61fe152eb3df1b9e140a170e8063faf895040242a066c4b62ae93025bef8cc |
| `results/pass-3/packaged-result.json` | f6343944a86bf4a8a662d3178cd6d3badd3a120d16a6184e3433e0c9cf8f3c61 |
| `results/pass-4/packaged-result.json` | 29479ab6e7974904e6c7ae9479460d531ee712b433a51cd915fad38ab1739d7d |
| `results/pass-5/packaged-result.json` | faed7dc1496842cd72cf94aecf740e6c806fa152aba85d39bddd3c3776b54223 |
| `results/pass-6/packaged-result.json` | 6ce26e70f3e19d75bb736eb70f4032e4efc6f58cd698bd1709ef3e55d60e6f7e |
| `results/first-pass-run1/packaged-result.json` | fd88b739662f952f0c5e5249ce3dd11811c80f9b7a1c45b8a56420a3a8e33ffd |
| `results/first-pass-run2/packaged-result.json` | 1ed05f950b1f0b7b024d288f9d48ca45f4bbe6b7c42e9d762baa5fe6d7964533 |
| `results/first-pass-run3/packaged-result.json` | 38e7ad6d0272cf74031ccd93326cc6d09b5dbe368a4d2d4fd3963baa255f9361 |
| `logs/attempt-0-run.log` | 28cea0f79cbfb4bc8987876c419ce12655c9c94d8c12ab63a121d4a795637c70 |
| `logs/first-pass-runs.log` | a91437e48accdf07b3702e70cd789b6ffb5a6f09612aca949444fbeb0cee8c85 |
| `logs/npm-ci.log` | 785f28c6580e0d50cdb3a0b26a119920e3ca51a0b5c86615ba11c2a6de969f6e |
| `logs/package-win-attempt-2-authenticode-psmodulepath.log` | 37bc5589485574073a76c56ac6c232a4cc55dee3de396c02f34c1aa6bc03b247 |
| `logs/package-win-attempt-3-ok.log` | cbecce215774ad82759da040a715452c7468e10a09296dc3c4b4a21e5a4f07d7 |
| `logs/passes-1-3.log` | a91437e48accdf07b3702e70cd789b6ffb5a6f09612aca949444fbeb0cee8c85 |
| `logs/passes-4-6.log` | 7876d523714b15beea05363e50be08076e1dbd6f287f0feea41497120957fef5 |
| `explorer-experiment/explorer-fallback.ps1` | ba71f1e719f6951d4db9f7b902cdbe9c99fe85ee3a047d82f9a7a3860591d7d4 |
| `explorer-experiment/immediate-redirect.json` | ff344b4f6f7819883dba92c072d2cf31cbb2a28b1004bcd9f5a372bf4229b494 |
| `explorer-experiment/immediate.json` | 72e02cca96168df129060e32737cdb9bf63df9336b82fc883aa55ff3629adadd |
| `explorer-experiment/wait_path.json` | 8eca311e13637a17ab362798157031c25bb5cf806cea009e814a4b1f42da9ced |
