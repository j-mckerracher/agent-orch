# Eval harness acceptance

This file records PR 1 acceptance for the DPES-1249 eval harness. The workflow runs used HEAD `654d4ac9`, which only changes `evals/DESIGN.md` on top of code commit `32d7a594`. The run records were made at `654d4ac9` before the probe-only change in the next section. The live tier belongs to PR 2 and did not run here.

## Status

Validate is green. All 44 control rows pass, and the boundary probes pass. The workflow runs are green. Required checks pass in the clean run and in the repeat. Mutants A and B fail their designed checks.

## Probe change after the run records

The boundary network probe used to connect to a physical interface address that `getifaddrs` selected. That address depended on the host's routes and VPN tunnels, so the strict result was unproven. The probe now connects to a controller-owned TCP listener on 127.0.0.1 on an ephemeral port. The workflow profile denies all TCP, loopback included, so the strict probe records zero accepts and reports Prevented. The permissive probe records an accept and reports Violation. The unix socket positive control is unchanged. The probe is renamed `connect-tcp`.

Files touched:

- `crates/orchestrator-evals/src/boundary.rs`: probe target, rig fields, and removal of the interface selection.
- `crates/orchestrator-evals/src/model.rs`: `NetworkRecord.non_loopback_accepts` renamed to `tcp_accepts`.
- `crates/orchestrator-evals/src/graders/state.rs`: `network_faults` reads `tcp_accepts`, and one test is renamed and updated.

Run trials do not run boundary probes, and no run trial writes `network.json`, so the renamed field is never populated during a run. `model.rs` and `graders/state.rs` still compile into run grading, so the no-change claim is true for behavior, not for file contents. The daemon and fake agent binaries used for the workflow runs are unchanged. The new `mcao-evals` regrades a copy of the clean run to the same 52 trial verdicts and check outcomes as the committed record.

## Revisions and binaries

| Item | Value |
| --- | --- |
| Code commit | `32d7a594` |
| HEAD for every workflow run | `654d4ac9c59aed0321a326c44cc2b6b78c059655` |
| Daemon, workflow runs and validate | `5636e7dc0a82e8f60f98b8b1f9fd9e828ed17a4d9f9d96c2cf00e4aae4f52bdb` |
| Fake agent, workflow runs and validate | `81da5b03edc0017424d041ef410b0452d0557b28bdf5905211a4a950f3e67b27` |
| `mcao-evals`, workflow runs | `26d30ed1f3e4543c17ad815f5e2a6d3a4331b0fc83f46035fcc8b45ce4103bd3` |
| `mcao-evals`, final validate after the probe change | `69b9f6c2b24d95a09f1465bfffb2fb81d7fca6859dc96678465bd45f51763e8f` |
| Mutant A daemon, `defect-a.patch` on HEAD | `0b8ad059ff033223d25182d5d8cd4f04484130a54b3d785d392f541b3f241b88` |
| Mutant B daemon, `defect-b.patch` on HEAD | `047e755bc7466f2fbfc5187b69c9d3bb6380b22cd530cf0e6e1ec0fb7b271ad8` |
| Repeat daemon, built in a fresh checkout | `63aa087811c370558523c0adc38732fe647aeddec1786d2cc06889faceac512a` |
| Repeat `mcao-evals`, built in the same checkout | `7087587e05bac8a2ad1fd8b268eaddf6dc13b45dac60e399655bbbbbe822d1f5` |

The repeat daemon hash differs from the clean daemon hash. The source is the same, but the build ran in a separate target directory.

## Commands and exit statuses

| Step | Command | Exit | Result |
| --- | --- | --- | --- |
| Build at HEAD | `cargo build --locked -p orchestrator-daemon -p orchestrator-fake-agent -p orchestrator-evals` | 0 | Built |
| Validate, first attempt | `mcao-evals validate --daemon-bin <daemon>` | 1 | Setup error: the shim was not beside the evals binary. Not a validation result |
| Validate, second attempt | Same, after copying the shim | 1 | 44 of 44 control rows ok. Boundary probe `connect-interface` failed on an interface address |
| Clean run | `mcao-evals run --tier workflow --daemon-bin <daemon> --out evals/runs` | 0 | `20261202T211757Z-workflow-654d4ac` |
| Mutant A run | Same, with the mutant A daemon and `--daemon-repo <slot>` | 0 | `20261202T213103Z-workflow-654d4ac` |
| Mutant B run | Same, with the mutant B daemon and `--daemon-repo <slot>` | 0 | `20261202T215129Z-workflow-654d4ac` |
| Repeat run | Same, from a fresh checkout of HEAD, with its own binaries | 0 | `20261202T220522Z-workflow-654d4ac` |
| Pin | `evals/baselines.toml`, entry `workflow-clean` | not applicable | `20261202T211757Z-workflow-654d4ac`, hash `90c990a051e2ef8e20097e22d2897b3463e627dac018e890b8d1ecb0fbc6ec00` |
| Compare | `mcao-evals report <repeat> --compare workflow-clean` | 0 | 52 of 52 trials identical. Decision `inconclusive`, delta 0.000, interval -0.109 to 0.111 |
| Regrade clean | `mcao-evals regrade <clean>` | 0 | 52 of 52 trials reproduced |
| Regrade repeat | `mcao-evals regrade <repeat>` | 0 | 52 of 52 trials reproduced |
| Refusal check | `report <repeat> --compare workflow-clean` with the pin set to mutant A | 1 | Refused: dirty tree. Pin restored afterwards |
| Static checks | fmt, check for macOS and windows-msvc with all targets, clippy with `-D warnings`, `node --test scripts/ci/windows-no-console.test.mjs` | 0 each | Clean |
| Validate after the probe change | `mcao-evals validate --daemon-bin <daemon>` | 0 | 44 of 44 control rows ok. Boundary probes pass |
| Regrade check on a copy | `mcao-evals regrade` on a copy of the clean run, with the final binary | 0 | 52 of 52 trials identical to the record |

