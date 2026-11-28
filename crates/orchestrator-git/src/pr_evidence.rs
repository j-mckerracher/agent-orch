//! Builds the body of a pull request that delivers a cloud-imported result.
//!
//! The body is generated from typed fields only, so no text returned by a cloud
//! run reaches it. Identifiers parse into newtypes that accept one grammar each.
//! Free text, here the verification command names, is screened. A value with a
//! URL, a credential shape or a non-printable character fails the whole build
//! with an error that names the field and never the value. The build refuses
//! rather than redacts: a redacted body would look complete while hiding that a
//! value was rejected. Screened text is escaped, so Markdown in it cannot open a
//! heading, a comment or a block.
//!
//! The section order and checklist text follow the organization's pull request
//! template. `tests/fixtures/org_pr_template.md` is the snapshot that the golden
//! test compares against. Lists are budgeted in bytes. A list that runs over
//! says how many entries it left out, and every body stays under GitHub's
//! 65,536-character limit.

mod template;

use std::num::NonZeroU32;

use crate::verification::CommandStatus;
use orchestrator_core::work_item::{is_jira_key, is_owner, is_repo};
use thiserror::Error;

pub use template::ChangeType;

/// GitHub refuses a pull request body over this many characters. The byte
/// budgets below keep every body under it.
pub const MAX_PR_BODY_BYTES: usize = 65_536;
/// Byte budget for the verification command list.
pub const VERIFICATION_LIST_BUDGET_BYTES: usize = 48 * 1024;
/// Byte budget for the CI run link list.
pub const RUN_LIST_BUDGET_BYTES: usize = 8 * 1024;
/// Longest verification command name, in bytes, before escaping.
pub const MAX_COMMAND_NAME_BYTES: usize = 512;

/// Prefix of the Jira links in the Ticket section.
const JIRA_BROWSE_URL: &str = "https://mccdh.atlassian.net/browse/";
/// Prefix of the CI run links in the Workflow Runs section.
const GITHUB_URL: &str = "https://github.com/";
/// Credential prefixes in the forms providers issue them. Matched case-sensitively.
const CREDENTIAL_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "AKIA",
    "AIza",
    "ya29.",
    "xoxb-",
    "xoxp-",
    "sk-ant-",
    "sk-proj-",
    "-----BEGIN",
];
/// Parameter names of signed URLs and authorization headers. Matched case-insensitively.
/// Secret options and assignments are matched by `SENSITIVE_KEY_SUFFIXES` instead.
const CREDENTIAL_MARKERS: &[&str] = &["x-amz-", "x-goog-", "bearer ", "authorization:"];
/// Ends of option and assignment names whose value is a secret, matched on the name with
/// separators removed and case folded: `--api-key`, `AWS_SECRET_ACCESS_KEY`, and the SAS `sig`.
const SENSITIVE_KEY_SUFFIXES: &[&str] = &[
    "accesskey",
    "apikey",
    "authorization",
    "bearer",
    "credential",
    "credentials",
    "passwd",
    "password",
    "privatekey",
    "secret",
    "secretkey",
    "sig",
    "signature",
    "token",
];
/// The fixed Testing line. The cloud manifest marks its tests as self-reported.
const SELF_REPORTED_LINE: &str = "Tests were self-reported by the cloud run. The manifest marks them `self-reported` and `independent_verification` is false, so they are not independent verification.";

/// A Jira work-item key such as `DPES-880`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JiraKey(String);

