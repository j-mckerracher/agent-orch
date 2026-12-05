//! Builds the body of a pull request that delivers a cloud-imported result.
//!
//! The body is generated from typed fields only, so no text returned by a cloud
//! run reaches it. Identifiers parse into newtypes that accept one grammar each.
//! The owner and the repository name also refuse a token prefix at their start,
//! because their grammars admit lowercase letters, digits and hyphens. The task and
//! approval ids are plain strings that the build checks, and they refuse a token prefix too.
//! The requester is a plain string as well: a GitHub login or an `hmac-sha256:` pseudonym, never
//! an email address.
//!
//! A verification command renders as its program name and nothing else. The name
//! must match an allowlist: a lowercase `[a-z][a-z0-9-]*` word of at most
//! `MAX_COMMAND_WORD_BYTES` bytes, with no token prefix at its start. Arguments and
//! subcommands have no field in the input, so they never render. A value that
//! fails a check refuses the whole build, and the error names the field but never
//! the value. The build refuses rather than redacts: a redacted body would look
//! complete while hiding that a value was rejected.
//!
//! The section order and checklist text follow the organization's pull request
//! template. `tests/fixtures/org_pr_template.md` is the snapshot that the golden
//! test compares against. Lists are budgeted in bytes. A list that runs over
//! says how many entries it left out, and every body stays under GitHub's
//! 65,536-character limit.

mod template;

use std::num::NonZeroU32;

use crate::verification::{CommandStatus, VerificationStatus};
use orchestrator_core::memory::starts_with_token_prefix;
use orchestrator_core::verification_selection::TESTS_NOT_REQUIRED;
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
/// Longest program name the body renders, in bytes.
pub const MAX_COMMAND_WORD_BYTES: usize = 32;
/// Bytes allowed after the first letter of a program name. With that letter, this
/// is the pattern `[a-z][a-z0-9-]*`, capped at `MAX_COMMAND_WORD_BYTES`.
const COMMAND_WORD_BODY_BYTES: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789-";

/// Prefix of the Jira links in the Ticket section.
const JIRA_BROWSE_URL: &str = "https://mccdh.atlassian.net/browse/";
/// Prefix of the CI run links in the Workflow Runs section.
const GITHUB_URL: &str = "https://github.com/";
/// The fixed Testing line. The cloud manifest marks its tests as self-reported.
const SELF_REPORTED_LINE: &str = "Tests were self-reported by the cloud run. The manifest marks them `self-reported` and `independent_verification` is false, so they are not independent verification.";
/// Stated under the verification list. Each command is shown by its program name only,
/// so a passing line does not show which checks ran.
const COMMAND_PREFIX_NOTE: &str = "Each command is shown by its program name only. Arguments are omitted, so a line such as `cargo` does not show which checks ran.";

/// Longest task or approval id the body shows, in bytes.
const MAX_ID_BYTES: usize = 128;

/// Longest GitHub login the body shows, in bytes.
const MAX_LOGIN_BYTES: usize = 39;
/// Prefix of the pseudonym the audit envelope records for a local account, then 64 hex digits.
const PSEUDONYM_PREFIX: &str = "hmac-sha256:";
const PSEUDONYM_HEX_DIGITS: usize = 64;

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
        // Both grammars admit lowercase letters, digits and hyphens, so a provider token
        // can pass them and the run links would publish it. The shared rule checks the start.
        for (field, value) in [("repository owner", owner), ("repository name", name)] {
            if starts_with_token_prefix(value) {
                return Err(EvidenceError::CredentialLike {
                    field: field.to_owned(),
                });
            }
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

/// One verification command as the verification store recorded it. Only the program name
/// reaches the body: the verifier's arguments have no field here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationOutcome {
    /// Program name, a bare word such as `cargo`. A path, a flag or a value is refused.
    pub program: String,
    /// Process outcome, recorded beside the exit code: output-capture failure is `Failed` with exit 0.
    pub status: CommandStatus,
    /// Exit code, or `None` when the process was killed or never started.
    pub exit_status: Option<i32>,
    /// Wall time in milliseconds.
    pub duration_ms: u64,
}

