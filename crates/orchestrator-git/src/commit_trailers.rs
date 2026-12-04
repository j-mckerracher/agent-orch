//! Commit trailers that name the task a candidate delivers (DPES-741).
//!
//! The daemon writes three trailers on the commits of a local candidate when the candidate is created:
//! `Task`, the task id; `Requester`, the account the work is for; and `Correlation-Id`, the attempt's
//! audit id. A commit is rewritten only when it is the candidate's alone: reachable from HEAD, from
//! neither `base` nor any ref other than the branch HEAD names, and not already carrying this task's
//! complete trailer set. So a commit that was published, that came from upstream, or that another branch
//! holds is never rewritten, and a later attempt keeps the commits an earlier attempt stamped. A commit
//! that names another task, or carries a partial or duplicated set, is refused rather than completed.
//! A rewritten commit keeps its tree, author and committer, takes its rewritten parents, and drops a
//! signature header, which signed the old object. HEAD moves only after every new object is written.
//!
//! Delivery checks the commits a pull request would add: those reachable from the checked head and from
//! neither the target's remote-tracking branch, or `base` when that branch is not known, nor their
//! ancestors. Each must carry exactly one `Task` naming the task, one valid `Requester` and one valid
//! `Correlation-Id`. The identity returned is the newest commit's, so the pull request body names what the
//! commits carry.
//!
//! Trailers are read only from a message's trailer block, its last paragraph, as Git reads them, and a
//! trailer may be written `Key: value` or `Key:value`. The values are metadata only. A value with a line
//! break, a control character or surrounding space, or one that is not a login, a pseudonym or a UUIDv7,
//! is refused before any commit is written, and the error names the field, never the value.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use orchestrator_core::memory::starts_with_token_prefix;
use thiserror::Error;

const TASK: &str = "Task";
const REQUESTER: &str = "Requester";
const CORRELATION: &str = "Correlation-Id";
/// Longest GitHub login a requester may be, in bytes.
const MAX_LOGIN_BYTES: usize = 39;
/// Prefix of the pseudonym the audit envelope records for a local account, then 64 hex digits.
const PSEUDONYM_PREFIX: &str = "hmac-sha256:";
const PSEUDONYM_HEX_DIGITS: usize = 64;

/// The values every commit of a candidate is stamped with.
#[derive(Debug, Clone, Copy)]
pub struct CandidateTrailers<'a> {
    /// The task the candidate belongs to.
    pub task_id: &'a str,
    /// The requester: a GitHub login, or the `hmac-sha256:` pseudonym of the account.
    pub requester: &'a str,
    /// The attempt's audit correlation id, a canonical UUIDv7.
    pub correlation_id: &'a str,
}

/// The requester and audit id that a delivered candidate's commits carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskIdentity {
    pub requester: String,
    pub correlation_id: String,
}

