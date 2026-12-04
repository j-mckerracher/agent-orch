//! Workstream knowledge: the pure rules (DPES-1108).
//!
//! A workstream holds documents. Each is a keyed markdown body with a one-line title and summary,
//! and the index lists the title and summary without the body. A reference document is material
//! the orchestrators and the user read. At most one document is the workstream's `instructions`,
//! which reaches every worker the workstream dispatches, so it has a smaller body cap.
//!
//! Knowledge is reference material, never authority: nothing here can change a verification gate,
//! a bound, a grant or a setting.
//!
//! Every rule refuses rather than strips, so the user sees what was not accepted. A refusal is a
//! stable code, and it never holds the text it refused. A title and a summary are one line. A body
//! may hold line breaks and tabs. Invisible characters are refused everywhere, because a hidden
//! character can make a prompt read differently than the screen shows it. The title, the summary
//! and every body line go through the same secret screen as memory entries.
//!
//! The store archives every replaced or removed document, and it runs these rules again before it
//! writes, so a caller that skipped them cannot plant a refused document.

use crate::memory::{self, OverBudget};
use crate::retention::DAY_MS;
use serde::{Deserialize, Serialize};

/// Longest title, in characters. The title is one line of the index.
pub const MAX_TITLE_CHARS: usize = 200;
/// Longest summary, in bytes. The summary is one line of the index.
pub const MAX_SUMMARY_BYTES: usize = 200;
/// Longest reference body, in bytes.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Longest instructions body, in bytes. Every worker the workstream dispatches pays for it.
pub const MAX_INSTRUCTIONS_BODY_BYTES: usize = 4 * 1024;
/// Longest reference body an orchestrator proposes, in bytes. A proposal is one action of a block
/// of at most 16 KiB, and its stored parameters are capped at 20 KiB. JSON escaping can double a
/// body (every quote takes two bytes), so a body of this size with its title and summary still
/// fits. The app saves bodies up to [`MAX_BODY_BYTES`].
pub const MAX_PROPOSED_BODY_BYTES: usize = 6 * 1024;
/// Budget of one workstream's documents: the key, title, summary and body bytes of all of them.
pub const WORKSTREAM_BUDGET_BYTES: usize = 256 * 1024;
/// Most documents one workstream holds. A new key past it is refused, an existing key is not.
pub const MAX_DOCUMENTS: usize = 50;
/// Budget of one repository's documents: the key, title, summary and body bytes of all of them.
pub const REPOSITORY_BUDGET_BYTES: usize = 256 * 1024;
/// Most documents one repository holds. A new key past it is refused, an existing key is not.
pub const REPOSITORY_MAX_DOCUMENTS: usize = 50;
/// Days after which an unconfirmed document is listed as stale. The rule for learnings.
pub const STALE_AFTER_DAYS: u64 = memory::LEARNING_STALE_AFTER_DAYS;

/// What a document is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentKind {
    /// Material the orchestrators and the user read.
    #[default]
    Reference,
    /// The workstream's standing instructions to every worker. Writing it needs the user's word,
    /// which the action authority enforces.
    Instructions,
}

impl DocumentKind {
    /// Stored and wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reference => "reference",
            Self::Instructions => "instructions",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "reference" => Some(Self::Reference),
            "instructions" => Some(Self::Instructions),
            _ => None,
        }
    }
}

/// Which kind of owner keeps a set of documents. A workstream keeps reference documents and its
/// instructions. A repository keeps reference documents only: its material reaches the
/// orchestrators and the user, never every worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeOwnerKind {
    Workstream,
    Repository,
}

impl KnowledgeOwnerKind {
    /// Stable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Workstream => "workstream",
            Self::Repository => "repository",
        }
    }

    /// The budget of the owner's documents: the key, title, summary and body bytes of all of them.
    pub const fn budget_bytes(self) -> usize {
        match self {
            Self::Workstream => WORKSTREAM_BUDGET_BYTES,
            Self::Repository => REPOSITORY_BUDGET_BYTES,
        }
    }

    /// The most documents the owner holds.
    pub const fn max_documents(self) -> usize {
        match self {
            Self::Workstream => MAX_DOCUMENTS,
            Self::Repository => REPOSITORY_MAX_DOCUMENTS,
        }
    }

    /// Whether the owner may hold an instructions document, which its workers all read.
    pub const fn allows_instructions(self) -> bool {
        match self {
            Self::Workstream => true,
            Self::Repository => false,
        }
    }
}