/// What the verification store recorded for one candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationRecord {
    /// The commit the verifier checked. A record for another commit is refused, never shown as this candidate's result.
    pub commit: CommitSha,
    /// The verifier's overall result. It can be `Failed` or `Rejected` even when every
    /// command passed, because it also covers the worktree, the candidate and the protected paths.
    pub overall: VerificationStatus,
    /// The commands the verifier ran, in the order it ran them.
    pub outcomes: Vec<VerificationOutcome>,
    /// Why the selection ran no commands on purpose. `None` when commands ran, or when no reason was recorded.
    pub no_checks_reason: Option<NoChecksReason>,
}

/// Why a verification run recorded no commands on purpose. The labels name the reason the
/// verifier records, so a reviewer can tell an intended zero from missing data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoChecksReason {
    /// The change needs no tests, such as a documentation-only change.
    TestsNotRequired,
    /// The project configures no verification gate, so nothing was selected to run.
    NoVerificationGateConfigured,
}

impl NoChecksReason {
    const fn label(self) -> &'static str {
        match self {
            Self::TestsNotRequired => TESTS_NOT_REQUIRED,
            Self::NoVerificationGateConfigured => "no verification gate configured",
        }
    }
}

/// Structured facts about one cloud-imported candidate. The body is built from these alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub jira: JiraKey,
    /// The task the candidate belongs to, checked when the body is built.
    pub task_id: String,
    /// The approval that authorized the pull request, checked when the body is built.
    pub approval_id: String,
    /// The requester the approval names: a GitHub login, or the `hmac-sha256:` pseudonym of the
    /// account. Checked when the body is built.
    pub requester: String,
    /// The attempt's audit correlation id, a canonical UUIDv7: the `Correlation-Id` every candidate commit carries.
    pub correlation_id: String,
    pub run: RunId,
    pub attempt: NonZeroU32,
    pub base: CommitSha,
    pub candidate: CommitSha,
    pub repo: RepoSlug,
    pub change_type: ChangeType,
    pub import_status: ImportStatus,
    pub tests: TestProvenance,
    /// What the verification store recorded. `None` when the store has no record for the candidate.
    pub verification: Option<VerificationRecord>,
    /// GitHub Actions run ids for the pull request's CI runs, in the order the forge lists them.
    pub ci_run_ids: Vec<u64>,
}

/// Why a body was not built. Each variant names a field, and none carries a value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EvidenceError {
    #[error("{kind} is not in the expected form")]
    InvalidIdentifier { kind: &'static str },
    #[error(
        "{field} is not a bare lowercase command word, so the body is refused rather than redacted"
    )]
    InvalidCommandWord { field: String },
    #[error("{field} looks like a credential, so the body is refused rather than redacted")]
    CredentialLike { field: String },
    #[error(
        "the verification record is for another commit than the candidate, so the body is refused rather than showing its result"
    )]
    RecordForOtherCommit,
}

