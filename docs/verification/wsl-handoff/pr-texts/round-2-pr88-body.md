Ten more canonical P1 runs from `main` at `2ef1ebec`, on the disposable distro. AC4 stays unverified. No run had a child alive at 30 s, so cleanup never ran and no `/proc/<pid>` removal was measured. With the six runs in #86 that is 0 of 16. Evidence is in `docs/verification/wsl-live-probes/evidence-p1-main-2ef1ebec.md`.

Alignment: meets "makes the evidence that a result is correct stronger, harder to fake or easier to see". An open gap is recorded as open, and `verified_gone` is `null` when cleanup did not run. No resist criterion matches.

Things to check:
- No production WSL agent launcher exists in `agent-orch` at `2ef1ebec` or in the local `firstmate` clone at `ed7ea46a`. The launch shape is labelled a fixture.
- One run logged `stdin_end` with a raw timestamp 19 ms after the kill, while the sampled VM clock offset was -122 s. [INFERENCE] the VM clock stepped. The EOF upper bound from PR 85 stays qualified.
- The PR 85 survivor runner is lines 1 to 547 of the probe at `8d385d39` plus `tail-p1s.ps1`. That check is new. The survivor variant stays separate and does not verify AC4.
- P6 was not repeated and `detached_process` was not run. Only P1 ran.
- The brief's Motif commits `ff9f8d0a` and `00dadd27` are not reachable from this repo, so I did not compare them.
- Jira DPES-1462 is not complete on this evidence.
