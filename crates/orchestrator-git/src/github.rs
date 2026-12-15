//! GitHub access behind one trait (DPES-1105, phase 4c).
//!
//! [`GitHub`] is the ONLY place the daemon touches a remote forge. [`GhCli`] is the real
//! implementation: it runs the user's own `gh` as a child process and nothing else. It never
//! reads a token, `gh`'s config or its keyring, never builds a shell string, never prints the
//! child's output, and never passes `--admin` or `--auto`. Every test of the daemon uses
//! `FakeGitHub` (see `github_fake`) instead.
//!
//! UNVERIFIED against live gh output. Every JSON field name, `bucket` value, exit-code
//! assumption and error-message substring this file relies on lives in the private `wire`
//! module below and was written from the `gh` help text and memory, not from a live call:
//! no real `gh` call was allowed while this was built. The user checks them once on a
//! throwaway repository (plan-4 section 11.5) before any project is put in pull request
//! mode. Until then a surprise fails closed: unknown text maps to a refusing error, an
//! unknown check state never counts as passed, and a changed field name fails the parse.
//! The host-qualified `--repo github.com/owner/name` form and the `isCrossRepository` and
//! `headRepositoryOwner` (an object with `login`) fields must be checked live too.
//!
//! The error type holds only fixed text, so no child output (which may carry a path, a token
//! or a URL with credentials) can reach a log, a card or an error reply.

use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use orchestrator_core::landing::{CheckState, MergeMethod, PrState};
use orchestrator_core::pr_feedback::{Feedback, FeedbackFault};
use serde_json::Value;

use crate::branch_prefix::is_safe_branch_name;
use crate::env_policy::EnvPolicy;
use crate::git::git;
use crate::process::{run_bounded, RunError};
use crate::Repository;

mod feedback;
mod revert_scan;
pub use revert_scan::RevertScan;

/// Variable that names a different `gh` program (tests and unusual installs).
pub const GH_PROGRAM_VARIABLE: &str = "AGENT_ORCH_GH_PROGRAM";

const VIEW_TIMEOUT: Duration = Duration::from_secs(20);
/// Bounds the remote writes: merge and create.
const MERGE_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest stdout read from `gh`, in bytes. More is a failure, not a truncation.
const MAX_STDOUT_BYTES: usize = 1024 * 1024;

/// Most required checks one view carries. More is refused: dropping some could hide a red one.
pub const MAX_CHECKS: usize = 100;
/// Most checks, required or not, one `checks` read carries. More is refused for the same reason.
pub const MAX_CHECK_DETAILS: usize = 500;
/// Longest check link kept, in characters. A longer link is dropped, never cut.
pub const MAX_LINK_CHARS: usize = 512;
/// Longest pull request title kept, in characters.
pub const MAX_TITLE_CHARS: usize = 200;
/// Longest check name kept, in characters.
pub const MAX_CHECK_NAME_CHARS: usize = 80;
const MAX_REPO_PART_CHARS: usize = 100;
const MAX_REF_CHARS: usize = 255;

/// Everything about the `gh` wire format the code guesses. UNVERIFIED against live gh output.
mod wire {
    /// `gh pr view --json` fields.
    pub const VIEW_FIELDS: &str =
        "number,state,headRefName,baseRefName,headRefOid,mergeable,title,mergeCommit,\
         isCrossRepository,headRepositoryOwner,url,isDraft,mergedAt,closedAt";
    /// `gh pr checks --required --json` fields. `bucket` is pass, fail, pending, skipping or cancel.
    pub const CHECK_FIELDS: &str = "name,bucket";
    /// `gh pr checks --json` fields for every check, required or not. `link` and `workflow` tell
    /// the worker where a failed check ran.
    pub const ALL_CHECK_FIELDS: &str = "name,bucket,link,workflow";
    /// `gh pr list --json` fields.
    pub const LIST_FIELDS: &str = "number,state,isCrossRepository,headRepositoryOwner";

    pub const STATE_OPEN: &str = "OPEN";
    pub const STATE_MERGED: &str = "MERGED";
    pub const STATE_CLOSED: &str = "CLOSED";

    pub const MERGEABLE_YES: &str = "MERGEABLE";
    pub const MERGEABLE_NO: &str = "CONFLICTING";

    pub const BUCKET_PASS: &str = "pass";
    pub const BUCKET_FAIL: &str = "fail";
    pub const BUCKET_CANCEL: &str = "cancel";
    pub const BUCKET_PENDING: &str = "pending";

    /// `gh pr checks --required` says this on stderr, with a non-zero exit, when none exist.
    pub const NO_REQUIRED_CHECKS: &str = "no required checks";
    /// `gh pr checks` says this on stderr, with a non-zero exit, when a pull request has no checks.
    pub const NO_CHECKS: &str = "no checks reported";

    /// Fixed child environment, added after the allowlist. None of it is a credential.
    pub const CHILD_ENV: [(&str, &str); 4] = [
        ("GH_PROMPT_DISABLED", "1"),
        ("GH_NO_UPDATE_NOTIFIER", "1"),
        ("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1"),
        ("NO_COLOR", "1"),
    ];

    /// Maps stderr (lower case) to an error. The first matching rule wins; the text is dropped.
    pub fn classify(stderr: &str) -> super::GitHubError {
        use super::GitHubError as E;
        let has = |needle: &str| stderr.contains(needle);
        if has("head branch") && has("modified") {
            E::HeadMoved
        } else if has("not logged in")
            || has("gh auth login")
            || has("no oauth token")
            || has("http 401")
        {
            E::NotSignedIn
        } else if has("could not resolve host") || has("error connecting") {
            E::Failed("network")
        } else if has("could not resolve to") || has("http 404") {
            E::NotFound
        } else if has("rate limit") {
            E::RateLimited
        } else if has("not mergeable")
            || has("merge conflict")
            || has("required status check")
            || has("review required")
            || has("protected branch")
            || has("http 405")
        {
            E::NotMergeable
        } else {
            E::Failed("gh_failed")
        }
    }
}

/// A repository on GitHub, named the way the `origin` remote names it. Never a URL.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoRef {
    owner: String,
    name: String,
}

impl RepoRef {
    /// `owner` and `name` of letters, digits, `.`, `_` and `-`, at most 100 characters each,
    /// not starting with `-` (an option) and not `.` or `..`.
    pub fn parse(owner: &str, name: &str) -> Option<Self> {
        let valid = |part: &str| {
            !part.is_empty()
                && part.len() <= MAX_REPO_PART_CHARS
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                && !part.starts_with('-')
                && part != "."
                && part != ".."
        };
        (valid(owner) && valid(name)).then(|| Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// Reads `https://github.com/o/n(.git)`, `ssh://git@github.com/o/n.git` and
    /// `git@github.com:o/n.git`. Userinfo (a token in a URL) is dropped, never kept or logged.
    /// Any other host, including a look-alike or a GitHub Enterprise host, gives `None`.
    pub fn from_remote_url(url: &str) -> Option<Self> {
        let url = url.trim();
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("ssh://"));
        let (authority, path) = match rest {
            Some(rest) => rest.split_once('/')?,
            None if !url.contains("://") => url.split_once(':')?,
            None => return None,
        };
        // Userinfo may carry a token, so `_` is allowed there; the host is stricter.
        let plain = |text: &str, extra: &[char]| {
            text.chars().all(|c| {
                c.is_ascii_alphanumeric()
                    || matches!(c, '.' | '@' | ':' | '-')
                    || extra.contains(&c)
            })
        };
        if !plain(authority, &['_']) {
            return None;
        }
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        if !plain(host, &[]) || !host.eq_ignore_ascii_case("github.com") {
            return None;
        }
        let path = path.trim_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let (owner, name) = path.split_once('/')?;
        Self::parse(owner, name)
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.owner, self.name)
    }
}

/// One required check. A check that is not required is never listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckRun {
    /// Remote text: controls stripped, at most 80 characters.
    pub name: String,
    pub state: CheckState,
}

/// One check of a pull request's head, required or not, as `gh pr checks` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckDetail {
    /// Remote text: controls stripped, at most 80 characters.
    pub name: String,
    pub state: CheckState,
    /// The check's own page, when GitHub gives an `https` one of at most [`MAX_LINK_CHARS`].
    pub link: Option<String>,
    /// The workflow that ran the check, when it has one. Remote text, at most 80 characters.
    pub workflow: Option<String>,
}

/// What the daemon reads of one pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestView {
    pub number: u64,
    /// The pull request's own page: `https://github.com/{owner}/{name}/pull/{number}`.
    pub url: String,
    pub state: PrState,
    /// Whether the pull request is a draft. A draft is not an open, ready pull request.
    pub draft: bool,
    pub head_branch: String,
    pub base_branch: String,
    /// 40 lower-case hex characters.
    pub head_sha: String,
    /// `None`: GitHub has not computed it, or the required checks could not be read.
    pub mergeable: Option<bool>,
    /// Remote text: controls stripped, at most 200 characters.
    pub title: String,
    /// The REQUIRED checks only, at most 100. Empty when there are none or they could not
    /// be read; the merge rule refuses both.
    pub checks: Vec<CheckRun>,
    /// Set when the pull request is merged.
    pub merge_sha: Option<String>,
    /// GitHub's merge time, RFC 3339 UTC. Set only when the pull request is merged.
    pub merged_at: Option<String>,
    /// GitHub's close time, RFC 3339 UTC. Set only when the pull request is closed unmerged.
    pub closed_at: Option<String>,
    /// The head lives in the base repository itself, not in a fork. A client that cannot tell
    /// refuses the view (`cross_repo`), so a real view is always `true`; the merge grant
    /// checks it again for itself.
    pub same_repository: bool,
}

