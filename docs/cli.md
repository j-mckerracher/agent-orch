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
agent-orch lookup <value>        # the task a Task or Correlation-Id trailer names
agent-orch timeline <task-id>    # metadata-only event timeline; --json for JSON
agent-orch diff <task-id>        # changes since the base commit
```

`timeline <task-id>` lists one row per journal event, in sequence order. Each row carries the sequence number, the write time, the event kind, the session id, and the allowlisted detail fields such as `state` or `tool_name`. Kinds and session ids appear as the journal holds them. A string detail value appears only when it is an ASCII identifier of letters, digits, `.`, `_`, `:` or `-`: a tool name of up to 64 characters, and any other id of up to 256, so a value that reads like prose is dropped. Numbers and booleans, such as `duration_ms` and `success`, appear as they are. Prompts, command text, and tool output are not exported. `--json` prints the same entries as a JSON array. An unknown task ID exits nonzero.

A candidate the daemon makes gets three trailers on each commit it adds, written when the candidate is created: `Task` (the task ID), `Requester` (the account the work is for) and `Correlation-Id` (the attempt's audit ID). MCAO records each commit it writes with its requester and audit ID, and publication accepts only recorded commits, so trailers a worker writes itself never name a requester. MCAO never rewrites a commit that a local ref holds (a branch, a tag or a remote-tracking ref) or that the base holds. A candidate is refused when a commit carries one of these trailer keys without MCAO's record, when its worktree has another branch checked out, when the repository is shallow or grafted, or when a merge embeds a signed tag over a commit MCAO would rewrite. Publication detects what is published only from the local repository's refs, so a commit a push made under a URL with no local remote-tracking ref is not seen. A candidate made by `agent-orch run` is not stamped, and publication refuses it as unstamped; so is a candidate made before this change, which has no trailers. `lookup <value>` takes a task ID, or a `Correlation-Id` copied from a commit, and prints the task it belongs to. A value that names no task, or names two different tasks, exits nonzero.

## Count pull request outcomes

```sh
agent-orch pr-outcomes                       # Markdown table, every repository
agent-orch pr-outcomes --project <id> --json # one repository, as JSON
```

The command reads the stored pull requests and writes nothing. It counts `merged` and `closed_unmerged` pull requests per UTC day and per UTC week. A week is Monday to Sunday and is named by its Monday. Open pull requests are not counted, and no rate is computed.

These definitions are provisional defaults for DPES-748. A metrics owner may revise them.

- **Cohort.** Every pull request MCAO stores for a recorded task: one MCAO opened, or one it adopted from a worker. Human-authored pull requests have no task and are not counted.
- **Period.** The UTC day of `merged_at` for a merged pull request and of `closed_at` for a closed one.
- **Unknown time.** A merged or closed pull request with no usable time shows on the `unknown_time` row and in no period. Pull requests that settled before the times were stored (migration 0101) are in this row.
- **Late data.** Counts are computed on each read, with no snapshot. A late state change lands in the period of its own event time, so earlier periods can change between reads.

## Daily activity rollups

```sh
agent-orch daily-rollups         # Markdown table, one row per UTC day with activity
agent-orch daily-rollups --json  # the same rows as a JSON array
```

The command reads this home's journal and writes nothing to it. Each row covers one UTC day that has journal events: `event_count`, `task_count`, the count of each event kind in `kinds`, and `pr_event_count` for pull request events. A day with activity but no pull request still has a row. A day with no events has none.

Each row names its home (`home_id`, one per data directory) and its human (`human`, the GitHub login that `gh` is signed in to, lowercased). The pair of `human` and `day` (UTC `YYYY-MM-DD`) is the key for joining gh-aw activity. This command does not read gh-aw data. It needs `gh` signed in and fails rather than write a row without a login. Rollups hold counts and event kind names only: no prompts, command text, or payloads.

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
