//! The worker status channel: the pure rules (DPES-1108 phase 4).
//!
//! A task worker is a headless CLI run with no input channel. It reports by appending one line
//! per event to a status file the brief names, in the daemon's data directory outside the
//! worktree. The daemon tails that file while the run lives and once more at exit. This module
//! parses the file; it reads no file and keeps no clock.
//!
//! Every line is untrusted worker output. A line is refused, never repaired: one that is too
//! long, is not UTF-8, holds a control, bidi or invisible character, names an unknown verb or a
//! malformed key is dropped and only its line number and refusal code are logged. A note is
//! data for the user and the orchestrator, never an instruction to either.
//!
//! Line form: `<verb> [key=<slug>] <note>`, where the key and the note are optional except that
//! `needs-decision` needs its question as the note.

use sha2::{Digest, Sha256};

use crate::question::{check_question, MAX_KEY_CHARS, MAX_QUESTION_BYTES};
use crate::task::WaitReason;

/// File name of the status file inside its per-attempt directory.
pub const STATUS_FILE_NAME: &str = "status";
/// Longest line, in bytes, without its line break: the verb, a key and a note of
/// [`MAX_QUESTION_BYTES`].
pub const MAX_LINE_BYTES: usize = MAX_QUESTION_BYTES + 96;
/// Most lines the daemon reads from one attempt's file. Later lines are ignored.
pub const MAX_LINES_PER_ATTEMPT: u32 = 200;
/// Most lines one read takes. The daemon reads about once a second while a run lives, so this
/// is the rate limit; lines over it wait for the next read.
pub const MAX_LINES_PER_READ: u32 = 20;
/// Most bytes the daemon reads from one status file.
pub const MAX_FILE_BYTES: u64 = (MAX_LINES_PER_ATTEMPT as u64) * (MAX_LINE_BYTES as u64 + 1);
/// Most questions one wait raises. Later `needs-decision` lines of the same run are recorded
/// as events but raise no question, so the answers of one resume stay within one command line.
pub const MAX_QUESTIONS_PER_WAIT: usize = 3;

/// Longest pull request URL a `pr-opened` line may name. The store's claim row holds the same bound.
pub const MAX_PULL_REQUEST_URL_BYTES: usize = 512;
/// Longest head branch a `pr-opened` line may name. The store's claim row holds the same bound.
const MAX_HEAD_BRANCH_BYTES: usize = 255;

/// What a status line reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusVerb {
    Working,
    NeedsDecision,
    Blocked,
    /// The worker opened its own pull request. Its note is `<url> <head-branch>`.
    PullRequestOpened,
    Done,
    Failed,
}

impl StatusVerb {
    pub const ALL: [Self; 6] = [
        Self::Working,
        Self::NeedsDecision,
        Self::Blocked,
        Self::PullRequestOpened,
        Self::Done,
        Self::Failed,
    ];

    /// The word a worker writes, which is also the stored value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::NeedsDecision => "needs-decision",
            Self::Blocked => "blocked",
            Self::PullRequestOpened => "pr-opened",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|verb| verb.as_str() == word)
    }
}

/// One accepted line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusLine {
    pub verb: StatusVerb,
    pub key: Option<String>,
    pub note: Option<String>,
}

/// Why a line was refused. The code is logged; the text never is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineError {
    TooLong,
    NotText,
    UnknownVerb,
    BadKey,
    /// A `needs-decision` line without a question, or a note the question rules refuse.
    BadNote,
}

impl LineError {
    pub const fn code(self) -> &'static str {
        match self {
            Self::TooLong => "too_long",
            Self::NotText => "not_text",
            Self::UnknownVerb => "unknown_verb",
            Self::BadKey => "bad_key",
            Self::BadNote => "bad_note",
        }
    }
}