/// The owner a document belongs to: a workstream by id, or a repository by its project id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeOwner {
    Workstream(String),
    Repository(String),
}

impl KnowledgeOwner {
    /// Which kind of owner this is.
    pub fn kind(&self) -> KnowledgeOwnerKind {
        match self {
            Self::Workstream(_) => KnowledgeOwnerKind::Workstream,
            Self::Repository(_) => KnowledgeOwnerKind::Repository,
        }
    }

    /// The workstream id or the project id.
    pub fn id(&self) -> &str {
        match self {
            Self::Workstream(id) | Self::Repository(id) => id,
        }
    }
}

/// The field a content refusal is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnowledgeField {
    Key,
    Title,
    Summary,
    Body,
}

impl KnowledgeField {
    /// Stable name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Key => "key",
            Self::Title => "title",
            Self::Summary => "summary",
            Self::Body => "body",
        }
    }
}

/// Why a write was refused. It holds no text: the code and, for a content refusal, the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KnowledgeRefusal {
    /// The key is not a memory key: 1 to 40 bytes of `a-z`, `0-9` and `-`, not starting with `-`.
    BadKey,
    EmptyTitle,
    TitleTooLong,
    EmptySummary,
    SummaryTooLong,
    EmptyBody,
    BodyTooLong,
    /// An instructions body past [`MAX_INSTRUCTIONS_BODY_BYTES`].
    InstructionsTooLong,
    /// A control or invisible character in the named field.
    ControlCharacter(KnowledgeField),
    /// The named field reads as a credential, or as a URL with credentials.
    LooksSensitive(KnowledgeField),
    /// The workstream would be over budget. Carries the size the write would have had.
    OverBudget(OverBudget),
    TooManyDocuments,
    /// The workstream already has an instructions document under another key.
    InstructionsExists,
    /// The key holds a document, and the write names the other kind or a restore finds the key
    /// taken again. A key keeps its kind: the document is removed before its key changes kind.
    KeyInUse,
    WorkstreamArchived,
    /// The archived version was restored before.
    AlreadyRestored,
    /// The owner may not hold an instructions document. Only a workstream's instructions reach
    /// its workers.
    InstructionsNotAllowed,
    /// The repository is archived. Its documents stay readable, and writes wait until it is
    /// registered again.
    RepositoryArchived,
}

impl KnowledgeRefusal {
    /// Stable code, at most 64 bytes.
    pub const fn code(self) -> &'static str {
        match self {
            Self::BadKey => "bad_key",
            Self::EmptyTitle => "empty_title",
            Self::TitleTooLong => "title_too_long",
            Self::EmptySummary => "empty_summary",
            Self::SummaryTooLong => "summary_too_long",
            Self::EmptyBody => "empty_body",
            Self::BodyTooLong => "body_too_long",
            Self::InstructionsTooLong => "instructions_too_long",
            Self::ControlCharacter(_) => "control_character",
            Self::LooksSensitive(_) => "looks_sensitive",
            Self::OverBudget(_) => "over_budget",
            Self::TooManyDocuments => "too_many_documents",
            Self::InstructionsExists => "instructions_exists",
            Self::KeyInUse => "key_in_use",
            Self::WorkstreamArchived => "workstream_archived",
            Self::AlreadyRestored => "already_restored",
            Self::InstructionsNotAllowed => "instructions_not_allowed",
            Self::RepositoryArchived => "repository_archived",
        }
    }

    /// The field a content refusal is about. `None` for a refusal of the workstream as a whole.
    pub const fn field(self) -> Option<KnowledgeField> {
        match self {
            Self::BadKey => Some(KnowledgeField::Key),
            Self::EmptyTitle | Self::TitleTooLong => Some(KnowledgeField::Title),
            Self::EmptySummary | Self::SummaryTooLong => Some(KnowledgeField::Summary),
            Self::EmptyBody | Self::BodyTooLong | Self::InstructionsTooLong => {
                Some(KnowledgeField::Body)
            }
            Self::ControlCharacter(field) | Self::LooksSensitive(field) => Some(field),
            Self::OverBudget(_)
            | Self::TooManyDocuments
            | Self::InstructionsExists
            | Self::KeyInUse
            | Self::WorkstreamArchived
            | Self::AlreadyRestored
            | Self::InstructionsNotAllowed
            | Self::RepositoryArchived => None,
        }
    }
}

