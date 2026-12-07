//! Creating the remote branch that a pull request opens from (DPES-880 S3), and publishing a
//! babysit's commits to its pull request branch (DPES-1295).
//!
//! The create-only push carries `--force-with-lease` with an empty expectation, which git accepts
//! only while the remote branch does not exist, so a branch that appears before the push is refused
//! too. The publish is a fast-forward push to the one branch its worktree has checked out, and it
//! never forces. Hooks are off for both pushes, and follow-tags and submodule recursion are too, so
//! each write stays on the approved ref. Every remote call has a deadline, and the remote head is
//! read back after each push.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::git::{slot_git, slot_git_command};
use crate::process::{run_bounded, RunError};
use crate::{Error, Repository};

const READ_TIMEOUT: Duration = Duration::from_secs(60);
const PUSH_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_OUTPUT: usize = 64 * 1024;

/// Why a branch was not created on the remote. Fixed text only; git's own output stays out of it.
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    /// The remote branch exists at another commit. Nothing was pushed.
    #[error("the remote branch exists at another commit")]
    BranchExists,
    /// The outcome is not known: the remote could not be read, or a push may have landed and does
    /// not read back yet. The branch may or may not exist.
    #[error("the outcome of the push is unknown")]
    Unknown,
    /// The push did not land, so nothing was written to the remote.
    #[error(transparent)]
    Git(#[from] Error),
}

/// Runs git against a remote, with a deadline and bounded output. A stalled transport is stopped,
/// so it cannot hold the landing thread.
fn git_bounded(
    step: &'static str,
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, Error> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "core.longpaths=true"])
        .args(args);
    match run_bounded(&mut command, timeout, MAX_OUTPUT) {
        Ok(output) if output.status.success() => {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
        Ok(output) => Err(Error::Git {
            step,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
        Err(RunError::Timeout) => Err(Error::GitTimedOut { step }),
        Err(RunError::Spawn(error)) => Err(Error::GitSpawn {
            step,
            detail: error.to_string(),
        }),
        // The child ran, and reading its outcome failed: whether it wrote anything is not known.
        Err(RunError::Failed(_)) => Err(Error::GitInterrupted { step }),
    }
}

/// The commit `branch` points at on `remote`, or `None` when the remote has no such branch.
pub fn remote_head(
    repository: &Repository,
    remote: &str,
    branch: &str,
) -> Result<Option<String>, Error> {
    remote_ref(repository, remote, &format!("refs/heads/{branch}"))
}

/// The commit the full ref `refname`, such as `refs/pull/7/head`, points at on `remote`, or `None` when the remote
/// does not advertise it.
pub fn remote_ref(
    repository: &Repository,
    remote: &str,
    refname: &str,
) -> Result<Option<String>, Error> {
    let listing = git_bounded(
        "ls_remote_ref",
        repository.path(),
        &["ls-remote", remote, refname],
        READ_TIMEOUT,
    )?;
    Ok(listing.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == refname).then(|| sha.to_owned())
    }))
}

/// Fetches `branch` from `remote_url`, the endpoint the push is pinned to, and returns the commit it fetched. The tip is
/// read once from the remote, and that exact commit is fetched by id, so nothing in the shared repository is read back and
/// no concurrent ref update can change the commit the delivery check uses. Hooks, fsmonitor and submodule recursion are
/// off, because the repository's configuration is shared with the agent's worktrees.
pub fn fetch_branch(
    repository: &Repository,
    remote_url: &str,
    branch: &str,
) -> Result<String, Error> {
    let tip =
        remote_head(repository, remote_url, branch)?.ok_or_else(|| Error::RemoteBranchMissing {
            branch: branch.to_owned(),
        })?;
    git_bounded(
        "fetch_branch",
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "fetch",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--quiet",
            remote_url,
            tip.as_str(),
        ],
        PUSH_TIMEOUT,
    )?;
    git_bounded(
        "fetch_branch",
        repository.path(),
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{tip}^{{commit}}"),
        ],
        READ_TIMEOUT,
    )?;
    Ok(tip)
}

