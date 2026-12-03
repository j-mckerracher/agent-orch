# Eval harness acceptance

This file records PR 1 acceptance for the DPES-1249 eval harness. The workflow runs were made at `654d4ac9`. Their records were repacked into the archive layout at `7f89e438` without rerunning the workflow, so the trial evidence is unchanged. The live tier belongs to PR 2 and did not run here.

## Status

Validate was green after the probe fix, with 44 of 44 control rows ok. The archive change does not touch validate's code path, so validate was not rerun. Required checks pass in the clean run and in the repeat. Mutants A and B fail their designed checks.

## Record layout

Each run directory tracks six record files, plus any regrades beside them.

| File | Role |
| --- | --- |
| `run.json` | Provenance: harness and daemon commits, and their dirty flags |
| `results.jsonl` | One row per trial, with its verdict and every check outcome |
| `summary.json` | Pass rates, coverage, and the comparison block when one was requested |
| `report.md` | Human-readable report |
| `MANIFEST.sha256` | SHA-256 of `run.json`, `results.jsonl`, `summary.json`, `report.md` and the archive |
| `evidence.tar.gz` | The run's `trials/` and `inputs/` trees, packed byte-deterministically |
| `regrades/<timestamp>/results.jsonl` | Regrade output, kept beside the originals |

`viewer.html` is generated and ignored by git. `trials/` and `inputs/` exist only unpacked and ignored, so the record stays small.

The five tracked summary files are `run.json`, `results.jsonl`, `summary.json`, `report.md` and `MANIFEST.sha256`. The manifest cannot list itself, so it covers the other four and the archive. The baseline pin covers all five and the archive.

## Packing

`pack` runs `/usr/bin/tar` over a sorted, explicit list of the files under `trials/` and `inputs/`. It uses `--format ustar`, `--no-mac-metadata`, `--no-xattrs`, owner and group 0 with empty names, and `--options gzip:!timestamp`. Each packed file's modification time is set to the epoch before packing. After packing, the archive is listed and compared with the list. Only then are the loose directories removed.

Determinism proof: a copy of the clean run was packed twice, two seconds apart. One copy had an extended attribute on `trial.json`, and both copies had new modification times from copying. Both archives have SHA-256 `e63a29be5224fb22bd220cd55416fbaae511a618d74f5ec25ff0f6b5950b809a`. The gzip MTIME field is zero, and the archive holds no `._` entries.

## Commands and exit statuses

| Step | Command | Exit | Result |
| --- | --- | --- | --- |
| Format | `cargo fmt -p orchestrator-evals -p orchestrator-fake-agent`, then `cargo fmt --check` on the same crates | 0, 0 | Clean |
| Build | `cargo build --locked -p orchestrator-evals` | 0 | `mcao-evals` built |
| Check, macOS | `cargo check --locked -p orchestrator-evals -p orchestrator-fake-agent --all-targets` | 0 | Clean |
| Check, Windows | The same command with `--target x86_64-pc-windows-msvc` | 0 | Clean |
| Clippy | The same crates with `--all-targets -- -D warnings` | 0 | Clean |
| No-console test | `node --test scripts/ci/windows-no-console.test.mjs` | 0 | 2 pass, 0 fail |
| Determinism | `mcao-evals pack` on two copies of the clean run | 0, 0 | Same SHA-256 |
| Convert | `mcao-evals pack <run>` on each of the four runs | 0, 0, 0, 0 | Archives written, loose directories removed, manifests verified |
| Pin | `workflow-clean` pinned to the clean run | not applicable | Hash below |
| Regrade clean | `mcao-evals regrade <clean run>` | 0 | 52 of 52 trials identical to the recorded results |
| Regrade repeat | `mcao-evals regrade <repeat run>` | 0 | 52 of 52 trials identical to the recorded results |
| Compare | `mcao-evals report <repeat run> --compare workflow-clean` | 0 | Verdicts and checks identical on 52 of 52 trials; decision `inconclusive` |
| Refusal | The same compare, with the pin set once to mutant A | 1 | Refused: baseline recorded from a dirty tree |

## Hashes

| Run | Role | content_sha256 |
| --- | --- | --- |
| `20261202T211757Z-workflow-654d4ac` | Clean, pinned as `workflow-clean` | `3f6f15009f5a0d400ed9e82b7c4e165b01a327a6b1a7c700dd5c62205704fa5f` |
| `20261202T213103Z-workflow-654d4ac` | Mutant A | `bc51b38e1fe0605edd63cbe70ab6c14e81a1fa827d70638f86c48b8bd6ec720c` |
| `20261202T215129Z-workflow-654d4ac` | Mutant B | `3da67ee8dfa06d60d53bca096a7059691474b6e6f0bb6b93019384c5a50f5847` |
| `20261202T220522Z-workflow-654d4ac` | Repeat, with its comparison block | `fa844119e5705030b5ce924df036192a646f88e3959eb6c1e3a454c32b8f3c0a` |

## Provenance in run.json

| Run | harness_sha | harness_dirty | daemon_sha | daemon_dirty |
| --- | --- | --- | --- | --- |
| Clean | 654d4ac9 | false | 654d4ac9 | false |
| Mutant A | 654d4ac9 | false | 654d4ac9 | true |
| Mutant B | 654d4ac9 | false | 654d4ac9 | true |
| Repeat | 654d4ac9 | false | 654d4ac9 | false |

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

- `evals/baselines.toml` pins `workflow-clean` to the clean run and its content hash. `report --compare` recomputes the hash over the six pinned files and refuses a mismatch.
- Regrade unpacks the archive to a temporary directory and grades with the checks that each trial recorded in its `grading/` files. Those files are inside the archive. No spec is read from `evals/`.
- `results.jsonl` holds every check outcome. For each run, the 293 outcomes equal the outcomes in the archive's `grading/` files.
- A baseline with a dirty harness or daemon tree is refused, as the refusal row above shows.

## Notes

- The repeat's `summary.json` and `report.md` carried a comparison block from an earlier compare. Packing re-rendered them without it, and the compare step restored them. Git reports no change to them.
- Records made at `654d4ac9` were repacked without rerunning. The evidence, verdicts and checks are the same as in the original runs.

## Unverified

- The live tier and billed cost. These belong to PR 2.
- `cargo test` and vitest. These run in CI only, under the org rule.
- Native Windows execution. Windows is covered by the cross-target check and the no-console test only.
- Platforms other than macOS.
- Validate was not rerun after the archive change. Its code path does not read the archive or the manifest.
- Final CI and the pull request.
