//! Commit trailers that name the task a candidate delivers (DPES-741).
//!
//! The daemon stamps every commit of a local candidate with three trailers: `Task`, the task id;
//! `Requester`, the account the work is for; and `Correlation-Id`, the attempt's audit id. The stamp
//! runs when the candidate is created, before any check or delivery reads it. A commit that already
//! carries the three trailers keeps its id. Any other commit is written again with the same tree,
//! author and committer. A parent that was written again is replaced in its child's parent line, and
//! a signature header is dropped, because it signed the old object. The branch moves only after every
//! new commit is written, so a failure leaves the candidate as it was.
//!
//! The values are metadata only. A value with a line break, a control character or surrounding space
//! is refused before any commit is written, and the error names the field, never the value.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;

use thiserror::Error;

const TASK: &str = "Task";
const REQUESTER: &str = "Requester";
const CORRELATION: &str = "Correlation-Id";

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

/// Why a stamp or a check did not complete.
#[derive(Debug, Error)]
pub enum TrailerError {
    #[error("the {field} trailer is empty, has a line break or control character, or has surrounding space")]
    InvalidValue { field: &'static str },
    #[error("git {step} failed: {detail}")]
    Git { step: String, detail: String },
    #[error("a commit object is not in the form git writes")]
    MalformedCommit,
}

/// Stamps every commit in `base..HEAD` of the worktree at `slot`, then moves HEAD to the stamped tip,
/// and returns that tip. A commit that already carries the three trailers keeps its id unless one of
/// its parents was written again.
pub fn stamp_candidate(
    slot: &Path,
    base: &str,
    trailers: &CandidateTrailers<'_>,
) -> Result<String, TrailerError> {
    trailers.check()?;
    let lines = trailers.lines();
    let head = text(slot, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let range = format!("{base}..{head}");
    let listed = text(slot, &["rev-list", "--reverse", "--topo-order", &range])?;
    let mut rewritten: HashMap<String, String> = HashMap::new();
    for commit in listed.lines() {
        let raw = run(slot, &["cat-file", "commit", commit], None)?;
        let object = CommitObject::parse(&raw)?;
        let carries = object.carries(&lines);
        let parent_moved = object
            .parents
            .iter()
            .any(|parent| rewritten.contains_key(parent));
        if carries && !parent_moved {
            continue;
        }
        let parents: Vec<String> = object
            .parents
            .iter()
            .map(|parent| rewritten.get(parent).unwrap_or(parent).clone())
            .collect();
        let message = if carries {
            object.message.clone()
        } else {
            with_trailers(&object.message, &lines)
        };
        let bytes = object.render(&parents, &message);
        let written = text_with_input(
            slot,
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &bytes,
        )?;
        rewritten.insert(commit.to_owned(), written);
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

/// Whether every commit in `base..HEAD` of the worktree at `slot` names `task_id` in a `Task` trailer.
/// True when the range is empty.
pub fn names_task_on_every_commit(
    slot: &Path,
    base: &str,
    task_id: &str,
) -> Result<bool, TrailerError> {
    let range = format!("{base}..HEAD");
    let log = run(
        slot,
        &["log", "--no-show-signature", "--format=%B%x00", &range],
        None,
    )?;
    let wanted = format!("{TASK}: {task_id}");
    Ok(log
        .split(|byte| *byte == 0)
        .filter(|message| message.iter().any(|byte| !byte.is_ascii_whitespace()))
        .all(|message| {
            String::from_utf8_lossy(message)
                .lines()
                .any(|line| line.trim_end() == wanted)
        }))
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
        let mut entries: Vec<Vec<u8>> = Vec::new();
        // The header block ends at the first blank line, so an empty line here is never a header.
        let head = head.strip_suffix(b"\n").unwrap_or(head);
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

    fn carries(&self, lines: &[String]) -> bool {
        let message = String::from_utf8_lossy(&self.message);
        lines.iter().all(|line| {
            message
                .lines()
                .any(|candidate| candidate.trim_end() == line)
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
}

/// The message with the trailer lines added after its body, separated by a blank line. Trailing
/// whitespace of the body is dropped, so the trailers always end the message.
fn with_trailers(message: &[u8], lines: &[String]) -> Vec<u8> {
    let end = message
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(0, |last| last + 1);
    let mut out = message[..end].to_vec();
    if !out.is_empty() {
        out.extend_from_slice(b"\n\n");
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
