Follow-up for the Explorer and live-run gaps listed in "Not done" above: #87 (DPES-1535).

- Native Explorer check on a disposable distro: pinned distro, a path with spaces, and a stopped distro all opened the right `\\wsl.localhost\...` folder, read back from Explorer's window state (`docs/verification/wsl-open-folder/evidence.md`).
- The 60 s bound is now measured. Cold `wslpath` took 3.0 to 5.5 s over 30 samples, and the bound is 30 s.
- A defect in this PR is fixed there: `wsl.exe -- wslpath` ran the path through the distro shell, so `$(cmd)` in a path ran. It is `--exec` now.
- The Open folder UI action is in #87.

This is an issue comment. #83 has no review threads, so nothing is resolved here, and DPES-1535 is not complete on this evidence.
