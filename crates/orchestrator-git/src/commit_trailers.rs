//! Commit trailers that name the task a candidate delivers (DPES-741).
//!
//! The daemon writes three trailers on each commit of a local candidate it stamps: `Task`, the task id; `Requester`,
//! the account the work is for; and `Correlation-Id`, the attempt's audit id. It records every commit it wrote, with its
//! requester and audit id, in the store, before the candidate's branch moves to it. Delivery accepts a commit only when
//! that record exists. The trailers inside a commit are text the agent can write too, so they never show who asked for
//! the work on their own.
//!
//! Stamping touches only the commits the candidate alone holds: reachable from the task's branch, from neither `base`
//! nor any other ref, and not recorded already. A commit that carries one of the three trailer keys without a record was
//! not written by MCAO, so the candidate is refused, unless the cloud worker wrote this candidate's three trailers on it:
//! that commit is then kept as written (`Writer::CloudWorker`). Which lines form a trailer block is decided by Git's own parser
//! (`git interpret-trailers --parse --no-divider`), so every trailer Git reads before a stamp is still read after it. The checked-out
//! branch must be the task's own, and the branch moves only from the head the stamp prepared, by compare-and-swap on that
//! branch's ref, so nothing else is rewritten. Every Git read and write here ignores replacement objects, so the history
//! inspected is the history that will be pushed.
//!
//! Delivery takes the commits a pull request would add: those reachable from the head the attempt verified and will
//! push, and not from the target's current tip, fetched through the pinned endpoint. The caller checks each against the
//! stamped-commit records.
//!
//! A requester and an audit id are checked before any commit is written: a value with a line break, a control character
//! or surrounding space, or one that is not a login, a pseudonym or a UUIDv7, is refused, and the error names the field,
//! never the value.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use orchestrator_core::memory::starts_with_token_prefix;
use thiserror::Error;

const TASK: &str = "Task";
const REQUESTER: &str = "Requester";
const CORRELATION: &str = "Correlation-Id";
/// The keys of the trailers MCAO writes, lower-cased for comparison as Git compares keys.
const OUR_KEYS: [&str; 3] = ["task", "requester", "correlation-id"];
/// Longest GitHub login a requester may be, in bytes.
const MAX_LOGIN_BYTES: usize = 39;
/// Prefix of the pseudonym the audit envelope records for a local account, then 64 hex digits.
const PSEUDONYM_PREFIX: &str = "hmac-sha256:";
const PSEUDONYM_HEX_DIGITS: usize = 64;
/// The largest commit object MCAO reads. A commit that needs more is refused before its message is loaded.
const MAX_COMMIT_BYTES: u64 = 1 << 20;
/// The most commits one stamp writes. Each commit costs several Git commands, so a longer chain is refused rather than
/// holding an import worker for minutes.
const MAX_STAMPED_COMMITS: usize = 10_000;

/// The values every commit MCAO stamps for a candidate carries.
#[derive(Debug, Clone, Copy)]
pub struct CandidateTrailers<'a> {
    /// The task the candidate belongs to.
    pub task_id: &'a str,
    /// The requester: a GitHub login, or the `hmac-sha256:` pseudonym of the account.
    pub requester: &'a str,
    /// The attempt's audit correlation id, a canonical UUIDv7.
    pub correlation_id: &'a str,
}

/// Who wrote the trailer keys a commit carries when MCAO did not record that commit (DPES-741). An agent writes any text,
/// so its commit is refused. The cloud worker writes this candidate's three trailers on the commit it returns, and that
/// commit is kept as written when they match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    Agent,
    CloudWorker,
}

