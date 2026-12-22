# DPES-1535 handoff report: Open WSL folder

For the agent that continues this work on another machine. This covers PR #87. The DPES-1462 half is in PR #86, `docs/verification/wsl-live-probes/REPORT-native-gaps-handoff.md`. Raw numbers, hashes, and the not-checked list are in `evidence.md` next to this file.

## State

- PR #87 is open, mergeable, and has no CI runs. Branch `feat/DPES-1535-open-wsl-folder-action`, head `cffa5351`, base `main` `418396eb`. The last code commit is `0658a53f`. Later commits add only this folder's evidence, logs, and this report.
- DPES-1535 is **not complete**. The packaged app was not driven, and the spec file was never found.
- Nothing was done in Jira. Ticket keys are in PR titles only.
- The brief said `motif-mcao` and the Windows fork. The owner told me to treat `motif-mcao` as `agent-orch`, so everything went to `j-mckerracher/agent-orch`.
- A comment is on PR 83 (issue comment 7932515922) pointing here. PR 83 has no review threads, so nothing was resolved.

## What changed in code

| File | Change |
|---|---|
| `apps/desktop/src-tauri/src/open_path.rs` | `wslpath` argv is `--exec`, not `--`. `open_wsl_folder(target: Option<String>)` opens the pinned home on `None`. `COLD_START_TIMEOUT` is 30 s, down from 60 s |
| `apps/desktop/src-tauri/src/open_path_tests.rs` | argv test updated. Two `#[ignore]` live tests, `live_translation_elapsed` and `live_open_wsl_folder`, print `LIVE {json}` lines |
| `apps/desktop/src/native/openWslFolder.ts` | `canOpenWslFolder()` (Tauri and a Windows user agent), `openWslFolder()` (invokes `open_wsl_folder` with `target: null`), `WSL_OPEN_BOUND_SECONDS = 30`. Keep this equal to the Rust constant |
| `apps/desktop/src/ui/views/settings/OpenWslFolder.tsx` | The button, startup text, a UI guard of bound plus 5 s, a message and Try again for each host code |
| `apps/desktop/src/ui/views/settings/HomeDirectorySection.tsx` | Renders `<OpenWslFolder />` under the field. The component never calls `setGroups` |
| `OpenWslFolder.test.tsx`, `HomeDirectorySection.test.tsx` | Component tests, plus a mocked-Tauri integration test that the setting is untouched |
| `docs/settings.md` | One paragraph for the action |
| `docs/verification/wsl-open-folder/` | `run-live.ps1`, `evidence.md`, `results/`, `logs/`, this report |

## The defect found in PR 83

`wsl.exe --distribution D -- wslpath -w <path>` runs the command through the distro shell. The path check only requires the pinned-home prefix, no `..`, and no control characters. So `$`, backticks, and `;` passed. By hand on the disposable distro, `$(touch /root/INJECTED)` in the path created the file. `--exec` fixes it. The runner repeats the case on the shipped code and the marker is absent in 3 of 3 runs. The by-hand run is a transcript, `logs/pre-fix-shell-expansion-transcript.txt`. Spaces survived under both forms, which is why the path-with-spaces check alone would not have found this.

## Findings

- Explorer opened `file://wsl.localhost/mcao-probe-noble/root/mcao%20home/proj%20one` for a spaced path, from a stopped distro and a running one, 6 of 6. It opened `.../root/mcao%20home` for the pinned home, 3 of 3. The location is read back from `Shell.Application`, not from the string the code built.
- Cold `wslpath` took 3001 to 5481 ms over 30 samples. Warm took 231 to 585 ms. The three runs differ by about 1.5 s on the cold median, and I did not find the cause.
- The 30 s bound is about 5x the maximum on one host and one disposable distro. It is my choice. The constant is the only thing to change.

## Decisions waiting on the owner

1. **Spec.** `DPES-1535-wsl-folder-opening-follow-up.md` and `Windows-WSL-PR-83-84-follow-up.md` are not in the repo or on the machine I used. PR 85's notes say the same. The placement under Home directory, the wording, the 30 s bound, and the `target: None` meaning are my choices from PR 83's recorded decisions. If the spec disagrees, change those.
2. **STRATEGY.md.** I read "hides an unknown behind a reassuring state" as not matching, because the success text says "Asked Explorer to open the folder", not "Opened". PR 83 raised the same question. AGENTS.md says to stop if it matches. If you read it as matching, stop and ask.
3. **Containment.** Still lexical. A symlink under the pinned home, a pinned home of `/`, and a mapped drive that points at a WSL UNC path are not handled. I left them, as the brief did not ask.
4. **Bound.** If a slower host times out, raise `COLD_START_TIMEOUT` and `WSL_OPEN_BOUND_SECONDS` together.

## Not done

- No packaged Tauri window was driven. The UI is tested in jsdom with a mocked host call, so the click-to-Explorer path through the real webview is untested. This is the biggest gap.
- A live stall to the bound, and a live failure for each error code. Host codes come from unit tests. The UI test exercises `wsl_timed_out` through the mocked host call.
- Window visibility and focus. The runner reads Explorer's window list.
- Non-ASCII paths, distro names with spaces, other hosts, other distros.
- Wait-then-reap of the Explorer child. Explorer is spawned and dropped, as in PR 83.
- No `rundll32` comparison. PR 83 said the spec marks it blocking. The spec was not available to check.

## Verification run

After the last code commit `0658a53f`:

- `cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml open_`: 13 passed, 2 ignored, exit 0.
- `npx vitest run src/ui/views/settings src/native`: 36 files, 479 tests passed.
- `run-live.ps1` on `mcao-probe-noble`: exit 0.

`cargo clippy --all-targets` exited 0 on `c9de8f3e`, which differs from `0658a53f` only in a comment. It had 2 warnings, in `notifications.rs`, `launch.rs`, and `updates.rs`.

`tsc -p tsconfig.app.json --noEmit` showed two TS2883 errors in `src/test/settingsPage.tsx` and `src/ui/views/agents/harness.tsx`. I did not touch them. They came from `node_modules` being a junction to another checkout. A normal `npm ci` checkout may not show them. I did not confirm that.

## Reproduce the native run

Needs an interactive Windows 11 session, WSL 2, the Rust toolchain, and a disposable distro. The runner refuses any distro except `mcao-probe-noble`, and refuses to run if `%LOCALAPPDATA%\agent-orch\wsl-distro.json` already exists. It writes a pin there and removes it in `finally`.

```powershell
pwsh -NoProfile -File docs/verification/wsl-open-folder/run-live.ps1 -Distro mcao-probe-noble -OutputPath C:\tmp\live.json
```

The run takes about 2 minutes after the build. It opens three Explorer windows and closes each. Use `-CargoTargetDir` or `CARGO_TARGET_DIR` to reuse a build cache. If it fails part-way, check for a leftover Explorer window and for the pin file.

## Traps

- The `LIVE` lines the ignored tests print must stay valid JSON. The first live run failed because one printed a Rust `Ok(())`.
- The Rust test executable name is `agent_orch_desktop_lib`. The runner finds it through `cargo test --no-run --message-format=json`.
- `wsl --terminate <distro>` stops one distro. Do not use `wsl --shutdown`. `Ubuntu` here is a work distro and was never touched.
- Windows working copies are CRLF (`core.autocrlf=true`). The hashes in `evidence.md` are over the LF blob.
- The frontend integration test mocks the host with `@tauri-apps/api/mocks` and spoofs the user agent. It restores both in `afterEach`.
