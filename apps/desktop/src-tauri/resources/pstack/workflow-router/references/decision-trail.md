# Decision trail

A reviewable log for long-running or unattended work. One TSV file, one row per decision. Cells stay single-line. Evidence is a pointer, not prose.

## Columns

- **ts.** ISO8601 timestamp.
- **phase.** The phase or workstream.
- **decision.** What was chosen or done, one line.
- **why.** The reason in plain words.
- **evidence.** A link or path that proves it: commit SHA, PR number, `file:line`, or an artifact, trace, or screenshot path. Never a paragraph.
- **result.** The outcome or predicate state: `tests green`, `reverted`, `pixel-diff 0`, `INCONCLUSIVE`, `open`.

Start a log with the header row, tab-separated:

```
ts	phase	decision	why	evidence	result
```

## Logging a row

Write each entry the way you would tell a teammate what you did. Plain words, concrete actions.

Log decision points and checkpoints, not every action: a fork chosen, a unit completed with its verification result, a pivot or revert with its trigger, a blocker surfaced, a gate fixed. For loop runs, write one row per iteration. Skip the trivial and self-evident.

Strip stray tabs and newlines from cells. Prefix any cell that starts with `=`, `+`, `-`, or `@` with a single quote, so a spreadsheet does not read it as a formula.

A run is one agent conversation. A pickup, a replacement agent, or a new chat starts a new run, and its first row has phase `start`.

## Where it lives

By default the log is a working artifact, not committed. Keep it at `decisions.tsv` in the work dir, or `.audit/<task-slug>.tsv` when several efforts run at once, and leave it out of git. Commit it only when a reviewer needs the trail to trust the result.

## Rules

- Append-only. A wrong call gets a new row that supersedes it. Earlier rows are never changed or removed.
- Prefer evidence produced by committed scripts over hand-made one-offs.

## Audit before handing back

Check the log told the truth. Read this run's own transcript only. Walk the rows against what happened:

- Every row maps to a real decision or action.
- Each row's evidence resolves and shows what the row claims.
- A fork, pivot, or abandoned approach that shaped the work but is not logged is a gap. Add a row.

Correct the log, not the story: add a superseding row, never edit one.

Then have a subagent on a different model family read the trail and the transcript and flag what the user should pay attention to: weak or missing evidence, verification claimed without proof, choices that look risky in hindsight. End the reply with an "Attention" section that names the reviewer's model and lists each flag with its rows. "No flags" is a valid result.

## Reviewing

Read top to bottom, follow the evidence pointers, spot-check. GitHub renders a committed TSV as a table. `column -s$'\t' -t decisions.tsv` renders it in a terminal.
