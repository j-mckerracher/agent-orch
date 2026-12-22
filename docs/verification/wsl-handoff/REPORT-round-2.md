# Round 2 report: DPES-1462 P1 gap and DPES-1535 packaged-app check

For whoever continues this work, on this or another machine. It covers the work after PRs 86 and 87 merged. The evidence itself is in PR #88 and PR #89. This report says what was done, what the evidence supports, what it does not, and what to decide next. `pr-texts/` holds the text of every PR body and comment posted in both rounds.

## State

| Item | State |
|---|---|
| PR #88, DPES-1462 | Open, mergeable, no CI runs. Branch `docs/DPES-1462-p1-exact-head`, head `ec0bda93`, base `main` `2ef1ebec` |
| PR #89, DPES-1535 | Open, mergeable, no CI runs. Branch `test/DPES-1535-packaged-windows-evidence`, head `fb9cfd85`, base `main` `2ef1ebec` |
| This PR | Docs only. It points at files that exist after #88 and #89 merge |
| DPES-1462 | **Not complete.** AC4 is unverified |
| DPES-1535 | **Not complete.** The packaged-app check ran without a disposable profile or VM, and one observation is unexplained |
| Jira | Not touched. Keys are in PR titles only |
| Repo identity | The brief says `mc-innersource/motif-mcao`. The owner said to treat `motif-mcao` as `agent-orch`, so every PR is in `j-mckerracher/agent-orch`. The Motif commits `ff9f8d0a` and `00dadd27` and the Motif PRs 2331 and 2332 are not reachable from here, so nothing was compared to them |

## DPES-1462

Work: ten canonical P1 runs from `main` at `2ef1ebec`, five plain and five with the VM held Running. Only P1 ran. Evidence: `docs/verification/wsl-live-probes/evidence-p1-main-2ef1ebec.md` and `results/native-gaps-2ef1ebec/` in #88.

| Question | Answer |
|---|---|
| Child alive before the launcher stop | 10 of 10 |
| Child alive at 30 s | 0 of 10. With #86's runs, 0 of 16 |
| Cleanup ran | 0 of 10, so no `/proc/<pid>` removal was measured. `verified_gone` is `null` |
| With the VM held | `/proc/<pid>` absent at 30 s in 5 of 5. Not a zombie |
| Without the hold | The distro was stopped at 30 s in 5 of 5 |
| Production WSL agent launcher | None in `agent-orch` at `2ef1ebec`. None in the local `firstmate` clone at `ed7ea46a` (not fetched). `firstmate_link.rs` spawns a bundled Windows sidecar with no WSL call. The ADR describes an adapter inside WSL2, which is a design statement. The tested launch shape is a fixture |
| PR 85 survivor runner | Lines 1 to 547 of the probe at `8d385d39`, a blank line, and `tail-p1s.ps1`. Checked byte for byte. The other three PR 85 runners share the 547 lines |
| EOF upper bound | Still qualified. In `holdvm-5` the sampled VM clock offset was -122167 ms, yet the raw `stdin_end` timestamp was 19 ms after the host's kill time. [INFERENCE] the VM clock stepped between the sample and the event. No figure from that run is a latency |
| P6 | Not repeated. #86's three runs and positive controls stand. `detached_process` not run |

Conditions of the missing survivor: one host, one distro, the direct `--exec` launch, the launcher stopped by a forced kill with stdin open, a 30 s wait. [INFERENCE] the WSL relay teardown ends the child. The time between the stop and the child's death was not measured.

Replied on PR 85 as an issue comment. PRs 83, 84, 85 have no review threads, so nothing was resolved.

## DPES-1535

Work: built `main` at `2ef1ebec` with `npm.cmd --prefix apps/desktop run package:win`, unpacked the installer, and clicked Open WSL folder in the release app on a disposable pinned distro. Six passes, 24 clicks. Evidence: `docs/verification/wsl-open-folder/packaged/evidence.md`, `results/`, `logs/`, and the runner in #89.