/// Why a stamp or a delivery check did not complete. No variant carries a trailer value.
#[derive(Debug, Error)]
pub enum TrailerError {
    #[error("the {field} trailer is not a value this record may carry, so it is refused")]
    InvalidValue { field: &'static str },
    #[error("a commit this candidate would deliver does not carry exactly one valid trailer set for the task")]
    Unstamped,
    #[error("the candidate adds no commit of its own to deliver")]
    NoCommits,
    #[error("git {step} failed: {detail}")]
    Git { step: String, detail: String },
    #[error("a commit object is not in the form git writes")]
    MalformedCommit,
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
    fn lines(&self) -> [String; 3] {
        [
            format!("{TASK}: {}", self.task_id),
            format!("{REQUESTER}: {}", self.requester),
            format!("{CORRELATION}: {}", self.correlation_id),
        ]
    }
}

/// Stamps the commits the candidate alone holds, then moves HEAD to the stamped tip and returns it. A
/// commit that is already stamped for this task, or that another ref reaches, keeps its id.
pub fn stamp_candidate(
    slot: &Path,
    base: &str,
    trailers: &CandidateTrailers<'_>,
) -> Result<String, TrailerError> {
    trailers.check()?;
    let lines = trailers.lines();
    let head = text(slot, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let mut excluded = ref_tips(slot, symbolic_head(slot)?.as_deref())?;
    excluded.push(base.to_owned());
    let mut rewritten: HashMap<String, String> = HashMap::new();
    for commit in commits_between(slot, &head, &excluded)? {
        let object = CommitObject::parse(&run(slot, &["cat-file", "commit", &commit], None)?)?;
        let needed = lines_still_needed(&object.trailer_block(), trailers.task_id, &lines)?;
        let parent_moved = object
            .parents
            .iter()
            .any(|parent| rewritten.contains_key(parent));
        if needed.is_empty() && !parent_moved {
            continue;
        }
        let parents: Vec<String> = object
            .parents
            .iter()
            .map(|parent| rewritten.get(parent).unwrap_or(parent).clone())
            .collect();
        let message = if needed.is_empty() {
            object.message.clone()
        } else {
            with_trailers(
                &object.message,
                &format!("agent-orch candidate {}", trailers.task_id),
                &needed,
            )
        };
        let bytes = object.render(&parents, &message);
        let written = text_with_input(
            slot,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &bytes,
        )?;
        rewritten.insert(commit, written);
    }
    let tip = rewritten.get(&head).unwrap_or(&head).clone();
    if tip != head {
        run(
            slot,
            &[
                "update-ref",
                "-m",
                "agent-orch: stamp candidate trailers",
                "HEAD",
                &tip,
                &head,
            ],
            None,
        )?;
    }
    Ok(tip)
}

/// The requester and audit id the commits `head` adds carry, once every one of them carries exactly one
/// valid trailer set for `task_id`. Those commits are reachable from `head` and from neither `upstream`,
/// the target's remote-tracking ref, nor `base` when that ref is not known.
pub fn task_identity(
    slot: &Path,
    head: &str,
    base: &str,
    upstream: Option<&str>,
    task_id: &str,
) -> Result<TaskIdentity, TrailerError> {
    let upstream_tip = match upstream {
        Some(name) => optional(slot, &["rev-parse", "--verify", "--quiet", name])?,
        None => None,
    };
    let excluded = vec![upstream_tip.unwrap_or_else(|| base.to_owned())];
    let mut newest = None;
    for commit in commits_between(slot, head, &excluded)? {
        let object = CommitObject::parse(&run(slot, &["cat-file", "commit", &commit], None)?)?;
        let block = object.trailer_block();
        let tasks = trailer_values(&block, TASK);
        let requesters = trailer_values(&block, REQUESTER);
        let correlations = trailer_values(&block, CORRELATION);
        let complete = matches!(tasks.as_slice(), [task] if *task == task_id)
            && matches!(requesters.as_slice(), [requester] if valid_requester(requester))
            && matches!(correlations.as_slice(), [id] if valid_correlation(id));
        if !complete {
            return Err(TrailerError::Unstamped);
        }
        newest = Some(TaskIdentity {
            requester: requesters[0].to_owned(),
            correlation_id: correlations[0].to_owned(),
        });
    }
    newest.ok_or(TrailerError::NoCommits)
}

/// The trailer lines a commit still needs, given the trailers its block already names. A commit naming
/// another task, or holding a duplicated, partial or unpaired requester or audit id, is refused, because
/// its values were not written for this candidate.
fn lines_still_needed(
    block: &[String],
    task_id: &str,
    lines: &[String; 3],
) -> Result<Vec<String>, TrailerError> {
    let tasks = trailer_values(block, TASK);
    let requesters = trailer_values(block, REQUESTER);
    let correlations = trailer_values(block, CORRELATION);
    if tasks.iter().any(|task| *task != task_id) || tasks.len() > 1 {
        return Err(TrailerError::Unstamped);
    }
    if requesters.len() > 1 || correlations.len() > 1 {
        return Err(TrailerError::Unstamped);
    }
    let has_pair = !requesters.is_empty() || !correlations.is_empty();
    if has_pair {
        // The pair is complete only alongside this task's own trailer. A pair without it is not ours to keep.
        return if requesters.len() == 1 && correlations.len() == 1 && tasks.len() == 1 {
            Ok(Vec::new())
        } else {
            Err(TrailerError::Unstamped)
        };
    }
    if tasks.is_empty() {
        Ok(lines.to_vec())
    } else {
        Ok(lines[1..].to_vec())
    }
}

/// The commits `positive` reaches and no commit in `excluded` reaches, parents before children.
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

/// The commit each ref names, except the ref `skip` names. An annotated tag is peeled through every tag
/// to its commit, and a tag of anything else is left out.
fn ref_tips(slot: &Path, skip: Option<&str>) -> Result<Vec<String>, TrailerError> {
    let listed = text(
        slot,
        &[
            "for-each-ref",
            "--format=%(objecttype) %(objectname) %(refname)",
        ],
    )?;
    let mut tips = Vec::new();
    for line in listed.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [kind, sha, refname] = fields.as_slice() else {
            continue;
        };
        if skip == Some(*refname) {
            continue;
        }
        match *kind {
            "commit" => tips.push((*sha).to_owned()),
            "tag" => tips.extend(optional(
                slot,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("{sha}^{{commit}}"),
                ],
            )?),
            _ => {}
        }
    }
    Ok(tips)
}

