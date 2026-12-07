use std::path::PathBuf;

use thiserror::Error;

/// Failures of repository validation, treehouse leases, task worktree creation,
/// and scoped diffs.
///
/// Worktree creation is conservative: a failed creation returns its treehouse
/// lease when treehouse allows it, and never deletes a branch or directory.
/// Diff operations accept only paths scoped to the validated repository and
/// never invoke external diff or text-conversion tools.
///
/// Updated: 2026-11-08T17:01:05+00:00.
#[derive(Debug, Error)]
pub enum Error {
    #[error("not a usable Git work tree at {path}: {detail}")]
    NotARepository { path: PathBuf, detail: String },

    /// The work tree is a linked worktree of a bare repository, which has no folder of its own to
    /// register.
    #[error("the repository behind {path} is bare, so it has no checkout to register")]
    BareRepository { path: PathBuf },

    #[error("base ref {refspec:?} does not resolve to a commit: {detail}")]
    InvalidBaseRef { refspec: String, detail: String },

    #[error("branch prefix {value:?} is invalid: {reason}")]
    InvalidBranchPrefix { value: String, reason: &'static str },

    #[error("task id is empty after sanitizing; a branch and worktree name is required")]
    EmptyTaskId,

    #[error("no free branch/worktree name after {attempts} attempts starting at {base:?}")]
    NameExhausted { base: String, attempts: u32 },

    #[error("worktrees root {root:?} is inside the repository work tree {toplevel:?}; it must live outside every work tree")]
    WorktreesRootInsideRepository { root: PathBuf, toplevel: PathBuf },

    #[error("worktree creation failed at {path} on branch {branch}; the partially created state was left in place for inspection: {source}")]
    CreationFailed {
        path: PathBuf,
        branch: String,
        #[source]
        source: Box<Error>,
    },

    #[error("the worktree path {path} is {length} characters, over the {max} that Git for Windows accepts for a worktree (it rejects `$GIT_DIR` beyond PATH_MAX - 40 characters even with core.longpaths); use a shorter worktrees root or task id. Nothing was created.")]
    WorktreePathTooLong {
        path: PathBuf,
        length: usize,
        max: usize,
    },

    #[error("git {step} exited with {status}: {stderr}")]
    Git {
        step: &'static str,
        status: std::process::ExitStatus,
        stderr: String,
    },

    /// A git call that talks to a remote did not finish in time and was stopped.
    #[error("git {step} did not finish in time and was stopped")]
    GitTimedOut { step: &'static str },

    /// A git call could not be started at all, so nothing ran.
    #[error("git {step} could not be started: {detail}")]
    GitSpawn { step: &'static str, detail: String },

    /// A git call that talks to a remote failed after it started, so its outcome was not read.
    /// The write may or may not have landed.
    #[error("git {step} was interrupted before its outcome was read")]
    GitInterrupted { step: &'static str },

    /// The remote does not advertise the branch, so there is no tip to fetch.
    #[error("the remote does not advertise branch {branch}, so there is no tip to fetch")]
    RemoteBranchMissing { branch: String },

    /// The worktree is not on the pull request branch, so nothing is published from it.
    #[error(
        "the worktree is on {found:?}, not the pull request branch {branch}; nothing was pushed"
    )]
    WrongBranch { branch: String, found: String },

    /// The remote branch holds a commit the local branch lacks, so a fast-forward push cannot publish it.
    #[error("the local {branch} is not a fast-forward of the remote branch; nothing was pushed")]
    NotFastForward { branch: String },

    /// The push ran, but the remote does not read back the local commit, so the write is unconfirmed.
    #[error(
        "the push to {branch} is not confirmed on the remote; the remote may or may not hold it"
    )]
    PublishUnconfirmed { branch: String },

    #[error("treehouse could not be run ({detail}); the worktree pool needs the treehouse program bundled with the app")]
    TreehouseUnavailable { detail: String },

    #[error("treehouse {step} did not finish in time and was stopped")]
    TreehouseTimeout { step: &'static str },

    #[error("treehouse {step} exited with {status}: {stderr}")]
    TreehouseFailed {
        step: &'static str,
        status: std::process::ExitStatus,
        stderr: String,
    },

    #[error(
        "every worktree in the treehouse pool is leased or dirty; return one or raise max_trees"
    )]
    WorktreePoolFull,

    #[error("worktree {path:?} is outside the worktrees root {root:?}; it was not returned")]
    WorktreeOutsideRoot { path: PathBuf, root: PathBuf },

    #[error("the shared attributes file {path} holds rules, which a review checkout cannot switch off; remove them, or review a repository without them")]
    AttributesNotNeutralised { path: PathBuf },

    #[error("the slot at {path} no longer has {branch} checked out, so it belongs to another lease; nothing was written")]
    SlotDisplaced { path: PathBuf, branch: String },

    #[error("worktree HEAD mismatch at {path}: expected {expected}, found {found}")]
    HeadMismatch {
        path: PathBuf,
        expected: String,
        found: String,
    },
    #[error("diff base must be a full Git object id")]
    InvalidDiffBase,

    #[error("diff candidate must be a full Git commit id")]
    InvalidDiffCandidate,

    #[error("diff path is outside the task worktree")]
    DiffPathOutsideWorktree,

    #[error("diff path is invalid")]
    InvalidDiffPath,

    #[error("failed to run git: {0}")]
    Io(#[from] std::io::Error),
}

/// Collapse git's stderr to its first line; git's fatal lines are single-line.
pub(super) fn first_line(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Summarize the whole of git's stderr on one line for `git worktree add`,
/// whose first line is a progress message and whose `fatal:` cause comes
/// last. Non-empty lines are joined by `; `; control characters (terminal
/// escapes) become `?`. Over 1024 characters, the tail is kept behind a
/// visible `...` because the cause is last. No secrets are redacted: this
/// is git's own output for local paths and refs, shown as received.
pub(super) fn stderr_detail(stderr: &[u8]) -> String {
    const MAX_CHARS: usize = 1024;
    const MARK: &str = "...";
    let text = String::from_utf8_lossy(stderr);
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.chars()
                .map(|c| if c.is_control() { '?' } else { c })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("; ");
    let len = joined.chars().count();
    if len <= MAX_CHARS {
        return joined;
    }
    let start = joined
        .char_indices()
        .nth(len - (MAX_CHARS - MARK.len()))
        .map_or(joined.len(), |(index, _)| index);
    format!("{MARK}{}", &joined[start..])
}

impl Error {
    pub(crate) fn not_a_repository(path: PathBuf, detail: String) -> Self {
        Self::NotARepository { path, detail }
    }
}