| Check | Result |
|---|---|
| Distro running, pinned home `/root/mcao home` | Explorer showed `\\wsl.localhost\mcao-probe-noble\root\mcao home`, 6 of 6 |
| Distro stopped | Startup text 12 to 38 ms after the click, done in 4.7 to 6.1 s, same Explorer location, 6 of 6 |
| Pin file missing | Alert and `Try again`, no window, 6 of 6 |
| Retry | Opened the folder, label back to `Open WSL folder`, 6 of 6 |
| Saved home setting | Identical in the daemon's SQLite store, `home_directory` and `updated_at`, after the save, after the clicks, and after the app stopped. 6 of 6 |
| Gap between the app's "Asked Explorer" and the window | 2.8 to 5.5 s. The first click of a pass was the longest |

Also in #89: `apps/desktop/src/native/openWslFolder.test.ts` (the Tauri and Windows gate, the null target, the code the UI keys on). `npx vitest run src/native src/ui/views/settings/OpenWslFolder.test.tsx src/ui/views/settings/HomeDirectorySection.test.tsx`: 4 files, 41 tests passed.

No product code changed in this round.

## Gaps and open risks

1. **No disposable user profile or VM.** The session has no administrator rights, and MCAO 0.1.84 with real data is installed here. The installer was never run. It was unpacked with 7-Zip, and the app ran with `AGENT_ORCH_DATA_DIR`, `LOCALAPPDATA`, and `APPDATA` in a scratch folder. Afterwards the uninstall entry, the install directory, and the real `%LOCALAPPDATA%\agent-orch` were untouched. The installer, upgrade, and a clean first run are untested. If the brief is strict, this is a miss.
2. **Wrong Explorer window, unexplained.** In the first three passes, 2 of 12 clicks ended with an Explorer window at `Documents` and none at the WSL folder. It did not recur in 24 later clicks or in 38 spawner-only tries (`explorer-experiment/`). The app says "Asked Explorer to open the folder", which is true but does not show the right window. I did not change the product. If you want a mitigation, the evidence does not pick one.
3. **DevTools input.** Clicks went through the WebView2 DevTools port with `Input.dispatchMouseEvent`, not an operating-system pointer.
4. **Second app launch.** In the first three passes a relaunch after killing the app showed `Authentication failed`. Not investigated. The final runner reads the store and does not relaunch.
5. **AC4** needs a launch shape in which the same fixture child survives the stop. None exists on `main`.
6. **Containment** of the pinned home is still lexical (symlinks, a pin of `/`, mapped drives).
7. **The 30 s bound** is about 5x the worst cold translation on one host. A slower host may need more. `COLD_START_TIMEOUT` and `WSL_OPEN_BOUND_SECONDS` change together.

## Decisions waiting on the owner

- Accept the unpacked-installer check, or provide an administrator session or a VM so the check can be repeated properly.
- Whether to chase the `Documents` window. A useful next step is more passes with `explorer.exe` command lines recorded.
- Whether to run one bounded `detached_process` case. The earlier timeout stands.
- Whether the Motif ports at `ff9f8d0a` and `00dadd27` should be compared to `2ef1ebec`. That needs access I did not have.
- The DPES-1535 spec file is still missing from the repo and this machine. Placement, wording, and the bound follow PR 83's decisions.

## Reproduce

Needs an interactive Windows 11 session, WSL 2, PowerShell 7, Node 22, 7-Zip, and a disposable distro. The distro used is `mcao-probe-noble`. Both runners refuse any other name.

```powershell
# DPES-1462, from apps/desktop/scripts at 2ef1ebec
pwsh -NoProfile -Command "& ./probe-wsl-adapter.ps1 -Distro mcao-probe-noble -Probe P1 -OutputPath C:\tmp\p1.json"
pwsh -NoProfile -Command "& ./probe-wsl-adapter.ps1 -Distro mcao-probe-noble -Probe P1 -HoldVm -OutputPath C:\tmp\p1-hold.json"

# DPES-1535, after #89 merges
$env:PSModulePath = 'C:\Users\<you>\Documents\WindowsPowerShell\Modules;C:\Program Files\WindowsPowerShell\Modules;C:\WINDOWS\system32\WindowsPowerShell\v1.0\Modules'
$env:CARGO_TARGET_DIR = 'C:\Users\<you>\ct\pkg'
npm.cmd --prefix apps/desktop ci
npm.cmd --prefix apps/desktop run package:win
pwsh -NoProfile -File docs/verification/wsl-open-folder/packaged/run-packaged.ps1 -Installer <path to MCAO_*_x64-setup.exe> -Distro mcao-probe-noble -OutputDir C:\tmp\packaged
```