/// Checks a workstream's document: its key, title, summary and body for `kind`, in that order.
pub fn check_document(
    key: &str,
    kind: DocumentKind,
    title: &str,
    summary: &str,
    body: &str,
) -> Result<(), KnowledgeRefusal> {
    check_document_for(
        KnowledgeOwnerKind::Workstream,
        key,
        kind,
        title,
        summary,
        body,
    )
}

/// Checks a document of `owner`: an instructions document only where the owner allows one, then
/// the key, title, summary and body for `kind`, in that order.
pub fn check_document_for(
    owner: KnowledgeOwnerKind,
    key: &str,
    kind: DocumentKind,
    title: &str,
    summary: &str,
    body: &str,
) -> Result<(), KnowledgeRefusal> {
    if kind == DocumentKind::Instructions && !owner.allows_instructions() {
        return Err(KnowledgeRefusal::InstructionsNotAllowed);
    }
    check_key(key)?;
    check_title(title)?;
    check_summary(summary)?;
    check_body(body, kind)
}

/// A key follows memory's rule, so a document and a memory entry name things the same way.
pub fn check_key(key: &str) -> Result<(), KnowledgeRefusal> {
    memory::check_key(key).map_err(|_| KnowledgeRefusal::BadKey)
}

fn check_title(title: &str) -> Result<(), KnowledgeRefusal> {
    if title.trim().is_empty() {
        return Err(KnowledgeRefusal::EmptyTitle);
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(KnowledgeRefusal::TitleTooLong);
    }
    check_line(title, KnowledgeField::Title)
}

fn check_summary(summary: &str) -> Result<(), KnowledgeRefusal> {
    if summary.trim().is_empty() {
        return Err(KnowledgeRefusal::EmptySummary);
    }
    if summary.len() > MAX_SUMMARY_BYTES {
        return Err(KnowledgeRefusal::SummaryTooLong);
    }
    check_line(summary, KnowledgeField::Summary)
}

/// One line of text: no control or invisible character, and no secret.
fn check_line(text: &str, field: KnowledgeField) -> Result<(), KnowledgeRefusal> {
    if text
        .chars()
        .any(|c| c.is_control() || memory::is_invisible(c))
    {
        return Err(KnowledgeRefusal::ControlCharacter(field));
    }
    if memory::looks_sensitive(text) {
        return Err(KnowledgeRefusal::LooksSensitive(field));
    }
    Ok(())
}

fn check_body(body: &str, kind: DocumentKind) -> Result<(), KnowledgeRefusal> {
    if body.trim().is_empty() {
        return Err(KnowledgeRefusal::EmptyBody);
    }
    let (limit, too_long) = match kind {
        DocumentKind::Reference => (MAX_BODY_BYTES, KnowledgeRefusal::BodyTooLong),
        DocumentKind::Instructions => (
            MAX_INSTRUCTIONS_BODY_BYTES,
            KnowledgeRefusal::InstructionsTooLong,
        ),
    };
    if body.len() > limit {
        return Err(too_long);
    }
    if !has_only_body_characters(body) {
        return Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body));
    }
    // A token split across a line break is one token once the breaks are gone, so the body is
    // screened whole as well as line by line.
    let unbroken: String = body.chars().filter(|c| !matches!(c, '\n' | '\r')).collect();
    if memory::looks_sensitive(&unbroken) || body.lines().any(memory::looks_sensitive) {
        return Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body));
    }
    Ok(())
}

/// A body may hold line breaks and tabs. A carriage return is allowed only as the first half of a
/// `\r\n` break, because a lone one can overwrite the text before it on the screen.
fn has_only_body_characters(body: &str) -> bool {
    let mut characters = body.chars().peekable();
    while let Some(character) = characters.next() {
        let allowed = match character {
            '\n' | '\t' => true,
            '\r' => characters.peek() == Some(&'\n'),
            _ => !character.is_control(),
        };
        if !allowed || memory::is_invisible(character) {
            return false;
        }
    }
    true
}