/// Parses one line, without its line break. A trailing carriage return is allowed.
pub fn parse_line(line: &str) -> Result<StatusLine, LineError> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    if line.len() > MAX_LINE_BYTES {
        return Err(LineError::TooLong);
    }
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let verb = StatusVerb::parse(verb).ok_or(LineError::UnknownVerb)?;
    let mut rest = rest.trim_start_matches(' ');
    let mut key = None;
    if let Some(after) = rest.strip_prefix("[key=") {
        let (slug, tail) = after.split_once(']').ok_or(LineError::BadKey)?;
        let shaped = (1..=MAX_KEY_CHARS).contains(&slug.len())
            && slug
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !shaped {
            return Err(LineError::BadKey);
        }
        key = Some(slug.to_owned());
        rest = tail.trim_start_matches(' ');
    }
    let note = rest.trim_end();
    if note.contains('\r') {
        return Err(LineError::NotText);
    }
    let note = (!note.is_empty()).then(|| note.to_owned());
    // The question rules are the store's, so a parsed question can always be raised.
    match &note {
        Some(text) if check_question(text, &[], key.as_deref()).is_err() => {
            return Err(LineError::BadNote)
        }
        Some(text)
            if verb == StatusVerb::PullRequestOpened && split_pull_request(text).is_none() =>
        {
            return Err(LineError::BadNote)
        }
        None if verb == StatusVerb::NeedsDecision || verb == StatusVerb::PullRequestOpened => {
            return Err(LineError::BadNote)
        }
        _ => {}
    }
    Ok(StatusLine { verb, key, note })
}

/// The URL and head branch of a `pr-opened` note, `<url> <head-branch>` with one space between
/// them. The URL is an `https` link and neither part holds a space. Whether the branch is a safe
/// name is the daemon's check, against the Git rules.
fn split_pull_request(note: &str) -> Option<(&str, &str)> {
    let (url, branch) = note.split_once(' ')?;
    let plain = |part: &str| !part.is_empty() && !part.contains(char::is_whitespace);
    (url.starts_with("https://")
        && url.len() <= MAX_PULL_REQUEST_URL_BYTES
        && plain(url)
        && plain(branch)
        && branch.len() <= MAX_HEAD_BRANCH_BYTES)
        .then_some((url, branch))
}

/// The pull request a status line reports, when it is a `pr-opened` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestReport {
    pub url: String,
    pub head_branch: String,
}

/// The pull request a line reports, or `None` for any other line.
pub fn pull_request_report(line: &StatusLine) -> Option<PullRequestReport> {
    if line.verb != StatusVerb::PullRequestOpened {
        return None;
    }
    let (url, head_branch) = split_pull_request(line.note.as_deref()?)?;
    Some(PullRequestReport {
        url: url.to_owned(),
        head_branch: head_branch.to_owned(),
    })
}

/// The lines one read takes from a status file.
#[derive(Debug, PartialEq, Eq)]
pub struct Read {
    /// Each line with its 1-based number in the file. Blank lines are skipped, not listed.
    pub lines: Vec<(u32, Result<StatusLine, LineError>)>,
    /// The number of the last line this read consumed, blank or not. The next read starts
    /// after it.
    pub through: u32,
}

/// Reads the lines after line `after` of `content`. Only lines that end with a line break are
/// taken, unless `last` is set (the run has exited, so a final line without one is complete).
/// At most [`MAX_LINES_PER_READ`] lines are taken, and none past [`MAX_LINES_PER_ATTEMPT`].
pub fn read_lines(content: &[u8], after: u32, last: bool) -> Read {
    let mut lines = Vec::new();
    let mut through = after;
    let mut pieces = content.split_inclusive(|byte| *byte == b'\n');
    let mut number = 0_u32;
    for piece in pieces.by_ref() {
        number += 1;
        if number <= after {
            continue;
        }
        if number > MAX_LINES_PER_ATTEMPT || number - after > MAX_LINES_PER_READ {
            break;
        }
        let complete = piece.ends_with(b"\n");
        if !complete && !last {
            break;
        }
        through = number;
        let body = piece.strip_suffix(b"\n").unwrap_or(piece);
        if body.iter().all(|byte| matches!(byte, b' ' | b'\t' | b'\r')) {
            continue;
        }
        let parsed = std::str::from_utf8(body)
            .map_err(|_| LineError::NotText)
            .and_then(parse_line);
        lines.push((number, parsed));
    }
    Read { lines, through }
}