/// A pull request to open. `head` is a branch that already exists on the remote and `base` is
/// the branch it merges into. `title` and `body` are text the caller built, never secrets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewPullRequest<'a> {
    pub base: &'a str,
    pub head: &'a str,
    pub title: &'a str,
    pub body: &'a str,
}

/// Why a GitHub call failed. Fixed text only: never the child's output.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GitHubError {
    /// No `gh` could be started.
    #[error("gh is not available")]
    NotAvailable,
    /// `gh` has no credential for github.com.
    #[error("gh is not signed in")]
    NotSignedIn,
    /// No such repository or pull request.
    #[error("repository or pull request not found")]
    NotFound,
    /// The pull request head is not the commit the caller bound.
    #[error("the pull request head moved")]
    HeadMoved,
    /// The host refused: conflicts, branch protection, a required review or check.
    #[error("the host refused the merge")]
    NotMergeable,
    #[error("rate limited")]
    RateLimited,
    #[error("timed out")]
    Timeout,
    /// A fixed code. Never text from the child.
    #[error("github call failed: {0}")]
    Failed(&'static str),
}

impl GitHubError {
    /// Whether a request may have left this machine and landed before the error: a merge
    /// that failed this way must be read back, never repeated blindly. False for an error
    /// that came before any request or that the host itself answered.
    pub const fn may_have_reached_host(self) -> bool {
        match self {
            Self::NotAvailable
            | Self::NotSignedIn
            | Self::NotFound
            | Self::HeadMoved
            | Self::NotMergeable
            | Self::RateLimited => false,
            Self::Timeout => true,
            Self::Failed(code) => {
                !matches!(code.as_bytes(), b"bad_argument" | b"spawn" | b"cross_repo")
            }
        }
    }
}

/// The remote forge. Blocking and object safe. The daemon holds an `Arc<dyn GitHub>`.
pub trait GitHub: Send + Sync {
    /// The repository `origin` points at, when it is on github.com.
    fn repo_of(&self, repository: &Repository) -> Result<RepoRef, GitHubError>;

    /// The repository a pinned push endpoint belongs to, when the forge can say. A GitHub URL names its
    /// repository; any other endpoint names none, so a push to it is refused.
    fn endpoint_repo(&self, endpoint: &str) -> Option<RepoRef> {
        RepoRef::from_remote_url(endpoint)
    }

    /// The open pull request whose head branch is `branch`, else the most recent one.
    fn find_by_branch(&self, repo: &RepoRef, branch: &str) -> Result<Option<u64>, GitHubError>;

    fn find_by_branch_at_base(
        &self, repo: &RepoRef, branch: &str, base: &str,
    ) -> Result<Option<u64>, GitHubError> {
        let Some(number) = self.find_by_branch(repo, branch)? else {
            return Ok(None);
        };
        Ok((self.view(repo, number)?.base_branch == base).then_some(number))
    }

    /// The open pull request from `repo`, not a fork, whose head commit is `sha` and whose base
    /// branch is `base`, whatever its head branch. A worker opens its own pull request, so this
    /// finds one MCAO did not create.
    fn find_by_head_commit(
        &self,
        repo: &RepoRef,
        sha: &str,
        base: &str,
    ) -> Result<Option<u64>, GitHubError>;
    fn view(&self, repo: &RepoRef, number: u64) -> Result<PullRequestView, GitHubError>;

    /// The review feedback of `number`: what reviewers asked for or commented, and the unresolved
    /// threads, minus the author's own items. A failed read is a typed fault, never host output.
    fn feedback(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault>;

    /// The feedback of `number` as [`GitHub::feedback`] reads it, but with the pull request
    /// author's own items kept. The watch of a worker's pull request needs them: the worker posts
    /// as the author, and MCAO must tell its own posts from the reviewers'.
    fn feedback_all(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault>;

    /// Every check of `number`'s head, required or not. Empty when the pull request has none.
    fn checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<CheckDetail>, GitHubError>;

    /// The login of the account `gh` signs in as.
    fn viewer_login(&self) -> Result<String, GitHubError>;

    /// Merges `number` ONLY if its head is still `head_sha`; the host enforces it. A
    /// `Timeout` or `Failed` error may follow a merge that landed (see
    /// [`GitHubError::may_have_reached_host`]): read the pull request back, never call
    /// this again for the same approval.
    fn merge(
        &self,
        repo: &RepoRef,
        number: u64,
        head_sha: &str,
        method: MergeMethod,
    ) -> Result<(), GitHubError>;

    /// Opens a pull request for `request`. The caller reads it back with
    /// [`GitHub::find_by_branch`] and [`GitHub::view`]. A `Timeout` or `Failed` error may
    /// follow a pull request that was opened (see [`GitHubError::may_have_reached_host`]), so
    /// the branch is read back before any retry.
    fn create_pull_request(
        &self,
        repo: &RepoRef,
        request: &NewPullRequest<'_>,
    ) -> Result<(), GitHubError>;

    /// The reverts that `base` received at or after `since` (RFC 3339 UTC, to the second). See
    /// [`RevertScan`] for what is read and what bounds the read. A failed call fails the scan.
    fn recent_reverts(
        &self,
        repo: &RepoRef,
        base: &str,
        since: &str,
    ) -> Result<RevertScan, GitHubError>;
}

fn is_head_sha(value: &str) -> bool {
    value.len() == 40
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The `--repo` value: host-qualified, so `gh` never falls back to its own default host.
fn repo_arg(repo: &RepoRef) -> String {
    format!("github.com/{repo}")
}

/// `gh pr view`.
pub fn view_args(repo: &RepoRef, number: u64) -> Vec<String> {
    vec![
        "pr".into(),
        "view".into(),
        number.to_string(),
        "--repo".into(),
        repo_arg(repo),
        "--json".into(),
        wire::VIEW_FIELDS.into(),
    ]
}

/// `gh pr checks`, required checks only.
pub fn checks_args(repo: &RepoRef, number: u64) -> Vec<String> {
    vec![
        "pr".into(),
        "checks".into(),
        number.to_string(),
        "--repo".into(),
        repo_arg(repo),
        "--required".into(),
        "--json".into(),
        wire::CHECK_FIELDS.into(),
    ]
}

/// `gh pr list` for one head commit targeting `base`. The search matches the commit's text, so the
/// result is then checked for an exact head and base by [`parse_by_head_commit`]. A sha that is not
/// 40 lower-case hex, or a base that is not a safe branch name, is refused.
pub fn head_commit_args(
    repo: &RepoRef,
    sha: &str,
    base: &str,
) -> Result<Vec<String>, GitHubError> {
    if !is_head_sha(sha) || !is_safe_branch_name(base) {
        return Err(GitHubError::Failed("bad_argument"));
    }
    Ok(vec![
        "pr".into(),
        "list".into(),
        "--repo".into(),
        repo_arg(repo),
        "--state".into(),
        "open".into(),
        "--base".into(),
        base.to_owned(),
        "--search".into(),
        sha.to_owned(),
        "--limit".into(),
        "20".into(),
        "--json".into(),
        "number,headRefOid,baseRefName,isCrossRepository,isDraft".into(),
    ])
}

/// `gh pr checks`, every check whether it is required or not.
pub fn all_checks_args(repo: &RepoRef, number: u64) -> Vec<String> {
    vec![
        "pr".into(),
        "checks".into(),
        number.to_string(),
        "--repo".into(),
        repo_arg(repo),
        "--json".into(),
        wire::ALL_CHECK_FIELDS.into(),
    ]
}

/// `gh api graphql` for the login of the account `gh` signs in as. The query is fixed text.
pub fn viewer_args() -> Vec<String> {
    vec![
        "api".into(),
        "graphql".into(),
        "-f".into(),
        "query={ viewer { login } }".into(),
    ]
}

/// `gh pr list` for one head branch. A branch that is not a safe branch name is refused.
pub fn find_args(repo: &RepoRef, branch: &str) -> Result<Vec<String>, GitHubError> {
    if !is_safe_branch_name(branch) {
        return Err(GitHubError::Failed("bad_argument"));
    }
    Ok(vec![
        "pr".into(),
        "list".into(),
        "--repo".into(),
        repo_arg(repo),
        "--head".into(),
        branch.to_owned(),
        "--state".into(),
        "all".into(),
        "--limit".into(),
        "20".into(),
        "--json".into(),
        wire::LIST_FIELDS.into(),
    ])
}

/// `gh pr merge`, bound to the head commit. Never `--admin`, never `--auto`. A head that is
/// not 40 lower-case hex characters is refused.
pub fn merge_args(
    repo: &RepoRef,
    number: u64,
    head_sha: &str,
    method: MergeMethod,
) -> Result<Vec<String>, GitHubError> {
    if !is_head_sha(head_sha) {
        return Err(GitHubError::Failed("bad_argument"));
    }
    let flag = match method {
        MergeMethod::Merge => "--merge",
        MergeMethod::Squash => "--squash",
        MergeMethod::Rebase => "--rebase",
    };
    Ok(vec![
        "pr".into(),
        "merge".into(),
        number.to_string(),
        "--repo".into(),
        repo_arg(repo),
        "--match-head-commit".into(),
        head_sha.to_owned(),
        flag.into(),
    ])
}

/// `gh pr create` for a branch that already exists on the remote. The title and body each travel
/// as one argv value (`--title=`, `--body=`), never through a shell or a file. An unsafe branch,
/// an empty or over-long title with a control character, or a body over the evidence cap or with
/// a NUL is refused before anything runs.
pub fn create_args(
    repo: &RepoRef,
    request: &NewPullRequest<'_>,
) -> Result<Vec<String>, GitHubError> {
    let title_ok = !request.title.is_empty()
        && request.title.chars().count() <= MAX_TITLE_CHARS
        && !request.title.chars().any(char::is_control);
    let body_ok =
        request.body.len() <= crate::pr_evidence::MAX_PR_BODY_BYTES && !request.body.contains('\0');
    if !is_safe_branch_name(request.base)
        || !is_safe_branch_name(request.head)
        || !title_ok
        || !body_ok
    {
        return Err(GitHubError::Failed("bad_argument"));
    }
    Ok(vec![
        "pr".into(),
        "create".into(),
        "--repo".into(),
        repo_arg(repo),
        "--base".into(),
        request.base.to_owned(),
        "--head".into(),
        request.head.to_owned(),
        format!("--title={}", request.title),
        format!("--body={}", request.body),
    ])
}

/// Plain text from the remote: controls stripped, cut to `max` characters.
fn plain(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// Whether `url` is a pull request page on github.com for `number`, under `repo`'s owner. The
/// repository name is not compared: after a rename the host reports the canonical URL under the new
/// name. A caller that settles a pull request it created compares the name itself.
fn is_pull_request_url(url: &str, repo: &RepoRef, number: u64) -> bool {
    let Some(path) = url.strip_prefix("https://github.com/") else {
        return false;
    };
    let mut parts = path.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(owner), Some(name), Some("pull"), Some(found), None)
            if owner.eq_ignore_ascii_case(repo.owner())
                && !name.is_empty()
                && found == number.to_string()
    )
}

fn parse_json(stdout: &[u8]) -> Result<Value, GitHubError> {
    serde_json::from_slice(stdout).map_err(|_| GitHubError::Failed("bad_json"))
}

fn text_field<'a>(value: &'a Value, key: &str) -> Result<&'a str, GitHubError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or(GitHubError::Failed("bad_json"))
}