/// The ref HEAD names, or `None` when HEAD is detached.
fn symbolic_head(slot: &Path) -> Result<Option<String>, TrailerError> {
    optional(slot, &["symbolic-ref", "-q", "HEAD"])
}

/// A Git answer that may be absent: exit status 1 means no answer, not a failure.
fn optional(slot: &Path, args: &[&str]) -> Result<Option<String>, TrailerError> {
    let step = args.first().copied().unwrap_or("git").to_owned();
    let output = crate::slot_git_command(slot)
        .args(args)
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

/// A requester as `pr_evidence` admits one: a GitHub login, or the `hmac-sha256:` pseudonym of an
/// account, and never a token-shaped value.
fn valid_requester(value: &str) -> bool {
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

/// A canonical UUIDv7: lower-case hexadecimal in 8-4-4-4-12 groups, version nibble 7 and variant nibble
/// 8, 9, a or b, as migration 0133 stores it.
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
    /// Every other header, continuation lines included, in the order they were written. Signature
    /// headers are not kept.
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
            } else if !(entry.starts_with(b"gpgsig ") || entry.starts_with(b"gpgsig-sha256 ")) {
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

    fn trailer_block(&self) -> Vec<String> {
        trailer_block(&String::from_utf8_lossy(&self.message))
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
}

/// The trailer block of a message: its last paragraph, when a paragraph comes before it and every line
/// of it is a trailer or continues one, with at least one trailer. The subject paragraph is never a
/// trailer block, as in Git.
fn trailer_block(message: &str) -> Vec<String> {
    let normalized = message.replace("\r\n", "\n");
    let text = normalized.trim_end();
    let Some((before, last)) = text.rsplit_once("\n\n") else {
        return Vec::new();
    };
    let lines: Vec<String> = last.lines().map(str::to_owned).collect();
    let is_block = !before.trim().is_empty()
        && lines.iter().any(|line| is_trailer(line))
        && lines
            .iter()
            .all(|line| is_trailer(line) || line.starts_with([' ', '\t']));
    if is_block {
        lines
    } else {
        Vec::new()
    }
}

/// Whether a line is a trailer: a token key of letters, digits and hyphens, a colon, then a value.
fn is_trailer(line: &str) -> bool {
    line.split_once(':').is_some_and(|(key, _)| {
        !key.is_empty()
            && key
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

/// Every value of the trailer `key` in a trailer block, in order. Git reads `Key: value` and `Key:value`
/// alike.
fn trailer_values<'a>(block: &'a [String], key: &str) -> Vec<&'a str> {
    block
        .iter()
        .filter_map(|line| Some(line.strip_prefix(key)?.strip_prefix(':')?.trim()))
        .collect()
}

/// The message with the trailer lines added. They join a trailer block at the end of the message, and
/// otherwise start a new paragraph, so the existing trailers stay one block for Git's parser. A message
/// with no subject gets `subject` first, because Git never reads trailers from the subject paragraph.
fn with_trailers(message: &[u8], subject: &str, lines: &[String]) -> Vec<u8> {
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
        let in_block = !trailer_block(&String::from_utf8_lossy(body)).is_empty();
        out.extend_from_slice(if in_block { b"\n" } else { b"\n\n" });
    }
    out.extend_from_slice(lines.join("\n").as_bytes());
    out.push(b'\n');
    out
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

/// Runs Git in the slot with the slot guard, so no hook or fsmonitor the agent wrote runs. Returns
/// stdout on success.
fn run(slot: &Path, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, TrailerError> {
    let step = args.first().copied().unwrap_or("git").to_owned();
    let failed = |detail: String| TrailerError::Git {
        step: step.clone(),
        detail,
    };
    let mut command = crate::slot_git_command(slot);
    command
        .args(args)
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