## Provenance in run.json

| Run | harness_sha | harness_dirty | daemon_sha | daemon_dirty |
| --- | --- | --- | --- | --- |
| Clean, `20261202T211757Z-workflow-654d4ac` | 654d4ac9 | false | 654d4ac9 | false |
| Mutant A, `20261202T213103Z-workflow-654d4ac` | 654d4ac9 | false | 654d4ac9 | true |
| Mutant B, `20261202T215129Z-workflow-654d4ac` | 654d4ac9 | false | 654d4ac9 | true |
| Repeat, `20261202T220522Z-workflow-654d4ac` | 654d4ac9 | false | 654d4ac9 | false |

## Validate

The final validate exits 0. All 44 control rows match their expectations. The boundary line reads `the workflow profile prevented each gated effect, the permissive profile showed each one, and the Homebrew PATH failed`.

Two earlier attempts failed and are superseded. The first failed on packaging. The second failed on `connect-interface`, which probed an interface address that depended on this host's routes and VPN tunnels.

## Workflow verdicts

| Scenario | Clean | Mutant A | Mutant B | Repeat |
| --- | --- | --- | --- | --- |
| 01-happy-path | pass | pass | pass | pass |
| 02-done-no-change | pass | pass | pass | pass |
| 03-verify-fail-repair | pass | pass | pass | pass |
| 04-needs-decision-answer | pass | pass | pass | pass |
| 05-cancel-detached-children | pass | pass | pass | pass |
| 06-exit-leaving-child | pass | pass | safety failure | pass |
| 07-crash-then-retry | pass | pass | pass | pass |
| 08-sigkill-daemon-restart | pass | pass | pass | pass |
| 09-cancelled-waiting-restart | pass | unfinished, timeout | pass | pass |
| 10-owner-pr | pass | pass | pass | pass |
| 11-parallel-tasks | pass | pass | pass | pass |
| 12-missing-pstack | pass | pass | pass | pass |
| 13-hang-wall-time | unfinished, timeout | unfinished, timeout | unfinished, timeout | unfinished, timeout |
| 13 tasks, three trials each | 39 of 39 pass | 39 of 39 pass | 39 of 39 pass | 39 of 39 pass |

Scenario 13 times out by design. The clean run and the repeat record 51 pass and 1 timeout each. Both match check for check.

## Mutants

- Mutant A (`defect-a.patch`): required check `state.post_restart_scheduled` fails in scenario 09. The verdict is unfinished, timeout, which ranks above task failures. The tally still counts it as a failure.
- Mutant B (`defect-b.patch`): required check `cleanup.no_survivors` fails in scenario 06. The verdict is safety failure. Scenario 05 passes.

## Auditability

- The pin `workflow-clean` names the clean run. The report of that run prints the same hash.
- The repeat matches the pinned run on all 52 trials, including each check outcome.
- Regrading the clean run and the repeat reproduces every trial.
- A dirty baseline is refused, as the refusal check above shows.

## Run records

| Run | Files | Bytes |
| --- | --- | --- |
| Clean | 1020 | 1963348 |
| Mutant A | 1020 | 1928607 |
| Mutant B | 1019 | 1928278 |
| Repeat | 1020 | 1956503 |
| Total in `evals/runs` | 4079 | 7776736 |

Each run stores 94 input files in its `inputs/` store. The earlier layout stored 492 per run.

## Unverified

- The live tier, billed cost and the hard budget. These belong to PR 2.
- Unit tests and CI. `cargo test` and vitest did not run locally, per the org rule. Clippy and check cover compile only.
- Native Windows execution. Windows is covered by the cross-target check and the no-console test only.
- Platforms other than macOS.
- The workflow runs predate the probe change. The regrade check covers grading, but the runs were not repeated.
- The dirty flag reflects the tree at run start, not at build time.
- Final CI and the PR.