fn ref_field(value: &Value, key: &str) -> Result<String, GitHubError> {
    let text = text_field(value, key)?;
    if text.is_empty() || text.chars().count() > MAX_REF_CHARS || text.chars().any(char::is_control)
    {
        return Err(GitHubError::Failed("bad_json"));
    }
    Ok(text.to_owned())
}

fn parse_pr_state(text: &str) -> Result<PrState, GitHubError> {
    match text {
        wire::STATE_OPEN => Ok(PrState::Open),
        wire::STATE_MERGED => Ok(PrState::Merged),
        wire::STATE_CLOSED => Ok(PrState::Closed),
        _ => Err(GitHubError::Failed("unknown_state")),
    }
}

/// A GitHub timestamp: absent or `null` is `None`, and a string must be an RFC 3339 UTC time.
fn outcome_time(value: &Value, key: &str) -> Result<Option<String>, GitHubError> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if is_utc_timestamp(text) => Ok(Some(text.clone())),
        Some(_) => Err(GitHubError::Failed("bad_json")),
    }
}

/// Whether `text` is `YYYY-MM-DDTHH:MM:SSZ` with a real calendar date and clock time.
fn is_utc_timestamp(text: &str) -> bool {
    let shaped = text.len() == 20
        && text.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return false;
    }
    let field = |start: usize, end: usize| text[start..end].parse::<u32>().unwrap_or(u32::MAX);
    let (year, month, day) = (field(0, 4), field(5, 7), field(8, 10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month: u32 = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
        && field(11, 13) <= 23
        && field(14, 16) <= 59
        && field(17, 19) <= 59
}

/// Whether the pull request head lives in `repo` itself, not in a fork. Fails closed: a
/// missing `isCrossRepository` is an error; a missing head owner (a deleted fork) is a fork.
fn is_from_repo(item: &Value, repo: &RepoRef) -> Result<bool, GitHubError> {
    let cross = item
        .get("isCrossRepository")
        .and_then(Value::as_bool)
        .ok_or(GitHubError::Failed("bad_json"))?;
    let owner = item
        .get("headRepositoryOwner")
        .and_then(|owner| owner.get("login"))
        .and_then(Value::as_str);
    Ok(!cross && owner.is_some_and(|login| login.eq_ignore_ascii_case(repo.owner())))
}

/// Reads `gh pr view --json` output into a view with no checks. A different number than the
/// one asked for, an unknown state or a head that is not 40 hex characters is an error.
pub fn parse_view(
    stdout: &[u8],
    number: u64,
    repo: &RepoRef,
) -> Result<PullRequestView, GitHubError> {
    let value = parse_json(stdout)?;
    if value.get("number").and_then(Value::as_u64) != Some(number) {
        return Err(GitHubError::Failed("wrong_number"));
    }
    if !is_from_repo(&value, repo)? {
        return Err(GitHubError::Failed("cross_repo"));
    }
    let state = parse_pr_state(text_field(&value, "state")?)?;
    let head_sha = text_field(&value, "headRefOid")?;
    if !is_head_sha(head_sha) {
        return Err(GitHubError::Failed("bad_head_sha"));
    }
    let mergeable = match value.get("mergeable").and_then(Value::as_str) {
        Some(wire::MERGEABLE_YES) => Some(true),
        Some(wire::MERGEABLE_NO) => Some(false),
        _ => None,
    };
    let merge_sha = match value.get("mergeCommit").and_then(|c| c.get("oid")) {
        Some(Value::String(oid)) if is_head_sha(oid) => Some(oid.clone()),
        Some(Value::String(_)) => return Err(GitHubError::Failed("bad_head_sha")),
        _ => None,
    };
    let url = text_field(&value, "url")?;
    if !is_pull_request_url(url, repo, number) {
        return Err(GitHubError::Failed("bad_url"));
    }
    let merged_at = outcome_time(&value, "mergedAt")?.filter(|_| state == PrState::Merged);
    let closed_at = outcome_time(&value, "closedAt")?.filter(|_| state == PrState::Closed);
    let draft = value
        .get("isDraft")
        .and_then(Value::as_bool)
        .ok_or(GitHubError::Failed("bad_draft"))?;
    Ok(PullRequestView {
        number,
        url: url.to_owned(),
        state,
        head_branch: ref_field(&value, "headRefName")?,
        base_branch: ref_field(&value, "baseRefName")?,
        head_sha: head_sha.to_owned(),
        mergeable,
        title: plain(text_field(&value, "title")?, MAX_TITLE_CHARS),
        checks: Vec::new(),
        merge_sha,
        merged_at,
        closed_at,
        draft,
        // `is_from_repo` refused a fork above.
        same_repository: true,
    })
}

/// Reads `gh pr checks --required --json` output. More than [`MAX_CHECKS`] is an error
/// rather than a cut, because a cut could drop a red check. An unknown `bucket` is
/// `Unknown`; a skipped check is also `Unknown`, so it never counts as passed.
pub fn parse_checks(stdout: &[u8]) -> Result<Vec<CheckRun>, GitHubError> {
    let value = parse_json(stdout)?;
    let items = value.as_array().ok_or(GitHubError::Failed("bad_json"))?;
    if items.len() > MAX_CHECKS {
        return Err(GitHubError::Failed("too_many_checks"));
    }
    items
        .iter()
        .map(|item| {
            Ok(CheckRun {
                name: plain(text_field(item, "name")?, MAX_CHECK_NAME_CHARS),
                state: check_state(text_field(item, "bucket")?),
            })
        })
        .collect()
}

/// Reads `gh pr checks --json` output for every check. More than [`MAX_CHECK_DETAILS`] is an error
/// rather than a cut, because a cut could drop a red check. A link that is not `https` is dropped.
pub fn parse_check_details(stdout: &[u8]) -> Result<Vec<CheckDetail>, GitHubError> {
    let value = parse_json(stdout)?;
    let items = value.as_array().ok_or(GitHubError::Failed("bad_json"))?;
    if items.len() > MAX_CHECK_DETAILS {
        return Err(GitHubError::Failed("too_many_checks"));
    }
    items
        .iter()
        .map(|item| {
            Ok(CheckDetail {
                name: plain(text_field(item, "name")?, MAX_CHECK_NAME_CHARS),
                state: check_state(text_field(item, "bucket")?),
                link: link_of(item),
                workflow: optional_plain(item, "workflow", MAX_CHECK_NAME_CHARS),
            })
        })
        .collect()
}

/// The state a `gh` check bucket means. An unknown bucket, and a skipped check, are `Unknown`, so
/// neither counts as passed.
fn check_state(bucket: &str) -> CheckState {
    match bucket {
        wire::BUCKET_PASS => CheckState::Passed,
        wire::BUCKET_FAIL | wire::BUCKET_CANCEL => CheckState::Failed,
        wire::BUCKET_PENDING => CheckState::Pending,
        _ => CheckState::Unknown,
    }
}

fn link_of(item: &Value) -> Option<String> {
    item.get("link")
        .and_then(Value::as_str)
        .filter(|link| {
            link.starts_with("https://")
                && link.chars().count() <= MAX_LINK_CHARS
                && !link.chars().any(|c| c.is_whitespace() || c.is_control())
        })
        .map(str::to_owned)
}

fn optional_plain(item: &Value, key: &str, max: usize) -> Option<String> {
    item.get(key)
        .and_then(Value::as_str)
        .map(|text| plain(text, max))
        .filter(|text| !text.is_empty())
}

/// The login in `gh api graphql` output for `viewer { login }`. GitHub logins are at most 39
/// ASCII letters, digits, hyphens, and underscores (Enterprise Managed Users use underscores);
/// anything else is refused.
pub fn parse_viewer(stdout: &[u8]) -> Result<String, GitHubError> {
    let value = parse_json(stdout)?;
    let login = value["data"]["viewer"]["login"]
        .as_str()
        .ok_or(GitHubError::Failed("bad_json"))?;
    let shaped = !login.is_empty()
        && login.len() <= 39
        && login
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_');
    if !shaped {
        return Err(GitHubError::Failed("bad_json"));
    }
    Ok(login.to_owned())
}

/// The open pull request whose head commit is exactly `sha` and whose base branch is `base`: a ready one before
/// a draft, and the highest number within each. A fork's pull request has its head in another repository, so
/// it never matches.
pub fn parse_by_head_commit(
    stdout: &[u8],
    sha: &str,
    base: &str,
) -> Result<Option<u64>, GitHubError> {
    let value = parse_json(stdout)?;
    let items = value.as_array().ok_or(GitHubError::Failed("bad_json"))?;
    let mut best: Option<(bool, u64)> = None;
    for item in items {
        if item.get("isCrossRepository").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        if text_field(item, "headRefOid")? != sha {
            continue;
        }
        if text_field(item, "baseRefName")? != base {
            continue;
        }
        let draft = item
            .get("isDraft")
            .and_then(Value::as_bool)
            .ok_or(GitHubError::Failed("bad_draft"))?;
        let number = item
            .get("number")
            .and_then(Value::as_u64)
            .ok_or(GitHubError::Failed("bad_json"))?;
        best = best.max(Some((!draft, number)));
    }
    Ok(best.map(|(_, number)| number))
}

pub fn parse_found(stdout: &[u8], repo: &RepoRef) -> Result<Option<u64>, GitHubError> {
    let value = parse_json(stdout)?;
    let items = value.as_array().ok_or(GitHubError::Failed("bad_json"))?;
    let mut best: Option<(bool, u64)> = None;
    for item in items {
        if !is_from_repo(item, repo)? {
            continue;
        }
        let number = item
            .get("number")
            .and_then(Value::as_u64)
            .ok_or(GitHubError::Failed("bad_json"))?;
        let open = parse_pr_state(text_field(item, "state")?)? == PrState::Open;
        if best.is_none_or(|current| (open, number) > current) {
            best = Some((open, number));
        }
    }
    Ok(best.map(|(_, number)| number))
}

/// The environment `gh` gets: the baseline allowlist plus `GH_CONFIG_DIR` (matching the worker
/// push guard, so daemon lookups see the same `gh` configuration directory the worker used).
/// `GH_TOKEN`, `GITHUB_TOKEN` and `GH_HOST` are not forwarded, and neither is the user's
/// `AGENT_ORCH_ENV_PASSTHROUGH` list (it also reaches agents). `gh` reads its own stored
/// sign-in.
pub fn gh_env_policy() -> EnvPolicy {
    EnvPolicy::with_names(["GH_CONFIG_DIR"])
}

/// What the `gh` child gets: the allowed environment plus the fixed additions, and a working
/// directory. Pure, so a test can assert it.
struct ChildParts {
    env: Vec<(OsString, OsString)>,
    cwd: PathBuf,
}

/// The working directory is the user's home when it is an existing directory (`gh` reads its
/// own config from there anyway and a home is not world-writable), else the temp directory;
/// never the repository, so a `gh` config file in the checkout is never read.
fn child_command_parts<I>(policy: &EnvPolicy, parent: I, home: Option<OsString>) -> ChildParts
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let mut env = policy.filter(parent);
    env.extend(
        wire::CHILD_ENV
            .iter()
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
    );
    let cwd = home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute() && path.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    ChildParts { env, cwd }
}