/// The branch `remote` names as its default, such as `main`, or `None` when it names none.
pub fn default_branch(repository: &Repository, remote: &str) -> Result<Option<String>, Error> {
    let listing = git_bounded(
        "ls_remote_default",
        repository.path(),
        &["ls-remote", "--symref", remote, "HEAD"],
        READ_TIMEOUT,
    )?;
    Ok(listing.lines().find_map(|line| {
        let target = line.strip_prefix("ref: refs/heads/")?;
        Some(target.split('\t').next()?.to_owned())
    }))
}

/// The one URL `remote` fetches from and pushes to, when there is exactly one of each and they are
/// the same. Git pushes to every push URL, so any other shape is refused (`None`). The URL is then
/// pinned for the run: the reads and the push use it, not the remote's name, whose configuration may
/// change while the run waits on the host. A rewrite rule that matches the URL is refused too: git
/// would apply it again to the URL the push names, and send the write elsewhere.
pub fn single_endpoint(repository: &Repository, remote: &str) -> Result<Option<String>, Error> {
    let fetch = git_bounded(
        "remote_fetch_url",
        repository.path(),
        &["remote", "get-url", "--all", remote],
        READ_TIMEOUT,
    )?;
    let push = git_bounded(
        "remote_push_url",
        repository.path(),
        &["remote", "get-url", "--push", "--all", remote],
        READ_TIMEOUT,
    )?;
    let prefixes = rewrite_prefixes(repository)?;
    let pinned = fetch.lines().count() == 1
        && push == fetch
        && !prefixes
            .iter()
            .any(|prefix| fetch.starts_with(prefix.as_str()));
    Ok(pinned.then_some(fetch))
}

/// The prefixes of the `insteadOf` and `pushInsteadOf` rules in the repository's configuration. Git prints
/// each rule as a NUL-terminated record, `key NEWLINE value`, so a subsection name with a space still parses.
fn rewrite_prefixes(repository: &Repository) -> Result<Vec<String>, Error> {
    let records = match git_bounded(
        "remote_rewrites",
        repository.path(),
        &[
            "config",
            "--null",
            "--get-regexp",
            r"^url\..*\.(push)?insteadof$",
        ],
        READ_TIMEOUT,
    ) {
        Ok(records) => records,
        // `git config` exits 1 when no key matches, which means there are no rules.
        Err(Error::Git { status, .. }) if status.code() == Some(1) => String::new(),
        Err(error) => return Err(error),
    };
    Ok(records
        .split('\0')
        .filter_map(|record| record.split_once('\n').map(|(_, prefix)| prefix.to_owned()))
        .filter(|prefix| !prefix.is_empty())
        .collect())
}

/// The commit the work tree at `worktree` has checked out.
pub fn head_commit(worktree: &Path) -> Result<String, Error> {
    slot_git("read_head", worktree, ["rev-parse", "--verify", "HEAD"])
}

/// Whether the work tree at `worktree` has no uncommitted or untracked change.
pub fn worktree_is_clean(worktree: &Path) -> Result<bool, Error> {
    let status = slot_git(
        "read_status",
        worktree,
        ["status", "--porcelain", "--untracked-files=all"],
    )?;
    Ok(status.is_empty())
}

/// Moves the branch checked out at `worktree` forward to `commit`, by fast-forward only, so no local commit is lost.
pub fn fast_forward_worktree(worktree: &Path, commit: &str) -> Result<(), Error> {
    slot_git(
        "fast_forward",
        worktree,
        ["merge", "--ff-only", "--quiet", commit],
    )
    .map(|_| ())
}

/// Whether `ancestor` is `descendant` itself or one of its ancestors, in the repository at
/// `repository`. An unknown commit is an error: the caller cannot tell, and treats that as no
/// descent.
pub fn is_ancestor(repository: &Path, ancestor: &str, descendant: &str) -> Result<bool, Error> {
    let status = slot_git_command(repository)
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .status()
        .map_err(Error::Io)?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(Error::Git {
            step: "is_ancestor",
            status,
            stderr: String::new(),
        }),
    }
}

