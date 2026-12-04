# Command-line client

The CLI runs one Codex task in an isolated Git worktree and inspects stored tasks. It is not in the installers, so build it from source ([requirements](build-from-source.md#requirements)).

## Build it

```sh
cargo build --release -p orchestrator-cli
./target/release/orchestrator-cli --help
```

The binary is named `orchestrator-cli`, and its help text calls the command `agent-orch`. The examples below use `agent-orch` for short.

## Run a task

```sh
agent-orch run --repo /path/to/repo --objective "Add a --version flag"
```

The task runs in a new worktree under the data directory, never in your checkout. It needs `codex` on `PATH` and a signed-in Codex CLI.

Run from a linked worktree, such as a Treehouse slot, `run` registers the primary checkout that worktree was made from, or reuses it if it is already registered. The slot itself never becomes a repository, and the new task branches from the slot's `HEAD`.

### Options

| Option | Default | Meaning |
| --- | --- | --- |
| `--repo` | required | Git repository to work in |
| `--objective` | required | The work request passed to Codex |
| `--task-id` | generated | Stable task ID |
| `--base-ref` | `main` | Commit or branch to start the worktree from |
| `--agent-program` | `codex` | Codex executable path or name |
| `--profile` | `standard` | Verification profile: `docs-only`, `small`, `standard`, or `high-risk` |

Repository checks apply. A repository's `direct-pr` or `no-mistakes` defaults run their checks as the task's verification, narrowed by the profile as for daemon tasks. The profile is a floor: a candidate whose changes need more than the profile raises it, and a change set that cannot be classified runs every check. So `docs-only` runs none only while every changed path is ordinary prose. `small` runs the focused checks (or all of them when none is focused), and `standard` and `high-risk` run all of them. CLI tasks always deliver to local review, whatever the repository's `direct-pr` or `no-mistakes` default.

### Result

When Codex finishes, the CLI records the candidate commit and prints `candidate: <commit>`. It exits 0 on success, 130 after a confirmed cancellation, and nonzero on failure. A verification failure prints `status: VerificationFailed (<reason>)`, exits nonzero, and keeps the worktree.

## Inspect and review

```sh
agent-orch tasks                 # list task IDs and states
agent-orch inspect <task-id>     # attempts, sessions, worktree, result
agent-orch timeline <task-id>    # metadata-only event timeline; --json for JSON
agent-orch diff <task-id>        # changes since the base commit
```

`timeline <task-id>` lists one row per journal event, in sequence order. Each row carries only metadata: the sequence number, the write time, the event kind, and allowlisted fields such as `state` or `tool_name`. Prompts, command text, and tool output never appear. `--json` prints the same entries as a JSON array. An unknown task ID exits nonzero.

## Count pull request outcomes

```sh
agent-orch pr-outcomes                       # Markdown table, every repository
agent-orch pr-outcomes --project <id> --json # one repository, as JSON
```

The command reads the stored pull requests and writes nothing. It counts `merged`, `closed_unmerged` and `reverted` pull requests per UTC day and per UTC week. A week is Monday to Sunday and is named by its Monday. Open pull requests are not counted, and no rate is computed.

These are the first-release definitions for DPES-748. A metrics owner may revise them.

- **Cohort.** Every pull request MCAO stores for a recorded task: one MCAO opened, or one it adopted from a worker. Human-authored pull requests have no task and are not counted.
- **Merged.** A pull request GitHub reports as merged into its base branch, including one that a later change reverted.
- **Closed unmerged.** A pull request closed without a merge.
- **Reverted.** A merged pull request that a later change on its base branch reverted. A change names the pull request when its title, or the first line of its body, begins with a revert word and carries the number, as in `Revert "... (#N)"` or `Reverts owner/repo#N`. A change names the merge commit when a commit message says `This reverts commit <sha>` with that commit's full id. The daemon reads the reverts of each base branch over the last 14 days, every six hours, so a revert is found soon after it lands. A revert of a revert is not followed, so the pull request it reverted stays counted as reverted.
- **Period.** The UTC day of `merged_at` for a merged pull request and of `closed_at` for a closed one. A reverted pull request is counted in the period of its merge, not of its revert, so `reverted` never exceeds `merged` in a period.
- **Unknown time.** A merged or closed pull request with no usable time shows on the `unknown_time` row and in no period. Pull requests that settled before the times were stored (migration 0101) are in this row.
- **Merge commit.** The merge commit is stored from the first poll that sees the merge (migration 0133). A pull request whose merge was read before that has no stored merge commit, so only a revert that names its number counts it.
- **Late data.** Counts are computed on each read, with no snapshot. A late state change lands in the period of its own event time, and a revert found later raises `reverted` for an earlier period.

## Cancel a task

```sh
agent-orch cancel <task-id>
```

## Clean up

```sh
agent-orch cleanup <task-id>
```

Cleanup removes a worktree only when it is clean and its commit is reachable from the base. Otherwise it exits nonzero and keeps the worktree.

## Disarm SIEM export

```sh
agent-orch siem-disarm
```

Clears the SIEM spool's armed flag so audit rotation may drop journal rows again. It refuses while journal rows are not yet projected, with no override, and is a no-op if the spool is already disarmed. See [SIEM export](siem-export.md#disarm-export) for details.

## Recover a stuck owner

If a run died and `inspect` still shows an unresolved owner, release it by hand once you have confirmed its processes exited. Copy the attempt ID, session ID, and generation from `inspect`.

```sh
agent-orch recover-owner <task-id> --attempt-id <id> --session-id <id> \
  --generation <hex> --confirm-processes-exited --reason "checked: no agent processes remain"
```

## Choose the data directory

Every command accepts `--data-dir <path>`. The default is the [data directory](configuration.md#data-directory). The data directory must be outside the repository you run against.