/// The bytes a document takes from its owner's budget: its key, title, summary and body.
/// The index reports the same number.
pub const fn document_bytes(key: &str, title: &str, summary: &str, body: &str) -> usize {
    key.len() + title.len() + summary.len() + body.len()
}

/// A document an owner holds, as the write rules count it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldDocument {
    pub key: String,
    pub kind: DocumentKind,
    pub bytes: usize,
}

/// Checks that a write of `key` as `kind`, `bytes` long, may be stored among the `held` documents
/// of a workstream. See [`check_write_for`].
pub fn check_write(
    held: &[HeldDocument],
    key: &str,
    kind: DocumentKind,
    bytes: usize,
) -> Result<(), KnowledgeRefusal> {
    check_write_for(KnowledgeOwnerKind::Workstream, held, key, kind, bytes)
}

/// Checks that a write of `key` as `kind`, `bytes` long, may be stored among the `held` documents
/// of `owner`. A key keeps its kind. A new key counts toward the owner's document cap. An
/// instructions document is for an owner that allows one, and it is the only one. The budget is
/// checked with [`memory::check_budget`], so a write that does not grow an over-budget owner still
/// fits and can edit it down.
pub fn check_write_for(
    owner: KnowledgeOwnerKind,
    held: &[HeldDocument],
    key: &str,
    kind: DocumentKind,
    bytes: usize,
) -> Result<(), KnowledgeRefusal> {
    if kind == DocumentKind::Instructions && !owner.allows_instructions() {
        return Err(KnowledgeRefusal::InstructionsNotAllowed);
    }
    let current = held.iter().find(|document| document.key == key);
    match current {
        Some(current) if current.kind != kind => return Err(KnowledgeRefusal::KeyInUse),
        None if held.len() >= owner.max_documents() => {
            return Err(KnowledgeRefusal::TooManyDocuments)
        }
        _ => {}
    }
    let other_instructions = held
        .iter()
        .any(|document| document.kind == DocumentKind::Instructions && document.key != key);
    if kind == DocumentKind::Instructions && other_instructions {
        return Err(KnowledgeRefusal::InstructionsExists);
    }
    let total: usize = held.iter().map(|document| document.bytes).sum();
    let replaced = current.map_or(0, |document| document.bytes);
    memory::check_budget(total, replaced, bytes, owner.budget_bytes())
        .map(|_| ())
        .map_err(KnowledgeRefusal::OverBudget)
}