/// Deletes `branch` from the repository at `repository`, atomically only while its tip is
/// `expected`: the head of a pull request that merged. A branch that has moved on is kept, and
/// so is one a work tree still has checked out. Uses `slot_git` so worker-controlled hooks and
/// fsmonitor never run under the daemon. Returns whether it deleted the branch.
pub fn delete_merged_branch(
    repository: &Path,
    branch: &str,
    expected: &str,
) -> Result<bool, Error> {
    let reference = format!("refs/heads/{branch}");
    if is_branch_checked_out(repository, &reference)? {
        return Ok(false);
    }
    let Ok(tip) = slot_git(
        "read_branch",
        repository,
        ["rev-parse", "--verify", "--quiet", reference.as_str()],
    ) else {
        return Ok(false);
    };
    if tip != expected {
        return Ok(false);
    }
    // Compare-and-delete: fails atomically if another process advanced `reference` since `rev-parse`.
    match slot_git(
        "delete_branch",
        repository,
        ["update-ref", "-d", reference.as_str(), expected],
    ) {
        Ok(_) => Ok(true),
        Err(Error::Git { stderr, .. })
            if stderr.contains("but expected") || stderr.contains("cannot lock ref") =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn is_branch_checked_out(repository: &Path, reference: &str) -> Result<bool, Error> {
    let list = slot_git(
        "list_worktrees",
        repository,
        ["worktree", "list", "--porcelain"],
    )?;
    let needle = format!("branch {reference}");
    Ok(list.lines().any(|line| line == needle))
}

/// Pushes `branch` to `remote` at `sha`, create-only, then reads the remote back. The lease refuses a
/// push over an existing branch, and the read-back then says whether that branch is at `sha` already.
/// The caller reads the branch before it claims the write slot, so a failure here may mean a push
/// has happened.
pub fn push_new_branch(
    repository: &Repository,
    remote: &str,
    sha: &str,
    branch: &str,
) -> Result<(), PushError> {
    let pushed = push_if_absent(repository, remote, sha, branch);
    let read = remote_head(repository, remote, branch);
    match (pushed, read) {
        (_, Err(_)) => Err(PushError::Unknown),
        (_, Ok(Some(head))) if head == sha => Ok(()),
        (Err(error), Ok(Some(_))) if known_not_landed(&error, branch) => {
            Err(PushError::BranchExists)
        }
        (_, Ok(Some(_))) => Err(PushError::Unknown),
        (Ok(()), Ok(None)) => Err(PushError::Unknown),
        (Err(error), Ok(None)) => {
            if known_not_landed(&error, branch) {
                Err(PushError::Git(error))
            } else {
                Err(PushError::Unknown)
            }
        }
    }
}

/// Whether a failed push is known not to have landed: git never started, or git printed a status line
/// that refuses `branch`. Any other failure may have landed, so its outcome is unknown.
fn known_not_landed(error: &Error, branch: &str) -> bool {
    match error {
        Error::GitSpawn { .. } => true,
        Error::Git { stderr, .. } => refused_ref(stderr, branch),
        _ => false,
    }
}

/// Whether git's output has a status line that refuses `branch`. Git prints a refused ref as `! [rejected]`
/// (the client refused it) or `! [remote rejected]` (the server did), then `<source> -> <destination>` and
/// a reason. Only a line of that shape whose destination is the branch counts.
fn refused_ref(stderr: &str, branch: &str) -> bool {
    let full = format!("refs/heads/{branch}");
    stderr.lines().any(|line| {
        let Some(status) = line.trim_start().strip_prefix('!') else {
            return false;
        };
        let status = status.trim_start();
        let Some(fields) = status
            .strip_prefix("[remote rejected]")
            .or_else(|| status.strip_prefix("[rejected]"))
        else {
            return false;
        };
        let mut fields = fields.split_whitespace();
        match (fields.next(), fields.next(), fields.next()) {
            (Some(_source), Some("->"), Some(destination)) => {
                destination == branch || destination == full
            }
            _ => false,
        }
    })
}

/// The push itself. Git refuses it while the remote branch exists, because the lease expects no
/// branch. Hooks, follow-tags and submodule recursion are off, so the write is the approved ref only.
fn push_if_absent(
    repository: &Repository,
    remote: &str,
    sha: &str,
    branch: &str,
) -> Result<(), Error> {
    let lease = format!("--force-with-lease=refs/heads/{branch}:");
    let refspec = format!("{sha}:refs/heads/{branch}");
    git_bounded(
        "push_new_branch",
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "push.followTags=false",
            "-c",
            "push.recurseSubmodules=no",
            "push",
            lease.as_str(),
            remote,
            refspec.as_str(),
        ],
        PUSH_TIMEOUT,
    )
    .map(|_| ())
}

/// What [`publish_branch`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Publication {
    /// The remote branch already holds the local commit, so nothing was pushed.
    Unchanged,
    /// The local commit was pushed and read back from the remote.
    Published,
}