impl JiraKey {
    /// Parses a key with the grammar that `orchestrator_core` uses for pasted keys.
    pub fn parse(value: &str) -> Result<Self, EvidenceError> {
        checked(value, is_jira_key(value), "Jira key").map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A cloud run identifier, `run_` followed by 32 lowercase hex digits, the grammar
/// of the protocol's run id pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunId(String);

impl RunId {
    pub fn parse(value: &str) -> Result<Self, EvidenceError> {
        let valid = value
            .strip_prefix("run_")
            .is_some_and(|hex| hex.len() == 32 && hex.bytes().all(is_lower_hex));
        checked(value, valid, "run id").map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A full lowercase SHA-1 commit id, the form the cloud import accepts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitSha(String);

impl CommitSha {
    pub fn parse(value: &str) -> Result<Self, EvidenceError> {
        let valid = value.len() == 40 && value.bytes().all(is_lower_hex);
        checked(value, valid, "commit id").map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The GitHub repository whose Actions runs the Workflow Runs section links.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSlug {
    owner: String,
    name: String,
}

impl RepoSlug {
    pub fn parse(owner: &str, name: &str) -> Result<Self, EvidenceError> {
        if !(is_owner(owner) && is_repo(name)) {
            return Err(EvidenceError::InvalidIdentifier { kind: "repository" });
        }
        Ok(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// The only import outcome that reaches a body. A refused import never gets one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportStatus {
    /// The bundle verified, the tree passed its checks, and the review ref names the candidate.
    Verified,
}

impl ImportStatus {
    const fn label(self) -> &'static str {
        match self {
            Self::Verified => "verified",
        }
    }
}

/// Provenance of a cloud run's test results. The import rule requires `self-reported`,
/// so no other value exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestProvenance {
    SelfReportedByCloudRun,
}

/// One verification command as the verification store recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationOutcome {
    /// Program and arguments as the verifier recorded them. Screened before use.
    pub name: String,
    /// Process outcome, recorded beside the exit code: output-capture failure is `Failed` with exit 0.
    pub status: CommandStatus,
    /// Exit code, or `None` when the process was killed or never started.
    pub exit_status: Option<i32>,
    /// Wall time in milliseconds.
    pub duration_ms: u64,
}

/// Structured facts about one cloud-imported candidate. The body is built from these alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub jira: JiraKey,
    pub run: RunId,
    pub attempt: NonZeroU32,
    pub base: CommitSha,
    pub candidate: CommitSha,
    pub repo: RepoSlug,
    pub change_type: ChangeType,
    pub import_status: ImportStatus,
    pub tests: TestProvenance,
    pub outcomes: Vec<VerificationOutcome>,
    /// GitHub Actions run ids for the pull request's CI runs, in the order the forge lists them.
    pub ci_run_ids: Vec<u64>,
}

/// Why a body was not built. Each variant names a field, and none carries a value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EvidenceError {
    #[error("{kind} is not in the expected form")]
    InvalidIdentifier { kind: &'static str },
    #[error("{field} must be non-empty printable ASCII within its length limit")]
    InvalidText { field: String },
    #[error("{field} contains a URL, so the body is refused rather than redacted")]
    UrlLike { field: String },
    #[error("{field} looks like a credential, so the body is refused rather than redacted")]
    CredentialLike { field: String },
}

/// Builds the pull request body for one cloud-imported candidate.
///
/// Pure and deterministic: identical input gives identical bytes.
pub fn build_evidence_body(evidence: &Evidence) -> Result<String, EvidenceError> {
    let outcomes = screen_outcomes(&evidence.outcomes)?;
    let sections = [
        summary(evidence),
        ticket(evidence),
        plan_and_rationale(),
        type_of_change(evidence.change_type),
        changes(evidence),
        testing(evidence.tests, &outcomes),
        workflow_runs(evidence),
        key_decisions(evidence),
        breaking_changes(),
        screenshots(),
        reviewer_focus(),
        checklist(),
    ];
    let mut body = sections.join("\n\n");
    body.push('\n');
    // The budgets bound every variable list, and the fixed text is far below the
    // limit. The large-list test checks the bound on a worst-case input.
    debug_assert!(body.len() <= MAX_PR_BODY_BYTES);
    Ok(body)
}

fn summary(evidence: &Evidence) -> String {
    format!(
        "## Summary\n\nReview candidate `{}` for `{}`: cloud run `{}`, attempt {}, on base `{}`. This body is built from structured fields only, and no text returned by the cloud run is included.",
        evidence.candidate.as_str(),
        evidence.jira.as_str(),
        evidence.run.as_str(),
        evidence.attempt,
        evidence.base.as_str(),
    )
}

fn ticket(evidence: &Evidence) -> String {
    let key = evidence.jira.as_str();
    let url = format!("{JIRA_BROWSE_URL}{key}");
    format!(
        "## Ticket\n\n{url}\n\n<!-- ai-pr-review:work-items:start -->\n```yaml\nschema_version: \"1.0\"\n\nprimary:\n  provider: jira\n  id: {key}\n  url: {url}\n```\n<!-- ai-pr-review:work-items:end -->"
    )
}

fn plan_and_rationale() -> String {
    "## Plan/Rationale\n\nDelivers the verified result of one cloud run as a pull request, so a person can review the candidate before anything merges. Merging stays with the person who owns the repository.".to_owned()
}

fn type_of_change(selected: ChangeType) -> String {
    let boxes: Vec<String> = ChangeType::ALL
        .iter()
        .map(|&change| {
            let mark = if change == selected { 'x' } else { ' ' };
            format!("- [{mark}] {}", change.label())
        })
        .collect();
    format!("## Type of Change\n\n{}", boxes.join("\n"))
}

fn changes(evidence: &Evidence) -> String {
    format!(
        "## Changes\n\n- Candidate commit `{}` on base `{}`. The commit is the change record, so this body lists no file changes.",
        evidence.candidate.as_str(),
        evidence.base.as_str(),
    )
}

fn testing(tests: TestProvenance, outcomes: &[ScreenedOutcome<'_>]) -> String {
    let TestProvenance::SelfReportedByCloudRun = tests;
    let mut section = format!("## Testing\n\n{SELF_REPORTED_LINE}");
    if outcomes.is_empty() {
        section.push_str("\n\nVerification commands recorded: 0. No check outcome was supplied, so this body claims no check passed.");
    } else {
        let lines: Vec<String> = outcomes.iter().map(outcome_line).collect();
        section.push_str("\n\n");
        section.push_str(&list_block(
            "Verification commands recorded",
            &lines,
            VERIFICATION_LIST_BUDGET_BYTES,
        ));
    }
    section
}

fn workflow_runs(evidence: &Evidence) -> String {
    let heading = "## Workflow Runs (AI Agents only)";
    if evidence.ci_run_ids.is_empty() {
        return format!(
            "{heading}\n\nNo CI run links were supplied when this body was built. Add them once the runs exist, or explain why there were none, as the template asks."
        );
    }
    let repo = &evidence.repo;
    let lines: Vec<String> = evidence
        .ci_run_ids
        .iter()
        .map(|id| {
            format!(
                "- {GITHUB_URL}{}/{}/actions/runs/{id}",
                repo.owner, repo.name
            )
        })
        .collect();
    let list = list_block("CI run links", &lines, RUN_LIST_BUDGET_BYTES);
    format!("{heading}\n\n<details>\n<summary>Show run links</summary>\n\n{list}\n\n</details>")
}

fn key_decisions(evidence: &Evidence) -> String {
    format!(
        "## Key Decisions (AI Agents only)\n\n- Candidate `{}` is cloud run `{}`, attempt {}, on base `{}`. Import status: {}.\n- Tests are recorded as self-reported, because the cloud manifest marks them so.\n- Free text is screened and escaped. A URL or a credential-shaped value stops the build instead of being redacted.",
        evidence.candidate.as_str(),
        evidence.run.as_str(),
        evidence.attempt,
        evidence.base.as_str(),
        evidence.import_status.label(),
    )
}

fn breaking_changes() -> String {
    "## Breaking Changes & Migration Notes (if applicable)\n\nNot assessed by the body builder. The author completes this section for a breaking change.".to_owned()
}

fn screenshots() -> String {
    "## Screenshots (if applicable)\n\nNot assessed by the body builder. The author completes this section for a UI change.".to_owned()
}

fn reviewer_focus() -> String {
    "## Reviewer Focus\n\n- Checklist items are for the author to check. This body checks none of them.\n- A count line that says `not listed` means its list was cut at the byte budget. The omitted entries are not in this body.".to_owned()
}

fn checklist() -> String {
    let groups: Vec<String> = template::CHECKLIST
        .iter()
        .map(|(heading, items)| {
            let boxes: Vec<String> = items.iter().map(|item| format!("- [ ] {item}")).collect();
            format!("{heading}\n\n{}", boxes.join("\n"))
        })
        .collect();
    format!("## Checklist\n\n{}", groups.join("\n\n"))
}

/// A verification outcome whose name has passed screening. It borrows the input.
struct ScreenedOutcome<'a> {
    name: &'a str,
    status: CommandStatus,
    exit_status: Option<i32>,
    duration_ms: u64,
}

fn screen_outcomes(
    outcomes: &[VerificationOutcome],
) -> Result<Vec<ScreenedOutcome<'_>>, EvidenceError> {
    outcomes
        .iter()
        .enumerate()
        .map(|(index, outcome)| {
            let name = screen_text(&outcome.name, MAX_COMMAND_NAME_BYTES)
                .map_err(|fault| text_error(fault, format!("verification[{index}].name")))?;
            Ok(ScreenedOutcome {
                name,
                status: outcome.status,
                exit_status: outcome.exit_status,
                duration_ms: outcome.duration_ms,
            })
        })
        .collect()
}

/// Why a free-text value was refused. It carries no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextFault {
    Invalid,
    Url,
    Credential,
}

fn text_error(fault: TextFault, field: String) -> EvidenceError {
    match fault {
        TextFault::Invalid => EvidenceError::InvalidText { field },
        TextFault::Url => EvidenceError::UrlLike { field },
        TextFault::Credential => EvidenceError::CredentialLike { field },
    }
}

/// Refuses a free-text value that is empty, too long, not printable ASCII, or that
/// has a URL or a credential shape. Control characters are refused, not trimmed, so a
/// trailing newline cannot vanish. Only spaces at the ends are trimmed. Nothing is redacted.
fn screen_text(value: &str, max_bytes: usize) -> Result<&str, TextFault> {
    let printable = value.bytes().all(|byte| (0x20..=0x7E).contains(&byte));
    if !printable || value.len() > max_bytes {
        return Err(TextFault::Invalid);
    }
    let text = value.trim_matches(' ');
    if text.is_empty() {
        return Err(TextFault::Invalid);
    }
    if has_url_shape(text) {
        return Err(TextFault::Url);
    }
    let lowered = text.to_ascii_lowercase();
    let credential = CREDENTIAL_PREFIXES
        .iter()
        .any(|prefix| text.contains(prefix))
        || CREDENTIAL_MARKERS
            .iter()
            .any(|marker| lowered.contains(marker))
        || names_a_secret(text);
    if credential {
        return Err(TextFault::Credential);
    }
    Ok(text)
}

/// True for text that carries a URL: a scheme, a protocol-relative `//`, a `host.tld/path`
/// form, or a query with `key=value` pairs. A schemeless signed URL matches one of these.
fn has_url_shape(text: &str) -> bool {
    text.contains("://")
        || text.contains("//")
        || text
            .find('?')
            .is_some_and(|query| text[query..].contains('='))
        || text.split_whitespace().any(looks_like_host_and_path)
}

/// True for `label.label.tld/...`: a dotted host whose last label is alphabetic, before the first slash.
fn looks_like_host_and_path(token: &str) -> bool {
    let Some((host, _path)) = token.split_once('/') else {
        return false;
    };
    let labels: Vec<&str> = host.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        && labels
            .last()
            .is_some_and(|tld| tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic()))
}

/// True when a word names a secret: `--key value`, `--key=value`, or `KEY=value`.
fn names_a_secret(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    words.iter().enumerate().any(|(index, word)| {
        let bare = word.trim_start_matches('-');
        let (key, assigned) = match bare.split_once('=') {
            Some((key, _value)) => (key, true),
            None => (bare, false),
        };
        let option_value = word.starts_with('-')
            && words
                .get(index + 1)
                .is_some_and(|next| !next.starts_with('-'));
        is_secret_key(key) && (assigned || option_value)
    })
}

/// True when the name, with separators removed and case folded, ends with a sensitive suffix.
fn is_secret_key(key: &str) -> bool {
    let folded: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    SENSITIVE_KEY_SUFFIXES
        .iter()
        .any(|suffix| folded.ends_with(suffix))
}

/// Backslash-escapes every ASCII punctuation character, so no Markdown construct
/// can start in the text. Screened text is printable ASCII, so this is complete.
fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn outcome_line(outcome: &ScreenedOutcome<'_>) -> String {
    let exit = match outcome.exit_status {
        Some(code) => format!("exit {code}"),
        None => "no exit status".to_owned(),
    };
    format!(
        "- {} - {}, {exit}, {} ms",
        escape_markdown(outcome.name),
        status_label(outcome.status),
        outcome.duration_ms
    )
}

/// The reader's word for each verifier status. The match is exhaustive, so a new status cannot go unnamed.
const fn status_label(status: CommandStatus) -> &'static str {
    match status {
        CommandStatus::Passed => "passed",
        CommandStatus::Failed => "failed",
        CommandStatus::TimedOut => "timed out",
        CommandStatus::Untrusted => "not authorized",
        CommandStatus::InvalidTimeout => "invalid timeout",
        CommandStatus::Skipped => "skipped",
        CommandStatus::SpawnFailed => "could not start",
    }
}

/// A count line, then as many `lines` as fit in `budget` bytes. When the list is
/// cut, the count line says how many entries it left out.
fn list_block(label: &str, lines: &[String], budget: usize) -> String {
    let mut listed = 0;
    let mut used = 0;
    for line in lines {
        if used + line.len() + 1 > budget {
            break;
        }
        used += line.len() + 1;
        listed += 1;
    }
    let total = lines.len();
    let note = if listed == total {
        "All are listed.".to_owned()
    } else {
        format!(
            "Listed {listed}; {} not listed because the list reached its {budget}-byte budget.",
            total - listed
        )
    };
    let mut block = format!("{label}: {total}. {note}");
    if listed > 0 {
        block.push_str("\n\n");
        block.push_str(&lines[..listed].join("\n"));
    }
    block
}

fn checked(value: &str, valid: bool, kind: &'static str) -> Result<String, EvidenceError> {
    if valid {
        Ok(value.to_owned())
    } else {
        Err(EvidenceError::InvalidIdentifier { kind })
    }
}

fn is_lower_hex(byte: u8) -> bool {
    matches!(byte, b'0'..=b'9' | b'a'..=b'f')
}
