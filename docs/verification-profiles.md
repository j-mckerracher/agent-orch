# Verification profiles

A verification profile sets how many of a repository's checks a task's run must execute, and whether that run can count as delivery evidence. The four profiles, from fewest checks to most, are `docs-only`, `small`, `standard`, and `high-risk`.

A task stores its profile at admission. Verification can raise the profile when the change needs more, but it never lowers it. Path classification rules are in the [assignment profile policy](assignment-profile-policy-v1.md). The task form and review screen are described in [Tasks](tasks.md#verification-profile), per-repository check settings in [Repository defaults](project-defaults.md), and the command-line flag in the [command-line client](cli.md).

## The four profiles

| Profile | Checks a run executes | Typical use |
| --- | --- | --- |
| `docs-only` | None, while every changed path is ordinary prose | Documentation changes |
| `small` | The focused checks, or every check when none is focused | Narrow changes the focused checks cover |
| `standard` | Every configured check | Changes that alter behavior |
| `high-risk` | Every configured check | Workflow, dependency, policy, and authorization changes, and changes the classifier cannot resolve |

Focused checks are marked per repository with `focused_checks` in [Repository defaults](project-defaults.md). `standard` and `high-risk` run the same checks. The difference is the recorded profile: a change set the classifier cannot resolve raises a run to `high-risk`.

## How a task gets its profile

In the desktop app, the New task dialog has a Profile select that proposes Standard. On the command line, `agent-orch run --profile <profile>` sets it, and the default is `standard`. The daemon refuses a submission with no profile, with the message "The task needs a verification profile: docs-only, small, standard, or high-risk."

When the daemon admits a task, it resolves the repository's base commit and stores a provisional decision with the task. The decision records the profile, the policy version, the digests of the policy and the task contract, and the full base commit. The store validates the decision before it saves the task. A retry or relaunch reads the stored decision back and never recomputes it.

An in-place repository, which is the home directory, has no base commit to pin. The daemon refuses a verification gate for it, and it refuses any delivery other than report-only.

## What escalation does

At verification, the engine judges the candidate's full change set. That is the commits from the base to the candidate branch, plus the uncommitted and untracked files in its worktree. The change set determines the profile the change needs.

The effective profile is the higher of the stored profile and the profile the change needs. A `standard` task that changes an authorization file runs as `high-risk`. A `high-risk` task whose change is only prose still runs as `high-risk`.

An escalated run records why. The escalation record holds its status, `classified` or `unresolved`. It also holds the profile the run raised from and to, the reason codes such as `NONTRIVIAL_BEHAVIOR` or `AUTHORIZATION_CHANGE`, and the paths that raised it. A path no rule recognizes gives the reason `UNKNOWN_SURFACE`. An empty change set, or one that cannot be read, gives `INCOMPLETE_DIFF_EVIDENCE`. In both cases the run is `high-risk`, and every check runs. For an unreadable change set, the read error is recorded in `unreadable_change_set`.

An in-place repository has no candidate commit to judge. Its stored profile stands, and nothing escalates.

Escalation never lowers a profile. A run can execute more checks than its stored profile requires, never fewer.

## What a run records

Each verification attempt writes a run record. Its `details` hold these fields:

- `selection.approved_profile` is the stored profile. `selection.profile` is the effective profile after escalation.
- `selection.escalation` is the escalation record, or `null` when the stored profile stands.
- `selection.unreadable_change_set` holds the read error, or `null`.
- `selection.reason` says why this set of checks was chosen, for example `tests not required` or `full command set`.
- `selection.commands` lists the checks the profile selected.
- `selection.decision` cites the stored decision by its task ID, policy version, profile, and digest.
- `commands` lists the checks the run executed, each with its status. Command arguments are redacted.
- `candidate_commit` is the commit the run verified.

An operator sees this in two places. The task page and Review candidate show the stored decision under Assignment, Evidence required, Policy, and Digests. The review markdown has a `## Verification` section with one entry per run. Each entry gives the run, the checks it required, the checks that ran, the reason, the decision, and whether the run was admitted for delivery.

A run counts as delivery evidence only if it passed, belongs to the task, and verified the candidate commit being delivered. Beyond that:

- A run that executed at least one check counts on its own result.
- A run that executed no check counts only when the stored decision is `docs-only`, the engine judged the run `docs-only`, and the run cites that decision. A docs-only task whose change escalates still needs a check to count.

## CI classification

CI classifies a pull request's changed files with the same policy, in `scripts/ci/assignment-profile.mjs`, through `scripts/ci/windows-jobs.mjs`. The result decides which native gates run. CI never reads a task's stored profile.

- A pull request whose changed files are all docs-only skips the Windows and macOS native gates. The Windows harness still runs.
- Any other pull request runs every native gate, including one whose changed files the classifier cannot resolve.
- Every other event, such as a push, the nightly schedule, or a manual run, runs every native gate.

The regression matrix checks that the engine and CI agree. For each row, the effective profile equals the stored profile raised to CI's classification, or to `high-risk` when CI cannot resolve the change.

## Reading the regression matrix

The matrix is `MATRIX` in `crates/orchestrator-engine/tests/verify.rs`. The test that checks it is `profile_matrix_agrees_across_admission_selection_escalation_evidence_and_ci`. It has 11 rows, and each row is a stored profile with a change set:

- `docs-only`: prose stays `docs-only`. A source change escalates to `standard`.
- `small`: prose stays `small` and runs its focused check. A source change escalates to `standard`. A top-level `README.md` does not lower the profile.
- `standard`: a source change stays `standard`. An authorization change escalates to `high-risk`. Prose does not lower the profile.
- `high-risk`: an authorization change stays `high-risk`. A path no rule recognizes escalates as unresolved. Prose does not lower the profile.

Each row checks five things, in order:

1. Admission: the stored decision has the submitted profile, at the provisional stage.
2. CI: the classifier's status and profile for the change set, and the effective profile that follows from them.
3. Completion: verification passes and the task succeeds.
4. Evidence: one passed run for the candidate commit, with the approved and effective profiles, the cited decision, the number of checks run, and delivery admission.
5. Escalation: the escalation record with its `status`, `from`, `to`, `reason_codes`, `paths`, and `paths_total`, or no record when the stored profile stands.

The matrix configures two checks and marks the first as focused. A `small` row therefore runs one check, and the other rows run two. Rows admit through `TaskAssignment::provisional` and `store.create`, the same constructors the daemon and the command-line client use. They do not call the daemon's submit handler.

## Known limits

- The matrix starts at admission in the store. It does not exercise the daemon's submit handler, so the handler's profile-required and base-resolution errors are not covered by the matrix.
- `standard` and `high-risk` run the same checks, as described under [The four profiles](#the-four-profiles).
- Every decision is provisional. The `final` stage exists in the types and their validation, but no production path creates one.
- The command-line run has its own admission in `orchestrator-cli`. It builds the assignment and stores the task itself, and it resolves `--base-ref`, which defaults to `main`, separately from the daemon. Verification still runs through the same engine path as daemon tasks, so the profile applies at verification. CLI tasks always deliver to local review.
- The command-line run does not repeat three of the daemon's admission checks, and these are open gaps. It admits tasks for archived repositories. It admits tasks for in-place repositories with a non-report delivery or a verification gate. Such a repository's verification runs report-only, so that gate cannot block delivery. It also skips the scheduler snapshot check over existing tasks.
- An in-place repository runs report-only. Its run records `reason` `in_place` and no candidate commit, so it never counts as delivery evidence.
- A task admitted before decisions were recorded has none. Verification runs every check as a provisional `standard`, and its run counts as delivery evidence only if it executes at least one check.
- The Rust reassessment mirrors the JavaScript classifier. Both copies are tested against the same change corpus, `docs/fixtures/assignment-change-corpus-v1.json`, so a change that makes one copy disagree with the corpus fails its test. The matrix's CI column runs the JavaScript classifier, so it compares the engine and CI only for its own rows.

## Unattended readiness

Before an unattended run is admitted, the daemon checks that its selected verification commands can run. The check never runs the repository's checks. For each selected command it:

- resolves the program on the PATH the verifier launches with; a path such as `./tool` is resolved against the repository root and never run;
- checks that the repository root exists;
- for `cargo`, `rustc`, `npm`, `node` and `git` found by name on that PATH, runs `--version` under the verifier's environment, with 2 seconds per probe and 5 seconds for the whole admission.

A command that fails a check makes the run not ready, and an unattended run is refused. The error names each failing command and its fix. An attended run is still admitted, and the finding is logged as `verification_not_ready`. A ready result is reused for 30 seconds for the same repository and command set. A refusal is checked again on every submit, so a fixed tool passes at once.

Other tools are only resolved. A script whose interpreter is missing therefore passes this check and fails at launch.