/// Publishes the commit checked out at `worktree` to `branch` on `remote_url`, the pinned endpoint of the branch's
/// pull request (DPES-1295). The worktree must be on `branch`, and the remote tip must be an ancestor of the local
/// commit, so the push is a fast-forward of that one ref: it never forces, pushes no tags, runs no hooks and
/// recurses into no submodules.
pub fn publish_branch(
    repository: &Repository,
    worktree: &Path,
    remote_url: &str,
    branch: &str,
) -> Result<Publication, Error> {
    let refname = format!("refs/heads/{branch}");
    let checked_out =
        slot_git("read_branch", worktree, ["symbolic-ref", "--quiet", "HEAD"]).unwrap_or_default();
    if checked_out != refname {
        return Err(Error::WrongBranch {
            branch: branch.to_owned(),
            found: checked_out,
        });
    }
    let local = head_commit(worktree)?;
    let remote =
        remote_head(repository, remote_url, branch)?.ok_or_else(|| Error::RemoteBranchMissing {
            branch: branch.to_owned(),
        })?;
    if remote == local {
        return Ok(Publication::Unchanged);
    }
    // A remote tip this clone does not hold is no descent, so it is refused with the rest.
    if !is_ancestor(worktree, &remote, &local).unwrap_or(false) {
        return Err(Error::NotFastForward {
            branch: branch.to_owned(),
        });
    }
    let refspec = format!("{local}:{refname}");
    git_bounded(
        "publish_branch",
        repository.path(),
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "push.followTags=false",
            "-c",
            "push.recurseSubmodules=no",
            "push",
            remote_url,
            refspec.as_str(),
        ],
        PUSH_TIMEOUT,
    )?;
    match remote_head(repository, remote_url, branch)? {
        Some(head) if head == local => Ok(Publication::Published),
        _ => Err(Error::PublishUnconfirmed {
            branch: branch.to_owned(),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::test_support::run_git;

    fn git_out(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/nonexistent-git-global")
            .env("GIT_CONFIG_SYSTEM", "/nonexistent-git-system")
            .args(args)
            .output()
            .expect("run git");
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    fn commit(dir: &Path, file: &str, contents: &str) -> String {
        fs::write(dir.join(file), contents).unwrap();
        run_git(dir, &["add", file]);
        run_git(
            dir,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "-q",
                "-m",
                file,
            ],
        );
        git_out(dir, &["rev-parse", "HEAD"])
    }

    /// A bare `origin` with one commit on `main`, cloned into `work` under `root`.
    fn clone_of_origin(root: &Path) -> Repository {
        let origin = root.join("origin.git");
        let work = root.join("work");
        run_git(
            root,
            &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
        );
        run_git(
            root,
            &["clone", origin.to_str().unwrap(), work.to_str().unwrap()],
        );
        commit(&work, "base.txt", "one");
        run_git(&work, &["push", "origin", "main"]);
        Repository::new(&work).unwrap()
    }

    #[test]
    fn push_new_branch_creates_an_absent_branch_and_reads_the_commit_back() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let candidate = commit(repo.path(), "candidate.txt", "two");
        push_new_branch(&repo, "origin", &candidate, "cloud-review/run_1-a1").unwrap();
        assert_eq!(
            remote_head(&repo, "origin", "cloud-review/run_1-a1").unwrap(),
            Some(candidate)
        );
    }

    #[test]
    fn push_new_branch_is_a_no_op_when_the_branch_already_points_at_the_commit() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let candidate = commit(repo.path(), "candidate.txt", "two");
        push_new_branch(&repo, "origin", &candidate, "moa/x").unwrap();
        push_new_branch(&repo, "origin", &candidate, "moa/x").unwrap();
        assert_eq!(
            remote_head(&repo, "origin", "moa/x").unwrap(),
            Some(candidate)
        );
    }

    #[test]
    fn push_new_branch_refuses_a_branch_at_another_commit_and_leaves_it_there() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let existing = commit(repo.path(), "existing.txt", "two");
        push_new_branch(&repo, "origin", &existing, "moa/x").unwrap();
        let other = commit(repo.path(), "other.txt", "three");
        assert!(matches!(
            push_new_branch(&repo, "origin", &other, "moa/x"),
            Err(PushError::BranchExists)
        ));
        assert_eq!(
            remote_head(&repo, "origin", "moa/x").unwrap(),
            Some(existing)
        );
    }

    /// Whether `dir` holds `commit` as a complete commit object, as Git itself reads it.
    fn has_commit(dir: &Path, commit: &str) -> bool {
        std::process::Command::new("git")
            .current_dir(dir)
            .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .status()
            .expect("run git")
            .success()
    }

    #[test]
    fn fetch_branch_returns_the_advertised_commit_and_writes_no_ref_or_fetch_head() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        // Another clone advances the remote, so the commit is new to `repo`.
        let other = root.path().join("other");
        run_git(root.path(), &["clone", origin_url, other.to_str().unwrap()]);
        let advanced = commit(&other, "advance.txt", "two");
        run_git(&other, &["push", "origin", "main"]);
        assert!(!has_commit(repo.path(), &advanced));
        let fetch_head = repo.path().join(".git").join("FETCH_HEAD");
        let fetch_head_before = fs::read(&fetch_head).ok();
        let refs_before = git_out(repo.path(), &["for-each-ref"]);

        let fetched = fetch_branch(&repo, origin_url, "main").unwrap();

        // The SHA returned is the one the remote advertised, and its object is now local.
        assert_eq!(fetched, advanced);
        assert!(has_commit(repo.path(), &fetched));
        // Nothing the clone shares was written: no ref moved, and FETCH_HEAD is as it was.
        assert_eq!(git_out(repo.path(), &["for-each-ref"]), refs_before);
        assert_eq!(fs::read(&fetch_head).ok(), fetch_head_before);
    }

    #[test]
    fn fetch_branch_refuses_a_branch_the_remote_does_not_advertise_and_writes_no_ref() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let origin = root.path().join("origin.git");
        let refs_before = git_out(repo.path(), &["for-each-ref"]);

        assert!(matches!(
            fetch_branch(&repo, origin.to_str().unwrap(), "no-such-branch"),
            Err(Error::RemoteBranchMissing { branch }) if branch == "no-such-branch"
        ));
        assert_eq!(git_out(repo.path(), &["for-each-ref"]), refs_before);
    }

    #[test]
    fn an_endpoint_a_rewrite_rule_applies_to_is_not_pinned() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let origin = single_endpoint(&repo, "origin").unwrap().unwrap();
        let set = |key: &str, value: &str| {
            assert!(
                std::process::Command::new("git")
                    .arg("-C")
                    .arg(repo.path())
                    .args(["config", key, value])
                    .status()
                    .unwrap()
                    .success()
            );
        };
        // The remote names an alias. `insteadOf` rewrites it to the approved URL, for fetch and push alike,
        // and a `pushInsteadOf` rule for that URL would rewrite the push a second time, to another place.
        set("remote.origin.url", "alias:origin");
        set(&format!("url.{origin}.insteadOf"), "alias:");
        set("url.file:///elsewhere/.pushInsteadOf", &origin);
        assert_eq!(single_endpoint(&repo, "origin").unwrap(), None);
    }

    #[test]
    fn a_rewrite_rule_whose_name_has_a_space_still_pins_no_endpoint() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let origin = single_endpoint(&repo, "origin").unwrap().unwrap();
        // A subsection name may hold a space. The rule sends pushes to the approved URL somewhere else.
        assert!(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args([
                    "config",
                    "url.file:///elsewhere with space/.pushInsteadOf",
                    &origin
                ])
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(single_endpoint(&repo, "origin").unwrap(), None);
    }

    #[test]
    fn create_only_push_is_refused_by_git_while_the_remote_branch_exists() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let existing = commit(repo.path(), "existing.txt", "two");
        push_if_absent(&repo, "origin", &existing, "moa/x").unwrap();
        // A child of `existing`: a plain push would fast-forward it, so only the lease refuses.
        let child = commit(repo.path(), "child.txt", "three");
        assert!(push_if_absent(&repo, "origin", &child, "moa/x").is_err());
        assert_eq!(
            remote_head(&repo, "origin", "moa/x").unwrap(),
            Some(existing)
        );
    }

    #[test]
    fn default_branch_names_the_branch_the_remote_head_points_at() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        assert_eq!(
            default_branch(&repo, "origin").unwrap(),
            Some("main".to_owned())
        );
    }

    #[test]
    fn single_endpoint_is_the_fetch_url_only_when_no_separate_push_url_is_set() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        let origin = root.path().join("origin.git").display().to_string();
        assert_eq!(single_endpoint(&repo, "origin").unwrap(), Some(origin));
        run_git(
            repo.path(),
            &["remote", "set-url", "--push", "origin", "/elsewhere.git"],
        );
        assert_eq!(single_endpoint(&repo, "origin").unwrap(), None);
    }

    #[test]
    fn single_endpoint_refuses_a_second_url_that_git_would_also_push_to() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        run_git(
            repo.path(),
            &["config", "--add", "remote.origin.url", "/elsewhere.git"],
        );
        assert_eq!(single_endpoint(&repo, "origin").unwrap(), None);
    }

    #[test]
    fn a_push_is_refused_only_by_a_status_line_that_names_the_branch() {
        assert!(refused_ref(
            " ! [rejected]        moa/x -> moa/x (stale info)\n",
            "moa/x"
        ));
        assert!(refused_ref(
            "To https://example.test/x.git\n ! [remote rejected] moa/x -> refs/heads/moa/x (hook declined)\n",
            "moa/x"
        ));
        // A status line for another branch is not a refusal of this one.
        assert!(!refused_ref(
            " ! [rejected]        main -> main (non-fast-forward)\n",
            "moa/x"
        ));
        // Text that merely contains the marker is not a status line.
        assert!(!refused_ref("! connection to [rejected] lost\n", "moa/x"));
        // A transport failure is not a refusal, even when the repository's name contains the word.
        assert!(!refused_ref(
            "fatal: the remote end hung up unexpectedly\nerror: acme/rejected-tools.git: connection reset",
            "moa/x"
        ));
    }

    #[test]
    fn a_failed_push_is_known_not_to_have_landed_only_when_git_never_ran_or_refused_the_branch() {
        assert!(known_not_landed(
            &Error::GitSpawn {
                step: "push_new_branch",
                detail: "git is not installed".to_owned(),
            },
            "moa/x"
        ));
        assert!(!known_not_landed(
            &Error::GitTimedOut {
                step: "push_new_branch"
            },
            "moa/x"
        ));
        assert!(!known_not_landed(
            &Error::GitInterrupted {
                step: "push_new_branch"
            },
            "moa/x"
        ));
    }

    /// A clone of `origin` on a pull request branch `feature`, with that branch pushed and one commit ahead of `main`.
    fn pull_request_clone(root: &Path) -> Repository {
        let repo = clone_of_origin(root);
        run_git(repo.path(), &["checkout", "-q", "-b", "feature"]);
        commit(repo.path(), "feature.txt", "feature");
        run_git(repo.path(), &["push", "-q", "origin", "feature"]);
        repo
    }

    #[test]
    fn publish_branch_fast_forwards_only_the_checked_out_branch() {
        let root = tempfile::tempdir().unwrap();
        let repo = pull_request_clone(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        let main_before = remote_head(&repo, origin_url, "main").unwrap();
        let fix = commit(repo.path(), "fix.txt", "fix");
        assert_eq!(
            publish_branch(&repo, repo.path(), origin_url, "feature").unwrap(),
            Publication::Published
        );
        assert_eq!(
            remote_head(&repo, origin_url, "feature").unwrap(),
            Some(fix)
        );
        assert_eq!(remote_head(&repo, origin_url, "main").unwrap(), main_before);
    }

    #[test]
    fn publish_branch_is_a_no_op_when_the_remote_already_holds_the_commit() {
        let root = tempfile::tempdir().unwrap();
        let repo = pull_request_clone(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        assert_eq!(
            publish_branch(&repo, repo.path(), origin_url, "feature").unwrap(),
            Publication::Unchanged
        );
    }

    #[test]
    fn publish_branch_refuses_a_worktree_on_another_branch_and_pushes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let repo = pull_request_clone(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        let feature_before = remote_head(&repo, origin_url, "feature").unwrap();
        run_git(repo.path(), &["checkout", "-q", "-b", "elsewhere"]);
        commit(repo.path(), "elsewhere.txt", "elsewhere");
        assert!(matches!(
            publish_branch(&repo, repo.path(), origin_url, "feature"),
            Err(Error::WrongBranch { .. })
        ));
        assert_eq!(
            remote_head(&repo, origin_url, "feature").unwrap(),
            feature_before
        );
    }

    #[test]
    fn publish_branch_refuses_a_remote_that_holds_a_commit_it_lacks() {
        let root = tempfile::tempdir().unwrap();
        let repo = pull_request_clone(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        let other = root.path().join("other");
        run_git(
            root.path(),
            &[
                "clone",
                "-q",
                "--branch",
                "feature",
                origin_url,
                other.to_str().unwrap(),
            ],
        );
        let theirs = commit(&other, "theirs.txt", "theirs");
        run_git(&other, &["push", "-q", "origin", "feature"]);
        commit(repo.path(), "mine.txt", "mine");
        assert!(matches!(
            publish_branch(&repo, repo.path(), origin_url, "feature"),
            Err(Error::NotFastForward { .. })
        ));
        assert_eq!(
            remote_head(&repo, origin_url, "feature").unwrap(),
            Some(theirs)
        );
    }

    #[test]
    fn remote_ref_reads_a_pull_request_head_and_reports_an_absent_one() {
        let root = tempfile::tempdir().unwrap();
        let repo = pull_request_clone(root.path());
        let origin = root.path().join("origin.git");
        let origin_url = origin.to_str().unwrap();
        let head = git_out(repo.path(), &["rev-parse", "HEAD"]);
        run_git(
            repo.path(),
            &["push", "-q", "origin", "HEAD:refs/pull/7/head"],
        );
        assert_eq!(
            remote_ref(&repo, origin_url, "refs/pull/7/head").unwrap(),
            Some(head)
        );
        assert_eq!(
            remote_ref(&repo, origin_url, "refs/pull/8/head").unwrap(),
            None
        );
    }
}