struct Finished {
    success: bool,
    stdout: Vec<u8>,
    /// Lower case, for matching only. Never logged or returned.
    stderr: String,
}

fn gh_error(error: RunError) -> GitHubError {
    match error {
        RunError::Spawn(error) if error.kind() == std::io::ErrorKind::NotFound => {
            GitHubError::NotAvailable
        }
        RunError::Spawn(_) => GitHubError::Failed("spawn"),
        RunError::Timeout => GitHubError::Timeout,
        RunError::Failed(code) => GitHubError::Failed(code),
    }
}

/// The real implementation: the user's `gh` as a child process.
pub struct GhCli {
    program: PathBuf,
    env: EnvPolicy,
    /// One `gh` at a time, so a slow host cannot start a thread storm.
    gate: Mutex<()>,
    view_timeout: Duration,
    merge_timeout: Duration,
    max_stdout: usize,
}

impl GhCli {
    /// `gh` from `PATH`, or the program named by `AGENT_ORCH_GH_PROGRAM`.
    pub fn from_env() -> Self {
        let program = std::env::var_os(GH_PROGRAM_VARIABLE)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from("gh"));
        Self::with_program(PathBuf::from(program))
    }

    pub fn with_program(program: PathBuf) -> Self {
        Self::with_limits(program, VIEW_TIMEOUT, MERGE_TIMEOUT, MAX_STDOUT_BYTES)
    }

    /// As [`GhCli::with_program`] with the time and output limits chosen by the caller (tests).
    pub fn with_limits(
        program: PathBuf,
        view_timeout: Duration,
        merge_timeout: Duration,
        max_stdout: usize,
    ) -> Self {
        Self {
            program,
            env: gh_env_policy(),
            gate: Mutex::new(()),
            view_timeout,
            merge_timeout,
            max_stdout,
        }
    }

    /// The only place that starts a process. Argv array, no shell, no stdin, allowlisted
    /// environment, bounded time and output; the child is killed and reaped on timeout.
    fn run_gh(&self, args: &[String], timeout: Duration) -> Result<Finished, GitHubError> {
        let _one_at_a_time = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        let parts = child_command_parts(
            &self.env,
            std::env::vars_os(),
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
        );
        let mut command = Command::new(&self.program);
        command
            .env_clear()
            .envs(parts.env)
            .args(args)
            .current_dir(parts.cwd);
        let output = run_bounded(&mut command, timeout, self.max_stdout).map_err(gh_error)?;
        Ok(Finished {
            success: output.status.success(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).to_lowercase(),
        })
    }

    /// The required checks. `gh pr checks` exits non-zero for pending or failing checks
    /// while still printing JSON, so parseable output wins over the exit status.
    fn required_checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<CheckRun>, GitHubError> {
        match self.check_listing(&checks_args(repo, number), wire::NO_REQUIRED_CHECKS)? {
            Some(stdout) => parse_checks(&stdout),
            None => Ok(Vec::new()),
        }
    }

    /// The stdout of a `gh pr checks` read, or `None` when `none_text` says there are no checks.
    /// Parseable output wins over the exit status, because `gh` exits non-zero for pending or
    /// failing checks while it still prints them.
    fn check_listing(
        &self,
        args: &[String],
        none_text: &str,
    ) -> Result<Option<Vec<u8>>, GitHubError> {
        let done = self.run_gh(args, self.view_timeout)?;
        if !done.stdout.is_empty() {
            return Ok(Some(done.stdout));
        }
        if done.stderr.contains(none_text) {
            return Ok(None);
        }
        if done.success {
            return Err(GitHubError::Failed("bad_json"));
        }
        Err(wire::classify(&done.stderr))
    }
}

impl GitHub for GhCli {
    fn repo_of(&self, repository: &Repository) -> Result<RepoRef, GitHubError> {
        let url = git(
            "read origin url",
            repository.path(),
            ["remote", "get-url", "origin"],
        )
        .map_err(|_| GitHubError::Failed("no_remote"))?;
        RepoRef::from_remote_url(&url).ok_or(GitHubError::Failed("not_github"))
    }

    fn find_by_branch(&self, repo: &RepoRef, branch: &str) -> Result<Option<u64>, GitHubError> {
        let done = self.run_gh(&find_args(repo, branch)?, self.view_timeout)?;
        if !done.success {
            return Err(wire::classify(&done.stderr));
        }
        parse_found(&done.stdout, repo)
    }

    fn find_by_branch_at_base(
        &self, repo: &RepoRef, branch: &str, base: &str,
    ) -> Result<Option<u64>, GitHubError> {
        if !is_safe_branch_name(base) {
            return Err(GitHubError::Failed("bad_argument"));
        }
        let mut args = find_args(repo, branch)?;
        args.extend(["--base".to_owned(), base.to_owned()]);
        let done = self.run_gh(&args, self.view_timeout)?;
        if !done.success {
            return Err(wire::classify(&done.stderr));
        }
        parse_found(&done.stdout, repo)
    }

