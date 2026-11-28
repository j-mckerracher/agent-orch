//! Creating the remote branch that a pull request opens from (DPES-880 S3).
//!
//! The push is create-only. A branch that is absent is pushed; a branch already at the same commit
//! is left alone; a branch at another commit is refused, and nothing is pushed. The push carries
//! `--force-with-lease` with an empty expectation, which git accepts only while the remote branch
//! does not exist, so a branch that appears after the check is refused as well. Nothing overwrites
//! a remote branch. Every remote call has a deadline, and the remote head is read back after the push.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::git::git;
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
    /// The remote branch does not read back at the commit that was pushed.
    #[error("the remote branch does not read back at the pushed commit")]
    ReadBackMismatch,
    /// The remote could not be read, so the branch may or may not exist.
    #[error("the remote could not be read, so the outcome is unknown")]
    Unknown,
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
            stderr: String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or_default()
                .to_owned(),
        }),
        Err(RunError::Timeout) => Err(Error::GitTimedOut { step }),
        Err(RunError::Spawn(error)) => Err(Error::GitSpawn {
            step,
            detail: error.to_string(),
        }),
        Err(RunError::Failed(code)) => Err(Error::GitSpawn {
            step,
            detail: code.to_owned(),
        }),
    }
}

/// The commit `branch` points at on `remote`, or `None` when the remote has no such branch.
pub fn remote_head(
    repository: &Repository,
    remote: &str,
    branch: &str,
) -> Result<Option<String>, Error> {
    let refname = format!("refs/heads/{branch}");
    let listing = git_bounded(
        "ls_remote_branch",
        repository.path(),
        &["ls-remote", remote, refname.as_str()],
        READ_TIMEOUT,
    )?;
    Ok(listing.lines().find_map(|line| {
        let (sha, name) = line.split_once('\t')?;
        (name == refname).then(|| sha.to_owned())
    }))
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

/// Whether pushes to `remote` go where fetches come from. A separate push URL would send the
/// candidate somewhere the approval did not name, so the executor refuses when they differ.
pub fn push_url_is_fetch_url(repository: &Repository, remote: &str) -> Result<bool, Error> {
    let fetch = git_bounded(
        "remote_fetch_url",
        repository.path(),
        &["remote", "get-url", remote],
        READ_TIMEOUT,
    )?;
    let push = git_bounded(
        "remote_push_url",
        repository.path(),
        &["remote", "get-url", "--push", remote],
        READ_TIMEOUT,
    )?;
    Ok(fetch == push)
}

/// The commit the work tree at `worktree` has checked out.
pub fn head_commit(worktree: &Path) -> Result<String, Error> {
    git("read_head", worktree, ["rev-parse", "--verify", "HEAD"])
}

/// Creates `branch` on `remote` at `sha`, unless it exists already: at `sha` that is a no-op, at
/// another commit it is refused. Returns once the remote reads back at `sha`.
pub fn push_new_branch(
    repository: &Repository,
    remote: &str,
    sha: &str,
    branch: &str,
) -> Result<(), PushError> {
    if let Some(head) = remote_head(repository, remote, branch).map_err(|_| PushError::Unknown)? {
        return if head == sha {
            Ok(())
        } else {
            Err(PushError::BranchExists)
        };
    }
    let pushed = push_if_absent(repository, remote, sha, branch);
    let read = remote_head(repository, remote, branch);
    match (pushed, read) {
        (_, Err(_)) => Err(PushError::Unknown),
        (_, Ok(Some(head))) if head == sha => Ok(()),
        (_, Ok(Some(_))) => Err(PushError::BranchExists),
        (Ok(()), Ok(None)) => Err(PushError::ReadBackMismatch),
        (Err(error), Ok(None)) => Err(PushError::Git(error)),
    }
}

/// The push itself. Git refuses it while the remote branch exists, because the lease expects no
/// branch. Hooks are off for the push, so no hook of the repository runs for it.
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
            "push",
            lease.as_str(),
            remote,
            refspec.as_str(),
        ],
        PUSH_TIMEOUT,
    )
    .map(|_| ())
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
    fn push_url_matches_the_fetch_url_only_when_no_separate_push_url_is_set() {
        let root = tempfile::tempdir().unwrap();
        let repo = clone_of_origin(root.path());
        assert!(push_url_is_fetch_url(&repo, "origin").unwrap());
        run_git(
            repo.path(),
            &["remote", "set-url", "--push", "origin", "/elsewhere.git"],
        );
        assert!(!push_url_is_fetch_url(&repo, "origin").unwrap());
    }
}