/// Builds the pull request body for one cloud-imported candidate.
///
/// Pure and deterministic: identical input gives identical bytes.
pub fn build_evidence_body(evidence: &Evidence) -> Result<String, EvidenceError> {
    screen_id(&evidence.task_id, "task id")?;
    screen_id(&evidence.approval_id, "approval id")?;
    screen_requester(&evidence.requester)?;
    screen_id(&evidence.correlation_id, "correlation id")?;
    let record = screen_record(evidence.verification.as_ref(), &evidence.candidate)?;
    let sections = [
        summary(evidence),
        ticket(evidence),
        plan_and_rationale(),
        type_of_change(evidence.change_type),
        changes(evidence),
        testing(evidence.tests, record.as_ref()),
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
        "## Summary\n\nReview candidate `{}` for `{}`: cloud run `{}`, attempt {}, on base `{}`. This body is built from structured fields only, and no text returned by the cloud run is included.\n\nTask: `{}`\n\nApproval: `{}`\n\nRequester: `{}`\n\nCorrelation-Id: `{}`",
        evidence.candidate.as_str(),
        evidence.jira.as_str(),
        evidence.run.as_str(),
        evidence.attempt,
        evidence.base.as_str(),
        evidence.task_id,
        evidence.approval_id,
        evidence.requester,
        evidence.correlation_id,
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

fn testing(tests: TestProvenance, record: Option<&ScreenedRecord<'_>>) -> String {
    let TestProvenance::SelfReportedByCloudRun = tests;
    let mut section = format!("## Testing\n\n{SELF_REPORTED_LINE}");
    let Some(record) = record else {
        section.push_str("\n\nNo verification record was supplied for this candidate, so this body claims no check passed and no overall result.");
        return section;
    };
    section.push_str(&format!(
        "\n\nOverall verification result: {}.",
        record.overall.as_str()
    ));
    if record.outcomes.is_empty() {
        let reason = match record.no_checks_reason {
            Some(reason) => format!("Reason: {}.", reason.label()),
            None => "No reason was recorded.".to_owned(),
        };
        section.push_str(&format!("\n\nVerification commands recorded: 0. {reason}"));
    } else {
        section.push_str("\n\n");
        section.push_str(&command_results(&record.outcomes));
        section.push_str("\n\n");
        // Failures first, so a cut list still names them. The sort is stable.
        let mut ordered: Vec<&ScreenedOutcome<'_>> = record.outcomes.iter().collect();
        ordered.sort_by_key(|outcome| outcome.status == CommandStatus::Passed);
        let lines: Vec<String> = ordered.into_iter().map(outcome_line).collect();
        section.push_str(&list_block(
            "Verification commands recorded",
            &lines,
            VERIFICATION_LIST_BUDGET_BYTES,
        ));
        section.push_str("\n\n");
        section.push_str(COMMAND_PREFIX_NOTE);
    }
    section
}

/// Counts every status across all outcomes. The count sits outside the budgeted list, so a
/// cut list cannot hide a failure, a timeout or a skipped check.
fn command_results(outcomes: &[ScreenedOutcome<'_>]) -> String {
    const STATUSES: [CommandStatus; 7] = [
        CommandStatus::Passed,
        CommandStatus::Failed,
        CommandStatus::TimedOut,
        CommandStatus::Untrusted,
        CommandStatus::InvalidTimeout,
        CommandStatus::Skipped,
        CommandStatus::SpawnFailed,
    ];
    let mut parts = Vec::new();
    let mut counted = 0;
    for status in STATUSES {
        let count = outcomes
            .iter()
            .filter(|outcome| outcome.status == status)
            .count();
        counted += count;
        if count > 0 {
            parts.push(format!("{count} {}", status_label(status)));
        }
    }
    debug_assert_eq!(
        counted,
        outcomes.len(),
        "STATUSES must name every CommandStatus"
    );
    format!("Command results: {}.", parts.join(", "))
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
        "## Key Decisions (AI Agents only)\n\n- Candidate `{}` is cloud run `{}`, attempt {}, on base `{}`. Import status: {}.\n- Tests are recorded as self-reported, because the cloud manifest marks them so.\n- A command renders as its program name only, which must be a lowercase word. Arguments never render, because the input has no field for them. A value that fails the screen stops the build instead of being redacted.",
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

/// A verification outcome whose program name has passed screening. It borrows the input.
struct ScreenedOutcome<'a> {
    program: &'a str,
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
            let program = screen_word(&outcome.program, || {
                format!("verification[{index}].program")
            })?;
            Ok(ScreenedOutcome {
                program,
                status: outcome.status,
                exit_status: outcome.exit_status,
                duration_ms: outcome.duration_ms,
            })
        })
        .collect()
}

/// A verification record whose command words have passed screening.
struct ScreenedRecord<'a> {
    overall: VerificationStatus,
    outcomes: Vec<ScreenedOutcome<'a>>,
    no_checks_reason: Option<NoChecksReason>,
}

