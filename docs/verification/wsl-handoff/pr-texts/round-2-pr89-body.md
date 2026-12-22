App-level check of Open WSL folder in a packaged Windows build, on `main` at `2ef1ebec` (the merge of #87). Evidence is in `docs/verification/wsl-open-folder/packaged/evidence.md`, separate from the historical runner evidence.

I built the 0.1.140 installer with `npm.cmd --prefix apps/desktop run package:win`, unpacked it, and clicked the button in the release app against a disposable pinned distro. Six passes, 24 clicks.

- Distro running, then stopped, pinned home `/root/mcao home`. Explorer's own window state showed `\\wsl.localhost\mcao-probe-noble\root\mcao home` each time, 12 of 12.
- Startup text showed 12 to 38 ms after every click. A stopped distro took 4.7 to 6.1 s to finish.
- With the pin file missing, the alert and `Try again` showed. Retry opened the folder. 6 of 6.
- The saved home setting was identical in the daemon's store after the save, the clicks, and the app stopping. `updated_at` did not change either.
- Adds `openWslFolder.test.ts` for the Tauri and Windows gate, the null target, and the error codes the UI keys on.

Alignment: meets "makes the evidence that a result is correct stronger, harder to fake or easier to see". Nothing here changes product code. No resist criterion matches.

Things to check:
- **Not a disposable user profile or VM.** I have no administrator rights, and an installed MCAO 0.1.84 with real data is on this machine. I never ran the installer. The runner unpacks it with 7-Zip and runs the app with its data, `LOCALAPPDATA`, and `APPDATA` in a scratch folder. The installer, the installed-app path, and a clean first run are untested. If you require a real profile or VM, this does not meet the brief.
- **Open observation.** In the first three passes, 2 of 12 clicks ended with an Explorer window at `Documents` and none at the WSL folder. It did not recur in 24 later clicks or 38 spawner-only tries. I did not find the cause and did not change product code. The app says `Asked Explorer to open the folder`, which is true but does not show the right window.
- The input came through the WebView2 DevTools port, not an operating-system pointer.
- The Motif PR 2332 head `00dadd27` is not reachable from this repo. I tested this tree and did not check that the port matches it.
- Building from a PowerShell 7 shell fails at `prepare-codeburn-sidecar` until `PSModulePath` is reset. The evidence file has the cause. No repo file changed.
- Jira DPES-1535 is not complete on this evidence.

Checks, after the last code change: `npx vitest run src/native src/ui/views/settings/OpenWslFolder.test.tsx src/ui/views/settings/HomeDirectorySection.test.tsx`: 4 files, 41 tests passed. `run-packaged.ps1`, six passes, all exit 0 with `scratch_removed` true and `Ubuntu` `Stopped` at the end of each.
