## Summary

- Adds a Windows-only **Open WSL folder** action under Settings > Repositories > Home directory. It shows startup text with the bound, stops waiting after the bound plus 5 s, and gives each host error code its own message and a **Try again** button. It never reads or writes the saved home setting.
- `open_wsl_folder` takes an optional target and opens the pinned home when none is given, so the webview needs no knowledge of the pin.
- **Fixes a command-injection path in PR 83.** `wslpath` ran as `wsl.exe -d D -- wslpath -w <path>`. The `--` form runs the command through the distro shell. By hand on the disposable distro, `$(touch /root/INJECTED)` in the path created the file. The argv is now `--exec`. The native runner repeats the case on the shipped code and the marker is absent in 3 of 3 runs.
- Sets the translation bound to 30 s from measurement. Cold `wslpath` took 3.0 to 5.5 s over 30 samples. The old 60 s was unmeasured.
- Native evidence in `docs/verification/wsl-open-folder/evidence.md`: the real code path opened Explorer at `\\wsl.localhost\mcao-probe-noble\...` for a path with spaces and for a stopped distro, 9 of 9, read back from Explorer's window state.
- Updates `docs/settings.md`.

## STRATEGY.md criterion

Meets "makes the evidence that a result is correct stronger, harder to fake or easier to see": the Explorer destination is read back from Explorer, and the UI reports what failed and why. On the resist list, the closest is "hides an unknown behind a reassuring state". The success text says "Asked Explorer to open the folder", not "Opened", because success is the Explorer spawn and not a window. No resist criterion matches in my reading. If you read it as matching, tell me and I stop.

## Things to check

- The DPES-1535 spec file is not in the repo or on this machine, and PR 85's notes say the same. Behavior follows PR 83's recorded decisions and the brief. The button's place under Home directory, the message wording, and the 30 s bound are my choices.
- Evidence was run from `0658a53f`, the last code commit. The PR head adds only the evidence folder.
- The packaged app was not driven. The UI is tested in jsdom with a mocked host call. See "Not checked" in the evidence file.
- Containment is still lexical (symlinks, a pin of `/`, mapped drives). Not changed here.
- Jira DPES-1535 is not complete on this evidence.

## Checks

Run after the last code edit, with `CARGO_TARGET_DIR` pointed at an existing build cache.

- `cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml open_`: 13 passed, 2 ignored (the live tests), exit 0.
- `cargo clippy --locked --manifest-path apps/desktop/src-tauri/Cargo.toml --all-targets`: exit 0. It reported 2 warnings, in `notifications.rs`, `launch.rs`, and `updates.rs`. None are in these files.
- `rustfmt --check` on `open_path.rs` and `open_path_tests.rs`: clean.
- `npx vitest run src/ui/views/settings src/native`: 36 files, 479 tests passed.
- `tsc -p tsconfig.app.json --noEmit`: two TS2883 errors in `src/test/settingsPage.tsx` and `src/ui/views/agents/harness.tsx`, neither touched here. They come from the `node_modules` junction to another checkout. No error in the new files.
- `run-live.ps1` three times on `mcao-probe-noble`, all exit 0.


## Handoff report

`docs/verification/wsl-open-folder/REPORT-handoff.md` has the state, the PR 83 defect, open decisions, what is not done, how to reproduce, and traps, for whoever continues on another machine.
