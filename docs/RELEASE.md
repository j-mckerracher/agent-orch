# Release process

How `motif-mcao` is versioned and released. Run release-please on `main` to prepare a release pull
request. Run it again after the merge to create the tag and start the macOS and Windows build and
publish jobs described in [release-ci.md](release-ci.md).

## How a release happens

1. Merge work to `main` as usual, then run `gh workflow run release-please.yml --ref main` to open or
   refresh the release pull request (see [Versioning](#versioning) and [Changelog](#changelog)).
2. The release pull request is titled `chore(release): DPES-1106 - Release X.Y.Z` and comes from the
   branch `release-please--branches--main`. It bumps every version file and writes the version's
   section of `docs/changelog.md`.
3. If GitHub shows **Approve workflows to run**, approve PR checks. Get an approving code owner
   review, then add the PR to the merge queue. The Windows and macOS gates run on the queued commit.
   Refresh the release pull request before
   approving it if more changes need to ship. Refreshing it can dismiss existing approvals.
4. If the merged version is wrong, follow [Rollback and mistakes](#rollback-and-mistakes) first.
   Otherwise, run `gh workflow run release-please.yml --ref main` again. That run creates a draft
   release, creates the annotated `vX.Y.Z` tag at the merge commit, and starts `release.yml` on the
   tag with `publish=true`.
5. `release.yml` builds both platforms and publishes the release. It does not re-run `ci.yml` or
   `audit.yml`: the PR checks and merge-queue native tests cover the release before it merges.
6. Check the release page. It lists the installers and `SHA256SUMS`, and it is a prerelease while any
   installer is unsigned.

`PR Validate` is skipped on the release pull request, because release-please generates its branch
name and body and they do not match the pull request template. release-please uses the built-in
GitHub Actions token so the pull request workflows wait for approval.

## Versioning

- Releases follow [Semantic Versioning](https://semver.org/): `vMAJOR.MINOR.PATCH`, for example
  `v0.1.1`. The tag is the version with a `v` prefix; the version files carry the bare version.
- While the major version is `0`, a breaking change bumps **MINOR** (`v0.1.1` to `v0.2.0`). A breaking
  change is a `!` after the type (`feat!:`) or a `BREAKING CHANGE:` footer. Every other conventional
  commit that reaches `main` bumps **PATCH**, including `feat`, `fix` and `update`.
- From `v1.0.0`, the standard rules apply: MAJOR for breaking changes, MINOR for `feat`, PATCH for the rest.
- To set the next version yourself, put a `Release-As: X.Y.Z` footer on a commit that reaches `main`
  before the release pull request merges. release-please uses that version.
- There are no pre-release suffixes (`-rc.1`, `+build`) in alpha.
- Tags are **annotated** and **immutable**: a published tag is never moved or re-created. A mistake
  is fixed by the next release.

## Changelog

release-please writes each version's section of `docs/changelog.md` from the conventional commit
subjects that reach `main`. Do not edit a generated section by hand. There is no `Unreleased` section.

The changelog's header sets three markdownlint rules for that file only, to match what release-please
writes: MD012 off (two blank lines before each type heading), MD004 off (`*` list items, while the 0.1.0
section uses `-`) and MD024 `siblings_only` (every release repeats headings such as `### Features`).
Every other rule still applies, and gitleaks still scans the file. Keep the comment in the header, above
the first release section, where release-please leaves it unchanged.

- The commit subject is the changelog line, and it appears with its scope and Jira key as written.
  Write it for a reader of the release notes: `fix(desktop): DPES-1234 - Keep the tray open after a
  restart`. Start the description with a capital letter, as the commit rules require.
- These types appear in the notes: `feat` (Features), `fix` (Bug Fixes), `update` (Updates), `upgrade`
  (Upgrades), `perf` (Performance), `refactor` (Refactoring), `docs` (Documentation), `test` (Tests),
  `build` (Build), `ci` (CI) and `revert` (Reverts). `style` and `chore` do not appear.
- A hidden type still counts toward the bump. A merge whose commits have no conventional subject
  opens no release pull request.
- Merge commits can list a change twice. A pull request merged with a merge commit is read as its
  inner commits plus the merge commit, whose title line is the pull request title. When both carry the
  same conventional subject, the notes show it twice. A squash merge gives one commit and one entry,
  so squash merges are preferred. The ruleset allows them.

## Prerequisites

- Approval rights for the release pull request. Its code owner is `@mc-innersource/mc-innersource-admin`
  (see `.github/CODEOWNERS`).
- The repository variable `ALLOW_UNSIGNED_RELEASE` set to `true`. Releases are unsigned today, and a
  `v*` tag build fails without this variable (see [Unsigned releases](release-ci.md#unsigned-releases)).
- Permission to dispatch workflows and a repository setting that allows GitHub Actions to create
  pull requests.
- Passing `ci.yml` and `audit.yml` runs on `main` before merging the release pull request. Dispatch
  those workflows on `main` if the latest runs do not cover the commit you plan to release.

## Version sources

release-please writes these files in the release pull request. They must all hold the same version,
and the publish job refuses a tag that is not `v` plus the version in each of the first four.

| File | Field |
| --- | --- |
| `Cargo.toml` | `[workspace.package] version` (every engine crate inherits it) |
| `apps/desktop/src-tauri/Cargo.toml` | `[package] version` |
| `apps/desktop/src-tauri/tauri.conf.json` | `version` (installer and app version) |
| `apps/desktop/package.json` | `version` |
| `Cargo.lock`, `apps/desktop/src-tauri/Cargo.lock` | the `version` of each local package (the workspace crates and the path dependencies) |
| `apps/desktop/package-lock.json` | the root `version` and the `packages[""]` version |

These are set by the `extra-files` in `release-please-config.json`. Do not edit them by hand on the
release branch: release-please rewrites the release branch on each run, which overwrites a hand edit.
Only a crate or package added later needs a new `extra-files` entry.

Check that they agree (run from the repository root):

```bash
grep -m1 '^version' Cargo.toml apps/desktop/src-tauri/Cargo.toml
node -p "['package.json','src-tauri/tauri.conf.json','package-lock.json'].map(f => f + ' ' + require('./apps/desktop/' + f).version).join('\n')"
```

## Release steps

1. **Merge work to `main` and dispatch release-please there.** The run uses conventional commits
   to open or update the release pull request.
2. **Review the release pull request.** Read the proposed version and the changelog section. The
   changelog is the commit subjects, so a wrong line is fixed by editing the commit subject on its
   pull request before the release merges.
3. **Merge the release pull request** after its approval. The merge is the release decision.
4. If the merged version is wrong, follow [Rollback and mistakes](#rollback-and-mistakes) first.
   Otherwise, **dispatch release-please on `main` again.** It creates the tag and starts the
   `release.yml` workflow on that tag. Watch both runs in the Actions tab.
5. **Check the release page** (see [Verify a release](#verify-a-release)).
6. **Notify consumers.** Tell the maintainers of anything that pins a release (for example the
   `ai-local-setup` install skill's `MOA_VERSION`) to move to the new tag.

## First release after v0.1.0

v0.1.0 was cut by hand. Its tag is the commit `d0a7f6659`, and the manifest holds `0.1.0`. The
`bootstrap-sha` in `release-please-config.json` is that commit, so the first release pull request
collects only the commits after it and proposes `0.1.1`. release-please ignores `bootstrap-sha` once a
release pull request has merged, and it can then be removed.

## Hotfixes and manual releases

- **Hotfix.** Merge a `fix` commit to `main` and follow the [release steps](#release-steps) for the next
  patch version. There are no release branches, so a fix for an older version ships from `main`.
  A `fix` commit to `main` does not start a release by itself.
- **Re-run a failed release.** Re-run the failed job from its run page. If the tag exists but the run
  did not start, run the release by hand with `gh workflow run release.yml --ref vX.Y.Z -f publish=true`.
- **Release without a release pull request.** Only when release-please cannot do it. Create the annotated
  tag at a `main` commit whose version files already hold `X.Y.Z`, push it, and dispatch the workflow:

  ```bash
  git checkout main && git pull --ff-only origin main
  git tag -a vX.Y.Z -m "Release vX.Y.Z"
  git push origin vX.Y.Z
  gh workflow run release.yml --ref vX.Y.Z -f publish=true
  ```

  Pushing the tag alone does not start a release. Do not also merge a release pull request for the same version.

## Verify a release

```bash
git fetch origin --tags
git cat-file -t vX.Y.Z                       # prints "tag" (annotated, not "commit")
git tag -l --sort=v:refname 'v*'             # releases in semver order
git tag -l --format='%(objecttype) %(refname:short) %(subject)' 'v*'
git describe --tags vX.Y.Z                   # prints "vX.Y.Z"
git show vX.Y.Z:apps/desktop/src-tauri/tauri.conf.json | grep '"version"'
gh release view vX.Y.Z --json tagName,isPrerelease,isDraft,assets \
  --jq '{tag: .tagName, prerelease: .isPrerelease, draft: .isDraft, assets: [.assets[].name]}'
```

The release lists the two installers and `SHA256SUMS`. It is a prerelease when the build was unsigned.
A `draft: true` release has not been published yet, and the release run is still working on it.

A consumer pins a release by checking out its tag:

```bash
git fetch origin tag vX.Y.Z --no-tags
git checkout vX.Y.Z
```

## Rollback and mistakes

- **Release run failed before publishing.** The release is a draft, so nobody can see it. Fix the cause,
  then re-run the failed job. The draft and the tag are reused, so nothing needs to be deleted.
- **Tag pushed by mistake, and no build was approved and no consumer pinned it.** Cancel the `release`
  run if it was dispatched, delete the draft release if it exists (`gh release delete vX.Y.Z --yes`),
  then delete the tag in both places:

  ```bash
  git tag -d vX.Y.Z
  git push origin :refs/tags/vX.Y.Z
  ```

- **Release already built or pinned.** Do not delete or move the tag. Fix forward with the next release
  (`vX.Y.(Z+1)`) and tell consumers to skip the bad version.
- **Release published by mistake, and nobody has downloaded it.** Delete the release and keep the tag:
  `gh release delete vX.Y.Z --yes`. A release that someone has downloaded or pinned is fixed forward, as above.
- **Release pull request merged with a wrong version.** Waiting leaves the merged pull request marked
  `autorelease: pending`. The next `release-please.yml` dispatch can still tag that merge and start
  its publish run, even if you meant to prepare another release.
  - Only if the merged commit and its version are safe to ship, dispatch `release-please.yml` on
    `main` to publish the pending release. Verify publication, then fix forward with a new release.
    If needed, use a `Release-As` footer on a commit to `main` to choose the next version.
  - If the pending release is unsafe to publish, stop and contact the release code owner. Do not
    dispatch `release-please.yml` on `main` or run `release.yml` with `publish=true` for the wrong tag.
    Do not use the manual release steps to bypass the pending release.
- **Wrong commit tagged.** If the tag is still unused, delete it as above and tag the right commit.
  Otherwise fix forward.

Optional: tag signing (`git tag -s`) is allowed but not required in alpha. release-please's tags are
annotated by the release workflow, and they are not signed.