fn screen_record<'a>(
    record: Option<&'a VerificationRecord>,
    candidate: &CommitSha,
) -> Result<Option<ScreenedRecord<'a>>, EvidenceError> {
    record
        .map(|record| {
            if record.commit != *candidate {
                return Err(EvidenceError::RecordForOtherCommit);
            }
            Ok(ScreenedRecord {
                overall: record.overall,
                outcomes: screen_outcomes(&record.outcomes)?,
                no_checks_reason: record.no_checks_reason,
            })
        })
        .transpose()
}

/// Accepts a task or approval id in the form the task store accepts: 1 to `MAX_ID_BYTES` ASCII
/// letters, digits, `-` or `_`. The body publishes both ids, so a provider token is refused too.
fn screen_id(value: &str, kind: &'static str) -> Result<(), EvidenceError> {
    let valid = (1..=MAX_ID_BYTES).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
    if !valid {
        return Err(EvidenceError::InvalidIdentifier { kind });
    }
    if starts_with_token_prefix(value) {
        return Err(EvidenceError::CredentialLike {
            field: kind.to_owned(),
        });
    }
    Ok(())
}

/// Accepts the requester as a GitHub login (1 to `MAX_LOGIN_BYTES` ASCII letters, digits, hyphens or
/// underscores, with no hyphen at either end) or as the `hmac-sha256:` pseudonym of a local account. An
/// email address fits neither form, so the body never shows one.
/// A token can fit the login form (`glpat-` followed by letters and digits), so the shared token-prefix
/// rule applies to the accepted value too.
fn screen_requester(value: &str) -> Result<(), EvidenceError> {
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
    if !(login || pseudonym) {
        return Err(EvidenceError::InvalidIdentifier { kind: "requester" });
    }
    if starts_with_token_prefix(value) {
        return Err(EvidenceError::CredentialLike {
            field: "requester".to_owned(),
        });
    }
    Ok(())
}

/// Returns `word` when it is a bare command word with no credential shape. The field name
/// is built only on refusal, and neither refusal carries the word.
fn screen_word(word: &str, field: impl FnOnce() -> String) -> Result<&str, EvidenceError> {
    if !is_command_word(word) {
        return Err(EvidenceError::InvalidCommandWord { field: field() });
    }
    if starts_with_token_prefix(word) {
        return Err(EvidenceError::CredentialLike { field: field() });
    }
    Ok(word)
}

/// True for a bare command word: `[a-z][a-z0-9-]*`, at most `MAX_COMMAND_WORD_BYTES` bytes.
/// Flags, paths, URLs, headers, assignments, values and whitespace all fail it.
fn is_command_word(word: &str) -> bool {
    match word.as_bytes().split_first() {
        Some((first, rest)) => {
            word.len() <= MAX_COMMAND_WORD_BYTES
                && first.is_ascii_lowercase()
                && rest
                    .iter()
                    .all(|byte| COMMAND_WORD_BODY_BYTES.contains(byte))
        }
        None => false,
    }
}

/// The bare command word a verifier program renders as: its file name, with a Windows shim or an
/// executable suffix dropped, lowercased, when that is a command word. The name is screened as written
/// first, because a token prefix is case-sensitive and lowercasing would hide it. A path, flag or value
/// has no word.
pub fn program_word(program: &str) -> Option<String> {
    let name = program.rsplit(['/', '\\']).next()?;
    if starts_with_token_prefix(name) {
        return None;
    }
    let lowered = name.to_ascii_lowercase();
    let word = ["exe", "cmd", "bat"]
        .iter()
        .find_map(|suffix| lowered.strip_suffix(&format!(".{suffix}")))
        .unwrap_or(&lowered);
    (is_command_word(word) && !starts_with_token_prefix(word)).then(|| word.to_owned())
}

fn outcome_line(outcome: &ScreenedOutcome<'_>) -> String {
    let exit = match outcome.exit_status {
        Some(code) => format!("exit {code}"),
        None => "no exit status".to_owned(),
    };
    format!(
        "- {} - {}, {exit}, {} ms",
        outcome.program,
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