/// Whether a document is listed as stale: unconfirmed for more than [`STALE_AFTER_DAYS`]. A stale
/// document is listed for the user and never deleted. A clock that went backwards never makes one
/// stale.
pub const fn is_stale(confirmed_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(confirmed_at_ms) > STALE_AFTER_DAYS * DAY_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prose(bytes: usize) -> String {
        "word ".repeat(bytes / 5 + 1)[..bytes].to_owned()
    }

    fn held(key: &str, kind: DocumentKind, bytes: usize) -> HeldDocument {
        HeldDocument {
            key: key.to_owned(),
            kind,
            bytes,
        }
    }

    fn reference_check(title: &str, summary: &str, body: &str) -> Result<(), KnowledgeRefusal> {
        check_document("notes", DocumentKind::Reference, title, summary, body)
    }

    #[test]
    fn a_key_follows_the_memory_key_rule() {
        assert_eq!(check_key("release-plan"), Ok(()));
        assert_eq!(check_key(&"k".repeat(40)), Ok(()));
        for bad in [
            "",
            "-lead",
            "Upper",
            "with space",
            "under_score",
            &"k".repeat(41),
        ] {
            assert_eq!(check_key(bad), Err(KnowledgeRefusal::BadKey), "{bad}");
        }
    }

    #[test]
    fn a_title_is_one_line_of_at_most_200_characters() {
        let at_limit = "word ".repeat(40);
        assert_eq!(at_limit.chars().count(), MAX_TITLE_CHARS);
        assert_eq!(reference_check(&at_limit, "Summary", "Body"), Ok(()));
        assert_eq!(
            reference_check(&format!("{at_limit}x"), "Summary", "Body"),
            Err(KnowledgeRefusal::TitleTooLong)
        );
        assert_eq!(
            reference_check(&"é".repeat(200), "Summary", "Body"),
            Ok(()),
            "200 characters of two bytes each"
        );
        assert_eq!(
            reference_check("   ", "Summary", "Body"),
            Err(KnowledgeRefusal::EmptyTitle)
        );
        assert_eq!(
            reference_check("two\nlines", "Summary", "Body"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Title))
        );
    }

    #[test]
    fn a_summary_is_one_line_of_at_most_200_bytes() {
        assert_eq!(reference_check("Title", &"é".repeat(100), "Body"), Ok(()));
        assert_eq!(
            reference_check("Title", &"é".repeat(101), "Body"),
            Err(KnowledgeRefusal::SummaryTooLong)
        );
        assert_eq!(
            reference_check("Title", " ", "Body"),
            Err(KnowledgeRefusal::EmptySummary)
        );
        assert_eq!(
            reference_check("Title", "tab\there", "Body"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Summary))
        );
    }

    #[test]
    fn a_reference_body_is_capped_at_32_kib_and_an_instructions_body_at_4_kib() {
        assert_eq!(
            reference_check("Title", "Summary", &prose(MAX_BODY_BYTES)),
            Ok(())
        );
        assert_eq!(
            reference_check("Title", "Summary", &prose(MAX_BODY_BYTES + 1)),
            Err(KnowledgeRefusal::BodyTooLong)
        );
        assert_eq!(
            check_document(
                "notes",
                DocumentKind::Instructions,
                "Title",
                "Summary",
                &prose(MAX_INSTRUCTIONS_BODY_BYTES)
            ),
            Ok(())
        );
        assert_eq!(
            check_document(
                "notes",
                DocumentKind::Instructions,
                "Title",
                "Summary",
                &prose(MAX_INSTRUCTIONS_BODY_BYTES + 1)
            ),
            Err(KnowledgeRefusal::InstructionsTooLong)
        );
        assert_eq!(
            reference_check("Title", "Summary", &prose(MAX_INSTRUCTIONS_BODY_BYTES + 1)),
            Ok(())
        );
    }

    #[test]
    fn an_empty_body_is_refused() {
        assert_eq!(
            reference_check("Title", "Summary", " \n\t "),
            Err(KnowledgeRefusal::EmptyBody)
        );
    }

    #[test]
    fn a_body_may_hold_line_breaks_and_tabs_but_no_other_control_or_invisible_character() {
        assert_eq!(
            reference_check("Title", "Summary", "one\ntwo\tthree"),
            Ok(())
        );
        assert_eq!(reference_check("Title", "Summary", "one\r\ntwo"), Ok(()));
        assert_eq!(
            reference_check("Title", "Summary", "bell\u{7}"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
        );
        assert_eq!(
            reference_check("Title", "Summary", "bidi \u{202e}txet"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
        );
        assert_eq!(
            reference_check("Title", "Summary", "zero\u{200b}width"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
        );
    }

    #[test]
    fn a_lone_carriage_return_is_refused_because_it_can_overwrite_the_line_before_it() {
        assert_eq!(
            reference_check("Title", "Summary", "safe line\rreplaced"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
        );
        assert_eq!(
            reference_check("Title", "Summary", "ends in a lone return\r"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
        );
    }

    #[test]
    fn title_summary_and_every_body_line_are_screened_for_secrets() {
        assert_eq!(
            reference_check("token ghp_abcdefghijklmnop", "Summary", "Body"),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Title))
        );
        assert_eq!(
            reference_check("Title", "clone https://user:pw@example.com/repo", "Body"),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Summary))
        );
        assert_eq!(
            reference_check("Title", "Summary", "Intro line\nkey sk-abcdefghijkl\nOutro"),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body))
        );
    }

    #[test]
    fn a_secret_hidden_behind_a_zero_width_character_is_refused() {
        let split_token = format!("token ghp_{}\u{200b}{}", "a".repeat(10), "a".repeat(26));
        assert!(matches!(
            reference_check(&split_token, "Summary", "Body"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Title))
                | Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Title))
        ));
        let split_body = format!("notes\nghp_{}\u{200b}{}", "a".repeat(10), "a".repeat(26));
        assert!(matches!(
            reference_check("Title", "Summary", &split_body),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Body))
                | Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body))
        ));
        let split_summary = format!("ghp_{}\u{2060}{}", "a".repeat(10), "a".repeat(26));
        assert!(matches!(
            reference_check("Title", &split_summary, "Body"),
            Err(KnowledgeRefusal::ControlCharacter(KnowledgeField::Summary))
                | Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Summary))
        ));
    }

    #[test]
    fn a_token_split_across_a_line_break_is_refused_as_one_token() {
        let split_prefix = format!("notes\nghp_{}\n{}", "a".repeat(20), "a".repeat(20));
        assert_eq!(
            reference_check("Title", "Summary", &split_prefix),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body))
        );
        let split_behind_a_label =
            format!("notes\ntoken:ghp_{}\n{}", "a".repeat(18), "a".repeat(18));
        assert_eq!(
            reference_check("Title", "Summary", &split_behind_a_label),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body))
        );
        let split_url = "clone it from https:\n//user:pw@example.com/repo";
        assert_eq!(
            reference_check("Title", "Summary", split_url),
            Err(KnowledgeRefusal::LooksSensitive(KnowledgeField::Body))
        );
    }

    #[test]
    fn an_ordinary_multi_line_markdown_body_is_accepted() {
        let body = [
            "# Release checklist",
            "",
            "- Run the suite before tagging.",
            "- Update the changelog.",
            "",
            "## Steps",
            "",
            "1. Tag the release.",
            "2. Publish the notes.",
            "",
            "```sh",
            "cargo test --workspace",
            "```",
        ]
        .join("\n");
        assert_eq!(reference_check("Title", "Summary", &body), Ok(()));
    }

    #[test]
    fn plain_text_and_paths_are_accepted() {
        assert_eq!(
            reference_check(
                "Repository at /Users/someone/code",
                "See ../config/local for the plan",
                "Clone to ~/code\n./run.sh\n"
            ),
            Ok(())
        );
    }

    #[test]
    fn a_document_takes_its_key_title_summary_and_body_bytes_from_the_budget() {
        assert_eq!(document_bytes("pr-size", "Pull sizes", "Small", "Body"), 26);
        assert_eq!(document_bytes("k", "", "", ""), 1);
    }

    #[test]
    fn a_new_key_counts_toward_the_document_cap_but_an_existing_key_does_not() {
        let full: Vec<HeldDocument> = (0..MAX_DOCUMENTS)
            .map(|n| held(&format!("d-{n}"), DocumentKind::Reference, 1))
            .collect();
        assert_eq!(
            check_write(&full, "fresh", DocumentKind::Reference, 1),
            Err(KnowledgeRefusal::TooManyDocuments)
        );
        assert_eq!(
            check_write(&full, "d-0", DocumentKind::Reference, 1),
            Ok(())
        );
        assert_eq!(MAX_DOCUMENTS, 50);
    }

    #[test]
    fn a_workstream_holds_one_instructions_document_under_one_key() {
        let held_now = [held("standing", DocumentKind::Instructions, 10)];
        assert_eq!(
            check_write(&held_now, "other", DocumentKind::Instructions, 5),
            Err(KnowledgeRefusal::InstructionsExists)
        );
        assert_eq!(
            check_write(&held_now, "standing", DocumentKind::Instructions, 5),
            Ok(())
        );
        assert_eq!(
            check_write(&held_now, "other", DocumentKind::Reference, 5),
            Ok(())
        );
    }

    #[test]
    fn a_key_keeps_its_kind_so_an_instructions_document_cannot_be_rewritten_as_reference() {
        let reference = [held("notes", DocumentKind::Reference, 10)];
        assert_eq!(
            check_write(&reference, "notes", DocumentKind::Instructions, 5),
            Err(KnowledgeRefusal::KeyInUse)
        );
        let instructions = [held("standing", DocumentKind::Instructions, 10)];
        assert_eq!(
            check_write(&instructions, "standing", DocumentKind::Reference, 5),
            Err(KnowledgeRefusal::KeyInUse)
        );
    }

    #[test]
    fn a_write_past_the_workstream_budget_is_refused_with_the_size_it_would_have_had() {
        let held_now = [held("big", DocumentKind::Reference, 250_000)];
        assert_eq!(
            check_write(&held_now, "new", DocumentKind::Reference, 20_000),
            Err(KnowledgeRefusal::OverBudget(OverBudget {
                bytes: 270_000,
                budget: 262_144,
            }))
        );
        assert_eq!(
            check_write(&held_now, "new", DocumentKind::Reference, 12_144),
            Ok(())
        );
    }

    #[test]
    fn an_over_budget_workstream_can_still_be_edited_down_but_not_grown() {
        let over = [
            held("big", DocumentKind::Reference, 300_000),
            held("small", DocumentKind::Reference, 1_000),
        ];
        assert_eq!(
            check_write(&over, "small", DocumentKind::Reference, 900),
            Ok(())
        );
        assert_eq!(
            check_write(&over, "small", DocumentKind::Reference, 1_100),
            Err(KnowledgeRefusal::OverBudget(OverBudget {
                bytes: 301_100,
                budget: 262_144,
            }))
        );
    }

    #[test]
    fn only_an_unconfirmed_document_goes_stale_after_180_days() {
        let day = DAY_MS;
        assert_eq!(STALE_AFTER_DAYS, 180);
        assert!(!is_stale(1_000, 1_000 + 180 * day));
        assert!(is_stale(1_000, 1_000 + 180 * day + 1));
        assert!(!is_stale(5_000, 1_000));
    }

    #[test]
    fn each_refusal_has_the_code_the_wire_uses_and_names_its_field() {
        let cases = [
            (
                KnowledgeRefusal::BadKey,
                "bad_key",
                Some(KnowledgeField::Key),
            ),
            (
                KnowledgeRefusal::EmptyTitle,
                "empty_title",
                Some(KnowledgeField::Title),
            ),
            (
                KnowledgeRefusal::TitleTooLong,
                "title_too_long",
                Some(KnowledgeField::Title),
            ),
            (
                KnowledgeRefusal::EmptySummary,
                "empty_summary",
                Some(KnowledgeField::Summary),
            ),
            (
                KnowledgeRefusal::SummaryTooLong,
                "summary_too_long",
                Some(KnowledgeField::Summary),
            ),
            (
                KnowledgeRefusal::EmptyBody,
                "empty_body",
                Some(KnowledgeField::Body),
            ),
            (
                KnowledgeRefusal::BodyTooLong,
                "body_too_long",
                Some(KnowledgeField::Body),
            ),
            (
                KnowledgeRefusal::InstructionsTooLong,
                "instructions_too_long",
                Some(KnowledgeField::Body),
            ),
            (
                KnowledgeRefusal::ControlCharacter(KnowledgeField::Summary),
                "control_character",
                Some(KnowledgeField::Summary),
            ),
            (
                KnowledgeRefusal::LooksSensitive(KnowledgeField::Body),
                "looks_sensitive",
                Some(KnowledgeField::Body),
            ),
            (
                KnowledgeRefusal::OverBudget(OverBudget {
                    bytes: 1,
                    budget: 0,
                }),
                "over_budget",
                None,
            ),
            (
                KnowledgeRefusal::TooManyDocuments,
                "too_many_documents",
                None,
            ),
            (
                KnowledgeRefusal::InstructionsExists,
                "instructions_exists",
                None,
            ),
            (KnowledgeRefusal::KeyInUse, "key_in_use", None),
            (
                KnowledgeRefusal::WorkstreamArchived,
                "workstream_archived",
                None,
            ),
            (KnowledgeRefusal::AlreadyRestored, "already_restored", None),
            (
                KnowledgeRefusal::InstructionsNotAllowed,
                "instructions_not_allowed",
                None,
            ),
            (
                KnowledgeRefusal::RepositoryArchived,
                "repository_archived",
                None,
            ),
        ];
        for (refusal, code, field) in cases {
            assert_eq!(refusal.code(), code);
            assert_eq!(refusal.field(), field, "{code}");
        }
        assert_eq!(KnowledgeField::Body.as_str(), "body");
    }

    #[test]
    fn a_document_kind_parses_only_its_two_names() {
        assert_eq!(
            DocumentKind::parse("reference"),
            Some(DocumentKind::Reference)
        );
        assert_eq!(
            DocumentKind::parse("instructions"),
            Some(DocumentKind::Instructions)
        );
        assert_eq!(DocumentKind::parse("Reference"), None);
        assert_eq!(DocumentKind::Instructions.as_str(), "instructions");
    }

    #[test]
    fn a_repository_holds_reference_documents_and_no_instructions() {
        assert_eq!(
            check_document_for(
                KnowledgeOwnerKind::Repository,
                "standing",
                DocumentKind::Instructions,
                "Title",
                "Summary",
                "Body",
            ),
            Err(KnowledgeRefusal::InstructionsNotAllowed)
        );
        assert_eq!(
            check_write_for(
                KnowledgeOwnerKind::Repository,
                &[],
                "standing",
                DocumentKind::Instructions,
                5,
            ),
            Err(KnowledgeRefusal::InstructionsNotAllowed)
        );
        assert_eq!(
            check_document_for(
                KnowledgeOwnerKind::Workstream,
                "standing",
                DocumentKind::Instructions,
                "Title",
                "Summary",
                "Body",
            ),
            Ok(())
        );
    }

    #[test]
    fn a_repository_checks_a_reference_document_exactly_as_a_workstream_does() {
        let oversized = prose(MAX_BODY_BYTES + 1);
        let cases = [
            ("notes", "Title", "Summary", "Body"),
            ("Bad Key", "Title", "Summary", "Body"),
            ("notes", "", "Summary", "Body"),
            ("notes", "Title", "two\nlines", "Body"),
            ("notes", "Title", "Summary", ""),
            ("notes", "Title", "Summary", "bell\u{7}"),
            ("notes", "token ghp_abcdefghijklmnop", "Summary", "Body"),
            ("notes", "Title", "Summary", oversized.as_str()),
        ];
        for (key, title, summary, body) in cases {
            assert_eq!(
                check_document_for(
                    KnowledgeOwnerKind::Repository,
                    key,
                    DocumentKind::Reference,
                    title,
                    summary,
                    body,
                ),
                check_document_for(
                    KnowledgeOwnerKind::Workstream,
                    key,
                    DocumentKind::Reference,
                    title,
                    summary,
                    body,
                ),
                "{key} {title}"
            );
        }
        assert_eq!(
            check_document_for(
                KnowledgeOwnerKind::Repository,
                "notes",
                DocumentKind::Reference,
                "Title",
                "Summary",
                &oversized,
            ),
            Err(KnowledgeRefusal::BodyTooLong)
        );
    }

    #[test]
    fn a_repository_refuses_a_write_past_its_own_budget() {
        let held_now = [held(
            "big",
            DocumentKind::Reference,
            REPOSITORY_BUDGET_BYTES - 100,
        )];
        assert_eq!(
            check_write_for(
                KnowledgeOwnerKind::Repository,
                &held_now,
                "new",
                DocumentKind::Reference,
                100,
            ),
            Ok(())
        );
        assert_eq!(
            check_write_for(
                KnowledgeOwnerKind::Repository,
                &held_now,
                "new",
                DocumentKind::Reference,
                101,
            ),
            Err(KnowledgeRefusal::OverBudget(OverBudget {
                bytes: REPOSITORY_BUDGET_BYTES + 1,
                budget: REPOSITORY_BUDGET_BYTES,
            }))
        );
    }

    #[test]
    fn a_repository_refuses_a_new_key_past_its_own_document_cap() {
        let full: Vec<HeldDocument> = (0..REPOSITORY_MAX_DOCUMENTS)
            .map(|n| held(&format!("d-{n}"), DocumentKind::Reference, 1))
            .collect();
        assert_eq!(
            check_write_for(
                KnowledgeOwnerKind::Repository,
                &full,
                "fresh",
                DocumentKind::Reference,
                1,
            ),
            Err(KnowledgeRefusal::TooManyDocuments)
        );
        assert_eq!(
            check_write_for(
                KnowledgeOwnerKind::Repository,
                &full,
                "d-0",
                DocumentKind::Reference,
                1,
            ),
            Ok(())
        );
    }

    #[test]
    fn a_repository_writes_a_reference_document_exactly_as_a_workstream_does() {
        let held_now = [held("notes", DocumentKind::Reference, 10)];
        for (key, bytes) in [("notes", 5), ("fresh", 5), ("fresh", 300_000)] {
            assert_eq!(
                check_write_for(
                    KnowledgeOwnerKind::Repository,
                    &held_now,
                    key,
                    DocumentKind::Reference,
                    bytes,
                ),
                check_write_for(
                    KnowledgeOwnerKind::Workstream,
                    &held_now,
                    key,
                    DocumentKind::Reference,
                    bytes,
                ),
                "{key} {bytes}"
            );
        }
    }
}