/// Why a stamp or a delivery read did not complete. No variant carries a trailer value.
#[derive(Debug, Error)]
pub enum TrailerError {
    #[error("the {field} trailer is not a value this record may carry, so it is refused")]
    InvalidValue { field: &'static str },
    #[error("a commit this candidate adds already carries trailers that MCAO did not write, so it is refused")]
    ForeignTrailers,
    #[error("the worktree's HEAD is not the task's branch, so nothing is stamped or delivered")]
    WrongBranch,
    #[error("git {step} failed: {detail}")]
    Git { step: String, detail: String },
    #[error("a commit object is not in the form git writes")]
    MalformedCommit,
    #[error("this repository's Git configuration does not read the trailers MCAO writes, so the candidate is refused")]
    Unreadable,
    #[error("this repository's history is shallow or grafted, so MCAO cannot see every commit the candidate adds, and refuses it")]
    TruncatedHistory,
    #[error(
        "a commit on the task's branch is larger than MCAO reads, so the candidate is refused"
    )]
    Oversized,
    #[error("a ref outside this task took a commit the stamp would rewrite while the stamp was prepared, so MCAO refused the stamp and left the branch as it was")]
    ConcurrentRef,
    #[error("the task's branch moved after MCAO read it, so the stamp is refused and the branch is left as it was")]
    BranchMoved,
    #[error("a merge on the task's branch embeds a signed tag over a commit the stamp would rewrite, so MCAO refused the stamp and left the branch as it was")]
    MergeTagNamesRewrite,
    #[error("a commit on the task's branch is signed, and MCAO would drop its signature when it stamps the commit, so the candidate is refused")]
    SignedCommit,
    #[error("the candidate adds more than {limit} commits, which MCAO stamps in one pass, so it is refused")]
    TooManyCommits { limit: usize },
    #[error("a commit this candidate adds names a task, requester or audit id other than the candidate's, so it is refused")]
    MismatchedTrailers,
}

/// A stamp computed but not applied: the new commits are written, and the task's branch moves from `head` to `tip` only
/// when [`finish_stamp`] runs.
#[derive(Debug)]
pub struct Stamp {
    branch: String,
    head: String,
    tip: String,
    rewrites: Vec<Rewrite>,
    /// The rewritten commits none of whose parents is rewritten. A ref holding any rewritten commit holds one of these.
    roots: Vec<String>,
    /// Commits the cloud worker wrote for this candidate, kept as written. The caller records each one.
    attested: Vec<String>,
}

impl Stamp {
    /// The commits the stamp writes, each with the commit it replaces. Parents come before children.
    pub fn rewrites(&self) -> &[Rewrite] {
        &self.rewrites
    }

    /// The commit the branch names once the stamp is applied.
    pub fn tip(&self) -> &str {
        &self.tip
    }

    /// The cloud worker's commits the stamp keeps as they are. The caller records each before it names the branch.
    pub fn attested(&self) -> &[String] {
        &self.attested
    }
}

/// A commit a stamp writes in place of `previous`. `fresh` is true when MCAO writes its trailers now. It is false when
/// MCAO already stamped `previous` and only re-points it at rewritten parents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewrite {
    pub previous: String,
    pub commit: String,
    pub fresh: bool,
}

impl CandidateTrailers<'_> {
    fn check(&self) -> Result<(), TrailerError> {
        let values = [
            (TASK, self.task_id),
            (REQUESTER, self.requester),
            (CORRELATION, self.correlation_id),
        ];
        for (field, value) in values {
            if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
                return Err(TrailerError::InvalidValue { field });
            }
        }
        if !valid_requester(self.requester) {
            return Err(TrailerError::InvalidValue { field: REQUESTER });
        }
        if !valid_correlation(self.correlation_id) {
            return Err(TrailerError::InvalidValue { field: CORRELATION });
        }
        Ok(())
    }

    /// One line per trailer, in the order they are written.
    pub fn lines(&self) -> [String; 3] {
        [
            format!("{TASK}: {}", self.task_id),
            format!("{REQUESTER}: {}", self.requester),
            format!("{CORRELATION}: {}", self.correlation_id),
        ]
    }
}

