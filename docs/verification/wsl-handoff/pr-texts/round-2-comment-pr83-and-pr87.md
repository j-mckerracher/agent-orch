Explorer follow-up for this PR's "Not done" list: #89 (DPES-1535) checks Open WSL folder in a packaged Windows build, on `main` at `2ef1ebec`.

- Explorer's window showed the pinned distro's folder with a space in the path, with the distro running, stopped, and after a retry. 18 of 18 clicks in six passes.
- Not met: a disposable Windows user profile or VM. I had no administrator rights and the machine has an installed MCAO, so the installer was unpacked, not run.
- Open: 2 of 12 clicks in the first three passes ended with an Explorer window at `Documents` instead. It did not recur in 24 later clicks. No cause found.

This is an issue comment. #83 has no review thread, so nothing is resolved, and DPES-1535 is not complete on this evidence.