    fn find_by_head_commit(
        &self,
        repo: &RepoRef,
        sha: &str,
        base: &str,
    ) -> Result<Option<u64>, GitHubError> {
        let done = self.run_gh(&head_commit_args(repo, sha, base)?, self.view_timeout)?;
        if !done.success {
            return Err(wire::classify(&done.stderr));
        }
        parse_by_head_commit(&done.stdout, sha, base)
    }

    fn view(&self, repo: &RepoRef, number: u64) -> Result<PullRequestView, GitHubError> {
        let done = self.run_gh(&view_args(repo, number), self.view_timeout)?;
        if !done.success {
            return Err(wire::classify(&done.stderr));
        }
        let mut view = parse_view(&done.stdout, number, repo)?;
        match self.required_checks(repo, number) {
            Ok(checks) => view.checks = checks,
            // Could not learn the required set: say so with no checks and no mergeable
            // answer, which the merge rule refuses. Never assume there are none.
            Err(GitHubError::Failed(_)) => {
                view.mergeable = None;
                view.checks = Vec::new();
            }
            Err(other) => return Err(other),
        }
        Ok(view)
    }

    fn feedback(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
        feedback::read(self, repo, number)
    }

    fn feedback_all(&self, repo: &RepoRef, number: u64) -> Result<Feedback, FeedbackFault> {
        feedback::read_all(self, repo, number)
    }

    fn checks(&self, repo: &RepoRef, number: u64) -> Result<Vec<CheckDetail>, GitHubError> {
        match self.check_listing(&all_checks_args(repo, number), wire::NO_CHECKS)? {
            Some(stdout) => parse_check_details(&stdout),
            None => Ok(Vec::new()),
        }
    }

    fn viewer_login(&self) -> Result<String, GitHubError> {
        let done = self.run_gh(&viewer_args(), self.view_timeout)?;
        if !done.success {
            return Err(wire::classify(&done.stderr));
        }
        parse_viewer(&done.stdout)
    }

    fn recent_reverts(
        &self,
        repo: &RepoRef,
        base: &str,
        since: &str,
    ) -> Result<RevertScan, GitHubError> {
        revert_scan::read(self, repo, base, since)
    }

    fn merge(
        &self,
        repo: &RepoRef,
        number: u64,
        head_sha: &str,
        method: MergeMethod,
    ) -> Result<(), GitHubError> {
        let args = merge_args(repo, number, head_sha, method)?;
        let done = self.run_gh(&args, self.merge_timeout)?;
        if done.success {
            Ok(())
        } else {
            Err(wire::classify(&done.stderr))
        }
    }

    fn create_pull_request(
        &self,
        repo: &RepoRef,
        request: &NewPullRequest<'_>,
    ) -> Result<(), GitHubError> {
        let done = self.run_gh(&create_args(repo, request)?, self.merge_timeout)?;
        if done.success {
            Ok(())
        } else {
            Err(wire::classify(&done.stderr))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn repo() -> RepoRef {
        RepoRef::parse("octo", "demo").unwrap()
    }

    fn view_json(state: &str, mergeable: &str, merge_commit: &str) -> String {
        format!(
            r#"{{"number":7,"state":"{state}","headRefName":"moa/fix","baseRefName":"main",
            "headRefOid":"{SHA}","mergeable":"{mergeable}","title":"Fix it","url":"https://github.com/octo/demo/pull/7","isDraft":false,
            "mergeCommit":{merge_commit},
            "isCrossRepository":false,"headRepositoryOwner":{{"login":"octo"}}}}"#
        )
    }

    #[test]
    fn github_view_reads_whether_the_pull_request_is_a_draft() {
        let ready = view_json("OPEN", "MERGEABLE", "null");
        assert!(!parse_view(ready.as_bytes(), 7, &repo()).unwrap().draft);
        let draft = ready.replace(r#""isDraft":false"#, r#""isDraft":true"#);
        assert!(parse_view(draft.as_bytes(), 7, &repo()).unwrap().draft);
        let missing = ready.replace(r#""isDraft":false,"#, "");
        assert_eq!(
            parse_view(missing.as_bytes(), 7, &repo()),
            Err(GitHubError::Failed("bad_draft"))
        );
    }

    #[test]
    fn github_repo_ref_reads_the_forms_origin_urls_take() {
        let expected = Some(repo());
        for url in [
            "https://github.com/octo/demo",
            "https://github.com/octo/demo.git",
            "https://github.com/octo/demo/",
            "https://x-access-token:ghp_secret@github.com/octo/demo.git",
            "https://user@github.com/octo/demo.git",
            "ssh://git@github.com/octo/demo.git",
            "git@github.com:octo/demo.git",
            "github.com:octo/demo",
            "https://GitHub.com/octo/demo",
        ] {
            assert_eq!(RepoRef::from_remote_url(url), expected, "{url}");
        }
    }

    #[test]
    fn github_repo_ref_refuses_other_hosts_and_odd_paths() {
        for url in [
            "https://gitlab.com/octo/demo",
            "https://github.com.evil.example/octo/demo",
            "https://evilgithub.com/octo/demo",
            "https://github.com@evil.example/octo/demo",
            "http://github.com/octo/demo",
            "git://github.com/octo/demo",
            "https://github.com/octo",
            "https://github.com/octo/demo/extra",
            "https://github.com/-flag/demo",
            "https://github.com/octo/..",
            "https://github.com/oc to/demo",
            "/home/user/demo",
            "C:\\work\\demo",
            "",
        ] {
            assert_eq!(RepoRef::from_remote_url(url), None, "{url}");
        }
    }

    #[test]
    fn github_repo_ref_display_never_holds_userinfo() {
        let parsed =
            RepoRef::from_remote_url("https://tok:secret@github.com/octo/demo.git").unwrap();
        assert_eq!(parsed.to_string(), "octo/demo");
        assert!(!format!("{parsed:?}").contains("secret"));
    }

    #[test]
    fn github_merge_argv_binds_the_head_and_never_admin_or_auto() {
        let args = merge_args(&repo(), 7, SHA, MergeMethod::Squash).unwrap();
        assert_eq!(
            args,
            [
                "pr",
                "merge",
                "7",
                "--repo",
                "github.com/octo/demo",
                "--match-head-commit",
                SHA,
                "--squash"
            ]
        );
        for method in [MergeMethod::Merge, MergeMethod::Squash, MergeMethod::Rebase] {
            let args = merge_args(&repo(), 7, SHA, method).unwrap();
            assert!(!args.iter().any(|a| a == "--admin" || a == "--auto"));
            assert!(args.iter().any(|a| a == "--match-head-commit"));
        }
        assert!(merge_args(&repo(), 7, SHA, MergeMethod::Merge)
            .unwrap()
            .contains(&"--merge".to_owned()));
        assert!(merge_args(&repo(), 7, SHA, MergeMethod::Rebase)
            .unwrap()
            .contains(&"--rebase".to_owned()));
    }

    #[test]
    fn github_merge_argv_refuses_a_head_that_is_not_40_lower_hex() {
        let long = format!("{SHA}0");
        let upper = SHA.to_uppercase();
        for bad in [
            "",
            &SHA[..39],
            long.as_str(),
            upper.as_str(),
            "--admin",
            "-0123456789abcdef0123456789abcdef0123456",
        ] {
            assert_eq!(
                merge_args(&repo(), 7, bad, MergeMethod::Squash),
                Err(GitHubError::Failed("bad_argument")),
                "{bad}"
            );
        }
    }

    #[test]
    fn github_find_argv_refuses_an_option_like_or_unsafe_branch() {
        for bad in ["", "-x", "--head", "a b", "a;b", "a..b", "x/-y", "HEAD"] {
            assert_eq!(
                find_args(&repo(), bad),
                Err(GitHubError::Failed("bad_argument")),
                "{bad}"
            );
        }
        let args = find_args(&repo(), "moa/fix-1").unwrap();
        assert!(args
            .windows(2)
            .any(|w| w == ["--head", "moa/fix-1"].as_slice()));
    }

    #[test]
    fn github_argv_values_that_are_not_listed_flags_never_start_with_a_dash() {
        let flags = [
            "--repo",
            "--json",
            "--required",
            "--head",
            "--state",
            "--limit",
            "--match-head-commit",
            "--squash",
        ];
        let mut all = vec![view_args(&repo(), 7), checks_args(&repo(), 7)];
        all.push(find_args(&repo(), "moa/x").unwrap());
        all.push(merge_args(&repo(), 7, SHA, MergeMethod::Squash).unwrap());
        for args in all {
            for arg in args.iter().filter(|a| a.starts_with('-')) {
                assert!(flags.contains(&arg.as_str()), "{arg}");
            }
        }
    }

    #[test]
    fn github_view_and_checks_argv_name_the_wire_fields() {
        let view = view_args(&repo(), 7);
        assert_eq!(
            view[..5],
            ["pr", "view", "7", "--repo", "github.com/octo/demo"]
        );
        assert!(view.last().unwrap().contains("headRefOid"));
        assert!(view.last().unwrap().contains("isDraft"));
        assert!(view.last().unwrap().contains("isCrossRepository"));
        assert!(view.last().unwrap().contains("headRepositoryOwner"));
        assert!(view.last().unwrap().ends_with(",mergedAt,closedAt"));
        let checks = checks_args(&repo(), 7);
        assert!(checks.contains(&"--required".to_owned()));
        assert_eq!(checks.last().unwrap(), "name,bucket");
        let found = find_args(&repo(), "moa/x").unwrap();
        assert!(found.last().unwrap().contains("isCrossRepository"));
        assert!(found.last().unwrap().contains("headRepositoryOwner"));
        for args in [view, checks, found] {
            assert!(args
                .windows(2)
                .any(|w| w == ["--repo", "github.com/octo/demo"].as_slice()));
        }
    }

    #[test]
    fn github_parse_view_reads_an_open_pull_request() {
        let json = view_json("OPEN", "MERGEABLE", "null");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.state, PrState::Open);
        assert_eq!(view.head_sha, SHA);
        assert_eq!(view.mergeable, Some(true));
        assert_eq!(view.head_branch, "moa/fix");
        assert_eq!(view.base_branch, "main");
        assert_eq!(view.merge_sha, None);
        assert!(view.checks.is_empty());
    }

    #[test]
    fn github_create_argv_passes_each_value_as_one_argument() {
        let request = NewPullRequest {
            base: "main",
            head: "cloud-review/run_1-a1",
            title: "Add the export",
            body: "- item\n\nsome body",
        };
        assert_eq!(
            create_args(&repo(), &request).unwrap(),
            [
                "pr",
                "create",
                "--repo",
                "github.com/octo/demo",
                "--base",
                "main",
                "--head",
                "cloud-review/run_1-a1",
                "--title=Add the export",
                "--body=- item\n\nsome body",
            ]
        );
    }

    #[test]
    fn github_create_argv_refuses_an_option_like_branch_or_a_bad_title_or_body() {
        let good = NewPullRequest {
            base: "main",
            head: "moa/x",
            title: "Fix",
            body: "ok",
        };
        let refused = |request: NewPullRequest<'_>| create_args(&repo(), &request);
        let bad = || Err::<Vec<String>, _>(GitHubError::Failed("bad_argument"));
        assert_eq!(
            refused(NewPullRequest {
                base: "-rf",
                ..good
            }),
            bad()
        );
        assert_eq!(
            refused(NewPullRequest {
                head: "--admin",
                ..good
            }),
            bad()
        );
        assert_eq!(refused(NewPullRequest { title: "", ..good }), bad());
        assert_eq!(
            refused(NewPullRequest {
                title: "a\nb",
                ..good
            }),
            bad()
        );
        assert_eq!(
            refused(NewPullRequest {
                body: "a\0b",
                ..good
            }),
            bad()
        );
        let too_long = "x".repeat(crate::pr_evidence::MAX_PR_BODY_BYTES + 1);
        assert_eq!(
            refused(NewPullRequest {
                body: &too_long,
                ..good
            }),
            bad()
        );
    }

    #[test]
    fn github_create_argv_never_asks_for_a_draft_or_an_admin_or_auto_merge() {
        let request = NewPullRequest {
            base: "main",
            head: "moa/x",
            title: "Fix",
            body: "ok",
        };
        let args = create_args(&repo(), &request).unwrap();
        for forbidden in ["--draft", "--admin", "--auto"] {
            assert!(!args.iter().any(|arg| arg == forbidden));
        }
    }

    #[test]
    fn github_parse_view_keeps_the_url_the_host_reports() {
        let json = view_json("OPEN", "MERGEABLE", "null");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.url, "https://github.com/octo/demo/pull/7");
    }

