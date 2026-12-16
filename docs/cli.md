# Command-line client

The CLI runs Codex tasks in isolated Git worktrees, inspects stored tasks, and submits repo-less cloud work through an owner-authenticated daemon. It is not in the installers, so build it from source ([requirements](build-from-source.md#requirements)).

## Build it

```sh
cargo build --release -p orchestrator-cli
./target/release/orchestrator-cli --help
```

The binary is named `orchestrator-cli`, and its help text calls the command `agent-orch`. The examples below type `orchestrator-cli`, the name the built binary has.

Commands that use the data directory refuse while a factory reset is in progress or waiting for recovery. Open MCAO to finish recovery before retrying.

## Run a task

```sh
orchestrator-cli run --repo /path/to/repo --objective "Add a --version flag"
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

## Run cloud work without a repository

Use **Cloud Agents → Run without a repository** in Desktop, or use `cloud-work` on the CLI with an owner-managed daemon started with `--approver-stdin`. Keep the owner secret in memory. Do not export it, save it to a file, pass it on the command line, or run these commands with shell tracing enabled. The ordinary daemon token is not enough; the Desktop-generated owner secret is not exported to the CLI. The daemon needs its configured cloud origin, bucket and target. The service must allow repo-less work for that owner.

Create a private `draft.json`, for example:

```json
{
  "kind": "files",
  "input_policy": "synthetic",
  "task": "Summarize this sample and produce a findings table.",
  "inputs": ["/absolute/path/to/sample.txt"],
  "outputs": ["findings.csv"]
}
```

Use `"kind": "report"` with `"outputs": []` for a report alone. Inputs are explicit absolute paths; no directories are uploaded. Use portable filenames ending in `.md`, `.markdown`, `.txt`, `.csv`, or `.json`. Only send synthetic material or material approved for this cloud service. Do not include PHI or regulated data in inputs or task text. Choosing `"approved"` is your attestation, not a data classification check.

```sh
set +x
umask 077
OWNER_SECRET="$(openssl rand -hex 32)"
printf '%s\n' "$OWNER_SECRET" | orchestrator-daemon --data-dir "$DATA_DIR" --approver-stdin &
cloud_work() {
  printf '%s\n' "$OWNER_SECRET" | orchestrator-cli --data-dir "$DATA_DIR" cloud-work "$@"
}
cloud_work preview --draft draft.json > preview.json
# Review the paths and SHA-256 digests in preview.json before attesting.
cloud_work submit --draft draft.json --preview preview.json --attest > receipt.json
cloud_work status --receipt receipt.json
cloud_work result --receipt receipt.json
cloud_work save --receipt receipt.json --package-sha256 "$PACKAGE_SHA256" \
  --name findings.csv --directory /absolute/path/to/results
unset OWNER_SECRET
unset -f cloud_work
```

Run these with the same `--data-dir` as your daemon. The `result` command prints the report as JSON text and the package digest used by `save`. The save directory must already exist; the command never replaces or opens a file. Package checks establish integrity and report structure, not that the report's claims are true.

On Windows, saving holds the directory and its parents open to prevent replacement until the complete private file is published. The final rename stays in that directory and refuses to overwrite an existing file.

Keep the receipt to check status or inspect the result later. In Desktop, copy the run reference to reopen that run after starting another. If submission is unconfirmed, keep the same draft and preview for a retry; don't preview again just to retry. A CLI submit that knows the run ID but cannot confirm its start prints a receipt and exits with code 2. No part of this flow creates a Git checkout or pushes to a forge.

## Inspect and review

```sh
orchestrator-cli tasks                 # list task IDs and states
orchestrator-cli inspect <task-id>     # attempts, sessions, worktree, result
orchestrator-cli lookup <value>        # the task a Task or Correlation-Id trailer names
orchestrator-cli timeline <task-id>    # metadata-only event timeline; --json for JSON
orchestrator-cli diff <task-id>        # changes since the base commit
```

`timeline <task-id>` lists one row per journal event, in sequence order. Each row carries the sequence number, the write time, the event kind, the session id, and the allowlisted detail fields such as `state` or `tool_name`. Kinds and session ids appear as the journal holds them. A string detail value appears only when it is an ASCII identifier of letters, digits, `.`, `_`, `:` or `-`: a tool name of up to 64 characters, and any other id of up to 256, so a value that reads like prose is dropped. Numbers and booleans, such as `duration_ms` and `success`, appear as they are. Prompts, command text, and tool output are not exported. `--json` prints the same entries as a JSON array. An unknown task ID exits nonzero.

A candidate MCAO makes gets three trailers on each commit it adds, written when the candidate is created: `Task` (the task ID), `Requester` (the account the work is for) and `Correlation-Id` (the attempt's audit ID). The daemon and `orchestrator-cli run` stamp the same way. A cloud candidate is stamped when it is imported, before its approval is requested, so the approved commit is the stamped one. A cloud result built on another base than the task's pinned base is refused before anything is written. A commit the cloud returns with no trailers of its own is stamped like any other. With `AGENT_ORCH_CLOUD_ATTRIBUTION` on (see [configuration](configuration.md)), the cloud worker writes this candidate's exact `Task`, `Requester` and `Correlation-Id` trailers on the commit it returns, and that commit is kept as written, with its id unchanged, rather than rewritten; a commit naming any other task, requester or audit id, or only some of the three, is refused. MCAO records each commit it writes or keeps with its requester and audit ID, and publication accepts only recorded commits, so trailers an agent writes on its own never name a requester. MCAO never rewrites a commit that a local ref holds (a branch, a tag or a remote-tracking ref) or that the base holds. A candidate is refused when a commit carries one of these trailer keys without MCAO's record and was not written by the cloud worker for this candidate, when its worktree has another branch checked out, when the repository is shallow or grafted, when a merge embeds a signed tag over a commit MCAO would rewrite, when another ref already holds the commits of a cloud candidate, or when a stamp would write more than 10,000 commits at once. Publication detects what is published only from the local repository's refs, so a commit a push made under a URL with no local remote-tracking ref is not seen. A candidate made before this change has no trailers and no record, so publication refuses it as unstamped: run its task again. `lookup <value>` takes a task ID, or a `Correlation-Id` copied from a commit, and prints the task it belongs to. A value that names no task, or names two different tasks, exits nonzero.

## Cloud overflow

```sh
orchestrator-cli settings get                                   # overflow settings, and the agent that runs moved tasks
orchestrator-cli settings set cloud_overflow.enabled false      # true or false
orchestrator-cli settings set cloud_overflow.after_seconds 120  # whole seconds, 30 or more
orchestrator-cli tasks --placement cloud                        # list the tasks that run in the cloud
orchestrator-cli inspect <task-id>                              # placement line, then the reason line when placed
```

`settings get` prints `cloud_overflow.enabled`, `cloud_overflow.after_seconds`, `cloud_overflow.agent`, `cloud_overflow.model` and `cloud_overflow.thinking`. The agent, model and thinking level are read-only.

`settings set` writes the settings row directly, and the daemon reads that row on each scheduling pass. `enabled` takes `true` or `false`. `after_seconds` takes whole seconds, 30 or more. Any other value is refused.

`tasks --placement cloud` lists the tasks that overflow placed on the cloud, and the tasks you submit to the cloud directly. `tasks --placement local` lists the rest. Each row prints the task ID, the state and the placement, separated by tabs.

`inspect` prints `placement: cloud` for either kind of cloud task. For a task that overflow placed, the next line is its reason, for example `Running in the cloud because CPU 97% is over the 90% limit. Held 2m 10s.`

See [Cloud overflow](cloud-overflow.md) for the rules.

## Count pull request outcomes

```sh
orchestrator-cli pr-outcomes                       # Markdown table, every repository
orchestrator-cli pr-outcomes --project <id> --json # one repository, as JSON
```

The command reads the stored pull requests and writes nothing. It counts `merged`, `closed_unmerged` and `reverted` pull requests per UTC day and per UTC week. A week is Monday to Sunday and is named by its Monday. Open pull requests are not counted, and no rate is computed. The JSON adds `revert_coverage`, one entry for each project and base branch, so that a zero `reverted` count is not read as a complete result.

These are the first-release definitions for DPES-748. A metrics owner may revise them.

- **Cohort.** Every pull request MCAO stores for a recorded task: one MCAO opened, or one it adopted from a worker. Human-authored pull requests have no task and are not counted.
- **Merged.** A pull request GitHub reports as merged into its base branch, including one that a later change reverted.
- **Closed unmerged.** A pull request closed without a merge.
- **Reverted.** A merged pull request that a later change on the same base branch reverted. A change names the pull request by its number in this repository, when its title or first body line begins with a revert word and carries the number, as in `Revert "... (#N)"` or `Reverts owner/repo#N`. A reference qualified with another repository names nothing here. A change also names the pull request when a commit message says `This reverts commit <sha>` with the pull request's merge commit id. The daemon reads each base branch every six hours, over the last 14 days or since its last finished read when that is earlier, so a revert is found soon after it lands, even one that landed while the daemon was off. A revert of a revert is not followed, so the pull request it reverted keeps its mark.
- **Coverage.** `revert_coverage` gives the state of the last finished revert scan of each project and base branch: `complete` when the scan read every list to its end, `incomplete` when a bound stopped it so a revert may be missing, and `not_scanned` when no scan has finished, so that base's `reverted` count is unknown rather than zero. `scanned_at` is when that scan ran. The table shows the same states under the counts. A local-only project, or one whose stored pull requests belong to another repository than its origin, is not scanned. An archived project is not scanned either, but its last finished scan stays here, so the age of its counts shows.
- **Period.** The UTC day of `merged_at` for a merged pull request and of `closed_at` for a closed one. A reverted pull request is counted in the period of its merge, not of its revert, so `reverted` never exceeds `merged` in a period.
- **Unknown time.** A merged or closed pull request with no usable time shows on the `unknown_time` row and in no period. Pull requests that settled before the times were stored (migration 0101) are in this row.
- **Known limits.** A pull request whose merge was read before this release has no stored merge commit, so only a revert that names its number counts it. A revert that landed before the first finished scan, less the lookback, is not found. A task follows one open pull request at a time, so a replacement is refused while the stored one is open. An open pull request is read while its task is Succeeded, Waiting, or Running, as long as its project is not archived and the task is not archived or discarded, so a merge or close after its task has ended another way is not counted. A closed pull request is final once stored, so a reopen is not read: one that is reopened and merged later stays `closed_unmerged`. A read whose pull request search returns its limit of 100, or whose commit listing needs more than 10 pages of 100, reads as `incomplete`.
- **Late data.** Counts are computed on each read, with no snapshot. A late state change lands in the period of its own event time, and a revert found later raises `reverted` for an earlier period.
- **Export.** The JSON holds counts, period names, project ids, base branch names (in `revert_coverage` only, since a revert is scanned per base branch), scan times and coverage states. It holds no pull request title, body, head branch name or code.

### Acceptance verdicts (DPES-748)

Checked against `origin/main` at `aa7874df`, plus the commits on this branch. Tests named here run in CI and were not run on the machine that wrote this table. No row has deployed or live evidence: no real GitHub read or deployed daemon was involved. Verdicts first answer the board acceptance, then the Jira criteria.

| Criterion | Verdict | Local coverage | Deployed or live |
| --- | --- | --- | --- |
| Board: merged, closed and reverted counts per period | Met | `pr_outcomes_count_settled_rows_by_utc_day_and_week_and_leave_out_open_ones`; CLI `the_table_counts_every_project_by_day_and_week` | None |
| Board: definitions documented | Met; approval open | This section and the `pr_outcomes` module docs | None |
| Retried task adopts a replacement; closed outcome kept | Met | `a_closed_outcome_survives_the_adoption_of_its_replacement`; `a_closed_pull_request_is_replaced_by_an_adopted_one_and_a_merged_one_blocks_adoption` | None |
| Retried task adopts a replacement while the old pull request is open | Met: refused, never overwritten | `a_refused_replacement_leaves_the_open_pull_request_counted_once_when_it_merges`; `a_refused_replacement_leaves_the_open_pull_request_counted_once_when_it_closes`; the `Retargeted` refusal in `pr_observation_refuses_bad_input_and_foreign_targets` | None |
| Live pull request over its stale history row | Fixed | `pr_outcomes_count_a_live_pull_request_over_a_stale_history_row_for_its_number` | None |
| Revert that is itself reverted | Met | `pr_outcomes_keep_the_mark_of_a_pull_request_whose_revert_was_itself_reverted` | None |
| Revert landed while the daemon was off | Fixed | `a_scan_after_an_outage_reads_back_to_the_last_finished_scan` | None |
| Archived project keeps its coverage | Fixed | `pr_outcomes_keep_an_archived_projects_last_scan_in_the_coverage` | None |
| Period boundaries in UTC | Met | `pr_outcomes_count_settled_rows_by_utc_day_and_week_and_leave_out_open_ones`; `pr_outcomes_put_a_timestamp_with_an_offset_on_its_utc_day_and_week` | None |
| Large histories paged | Partly met: bounded and flagged | `commit_pages_stop_at_the_first_short_page_and_report_the_read_complete`; `commit_pages_that_are_all_full_stop_at_the_page_bound_and_report_the_read_incomplete`; `a_pull_list_at_its_limit_or_an_unfinished_commit_read_is_incomplete`. The store read is one query, not paged | None |
| Migration numbers have no collision on main | Met (static) | 122 migration files, 0001 to 0144; no version appears twice in `crates/orchestrator-store/migrations` | None |
| Export holds no PR titles, branch names or code beyond the definitions | Met | CLI `the_project_flag_limits_the_json_counts_to_that_project` (exact JSON) | None |
| Repeated evidence leaves the counts unchanged (Jira AC3) | Met | `pr_outcomes_do_not_change_when_the_same_revert_is_observed_again`; no integration replay | None |
| Unknown and open states shown, never a false zero (Jira AC2) | Partly met | `pr_outcomes_keep_a_settled_row_with_no_time_as_unknown`; `not_scanned` coverage; open rows excluded. The 30-day maturity state is not built | None |
| Review, CI and source-PR links (Jira AC1, T1) | Partly met | Merge and revert counts only | None |
| Reverts within 30 days; day 29, 30 and 31 windows; provenance (Jira T2, T3) | Not met | None; reverts count with no 30-day bound | None |
| Acceptance rate, first-push CI pass rate, review rounds, time to merge (Jira scope) | Not met | None | None |
| Pi extension loading criteria | N/A | No Pi extension files changed | N/A |

Open items, for a person to decide:

1. Definitions approval. DPES-744 lists the metric definitions as a blocking open question. A metrics owner must approve these definitions, including the 14-day scan window and reverts with no 30-day bound.
2. Scope. Jira lists acceptance rate, first-push CI pass rate, review rounds, time to merge and reverts within 30 days. The board acceptance is narrower, and this branch delivers only that.
3. Several open pull requests for one task. The store refuses a second one while the first is open, so no replaced pull request is lost. Allowing it would need a watch set for the superseded pull request and a rule for which one ends the wait. That is a product decision, not made here.

## Daily activity rollups

```sh
orchestrator-cli daily-rollups         # Markdown table, one row per UTC day with activity
orchestrator-cli daily-rollups --json  # the same rows as a JSON array
```

The command reads this home's journal and writes nothing to it. Each row covers one UTC day that has journal events: `event_count`, `task_count`, the count of each event kind in `kinds`, and `pr_event_count` for pull request events. A day with activity but no pull request still has a row. A day with no events has none.

Each row names its home (`home_id`, one per data directory) and its human (`human`, the GitHub login that `gh` is signed in to, lowercased). The pair of `human` and `day` (UTC `YYYY-MM-DD`) is the key for joining gh-aw activity. This command does not read gh-aw data. It needs `gh` signed in and fails rather than write a row without a login. Rollups hold counts and event kind names only: no prompts, command text, or payloads.

## Cancel a task

```sh
orchestrator-cli cancel <task-id>
```

## Clean up

```sh
orchestrator-cli cleanup <task-id>
```

Cleanup removes a worktree only when it is clean and its commit is reachable from the base. Otherwise it exits nonzero and keeps the worktree.

## Disarm SIEM export

```sh
orchestrator-cli siem-disarm
```

Clears the SIEM spool's armed flag so audit rotation may drop journal rows again. It refuses while journal rows are not yet projected, with no override, and is a no-op if the spool is already disarmed. See [SIEM export](siem-export.md#disarm-export) for details.

## Recover a stuck owner

If a run died and `inspect` still shows an unresolved owner, release it by hand once you have confirmed its processes exited. Copy the attempt ID, session ID, and generation from `inspect`.

```sh
orchestrator-cli recover-owner <task-id> --attempt-id <id> --session-id <id> \
  --generation <hex> --confirm-processes-exited --reason "checked: no agent processes remain"
```

## Choose the data directory

Every command accepts `--data-dir <path>`. The default is the [data directory](configuration.md#data-directory). The data directory must be outside the repository you run against.