/// How a run that exited cleanly is settled, from the lines it reported. A wait wins over any
/// claim: a `needs-decision` line stays a decision even if a `done` follows it, a decision wins
/// over a blocker, and a blocker over an opened pull request. An opened pull request waits for
/// its outcome, so it wins over a `failed` claim too. With no wait, a `failed` claim fails the
/// attempt, since a worker that says it failed is believed in the safe direction. A `done` claim
/// decides nothing: the candidate commit and verification do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settlement {
    Wait(WaitReason),
    ReportedFailure(Option<String>),
    Ordinary,
}

pub fn settle(lines: &[StatusLine]) -> Settlement {
    let has = |verb| lines.iter().any(|line| line.verb == verb);
    if has(StatusVerb::NeedsDecision) {
        return Settlement::Wait(WaitReason::Decision);
    }
    if has(StatusVerb::Blocked) {
        return Settlement::Wait(WaitReason::Blocker);
    }
    if has(StatusVerb::PullRequestOpened) {
        return Settlement::Wait(WaitReason::PullRequest);
    }
    match lines
        .iter()
        .rev()
        .find(|line| matches!(line.verb, StatusVerb::Done | StatusVerb::Failed))
    {
        Some(line) if line.verb == StatusVerb::Failed => {
            Settlement::ReportedFailure(line.note.clone())
        }
        _ => Settlement::Ordinary,
    }
}

/// How far a worker is through the checklist the brief asks for on a whole-set task: the
/// `<checked>/<total>` a `working` note starts with, such as `working 40/120 the CLI guides`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub checked: u32,
    pub total: u32,
}

impl Progress {
    pub const fn remaining(self) -> u32 {
        self.total - self.checked
    }
}