    #[test]
    fn github_parse_view_accepts_the_canonical_url_after_a_rename() {
        let json = view_json("OPEN", "MERGEABLE", "null").replace("octo/demo", "octo/renamed");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.url, "https://github.com/octo/renamed/pull/7");
    }

    #[test]
    fn github_parse_view_refuses_a_url_that_is_not_its_own_page() {
        let json = view_json("OPEN", "MERGEABLE", "null").replace("/pull/7", "/pull/8");
        assert_eq!(
            parse_view(json.as_bytes(), 7, &repo()).err(),
            Some(GitHubError::Failed("bad_url"))
        );
    }

    #[test]
    fn github_parse_view_maps_states_mergeable_and_merge_commit() {
        let json = view_json("CLOSED", "CONFLICTING", "null");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!((view.state, view.mergeable), (PrState::Closed, Some(false)));
        let json = view_json("OPEN", "UNKNOWN", "null");
        assert_eq!(
            parse_view(json.as_bytes(), 7, &repo()).unwrap().mergeable,
            None
        );
        let merged = format!(r#"{{"oid":"{SHA}"}}"#);
        let json = view_json("MERGED", "UNKNOWN", &merged);
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.state, PrState::Merged);
        assert_eq!(view.merge_sha.as_deref(), Some(SHA));
    }

    #[test]
    fn merged_fixture_records_merged_at_and_no_closed_at() {
        // Synthetic values in the `gh pr view --json` shape, not a live GitHub response.
        let json = include_str!("../tests/fixtures/pr_view/merged.json");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.state, PrState::Merged);
        assert_eq!(view.merged_at.as_deref(), Some("2026-11-28T10:00:00Z"));
        assert_eq!(view.closed_at, None);
    }

    #[test]
    fn closed_unmerged_fixture_records_closed_at_and_no_merged_at() {
        // Synthetic values in the `gh pr view --json` shape, not a live GitHub response.
        let json = include_str!("../tests/fixtures/pr_view/closed_unmerged.json");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.state, PrState::Closed);
        assert_eq!(view.closed_at.as_deref(), Some("2026-11-27T09:30:00Z"));
        assert_eq!(view.merged_at, None);
    }

    #[test]
    fn github_parse_view_leaves_both_outcome_times_empty_while_open() {
        let json = view_json("OPEN", "MERGEABLE", "null");
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!((view.merged_at, view.closed_at), (None, None));
    }

    #[test]
    fn github_parse_view_refuses_an_outcome_time_that_is_not_rfc3339_utc() {
        let merged = include_str!("../tests/fixtures/pr_view/merged.json");
        for bad in [
            r#""2026-11-28T10:00:00+01:00""#,
            r#""2026-11-28 10:00:00Z""#,
            r#""2026-02-30T10:00:00Z""#,
            "5",
        ] {
            let json = merged.replace(
                r#""mergedAt": "2026-11-28T10:00:00Z""#,
                &format!(r#""mergedAt": {bad}"#),
            );
            assert_eq!(
                parse_view(json.as_bytes(), 7, &repo()).err(),
                Some(GitHubError::Failed("bad_json")),
                "{bad}"
            );
        }
    }

    #[test]
    fn github_parse_view_refuses_what_it_cannot_place() {
        let unknown = view_json("DRAFTISH", "MERGEABLE", "null");
        assert_eq!(
            parse_view(unknown.as_bytes(), 7, &repo()),
            Err(GitHubError::Failed("unknown_state"))
        );
        let ok = view_json("OPEN", "MERGEABLE", "null");
        assert_eq!(
            parse_view(ok.as_bytes(), 8, &repo()),
            Err(GitHubError::Failed("wrong_number"))
        );
        let short = ok.replace(SHA, "abc");
        assert_eq!(
            parse_view(short.as_bytes(), 7, &repo()),
            Err(GitHubError::Failed("bad_head_sha"))
        );
        let upper = ok.replace(SHA, &SHA.to_uppercase());
        assert_eq!(
            parse_view(upper.as_bytes(), 7, &repo()),
            Err(GitHubError::Failed("bad_head_sha"))
        );
        for junk in ["", "[]", "{", "null", r#"{"number":7}"#] {
            assert!(parse_view(junk.as_bytes(), 7, &repo()).is_err(), "{junk}");
        }
    }

    #[test]
    fn github_parse_view_strips_controls_and_caps_the_title() {
        let long = "t".repeat(500);
        let json = view_json("OPEN", "MERGEABLE", "null")
            .replace("Fix it", &format!("a\\u001b[31mb\\n{long}"));
        let view = parse_view(json.as_bytes(), 7, &repo()).unwrap();
        assert_eq!(view.title.chars().count(), MAX_TITLE_CHARS);
        assert!(view.title.starts_with("a[31mb"));
        assert!(!view.title.chars().any(char::is_control));
    }

    #[test]
    fn github_parse_checks_maps_buckets_and_never_passes_the_unknown() {
        let json = r#"[{"name":"a","bucket":"pass"},{"name":"b","bucket":"fail"},
            {"name":"c","bucket":"cancel"},{"name":"d","bucket":"pending"},
            {"name":"e","bucket":"skipping"},{"name":"f","bucket":"novel"}]"#;
        let states: Vec<_> = parse_checks(json.as_bytes())
            .unwrap()
            .into_iter()
            .map(|check| check.state)
            .collect();
        assert_eq!(
            states,
            [
                CheckState::Passed,
                CheckState::Failed,
                CheckState::Failed,
                CheckState::Pending,
                CheckState::Unknown,
                CheckState::Unknown
            ]
        );
    }

    #[test]
    fn github_parse_checks_refuses_too_many_and_garbage() {
        let one = r#"{"name":"a","bucket":"pass"}"#;
        let ok = format!("[{}]", vec![one; MAX_CHECKS].join(","));
        assert_eq!(parse_checks(ok.as_bytes()).unwrap().len(), MAX_CHECKS);
        let over = format!("[{}]", vec![one; MAX_CHECKS + 1].join(","));
        assert_eq!(
            parse_checks(over.as_bytes()),
            Err(GitHubError::Failed("too_many_checks"))
        );
        assert_eq!(parse_checks(b"[]").unwrap(), Vec::new());
        for junk in ["", "{}", r#"[{"name":"a"}]"#, r#"[{"bucket":"pass"}]"#] {
            assert!(parse_checks(junk.as_bytes()).is_err(), "{junk}");
        }
    }

    #[test]
    fn github_parse_checks_caps_and_cleans_names() {
        let name = format!("x\\u0007{}", "n".repeat(300));
        let json = format!(r#"[{{"name":"{name}","bucket":"pass"}}]"#);
        let checks = parse_checks(json.as_bytes()).unwrap();
        assert_eq!(checks[0].name.chars().count(), MAX_CHECK_NAME_CHARS);
        assert!(!checks[0].name.chars().any(char::is_control));
    }

    #[test]
    fn github_all_checks_argv_read_every_check_with_its_link_and_workflow() {
        let args = all_checks_args(&repo(), 7);
        assert_eq!(
            args[..5],
            ["pr", "checks", "7", "--repo", "github.com/octo/demo"]
        );
        assert!(!args.contains(&"--required".to_owned()));
        assert_eq!(args.last().unwrap(), "name,bucket,link,workflow");
    }

    #[test]
    fn github_parse_check_details_keeps_each_check_link_and_workflow() {
        let json = r#"[{"name":"ci / test","bucket":"fail","link":"https://github.com/o/r/actions/runs/1/job/2","workflow":"CI"},
            {"name":"lint","bucket":"pending","link":"","workflow":""},
            {"name":"legacy","bucket":"pass","link":"http://example.test/x"}]"#;
        let checks = parse_check_details(json.as_bytes()).unwrap();
        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0].state, CheckState::Failed);
        assert_eq!(
            checks[0].link.as_deref(),
            Some("https://github.com/o/r/actions/runs/1/job/2")
        );
        assert_eq!(checks[0].workflow.as_deref(), Some("CI"));
        assert_eq!(checks[1].link, None, "an empty link is no link");
        assert_eq!(checks[1].workflow, None, "an empty workflow is no workflow");
        assert_eq!(checks[2].link, None, "a link that is not https is dropped");
    }

    #[test]
    fn github_parse_check_details_maps_buckets_like_the_required_checks() {
        let json = r#"[{"name":"a","bucket":"pass"},{"name":"b","bucket":"fail"},
            {"name":"c","bucket":"cancel"},{"name":"d","bucket":"pending"},
            {"name":"e","bucket":"skipping"},{"name":"f","bucket":"novel"}]"#;
        let states: Vec<_> = parse_check_details(json.as_bytes())
            .unwrap()
            .into_iter()
            .map(|check| check.state)
            .collect();
        assert_eq!(
            states,
            [
                CheckState::Passed,
                CheckState::Failed,
                CheckState::Failed,
                CheckState::Pending,
                CheckState::Unknown,
                CheckState::Unknown
            ]
        );
    }

    #[test]
    fn github_parse_check_details_refuses_too_many_checks_rather_than_cutting_them() {
        let one = r#"{"name":"a","bucket":"pass"}"#;
        let over = format!("[{}]", vec![one; MAX_CHECK_DETAILS + 1].join(","));
        assert_eq!(
            parse_check_details(over.as_bytes()),
            Err(GitHubError::Failed("too_many_checks"))
        );
        assert_eq!(parse_check_details(b"[]").unwrap(), Vec::new());
        assert!(parse_check_details(br#"[{"bucket":"pass"}]"#).is_err());
    }

    #[test]
    fn github_viewer_argv_asks_only_for_the_login() {
        let args = viewer_args();
        assert_eq!(args[..2], ["api", "graphql"]);
        assert_eq!(args.last().unwrap(), "query={ viewer { login } }");
    }

    #[test]
    fn github_parse_viewer_reads_the_login_and_refuses_anything_else() {
        assert_eq!(
            parse_viewer(br#"{"data":{"viewer":{"login":"octo-cat"}}}"#).unwrap(),
            "octo-cat"
        );
        assert_eq!(
            parse_viewer(br#"{"data":{"viewer":{"login":"j_doe_corp"}}}"#).unwrap(),
            "j_doe_corp"
        );
        for junk in [
            r#"{"data":{"viewer":{"login":""}}}"#,
            r#"{"data":{"viewer":{"login":"bad login"}}}"#,
            r#"{"data":{"viewer":{"login":"x\u0007"}}}"#,
            r#"{"data":{"viewer":null}}"#,
            r#"{"errors":[{"message":"nope"}]}"#,
        ] {
            assert!(parse_viewer(junk.as_bytes()).is_err(), "{junk}");
        }
    }

    fn list_item(number: u64, state: &str) -> String {
        format!(
            r#"{{"number":{number},"state":"{state}","isCrossRepository":false,
            "headRepositoryOwner":{{"login":"octo"}}}}"#
        )
    }

    fn fork_item(number: u64, state: &str) -> String {
        format!(
            r#"{{"number":{number},"state":"{state}","isCrossRepository":true,
            "headRepositoryOwner":{{"login":"stranger"}}}}"#
        )
    }

    fn list(items: &[String]) -> String {
        format!("[{}]", items.join(","))
    }

    #[test]
    fn github_parse_found_prefers_open_then_highest_number() {
        let json = list(&[
            list_item(3, "MERGED"),
            list_item(9, "CLOSED"),
            list_item(5, "OPEN"),
            list_item(4, "OPEN"),
        ]);
        assert_eq!(parse_found(json.as_bytes(), &repo()), Ok(Some(5)));
        let closed = list(&[list_item(3, "MERGED"), list_item(9, "CLOSED")]);
        assert_eq!(parse_found(closed.as_bytes(), &repo()), Ok(Some(9)));
        assert_eq!(parse_found(b"[]", &repo()), Ok(None));
        assert!(parse_found(b"{}", &repo()).is_err());
        let odd = list(&[list_item(1, "ODD")]);
        assert!(parse_found(odd.as_bytes(), &repo()).is_err());
        // A list entry without the fork fields fails closed.
        assert!(parse_found(br#"[{"number":1,"state":"OPEN"}]"#, &repo()).is_err());
    }

    #[test]
    fn github_a_pull_request_from_a_fork_is_never_found_or_viewed() {
        // The fork's pull request has the higher number and is open: it is still skipped.
        let json = list(&[
            fork_item(12, "OPEN"),
            list_item(5, "OPEN"),
            fork_item(13, "OPEN"),
        ]);
        assert_eq!(parse_found(json.as_bytes(), &repo()), Ok(Some(5)));
        let only_forks = list(&[fork_item(12, "OPEN")]);
        assert_eq!(parse_found(only_forks.as_bytes(), &repo()), Ok(None));
        // Same owner name but flagged cross-repository, and a different owner not flagged.
        let flagged = list(&[list_item(5, "OPEN")]).replace("false", "true");
        assert_eq!(parse_found(flagged.as_bytes(), &repo()), Ok(None));
        let other_owner = list(&[list_item(5, "OPEN")]).replace("octo", "stranger");
        assert_eq!(parse_found(other_owner.as_bytes(), &repo()), Ok(None));
        // A deleted fork has no head owner.
        let deleted = list(&[list_item(5, "OPEN")]).replace(
            r#""headRepositoryOwner":{"login":"octo"}"#,
            r#""headRepositoryOwner":null"#,
        );
        assert_eq!(parse_found(deleted.as_bytes(), &repo()), Ok(None));

        let view = view_json("OPEN", "MERGEABLE", "null");
        let flagged = view.replace("false", "true");
        let other_owner = view.replace(r#""login":"octo""#, r#""login":"stranger""#);
        for bad in [flagged, other_owner] {
            assert_eq!(
                parse_view(bad.as_bytes(), 7, &repo()),
                Err(GitHubError::Failed("cross_repo"))
            );
        }
        assert!(!GitHubError::Failed("cross_repo").may_have_reached_host());
    }

    #[test]
    fn github_stderr_maps_to_fixed_errors_in_priority_order() {
        use GitHubError as E;
        for (text, expected) in [
            (
                "pull request #7: head branch was modified. review and try again. (http 405)",
                E::HeadMoved,
            ),
            (
                "you are not logged in to any github hosts. run gh auth login",
                E::NotSignedIn,
            ),
            ("http 401: bad credentials", E::NotSignedIn),
            ("could not resolve host: github.com", E::Failed("network")),
            (
                "graphql: could not resolve to a repository with the name 'o/n'",
                E::NotFound,
            ),
            ("http 404: not found", E::NotFound),
            ("api rate limit exceeded", E::RateLimited),
            (
                "pull request is not mergeable: the merge commit cannot be cleanly created",
                E::NotMergeable,
            ),
            (
                "required status check \"build\" is expected",
                E::NotMergeable,
            ),
            ("http 405: method not allowed", E::NotMergeable),
            ("something new and strange", E::Failed("gh_failed")),
            ("", E::Failed("gh_failed")),
        ] {
            assert_eq!(wire::classify(text), expected, "{text}");
        }
    }

    #[test]
    fn github_errors_say_whether_a_request_may_have_landed() {
        assert!(GitHubError::Timeout.may_have_reached_host());
        assert!(GitHubError::Failed("gh_failed").may_have_reached_host());
        assert!(GitHubError::Failed("network").may_have_reached_host());
        for before in [
            GitHubError::NotAvailable,
            GitHubError::NotSignedIn,
            GitHubError::NotFound,
            GitHubError::HeadMoved,
            GitHubError::NotMergeable,
            GitHubError::RateLimited,
            GitHubError::Failed("bad_argument"),
            GitHubError::Failed("spawn"),
        ] {
            assert!(!before.may_have_reached_host(), "{before:?}");
        }
    }

    #[test]
    fn github_error_text_is_fixed() {
        assert_eq!(
            GitHubError::Failed("gh_failed").to_string(),
            "github call failed: gh_failed"
        );
        assert_eq!(GitHubError::NotSignedIn.to_string(), "gh is not signed in");
    }

    #[test]
    fn github_env_policy_allows_no_token_or_host_name() {
        let policy = gh_env_policy();
        for name in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GH_HOST",
            "AGENT_ORCH_ENV_PASSTHROUGH",
            "AGENT_ORCH_GH_PROGRAM",
            "ANTHROPIC_API_KEY",
        ] {
            assert!(!policy.allows(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "XDG_CONFIG_HOME", "HTTPS_PROXY", "GH_CONFIG_DIR"] {
            assert!(policy.allows(OsStr::new(name)), "{name}");
        }
        for (name, _) in wire::CHILD_ENV {
            assert!(!name.contains("TOKEN"));
        }
    }

    #[test]
    fn github_child_command_parts_carry_no_token_or_host_and_a_safe_directory() {
        let os = |text: &str| OsString::from(text);
        let parent = [
            ("PATH", "/usr/bin"),
            ("HOME", "/home/someone"),
            ("GH_TOKEN", "secret"),
            ("GITHUB_TOKEN", "secret"),
            ("GH_HOST", "example.test"),
            ("AGENT_ORCH_ENV_PASSTHROUGH", "GH_TOKEN"),
            ("ANTHROPIC_API_KEY", "secret"),
        ]
        .map(|(name, value)| (os(name), os(value)));
        let home = std::env::temp_dir();
        let parts =
            child_command_parts(&gh_env_policy(), parent.clone(), Some(home.clone().into()));
        let names: Vec<&OsString> = parts.env.iter().map(|(name, _)| name).collect();
        for kept in ["PATH", "HOME", "GH_PROMPT_DISABLED", "NO_COLOR"] {
            assert!(names.contains(&&os(kept)), "{kept}");
        }
        for dropped in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_HOST",
            "AGENT_ORCH_ENV_PASSTHROUGH",
            "ANTHROPIC_API_KEY",
        ] {
            assert!(!names.contains(&&os(dropped)), "{dropped}");
        }
        assert_eq!(parts.cwd, home);
        // A home that does not exist or is not absolute falls back to the temp directory.
        for bad in [
            Some(os("/nonexistent-dir/home")),
            Some(os("relative")),
            None,
        ] {
            let parts = child_command_parts(&gh_env_policy(), parent.clone(), bad);
            assert_eq!(parts.cwd, std::env::temp_dir());
        }
    }

    #[test]
    fn github_repo_ref_refuses_a_backslash_or_odd_character_in_the_authority() {
        for url in [
            "https://evil\\@github.com/octo/demo",
            "https://github.com\\/octo/demo",
            "https://user%40x@github.com/octo/demo",
            "https://us er@github.com/octo/demo",
            "https://user@git\u{0}hub.com/octo/demo",
            "ssh://git@github.com\\/octo/demo",
            "https://git hub.com/octo/demo",
            "https://u[1]@github.com/octo/demo",
        ] {
            assert_eq!(RepoRef::from_remote_url(url), None, "{url}");
        }
    }

    #[test]
    fn github_a_missing_program_is_not_available_and_runs_nothing() {
        let cli = GhCli::with_program(PathBuf::from("/nonexistent-dir/definitely-not-gh"));
        assert_eq!(cli.view(&repo(), 7), Err(GitHubError::NotAvailable));
        assert_eq!(
            cli.merge(&repo(), 7, SHA, MergeMethod::Squash),
            Err(GitHubError::NotAvailable)
        );
        assert_eq!(
            cli.find_by_branch(&repo(), "moa/x"),
            Err(GitHubError::NotAvailable)
        );
        // A bad argument is refused before any process is considered.
        assert_eq!(
            cli.merge(&repo(), 7, "bad", MergeMethod::Squash),
            Err(GitHubError::Failed("bad_argument"))
        );
    }

    /// A stub `gh`: a shell script in its own temp directory, removed on drop. Unix only.
    #[cfg(unix)]
    struct StubGh {
        dir: PathBuf,
        program: PathBuf,
    }

    #[cfg(unix)]
    impl StubGh {
        fn new(label: &str, script: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("gh-stub-{}-{label}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let program = dir.join("gh");
            std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self { dir, program }
        }
    }

    #[cfg(unix)]
    impl Drop for StubGh {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(unix)]
    #[test]
    fn github_a_gh_that_times_out_is_killed_and_reports_timeout() {
        use std::time::Instant;

        // `exec` so the kill lands on the sleeping process itself, not on a shell around it.
        let stub = StubGh::new("timeout", "exec sleep 30");
        let cli = GhCli::with_limits(
            stub.program.clone(),
            Duration::from_millis(200),
            Duration::from_millis(200),
            MAX_STDOUT_BYTES,
        );
        let started = Instant::now();
        assert_eq!(cli.view(&repo(), 7), Err(GitHubError::Timeout));
        assert_eq!(
            cli.merge(&repo(), 7, SHA, MergeMethod::Squash),
            Err(GitHubError::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[cfg(unix)]
    #[test]
    fn github_a_gh_that_prints_too_much_is_capped() {
        let stub = StubGh::new("flood", "exec head -c 100000 /dev/zero");
        let cli = GhCli::with_limits(
            stub.program.clone(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            1024,
        );
        assert_eq!(
            cli.find_by_branch(&repo(), "moa/x"),
            Err(GitHubError::Failed("output_too_large"))
        );
    }

    const HEAD: &str = "6f1c2a9d0e3b4a5c7d8e9f00112233445566778a";

    #[test]
    fn the_head_commit_lookup_searches_open_pulls_for_one_full_sha() {
        let args = head_commit_args(&repo(), HEAD, "main").unwrap();
        assert!(args.windows(2).any(|pair| pair == ["--state", "open"]));
        assert!(args.windows(2).any(|pair| pair == ["--base", "main"]));
        assert!(args.windows(2).any(|pair| pair == ["--search", HEAD]));
        assert!(args.windows(2).any(|pair| {
            pair == [
                "--json",
                "number,headRefOid,baseRefName,isCrossRepository,isDraft",
            ]
        }));
        for bad in [
            "",
            "HEAD",
            "6F1C2A9D0E3B4A5C7D8E9F00112233445566778A",
            "6f1c2a9",
        ] {
            assert_eq!(
                head_commit_args(&repo(), bad, "main").map(drop),
                Err(GitHubError::Failed("bad_argument")),
                "{bad}"
            );
        }
        assert_eq!(
            head_commit_args(&repo(), HEAD, "-bad").map(drop),
            Err(GitHubError::Failed("bad_argument")),
        );
    }

    #[test]
    fn a_head_commit_match_is_exact_same_repository_and_the_highest_number() {
        let json = format!(
            r#"[
                {{"number": 3, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": false, "isDraft": false}},
                {{"number": 9, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": true, "isDraft": false}},
                {{"number": 8, "headRefOid": "{HEAD}", "baseRefName": "release", "isCrossRepository": false, "isDraft": false}},
                {{"number": 7, "headRefOid": "{HEAD}0", "baseRefName": "main", "isCrossRepository": false, "isDraft": false}},
                {{"number": 5, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": false, "isDraft": false}}
            ]"#
        );
        assert_eq!(
            parse_by_head_commit(json.as_bytes(), HEAD, "main"),
            Ok(Some(5))
        );
        assert_eq!(
            parse_by_head_commit(json.as_bytes(), HEAD, "release"),
            Ok(Some(8))
        );
        assert_eq!(parse_by_head_commit(b"[]", HEAD, "main"), Ok(None));
    }

    #[test]
    fn a_ready_head_commit_match_beats_a_newer_draft() {
        let draft_then_ready = format!(
            r#"[
                {{"number": 6, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": false, "isDraft": true}},
                {{"number": 4, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": false, "isDraft": false}}
            ]"#
        );
        assert_eq!(
            parse_by_head_commit(draft_then_ready.as_bytes(), HEAD, "main"),
            Ok(Some(4))
        );
        let only_draft = format!(
            r#"[{{"number": 6, "headRefOid": "{HEAD}", "baseRefName": "main", "isCrossRepository": false, "isDraft": true}}]"#
        );
        assert_eq!(
            parse_by_head_commit(only_draft.as_bytes(), HEAD, "main"),
            Ok(Some(6))
        );
    }

    #[test]
    fn a_head_commit_pull_request_without_a_fork_flag_is_not_adopted() {
        let json = format!(r#"[{{"number": 4, "headRefOid": "{HEAD}", "baseRefName": "main"}}]"#);
        assert_eq!(
            parse_by_head_commit(json.as_bytes(), HEAD, "main"),
            Ok(None)
        );
    }
}
