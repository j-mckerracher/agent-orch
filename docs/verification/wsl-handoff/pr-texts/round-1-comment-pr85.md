Reply on the P1 notes above, with new evidence in #86 (`evidence-native-gaps.md`, probe run from `0d3924fa`).

- AC4 is still unverified. Six canonical direct-form P1 runs: the child was alive before the launcher stop in 6 of 6 and gone at the 30 s check in 6 of 6 (3 with the distro held Running, `/proc/<pid>` absent; 3 without, distro stopped). Cleanup did not run, so there is no removal check. `verified_gone` is now `null` in that case.
- The survivor variant was reviewed independently. Its values match the table. It is a different launch shape with a `cmdline`-only removal check, so it stays separate and does not close AC4.
- The `verified_gone: true` values in `p1-keepalive.json` and `p1-graceful-eof.json` are runner defaults, not measurements.
- The first rerun had a self-match bug in the liveness check. It is fixed, and the artifacts are kept apart.
- P6: `create_no_window` showed no new visible or taskbar-eligible window in 3 of 3, and a `create_new_console` control showed one in 3 of 3. Automated, no person watched. `detached_process` is not run.
- No agent launcher exists on `main`, so the tested shape is a fixture.

This is an issue comment, not a review thread. #85 has no review threads, so nothing is resolved. The claim is not supported, so I would not resolve one.