The build takes about 15 minutes. Each packaged pass takes about 1.5 minutes. Quit any running MCAO first, because the runner refuses to start otherwise.

## Traps

- A PowerShell 7 shell breaks the build at `prepare-codeburn-sidecar`: `bundled node.exe Authenticode status is , expected Valid`. The script calls Windows PowerShell 5.1, which cannot load `Microsoft.PowerShell.Security` from PowerShell 7 module paths. Reset `PSModulePath` as above.
- Without administrator rights, `C:\ct` cannot be created for a cargo target. Use a folder under the profile.
- `pwsh -File script.ps1 -P6Cases a,b` passes `a,b` as one string. Use `-Command "& ./script.ps1 ..."`.
- `Start-Process -ArgumentList` does not quote arguments with spaces. Quote them yourself.
- `Add-Type` with `System.Drawing` types in PowerShell 7 needs `-ReferencedAssemblies System.Drawing.Common,System.Drawing.Primitives`.
- Explorer screenshots through `PrintWindow` do not draw the address bar and show the operator's navigation entries. None were committed. The Explorer screenshots from the first runs stayed local.
- A tool call's `timeout` also bounds any background job it starts. Run long jobs from a script file with `nohup`.
- `wsl --terminate <distro>` stops one distro. Never use `wsl --shutdown`. `Ubuntu` is a work distro and was never touched. It was `Stopped` at the end of every run.
- Windows working copies are CRLF (`core.autocrlf=true`). Evidence hashes are over the LF blob.
- The shell tool's `sd` treats `$1` and `$Name` in a replacement as its own captures. Use the edit tool for PowerShell code.

## Leftovers on the machine

- Worktrees next to `agent-orch`: `agent-orch-1462-main`, `agent-orch-1535-pkg`, `agent-orch-1535-evidence`, `agent-orch-report`, and the round-1 ones. Safe to remove after the PRs merge.
- `C:\Users\jmckerra\ct\dpes1535`: the release build cache, several GB, plus the installer at `release\bundle\nsis`. Safe to delete.
- `C:\Users\jmckerra\Code\dpes-1462-main-raw`, `dpes-1535-pkg-raw`, and earlier `dpes-*-raw` folders hold the originals of what was committed, plus first-run Explorer screenshots that were withheld.
- No scratch folders remain under `%TEMP%` from the packaged runs.

## What shaped the choices

- **Prove it works.** The packaged check ran the release app, not jsdom. Failed first attempts were kept, not replaced.
- **Boundary discipline.** The installed app and its data were off limits, so the installer was unpacked and the app's data folders were redirected, not installed over.
- **Fix root causes.** The `Documents` window was tested without the app before any product change was considered. With no cause, it stayed an open observation.
- **Sequence into verifiable units.** One PR per ticket, one PR for this report.
- **Build the lever.** The runner, the DevTools driver, the store reader, and the spawner experiment are committed so a reviewer can rerun them.

## Index

| Where | What |
|---|---|
| #88 `docs/verification/wsl-live-probes/evidence-p1-main-2ef1ebec.md` | DPES-1462 P1 evidence |
| #88 `docs/verification/wsl-live-probes/results/native-gaps-2ef1ebec/` | Ten raw P1 artifacts and the run log |
| #89 `docs/verification/wsl-open-folder/packaged/evidence.md` | DPES-1535 packaged evidence |
| #89 `docs/verification/wsl-open-folder/packaged/run-packaged.ps1`, `cdp-drive.mjs`, `read-store.mjs` | The runner and helpers |
| #89 `.../packaged/results/` | Six passes, the first-pass runs, the failed first attempt, app screenshots for pass 1 |
| #89 `.../packaged/explorer-experiment/` | The spawner experiment and its three result sets |
| #89 `.../packaged/logs/` | Build attempts, `npm ci`, run output |
| #89 `apps/desktop/src/native/openWslFolder.test.ts` | The new focused test |
| `pr-texts/` in this PR | Every PR body and comment posted in rounds 1 and 2 |
| Round 1, already on `main` | `docs/verification/wsl-live-probes/` (PRs 85, 86), `docs/verification/wsl-open-folder/` (PR 87), and their handoff reports |