/// Computes the stamp for the candidate at HEAD and writes its new commit objects, without moving the branch. `known`
/// holds the commits MCAO already stamped for this task: they keep their ids unless a parent moved. `branch` is the
/// task's own branch, and HEAD must name it.
pub fn prepare_stamp(
    slot: &Path,
    base: &str,
    branch: &str,
    trailers: &CandidateTrailers<'_>,
    known: &HashSet<String>,
) -> Result<Stamp, TrailerError> {
    trailers.check()?;
    require_branch(slot, branch)?;
    let head = text(slot, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let mut excluded = ref_tips(slot, Some(&format!("refs/heads/{branch}")))?;
    excluded.push(base.to_owned());
    stamp_chain(
        slot,
        branch,
        &head,
        &excluded,
        trailers,
        known,
        Writer::Agent,
    )
}

/// Computes the stamp for the commits from `head` back to `base`, for `branch`, which does not exist yet: the caller
/// creates it at the stamp's tip once [`ensure_roots_unheld`] passes. No other ref is excluded, so a commit another ref
/// holds is refused rather than kept, because that ref would keep a commit the stamp replaces.
pub fn prepare_commit_stamp(
    slot: &Path,
    base: &str,
    head: &str,
    branch: &str,
    trailers: &CandidateTrailers<'_>,
    known: &HashSet<String>,
    writer: Writer,
) -> Result<Stamp, TrailerError> {
    trailers.check()?;
    if !is_ancestor(slot, base, head)? {
        return Err(TrailerError::Git {
            step: "stamp base".to_owned(),
            detail: "the candidate does not descend from its base".to_owned(),
        });
    }
    stamp_chain(
        slot,
        branch,
        head,
        &[base.to_owned()],
        trailers,
        known,
        writer,
    )
}

/// Writes the trailers onto each commit `head` reaches that neither `base` nor a commit in `excluded` reaches, parents
/// first. A commit `known` to MCAO keeps its id unless one of its parents moved.
fn stamp_chain(
    slot: &Path,
    branch: &str,
    head: &str,
    excluded: &[String],
    trailers: &CandidateTrailers<'_>,
    known: &HashSet<String>,
    writer: Writer,
) -> Result<Stamp, TrailerError> {
    refuse_truncated(slot)?;
    let lines = trailers.lines();
    let subject = format!("agent-orch candidate {}", trailers.task_id);
    let mut rewritten: HashMap<String, String> = HashMap::new();
    let mut rewrites = Vec::new();
    let mut attested = Vec::new();
    let range = commits_between(slot, head, excluded)?;
    if range.len() > MAX_STAMPED_COMMITS {
        return Err(TrailerError::TooManyCommits {
            limit: MAX_STAMPED_COMMITS,
        });
    }
    let mut roots = Vec::new();
    for commit in range {
        let size: u64 = text(slot, &["cat-file", "-s", &commit])?
            .parse()
            .map_err(|_| TrailerError::MalformedCommit)?;
        if size > MAX_COMMIT_BYTES {
            return Err(TrailerError::Oversized);
        }
        let object = CommitObject::parse(&run(slot, &["cat-file", "commit", &commit], None)?)?;
        let fresh = !known.contains(&commit);
        // A fresh commit that already carries MCAO's keys was written by someone else. Only the cloud worker may
        // keep them, and only when they name this candidate exactly.
        let accepted = fresh && has_our_keys(slot, &object.message)?;
        if accepted {
            if writer == Writer::Agent {
                return Err(TrailerError::ForeignTrailers);
            }
            if !names_candidate(slot, &object.message, &lines)? {
                return Err(TrailerError::MismatchedTrailers);
            }
        }
        let parent_moved = object
            .parents
            .iter()
            .any(|parent| rewritten.contains_key(parent));
        if object
            .tagged_commits()
            .iter()
            .any(|tagged| rewritten.contains_key(tagged))
        {
            return Err(TrailerError::MergeTagNamesRewrite);
        }
        if !fresh && !parent_moved {
            continue;
        }
        if accepted && !parent_moved {
            attested.push(commit);
            continue;
        }
        if !parent_moved {
            roots.push(commit.clone());
        }
        let parents: Vec<String> = object
            .parents
            .iter()
            .map(|parent| rewritten.get(parent).unwrap_or(parent).clone())
            .collect();
        let message = if fresh && !accepted {
            with_trailers(slot, &object.message, &subject, &lines)?
        } else {
            object.message.clone()
        };
        let rendered = object.render(&parents, &message);
        if rendered.len() as u64 > MAX_COMMIT_BYTES {
            return Err(TrailerError::Oversized);
        }
        let written = text_with_input(
            slot,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &rendered,
        )?;
        if fresh && !accepted && !trailers_read_back(slot, &written, &lines)? {
            return Err(TrailerError::Unreadable);
        }
        rewritten.insert(commit.clone(), written.clone());
        rewrites.push(Rewrite {
            previous: commit,
            commit: written,
            fresh,
        });
    }
    let tip = rewritten
        .get(head)
        .cloned()
        .unwrap_or_else(|| head.to_owned());
    Ok(Stamp {
        branch: branch.to_owned(),
        head: head.to_owned(),
        tip,
        rewrites,
        roots,
        attested,
    })
}

/// Moves the task's branch from the stamp's head to its tip. The branch must still name the head the stamp read, whether or
/// not the stamp rewrites anything, and the move is a compare-and-swap on that ref from that head, so a branch moved since
/// is refused and nothing is rewritten. A checkout that has moved away from the branch is refused too: the stamp moves only
/// the branch it was prepared for. A ref outside the branch that holds a commit the stamp rewrites is refused as well.
pub fn finish_stamp(slot: &Path, stamp: &Stamp) -> Result<(), TrailerError> {
    require_branch(slot, &stamp.branch)?;
    let branch_ref = format!("refs/heads/{}", stamp.branch);
    // A stamp that rewrites nothing still needs the branch to name the head it read: a branch moved since then holds commits the stamp never saw.
    if text(
        slot,
        &["rev-parse", "--verify", &format!("{branch_ref}^{{commit}}")],
    )? != stamp.head
    {
        return Err(TrailerError::BranchMoved);
    }
    if stamp.tip == stamp.head {
        return Ok(());
    }
    // A ref created or moved after the exclusions were read may hold a commit the stamp rewrites, and the rewrite would share it.
    ensure_roots_unheld(slot, stamp, Some(stamp.branch.as_str()))?;
    run(
        slot,
        &[
            "update-ref",
            "-m",
            "agent-orch: stamp candidate trailers",
            &branch_ref,
            &stamp.tip,
            &stamp.head,
        ],
        None,
    )?;
    Ok(())
}

/// Refuses unless no ref holds a commit the stamp rewrites. With `own_branch` set, that branch is the one the stamp moves,
/// and its own old commits do not count. A review chain names no branch yet, so it passes `None`, and then any ref
/// holding the chain refuses it, including a ref of the review's own name.
pub fn ensure_roots_unheld(
    slot: &Path,
    stamp: &Stamp,
    own_branch: Option<&str>,
) -> Result<(), TrailerError> {
    for root in &stamp.roots {
        if held_elsewhere(slot, own_branch, root)? {
            return Err(TrailerError::ConcurrentRef);
        }
    }
    Ok(())
}

/// Whether a ref other than `own_branch` holds a root of the commits `base..head` that a stamp rewrites: those `slot` has
/// no recorded commit for. A recorded commit is kept as it is, so it names no competing chain, and the review's own ref
/// may hold it. A ref holding any rewritten commit holds the rewritten roots of that commit's chain, so the roots decide.
pub fn rewritten_roots_held(
    slot: &Path,
    base: &str,
    head: &str,
    recorded: &HashSet<String>,
    own_branch: &str,
) -> Result<bool, TrailerError> {
    let range = format!("{base}..{head}");
    let listed = text(slot, &["rev-list", "--parents", range.as_str()])?;
    let rows: Vec<Vec<&str>> = listed
        .lines()
        .map(|line| line.split_whitespace().collect())
        .collect();
    let rewritten: HashSet<&str> = rows
        .iter()
        .filter_map(|row| row.first().copied())
        .filter(|commit| !recorded.contains(*commit))
        .collect();
    for row in &rows {
        let Some((commit, parents)) = row.split_first() else {
            continue;
        };
        if !rewritten.contains(commit) {
            continue;
        }
        let root = parents.iter().all(|parent| !rewritten.contains(parent));
        if root && held_elsewhere(slot, Some(own_branch), commit)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The commits a pull request from `head` would add to the target: those `head` reaches and `upstream`, the target's tip
/// fetched through the pinned endpoint, does not. Oldest first. The caller checks each against the stamped-commit records.
pub fn delivered_commits(
    slot: &Path,
    head: &str,
    upstream: &str,
) -> Result<Vec<String>, TrailerError> {
    refuse_truncated(slot)?;
    commits_between(slot, head, &[upstream.to_owned()])
}

/// Whether `ancestor` is `descendant` or one of its ancestors. Git exits 1 for a plain no; any other failure is an error.
pub fn is_ancestor(slot: &Path, ancestor: &str, descendant: &str) -> Result<bool, TrailerError> {
    let output = crate::slot_git_command(slot)
        .args([
            "-c",
            "core.commitGraph=false",
            "merge-base",
            "--is-ancestor",
            ancestor,
            descendant,
        ])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| TrailerError::Git {
            step: "merge-base".to_owned(),
            detail: error.to_string(),
        })?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(TrailerError::Git {
            step: "merge-base".to_owned(),
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// Refuses a repository whose history is shallow or grafted. A boundary hides the history beneath it, and a graft
/// changes the parents of a commit. A boundary on the base or excluded side hides commits the candidate shares with
/// that side; the walk would count them as the candidate's own, and stamping would rewrite them. Neither can be
/// checked range by range, so any shallow or grafted repository is refused.
fn refuse_truncated(slot: &Path) -> Result<(), TrailerError> {
    let grafted = read_lines(slot, "info/grafts")?
        .iter()
        .any(|line| !line.trim().is_empty() && !line.starts_with('#'));
    let shallow = !read_lines(slot, "shallow")?.is_empty();
    if grafted || shallow {
        return Err(TrailerError::TruncatedHistory);
    }
    Ok(())
}

/// The lines of a file in the repository's Git directory, or none when the file is absent.
fn read_lines(slot: &Path, name: &str) -> Result<Vec<String>, TrailerError> {
    let location = text(slot, &["rev-parse", "--git-path", name])?;
    match std::fs::read_to_string(slot.join(location)) {
        Ok(content) => Ok(content.lines().map(str::to_owned).collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(TrailerError::Git {
            step: "rev-parse".to_owned(),
            detail: error.to_string(),
        }),
    }
}

/// The branch HEAD names, as `refs/heads/<name>`, or `None` when HEAD is detached.
pub fn checked_out_branch(slot: &Path) -> Result<Option<String>, TrailerError> {
    optional(slot, &["symbolic-ref", "-q", "HEAD"])
}

/// Refuses unless HEAD names `refs/heads/<branch>`, the task's own branch. Nothing is staged, committed or stamped on any
/// other branch.
pub fn require_branch(slot: &Path, branch: &str) -> Result<(), TrailerError> {
    match checked_out_branch(slot)? {
        Some(name) if name == format!("refs/heads/{branch}") => Ok(()),
        _ => Err(TrailerError::WrongBranch),
    }
}

/// The commits `positive` reaches and no commit in `excluded` reaches, oldest first with parents before children.
fn commits_between(
    slot: &Path,
    positive: &str,
    excluded: &[String],
) -> Result<Vec<String>, TrailerError> {
    let mut input = format!("{positive}\n");
    for tip in excluded {
        input.push('^');
        input.push_str(tip);
        input.push('\n');
    }
    let listed = run(
        slot,
        &["rev-list", "--reverse", "--topo-order", "--stdin"],
        Some(input.as_bytes()),
    )?;
    Ok(String::from_utf8_lossy(&listed)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The commit each ref names, except the ref `skip` names. An annotated tag is peeled to its commit with the peeled
/// commit git reports, and a tag of a tag is peeled by git once more. A tag of anything but a commit is left out.
fn ref_tips(slot: &Path, skip: Option<&str>) -> Result<Vec<String>, TrailerError> {
    let listed = text(
        slot,
        &[
            "for-each-ref",
            "--format=%(objecttype) %(objectname) %(*objecttype) %(*objectname) %(refname)",
        ],
    )?;
    let mut tips = Vec::new();
    for line in listed.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["commit", sha, refname] if skip != Some(*refname) => tips.push((*sha).to_owned()),
            ["tag", _, "commit", peeled, refname] if skip != Some(*refname) => {
                tips.push((*peeled).to_owned());
            }
            ["tag", sha, "tag", _, refname] if skip != Some(*refname) => {
                tips.extend(optional(
                    slot,
                    &[
                        "rev-parse",
                        "--verify",
                        "--quiet",
                        &format!("{sha}^{{commit}}"),
                    ],
                )?);
            }
            _ => {}
        }
    }
    Ok(tips)
}

/// Whether a ref other than `own_branch`, when it is set, contains `commit`.
fn held_elsewhere(
    slot: &Path,
    own_branch: Option<&str>,
    commit: &str,
) -> Result<bool, TrailerError> {
    let own = own_branch.map(|branch| format!("refs/heads/{branch}"));
    let holders = text(
        slot,
        &["for-each-ref", "--format=%(refname)", "--contains", commit],
    )?;
    Ok(holders
        .lines()
        .any(|refname| own.as_deref() != Some(refname)))
}

/// A Git answer that may be absent: exit status 1 means no answer, not a failure.
fn optional(slot: &Path, args: &[&str]) -> Result<Option<String>, TrailerError> {
    let step = args.first().copied().unwrap_or("git").to_owned();
    let output = crate::slot_git_command(slot)
        .args(["-c", "core.commitGraph=false"])
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|error| TrailerError::Git {
            step: step.clone(),
            detail: error.to_string(),
        })?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_owned(),
        )),
        Some(1) => Ok(None),
        _ => Err(TrailerError::Git {
            step,
            detail: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        }),
    }
}

/// A requester as `pr_evidence` admits one: a GitHub login, or the `hmac-sha256:` pseudonym of an account, and never a
/// token-shaped value.
pub fn valid_requester(value: &str) -> bool {
    let login = (1..=MAX_LOGIN_BYTES).contains(&value.len())
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    let pseudonym = value.strip_prefix(PSEUDONYM_PREFIX).is_some_and(|hex| {
        hex.len() == PSEUDONYM_HEX_DIGITS
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    });
    (login || pseudonym) && !starts_with_token_prefix(value)
}

/// A canonical UUIDv7: lower-case hexadecimal in 8-4-4-4-12 groups, version nibble 7 and variant nibble 8, 9, a or b, as
/// migration 0133 stores it.
fn valid_correlation(value: &str) -> bool {
    const DASHES: [usize; 4] = [8, 13, 18, 23];
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| {
            if DASHES.contains(&index) {
                *byte == b'-'
            } else {
                matches!(byte, b'0'..=b'9' | b'a'..=b'f')
            }
        })
        && bytes[14] == b'7'
        && matches!(bytes[19], b'8' | b'9' | b'a' | b'b')
}

/// A commit object split into the parts a rewrite changes and the parts it keeps byte for byte.
struct CommitObject {
    tree: String,
    parents: Vec<String>,
    /// Every other header, continuation lines included, in the order they were written. Signature headers are not kept.
    headers: Vec<Vec<u8>>,
    message: Vec<u8>,
}

impl CommitObject {
    fn parse(raw: &[u8]) -> Result<Self, TrailerError> {
        let (head, message) = match raw.windows(2).position(|pair| pair == b"\n\n") {
            Some(at) => (&raw[..at], raw[at + 2..].to_vec()),
            None => (raw, Vec::new()),
        };
        // The header block ends at the blank line, so a final newline is the end of it, not a header.
        let head = head.strip_suffix(b"\n").unwrap_or(head);
        let mut entries: Vec<Vec<u8>> = Vec::new();
        for line in head.split(|byte| *byte == b'\n') {
            match entries.last_mut() {
                Some(entry) if line.first() == Some(&b' ') => {
                    entry.push(b'\n');
                    entry.extend_from_slice(line);
                }
                _ => entries.push(line.to_vec()),
            }
        }
        let mut tree = None;
        let mut parents = Vec::new();
        let mut headers = Vec::new();
        for entry in entries {
            if let Some(value) = entry.strip_prefix(b"tree ") {
                tree = Some(String::from_utf8_lossy(value).into_owned());
            } else if let Some(value) = entry.strip_prefix(b"parent ") {
                parents.push(String::from_utf8_lossy(value).into_owned());
            } else if entry.starts_with(b"gpgsig ") || entry.starts_with(b"gpgsig-sha256 ") {
                return Err(TrailerError::SignedCommit);
            } else {
                headers.push(entry);
            }
        }
        let tree = tree.ok_or(TrailerError::MalformedCommit)?;
        Ok(Self {
            tree,
            parents,
            headers,
            message,
        })
    }

    fn render(&self, parents: &[String], message: &[u8]) -> Vec<u8> {
        let mut out = format!("tree {}\n", self.tree).into_bytes();
        for parent in parents {
            out.extend_from_slice(format!("parent {parent}\n").as_bytes());
        }
        for header in &self.headers {
            out.extend_from_slice(header);
            out.push(b'\n');
        }
        out.push(b'\n');
        out.extend_from_slice(message);
        out
    }

    /// The commits the embedded signed tags of this commit name: the `object` line of each `mergetag` header.
    fn tagged_commits(&self) -> Vec<String> {
        self.headers
            .iter()
            .filter_map(|header| {
                let tag = header.strip_prefix(b"mergetag ")?;
                let first_line = tag.split(|byte| *byte == b'\n').next()?;
                let named = first_line.strip_prefix(b"object ")?;
                Some(String::from_utf8_lossy(named).into_owned())
            })
            .collect()
    }
}

/// The trailer lines Git's own parser reads from a message, unfolded to one `Key: value` line each. `--no-divider` keeps a
/// `---` line from ending the message, as `%(trailers)` does, so the view matches what any reader of the commit gets.
fn git_trailers(slot: &Path, message: &[u8]) -> Result<Vec<String>, TrailerError> {
    let parsed = run(
        slot,
        &["interpret-trailers", "--parse", "--no-divider"],
        Some(message),
    )?;
    Ok(String::from_utf8_lossy(&parsed)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// Whether one `Key: value` line Git's parser read is one of MCAO's trailers, compared as Git compares keys.
fn is_our_line(line: &str) -> bool {
    line.split_once(':').is_some_and(|(key, _)| {
        let key = key.to_ascii_lowercase();
        OUR_KEYS.contains(&key.as_str())
    })
}

/// Whether Git's parser reads one of MCAO's trailer keys in the message.
fn has_our_keys(slot: &Path, message: &[u8]) -> Result<bool, TrailerError> {
    Ok(git_trailers(slot, message)?
        .iter()
        .any(|line| is_our_line(line)))
}

/// Whether the MCAO trailers Git's parser reads in the message are exactly `lines`, each once. The cloud worker writes
/// that set for the candidate it ran, so any other set, including one naming another task, requester or audit id, does
/// not match.
fn names_candidate(slot: &Path, message: &[u8], lines: &[String]) -> Result<bool, TrailerError> {
    let ours: Vec<String> = git_trailers(slot, message)?
        .into_iter()
        .filter(|line| is_our_line(line))
        .collect();
    Ok(ours.len() == lines.len() && lines.iter().all(|line| ours.contains(line)))
}

/// Whether Git's commit trailer reader, under this repository's configuration, reads each line MCAO wrote as the trailer it
/// names, with the value written. A repository whose `trailer.separators` does not read `Key: value` would otherwise record
/// trailers that no reader sees.
fn trailers_read_back(slot: &Path, commit: &str, lines: &[String]) -> Result<bool, TrailerError> {
    for line in lines {
        let Some((key, value)) = line.split_once(": ") else {
            return Ok(false);
        };
        let read = text(
            slot,
            &[
                "log",
                "-1",
                &format!("--format=%(trailers:key={key},valueonly)"),
                commit,
            ],
        )?;
        if read != value {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The message with the trailer lines added. Git's parser decides where they go: when the message already ends in a
/// trailer block, they join it, so every trailer Git reads before the stamp still reads after it. Otherwise they start a
/// new paragraph. A message with no body gets `subject` first, since Git never reads trailers from the subject.
fn with_trailers(
    slot: &Path,
    message: &[u8],
    subject: &str,
    lines: &[String],
) -> Result<Vec<u8>, TrailerError> {
    let end = message
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(0, |last| last + 1);
    let body = &message[..end];
    let mut out = body.to_vec();
    if out.is_empty() {
        out.extend_from_slice(subject.as_bytes());
        out.extend_from_slice(b"\n\n");
    } else {
        let joins_block = !git_trailers(slot, body)?.is_empty();
        let separator: &[u8] = if joins_block { b"\n" } else { b"\n\n" };
        out.extend_from_slice(separator);
    }
    out.extend_from_slice(lines.join("\n").as_bytes());
    out.push(b'\n');
    Ok(out)
}

fn text(slot: &Path, args: &[&str]) -> Result<String, TrailerError> {
    Ok(String::from_utf8_lossy(&run(slot, args, None)?)
        .trim()
        .to_owned())
}

fn text_with_input(slot: &Path, args: &[&str], input: &[u8]) -> Result<String, TrailerError> {
    Ok(String::from_utf8_lossy(&run(slot, args, Some(input))?)
        .trim()
        .to_owned())
}

/// Runs Git in the slot with the slot guard, so no hook or fsmonitor the agent wrote runs. Replacement objects are ignored,
/// and the commit-graph cache is off, so the history read is the history that is published. Returns stdout on success.
fn run(slot: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, TrailerError> {
    let step = args.first().copied().unwrap_or("git").to_owned();
    let failed = |detail: String| TrailerError::Git {
        step: step.clone(),
        detail,
    };
    let mut command = crate::slot_git_command(slot);
    command
        .args(["-c", "core.commitGraph=false"])
        .args(args)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|error| failed(error.to_string()))?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin
            .write_all(bytes)
            .map_err(|error| failed(error.to_string()))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| failed(error.to_string()))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(failed(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
}
