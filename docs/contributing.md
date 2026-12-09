# Contributing

Read this before you open a pull request. Build steps are in [Build from source](build-from-source.md).

## File an issue

Search the [open and closed issues](https://github.com/mc-innersource/motif-mcao/issues?q=is%3Aissue) first. If one already covers your report, add to it instead of opening a new one.

[Open a new issue](https://github.com/mc-innersource/motif-mcao/issues/new/choose) with the organization's Generic Issue template. Set its type and label:

| Type | Use it for | Label |
| ---- | ---------- | ----- |
| Bug | Something that worked, or should work, and does not | `bug` |
| Feature | New behavior, or a change to existing behavior | `enhancement` |
| Task | Docs, refactors, CI, dependency and other maintenance work | `documentation`, `ci` or `performance`, when one fits |

Fill in what the type needs:

- **Bug.** Expected and actual behavior, numbered steps to reproduce, the MCAO version or commit, the operating system, and logs or screenshots with secrets removed. Say who it affects and whether there is a workaround.
- **Feature.** Start with the problem or use case. Then give the outcome you want, the alternatives you considered, and which "A change aligns when" test in [STRATEGY.md](../STRATEGY.md) it meets.
- **Task.** What changes, why now, and how you will know it is done.

Jira project DPES is the work item of record, and pull requests need a DPES key (see [Name branches and commits](#name-branches-and-commits)). When work on an issue starts, add its Jira key to the issue and the issue link to the Jira item. Put `Closes #N` in the footer of the commit or pull request that finishes it.

Never report a security vulnerability in an issue. Follow the [security policy](https://github.com/mc-innersource/.github/blob/main/SECURITY.md).

Bot workflows file issues labeled `agentic-workflows`. Close one when its failing run is fixed or a newer run supersedes it.

## Run the tests

From the repository root:

```sh
cargo test --locked --workspace
cargo test --locked --manifest-path apps/desktop/src-tauri/Cargo.toml
npm --prefix apps/desktop test
npm --prefix apps/desktop run test:e2e
npm --prefix apps/desktop run test:browser
node --test "scripts/**/*.test.mjs"
```

`test:e2e` runs against a real daemon over a Unix socket, so CI runs it on macOS only. `test:browser` runs Playwright layout checks.

## Run the CI gates locally

```sh
node scripts/ci/run-gates.mjs --list
```

This prints the gates for your platform. A gate passes only when its command exits 0, at least one test passed, none failed, and every test named in `scripts/ci/windows-test-names.json` / `macos-test-names.json` reported ok. No test count is pinned, so adding a test needs no edit there; removing or renaming a listed test does. Details are in [Release CI](release-ci.md).

## Run the security scan

Run Trivy from the repository root before you open or update a pull request. It must exit 0.

```sh
trivy fs --scanners vuln,secret,misconfig --severity HIGH,CRITICAL --exit-code 1 .
```

### If the scan fails

Fix the root cause of a finding. Do not suppress findings or lower the severity without agreement from the maintainers. Treat any secret the scan finds as compromised and rotate it.

## Give every button feedback

Every button that does something shows what happened (Nielsen heuristics 1, 4 and 9): a pending state while it runs, a specific success, and a specific failure with a way to recover. Use the one shared piece in `apps/desktop/src/ui/action.tsx`:

- `useAction()` runs the action. Pass it a function that resolves with an `Outcome` and may throw. A thrown error is shown as the failure.
- `<ActionStatus action={action} />` goes beside the control, outside any condition that a live update could unmount. It announces the result, clears a success after a few seconds, and keeps a failure with a Retry button.
- `<Button pending={action.pending}>` shows a spinner at the same width and ignores clicks, without disabling the button. Disable the other controls while one runs.

Size the feedback to the action: a short, self-clearing confirmation for a minor one, and a result that stays until replaced, plus an alert on failure, for a destructive or irreversible one. A control that only navigates or toggles something that visibly changes at once needs none of this. `SettingsPages.feedback.test.tsx` fails when a Settings button has no feedback, so add a new button to its table.

## Name branches and commits

- Branch: `type/DPES-NNNN_slug`, for example `feat/DPES-NNNN_short-slug`.
- Commit and PR title: `type(scope): DPES-NNNN - Description`, with a capital letter after the dash.
- User-visible changes use `feat`, `fix`, or `update`. Release-please turns the subject into the changelog entry.

## Open the pull request

Use the [organization PR template](https://github.com/mc-innersource/.github). Fill in the Jira work-item block and list every CI run under Workflow Runs. Open the pull request as ready for review, not as a draft, and do not merge while a check is red.

## Cut a release

Merging the release pull request that release-please opens cuts a release. See [Release process](RELEASE.md).