/// The progress a line reports, when it is a `working` line whose note starts with
/// `<checked>/<total>` and the count is possible.
pub fn progress(line: &StatusLine) -> Option<Progress> {
    if line.verb != StatusVerb::Working {
        return None;
    }
    let count = line.note.as_deref()?.split(' ').next()?;
    let (checked, total) = count.split_once('/')?;
    let number = |text: &str| -> Option<u32> {
        (!text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    let (checked, total) = (number(checked)?, number(total)?);
    (total > 0 && checked <= total).then_some(Progress { checked, total })
}

/// Most times MCAO resumes one run's worker because it stopped with checklist items left.
pub const MAX_CONTINUES: u32 = 12;

/// Whether MCAO resumes a worker that ended its turn cleanly before finishing its checklist, and
/// the progress it resumes from. `lines` are the session's own, `before` is the progress the
/// session started from and `continues` how many times this run was resumed so already. A
/// question for the user or an opened pull request is never skipped. An absent baseline counts
/// as zero, and a session that checked nothing more than the one before it is settled as it
/// reported, so a real block reaches the user after one try.
pub fn continuation(
    lines: &[StatusLine],
    before: Option<Progress>,
    continues: u32,
) -> Option<Progress> {
    if continues >= MAX_CONTINUES
        || lines
            .iter()
            .any(|line| line.verb == StatusVerb::PullRequestOpened)
        || matches!(
            settle(lines),
            Settlement::Wait(WaitReason::Decision | WaitReason::PullRequest)
        )
    {
        return None;
    }
    let now = lines.iter().rev().find_map(progress)?;
    let baseline = before.map_or(0, |before| before.checked);
    let advanced = now.checked > baseline;
    (now.remaining() > 0 && advanced).then_some(now)
}

/// The id of the question a `needs-decision` line raises: stable for the attempt and line, so
/// reading the file again raises nothing twice. 39 characters, under the store's 128.
pub fn question_id(attempt_id: &str, line: u32) -> String {
    let digest = Sha256::digest(format!("{attempt_id}\n{line}").as_bytes());
    let hex: String = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("worker-{hex}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(verb: StatusVerb, note: Option<&str>) -> StatusLine {
        StatusLine {
            verb,
            key: None,
            note: note.map(str::to_owned),
        }
    }

    #[test]
    fn a_line_has_a_verb_an_optional_key_and_an_optional_note() {
        assert_eq!(
            parse_line("needs-decision [key=db-choice] Use SQLite or Postgres?"),
            Ok(StatusLine {
                verb: StatusVerb::NeedsDecision,
                key: Some("db-choice".into()),
                note: Some("Use SQLite or Postgres?".into()),
            })
        );
        assert_eq!(parse_line("done"), Ok(line(StatusVerb::Done, None)));
        assert_eq!(
            parse_line("blocked  the test database is down \r"),
            Ok(line(StatusVerb::Blocked, Some("the test database is down")))
        );
        for verb in StatusVerb::ALL {
            assert_eq!(StatusVerb::parse(verb.as_str()), Some(verb));
        }
    }

    #[test]
    fn a_line_is_refused_rather_than_repaired() {
        for (text, error) in [
            ("finished all of it", LineError::UnknownVerb),
            ("Done", LineError::UnknownVerb),
            ("", LineError::UnknownVerb),
            ("blocked [key=Not A Slug] x", LineError::BadKey),
            ("blocked [key=unclosed x", LineError::BadKey),
            ("blocked [key=] x", LineError::BadKey),
            ("needs-decision", LineError::BadNote),
            ("needs-decision [key=a]", LineError::BadNote),
            ("working \u{202E}evil", LineError::BadNote),
            ("working a\u{0007}bell", LineError::BadNote),
            ("working a\rb", LineError::NotText),
        ] {
            assert_eq!(parse_line(text), Err(error), "{text:?}");
        }
        let long = format!("working {}", "x".repeat(MAX_LINE_BYTES));
        assert_eq!(parse_line(&long), Err(LineError::TooLong));
        let long_question = format!("needs-decision {}", "q".repeat(MAX_QUESTION_BYTES + 1));
        assert_eq!(parse_line(&long_question), Err(LineError::BadNote));
    }

    #[test]
    fn a_read_takes_whole_lines_after_the_last_one_and_keeps_numbering() {
        let file = b"working reading the parser\n\nbogus line\nblocked no network\npartial";
        let read = read_lines(file, 0, false);
        assert_eq!(read.through, 4);
        assert_eq!(
            read.lines,
            vec![
                (1, Ok(line(StatusVerb::Working, Some("reading the parser")))),
                (3, Err(LineError::UnknownVerb)),
                (4, Ok(line(StatusVerb::Blocked, Some("no network")))),
            ]
        );
        // The unfinished last line waits until the run has exited.
        assert_eq!(read_lines(file, 4, false).lines, vec![]);
        let last = read_lines(file, 4, true);
        assert_eq!(last.through, 5);
        assert_eq!(last.lines, vec![(5, Err(LineError::UnknownVerb))]);
        // Invalid UTF-8 is refused as one line, not the file.
        let bytes = b"working ok\n\xff\xfe\n";
        assert_eq!(
            read_lines(bytes, 0, true).lines[1],
            (2, Err(LineError::NotText))
        );
    }

    #[test]
    fn a_read_is_bounded_per_read_and_per_attempt() {
        let file = "working step\n".repeat(MAX_LINES_PER_ATTEMPT as usize + 50);
        let first = read_lines(file.as_bytes(), 0, true);
        assert_eq!(first.lines.len(), MAX_LINES_PER_READ as usize);
        assert_eq!(first.through, MAX_LINES_PER_READ);
        let mut after = 0;
        let mut taken = 0;
        loop {
            let read = read_lines(file.as_bytes(), after, true);
            if read.through == after {
                break;
            }
            taken += read.lines.len();
            after = read.through;
        }
        assert_eq!(taken, MAX_LINES_PER_ATTEMPT as usize);
        assert_eq!(after, MAX_LINES_PER_ATTEMPT);
    }

    #[test]
    fn a_wait_wins_over_any_claim_and_only_failed_is_believed() {
        use StatusVerb::*;
        let settle_of = |verbs: &[StatusVerb]| {
            settle(
                &verbs
                    .iter()
                    .map(|verb| line(*verb, Some("note")))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(settle_of(&[]), Settlement::Ordinary);
        assert_eq!(settle_of(&[Working, Done]), Settlement::Ordinary);
        assert_eq!(
            settle_of(&[NeedsDecision, Done]),
            Settlement::Wait(WaitReason::Decision)
        );
        assert_eq!(
            settle_of(&[Blocked, NeedsDecision]),
            Settlement::Wait(WaitReason::Decision)
        );
        assert_eq!(
            settle_of(&[Working, Blocked, Done]),
            Settlement::Wait(WaitReason::Blocker)
        );
        assert_eq!(
            settle_of(&[Failed, Done]),
            Settlement::Ordinary,
            "the last claim counts"
        );
        assert_eq!(
            settle_of(&[Done, Failed]),
            Settlement::ReportedFailure(Some("note".into()))
        );
    }

    #[test]
    fn an_opened_pull_request_waits_unless_the_worker_needs_help() {
        use StatusVerb::*;
        let settle_of = |verbs: &[StatusVerb]| {
            settle(
                &verbs
                    .iter()
                    .map(|verb| line(*verb, Some("note")))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            settle_of(&[PullRequestOpened, Done]),
            Settlement::Wait(WaitReason::PullRequest)
        );
        assert_eq!(
            settle_of(&[Failed, PullRequestOpened]),
            Settlement::Wait(WaitReason::PullRequest),
            "an opened pull request outranks a failed claim"
        );
        assert_eq!(
            settle_of(&[PullRequestOpened, Blocked]),
            Settlement::Wait(WaitReason::Blocker)
        );
        assert_eq!(
            settle_of(&[PullRequestOpened, NeedsDecision]),
            Settlement::Wait(WaitReason::Decision)
        );
    }

    #[test]
    fn a_pull_request_line_names_an_https_url_and_one_head_branch() {
        let url = "https://github.com/acme/widgets/pull/7";
        let parsed = parse_line(&format!("pr-opened {url} feat/DPES-1108_pr-wait")).unwrap();
        assert_eq!(parsed.verb, StatusVerb::PullRequestOpened);
        assert_eq!(
            pull_request_report(&parsed),
            Some(PullRequestReport {
                url: url.into(),
                head_branch: "feat/DPES-1108_pr-wait".into(),
            })
        );
        assert_eq!(pull_request_report(&line(StatusVerb::Done, None)), None);
    }

    #[test]
    fn a_pull_request_line_without_one_https_url_and_one_branch_is_refused() {
        let url = "https://github.com/acme/widgets/pull/7";
        let long_url = format!("https://{}", "a".repeat(MAX_PULL_REQUEST_URL_BYTES));
        for text in [
            "pr-opened".to_owned(),
            "pr-opened ".to_owned(),
            format!("pr-opened {url}"),
            "pr-opened http://github.com/acme/widgets/pull/7 feat/x".to_owned(),
            format!("pr-opened {url} feat/x extra"),
            format!("pr-opened {url}  feat/x"),
            format!("pr-opened {long_url} feat/x"),
            format!("pr-opened {url} {}", "b".repeat(MAX_HEAD_BRANCH_BYTES + 1)),
        ] {
            assert_eq!(parse_line(&text), Err(LineError::BadNote), "{text:?}");
        }
    }

    #[test]
    fn a_working_line_names_no_pull_request_however_it_reads() {
        let looks_like_one = Some("https://github.com/a/b/pull/1 feat/x");
        assert_eq!(
            pull_request_report(&line(StatusVerb::Working, looks_like_one)),
            None
        );
    }

    #[test]
    fn a_working_line_reports_progress_only_as_a_leading_possible_count() {
        let at = |note: &str| progress(&line(StatusVerb::Working, Some(note)));
        assert_eq!(
            at("40/120 checking the CLI guides"),
            Some(Progress {
                checked: 40,
                total: 120
            })
        );
        assert_eq!(
            at("0/3"),
            Some(Progress {
                checked: 0,
                total: 3
            })
        );
        for note in [
            "checking 40/120",
            "121/120 over",
            "1/0",
            "-1/3",
            "1 /3",
            "a/3",
            "99999999999/99999999999",
        ] {
            assert_eq!(at(note), None, "{note:?}");
        }
        assert_eq!(progress(&line(StatusVerb::Done, Some("3/3 all"))), None);
    }

    #[test]
    fn a_worker_that_stops_with_items_left_is_continued_while_it_makes_progress() {
        use StatusVerb::*;
        let lines = |pairs: &[(StatusVerb, &str)]| -> Vec<StatusLine> {
            pairs
                .iter()
                .map(|(verb, note)| line(*verb, Some(note)))
                .collect()
        };
        let at = |checked, total| Progress { checked, total };
        let stopped = lines(&[(Working, "2/5 batch one"), (Failed, "the rest is left")]);
        assert_eq!(continuation(&stopped, None, 0), Some(at(2, 5)));
        assert_eq!(continuation(&stopped, Some(at(1, 5)), 3), Some(at(2, 5)));
        let blocked = lines(&[(Working, "3/5"), (Blocked, "the rest needs review")]);
        assert_eq!(continuation(&blocked, Some(at(2, 5)), 1), Some(at(3, 5)));

        assert_eq!(
            continuation(&stopped, Some(at(2, 5)), 1),
            None,
            "no progress"
        );
        let no_initial_progress = lines(&[(Working, "0/353"), (Blocked, "permission denied")]);
        assert_eq!(
            continuation(&no_initial_progress, None, 0),
            None,
            "an absent baseline is zero"
        );
        assert_eq!(continuation(&stopped, None, MAX_CONTINUES), None, "bounded");
        let finished = lines(&[(Working, "5/5"), (Done, "all checked")]);
        assert_eq!(continuation(&finished, None, 0), None);
        assert_eq!(continuation(&lines(&[(Failed, "gave up")]), None, 0), None);
        let asks = lines(&[(Working, "2/5"), (NeedsDecision, "Which one?")]);
        assert_eq!(continuation(&asks, None, 0), None);
        let opened = lines(&[
            (Working, "2/5"),
            (PullRequestOpened, "https://github.com/a/b/pull/1 feat/x"),
        ]);
        assert_eq!(continuation(&opened, None, 0), None);
        let blocked_after_opening = lines(&[
            (Working, "2/5"),
            (PullRequestOpened, "https://github.com/a/b/pull/1 feat/x"),
            (Blocked, "waiting for review"),
        ]);
        assert_eq!(
            settle(&blocked_after_opening),
            Settlement::Wait(WaitReason::Blocker),
            "settlement keeps its existing blocker precedence"
        );
        assert_eq!(
            continuation(&blocked_after_opening, None, 0),
            None,
            "an opened pull request is never masked by settlement"
        );
    }

    #[test]
    fn a_question_id_is_stable_per_attempt_and_line() {
        let id = question_id("t-1-attempt-1", 3);
        assert_eq!(id, question_id("t-1-attempt-1", 3));
        assert_ne!(id, question_id("t-1-attempt-1", 4));
        assert_ne!(id, question_id("t-1-attempt-2", 3));
        assert_eq!(id.len(), 39);
        assert!(id.starts_with("worker-"));
    }
}
