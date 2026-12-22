New P1 evidence for the remaining P1 notes above: #88 (`evidence-p1-main-2ef1ebec.md`), run from `main` at `2ef1ebec`.

- 10 canonical direct-form runs (5 plain, 5 with the VM held). The child was alive before the stop in 10 of 10 and gone at the 30 s check in 10 of 10. With the VM held, `/proc/<pid>` was absent. Cleanup did not run, so `verified_gone` is `null`. AC4 stays unverified. Counting #86, 0 of 16 runs had a survivor.
- No production WSL agent launcher found in `agent-orch` at `2ef1ebec` or in `firstmate` at `ed7ea46a`. The launch shape is a fixture.
- The survivor runner is lines 1 to 547 of the probe at `8d385d39` plus `tail-p1s.ps1`, checked byte for byte. It stays separate from the canonical result.
- The EOF upper bound stays qualified. One run shows the sampled VM clock offset can be wrong by about 122 s.

This is an issue comment. PR 85 has no review thread, and the claim is not supported, so nothing is resolved.
