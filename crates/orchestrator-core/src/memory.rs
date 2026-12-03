//! Preferences and learnings: the pure rules (DPES-1108 phase 6).
//!
//! The orchestrator's memory is four kinds of document, each a list of keyed one-line entries
//! with a byte budget and a last-confirmed time:
//!
//! - **Shared preferences** (`preference` in the `global` scope): the user's standing defaults.
//!   Every conversation reads them, wake turns included. Only the user and the global
//!   conversation write them; a write from any other conversation is refused
//!   ([`MemoryDenial::SharedReadOnly`]) and the agent is told to report it up instead.
//! - **Local preferences** (`preference` in a `workstream:` or `project:` scope): the same for one
//!   workstream conversation or one project coordinator. The user and that conversation write
//!   them.
//! - **Learnings** (`learning` in any scope): operational facts the orchestrator of that scope
//!   recorded. Data, not the user's wishes. They go stale when unconfirmed for
//!   [`LEARNING_STALE_AFTER_DAYS`] days; a stale entry is listed for the user, never deleted.
//! - **Standing brief** (`brief` in any scope): the orchestrator's summary of where its scope
//!   stands. A replaced brief is kept as an archived version, which retention prunes.
//! - **Commitments** (`commitment` in any scope): what was committed to. Removing one closes it;
//!   the archive keeps it as `removed`.
//!
//! A write names a key, so writing the same key again updates the entry in place. Every rule
//! here refuses rather than strips, so the user sees what was not accepted, and a refusal is a
//! stable code that never holds the entry text.

use serde::{Deserialize, Serialize};

/// Longest entry key, in bytes.
pub const MAX_KEY_BYTES: usize = 40;
/// Longest entry text, in bytes.
pub const MAX_TEXT_BYTES: usize = 280;
/// Budget of the shared preferences, in bytes of key plus text over all entries.
pub const SHARED_PREFERENCES_BUDGET: usize = 2048;
/// Budget of one workstream's or one project's preferences.
pub const LOCAL_PREFERENCES_BUDGET: usize = 2048;
/// Budget of one scope's learnings.
pub const LEARNINGS_BUDGET: usize = 1024;
/// Budget of one scope's standing brief, in bytes of key plus text over all entries.
pub const STANDING_BRIEF_BUDGET: usize = 2048;
/// Budget of one scope's commitments, in bytes of key plus text over all entries.
pub const COMMITMENT_BUDGET: usize = 1024;
/// Days after which an unconfirmed learning is listed as stale. Preferences never go stale:
/// the user wrote or approved them, and only the user retires them.
pub const LEARNING_STALE_AFTER_DAYS: u64 = 180;
/// Longest workstream or project id a scope may name, in bytes.
const MAX_SCOPE_ID_BYTES: usize = 4096;
const DAY_MS: u64 = 86_400_000;

/// Shortest run of base64 or hex characters that reads as a token.
const TOKEN_RUN_CHARS: usize = 32;
/// Word starts that name a credential. `sk-` and the others only count at the start of a word.
const TOKEN_PREFIXES: [&str; 13] = [
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "github_pat_",
    "sk-",
    "xoxb-",
    "xoxp-",
    "xox-",
    "glpat-",
    "AIza",
    "npm_",
    "eyJ",
];

/// What a document holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryKind {
    /// The user's standing defaults.
    Preference,
    /// Operational facts the orchestrator recorded.
    Learning,
    /// The orchestrator's standing brief of its scope. A replaced brief is archived as a version.
    StandingBrief,
    /// Something committed to. Removing it, or setting its text to `done`, closes it; the archive
    /// keeps it.
    Commitment,
}

impl MemoryKind {
    /// Every kind, in wire order.
    pub const ALL: [Self; 4] = [
        Self::Preference,
        Self::Learning,
        Self::StandingBrief,
        Self::Commitment,
    ];

    /// Stored and wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Preference => "preference",
            Self::Learning => "learning",
            Self::StandingBrief => "brief",
            Self::Commitment => "commitment",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }
}

impl std::str::FromStr for MemoryKind {
    type Err = UnknownMemoryKind;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value).ok_or(UnknownMemoryKind)
    }
}

/// A name that is not a memory kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnknownMemoryKind;

/// Whose document: the global scope, one workstream conversation or one project coordinator.
/// The text form is the conversation's scope: `global`, `workstream:<id>` or `project:<id>`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum MemoryScope {
    Global,
    Workstream(String),
    Project(String),
}

impl MemoryScope {
    /// Parses `global`, `workstream:<id>` or `project:<id>`. The id is not empty, has no control
    /// character and is at most 4,096 bytes.
    pub fn parse(value: &str) -> Option<Self> {
        if value == "global" {
            return Some(Self::Global);
        }
        let valid = |id: &str| {
            !id.is_empty() && id.len() <= MAX_SCOPE_ID_BYTES && !id.chars().any(char::is_control)
        };
        if let Some(id) = value.strip_prefix("workstream:") {
            return valid(id).then(|| Self::Workstream(id.to_owned()));
        }
        if let Some(id) = value.strip_prefix("project:") {
            return valid(id).then(|| Self::Project(id.to_owned()));
        }
        None
    }

    /// The text form [`Self::parse`] reads.
    pub fn as_string(&self) -> String {
        match self {
            Self::Global => "global".to_owned(),
            Self::Workstream(id) => format!("workstream:{id}"),
            Self::Project(id) => format!("project:{id}"),
        }
    }
}

/// The byte budget of one document.
pub const fn budget(kind: MemoryKind, scope: &MemoryScope) -> usize {
    match (kind, scope) {
        (MemoryKind::Preference, MemoryScope::Global) => SHARED_PREFERENCES_BUDGET,
        (MemoryKind::Preference, _) => LOCAL_PREFERENCES_BUDGET,
        (MemoryKind::Learning, _) => LEARNINGS_BUDGET,
        (MemoryKind::StandingBrief, _) => STANDING_BRIEF_BUDGET,
        (MemoryKind::Commitment, _) => COMMITMENT_BUDGET,
    }
}

/// The document a `memory.set` action names, relative to the conversation that wrote it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDocument {
    /// The shared preferences.
    Shared,
    /// This conversation's own preferences.
    Local,
    /// This conversation's own learnings.
    Learnings,
    /// This conversation's standing brief: where its scope stands. Replaced in place.
    Brief,
    /// This conversation's open commitments. Its text `done` closes one.
    Commitment,
}

impl MemoryDocument {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shared => "shared",
            Self::Local => "local",
            Self::Learnings => "learnings",
            Self::Brief => "brief",
            Self::Commitment => "commitment",
        }
    }
}

/// Why a conversation may not write the document it named.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemoryDenial {
    /// The shared preferences are read-only outside the global conversation. The agent reports
    /// the preference up (to the user, or to the global orchestrator) instead.
    SharedReadOnly,
    /// The global conversation has no local preferences; its own are the shared ones.
    NoLocalScope,
}

impl MemoryDenial {
    pub const ALL: [Self; 2] = [Self::SharedReadOnly, Self::NoLocalScope];

    /// Stable key, at most 64 bytes, stored as a proposal denial.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SharedReadOnly => "shared_preferences_read_only",
            Self::NoLocalScope => "no_local_preferences_here",
        }
    }
}

/// The document a conversation in `writer` reaches when it names `document`. This is the
/// read-only guard for the shared preferences: the daemon runs it when the proposal is stored and
/// again when it executes.
pub fn resolve(
    document: MemoryDocument,
    writer: &MemoryScope,
) -> Result<(MemoryKind, MemoryScope), MemoryDenial> {
    match (document, writer) {
        (MemoryDocument::Shared, MemoryScope::Global) => {
            Ok((MemoryKind::Preference, MemoryScope::Global))
        }
        (MemoryDocument::Shared, _) => Err(MemoryDenial::SharedReadOnly),
        (MemoryDocument::Local, MemoryScope::Global) => Err(MemoryDenial::NoLocalScope),
        (MemoryDocument::Local, scope) => Ok((MemoryKind::Preference, scope.clone())),
        (MemoryDocument::Learnings, scope) => Ok((MemoryKind::Learning, scope.clone())),
        (MemoryDocument::Brief, scope) => Ok((MemoryKind::StandingBrief, scope.clone())),
        (MemoryDocument::Commitment, scope) => Ok((MemoryKind::Commitment, scope.clone())),
    }
}

/// Whether a write closes a commitment instead of setting its text: a commitment whose text is
/// `done`, in any letter case and with the spaces around it ignored. The store removes the
/// entry, and the archive keeps it.
pub fn closes_commitment(kind: MemoryKind, text: &str) -> bool {
    kind == MemoryKind::Commitment && text.trim().eq_ignore_ascii_case("done")
}

/// Why an entry was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryRefusal {
    /// The key is empty, too long or has a character other than `a-z`, `0-9` and `-`.
    BadKey,
    /// Blank after trimming.
    Empty,
    /// More than [`MAX_TEXT_BYTES`] bytes.
    TooLong,
    /// A newline, tab or other control character, or a bidi or zero-width character.
    ControlCharacter,
    /// A URL with credentials, or a token.
    LooksSensitive,
}

impl EntryRefusal {
    /// Stable code.
    pub const fn code(self) -> &'static str {
        match self {
            Self::BadKey => "bad_key",
            Self::Empty => "empty",
            Self::TooLong => "too_long",
            Self::ControlCharacter => "control_character",
            Self::LooksSensitive => "looks_sensitive",
        }
    }
}

/// A key is 1 to [`MAX_KEY_BYTES`] bytes of `a-z`, `0-9` and `-`, starting with a letter or digit.
pub fn check_key(key: &str) -> Result<(), EntryRefusal> {
    let shaped = key
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if key.is_empty() || key.len() > MAX_KEY_BYTES || !shaped || key.starts_with('-') {
        return Err(EntryRefusal::BadKey);
    }
    Ok(())
}

/// Validates one entry's text: one line, not blank, at most [`MAX_TEXT_BYTES`] bytes, and
/// nothing that reads as a secret. Paths are allowed.
pub fn check_text(text: &str) -> Result<(), EntryRefusal> {
    if text.trim().is_empty() {
        return Err(EntryRefusal::Empty);
    }
    if text.len() > MAX_TEXT_BYTES {
        return Err(EntryRefusal::TooLong);
    }
    // A bidi or zero-width character can make a prompt line read differently than the
    // Settings view shows it, so it is refused with the controls.
    if text.chars().any(char::is_control) || strip_invisible(text).len() != text.len() {
        return Err(EntryRefusal::ControlCharacter);
    }
    if looks_sensitive(text) {
        return Err(EntryRefusal::LooksSensitive);
    }
    Ok(())
}

/// Validates a whole entry: its key, then its text.
pub fn check_entry(key: &str, text: &str) -> Result<(), EntryRefusal> {
    check_key(key)?;
    check_text(text)
}

/// The bytes one entry takes from its document's budget: its key and its text, both of which
/// the prompt carries.
pub const fn entry_bytes(key: &str, text: &str) -> usize {
    key.len() + text.len()
}

/// A write that would leave its document over the budget.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverBudget {
    /// The document's size after the write.
    pub bytes: usize,
    pub budget: usize,
}

/// The document's size after a write, or the size it would have had when that is over the
/// budget. `current` is the document's size now, `replaced` the bytes of the entry the write
/// replaces (0 for a new key) and `added` the bytes of the written entry. A write that does not
/// grow the document is always allowed, so a document that is over budget (from the notes it
/// was migrated from, or a lower budget) can still be edited down.
pub fn check_budget(
    current: usize,
    replaced: usize,
    added: usize,
    budget: usize,
) -> Result<usize, OverBudget> {
    let after = current.saturating_sub(replaced) + added;
    if after <= budget || after <= current {
        Ok(after)
    } else {
        Err(OverBudget {
            bytes: after,
            budget,
        })
    }
}

/// Whether an entry is listed as stale: a learning unconfirmed for more than
/// [`LEARNING_STALE_AFTER_DAYS`]. Only a learning goes stale.
pub const fn is_stale(kind: MemoryKind, confirmed_at_ms: u64, now_ms: u64) -> bool {
    match kind {
        MemoryKind::Learning => {
            now_ms.saturating_sub(confirmed_at_ms) > LEARNING_STALE_AFTER_DAYS * DAY_MS
        }
        MemoryKind::Preference | MemoryKind::StandingBrief | MemoryKind::Commitment => false,
    }
}

/// True when `text` reads as a URL with credentials or a token, after removing the characters
/// that render as nothing (so a zero-width or bidi character inside a token cannot hide it).
pub fn looks_sensitive(text: &str) -> bool {
    looks_sensitive_visible(&strip_invisible(text))
}

/// `text` without the characters that render as nothing (see [`is_invisible`]).
fn strip_invisible(text: &str) -> String {
    text.chars().filter(|c| !is_invisible(*c)).collect()
}

/// True for a character that renders as nothing: zero-width, bidi, soft hyphen, line and
/// paragraph separators, tag characters and the joiners. Workstream knowledge refuses these
/// too, so the set lives here once.
pub(crate) const fn is_invisible(c: char) -> bool {
    matches!(c,
        '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{2069}'
        | '\u{feff}'
        | '\u{00ad}'
        | '\u{061c}'
        | '\u{e0000}'..='\u{e007f}')
}

/// True for a URL with credentials, a token-shaped string (`ghp_`, `github_pat_`, `sk-`,
/// `glpat-`, `AIza`, `npm_`, `eyJ`, `xox` plus a letter and `-`, `AKIA`), or a 32 or longer
/// base64 run that is not a path.
fn looks_sensitive_visible(text: &str) -> bool {
    if has_url_credentials(text) || has_token_run(text) {
        return true;
    }
    text.split_whitespace().any(|word| {
        let word =
            word.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'));
        starts_with_token_prefix(word)
    })
}

/// True when `word` begins with a credential shape: a known token prefix, a Slack token
/// (`xox`, one letter, `-`), or an AWS access key (`AKIA`, 16 bytes or more). Only the start
/// of the word counts, so an ordinary name that merely contains a prefix is not a token.
/// `looks_sensitive` and the PR evidence screen both use this rule.
pub fn starts_with_token_prefix(word: &str) -> bool {
    TOKEN_PREFIXES.iter().any(|prefix| word.starts_with(prefix))
        || is_slack_token_start(word)
        || (word.starts_with("AKIA") && word.len() >= 16)
}

/// `xox`, one letter, then `-`: the Slack token family (`xoxb-`, `xoxa-`, `xoxs-`).
fn is_slack_token_start(word: &str) -> bool {
    let mut chars = word.strip_prefix("xox").unwrap_or("").chars();
    matches!((chars.next(), chars.next()), (Some(c), Some('-')) if c.is_ascii_alphabetic())
}

/// A `scheme://user:pass@host` shape: an `@` between `://` and the next `/`.
fn has_url_credentials(text: &str) -> bool {
    text.match_indices("://").any(|(index, _)| {
        let rest = &text[index + 3..];
        let authority = rest.split(['/', ' ']).next().unwrap_or("");
        authority.contains('@')
    })
}

/// A run of [`TOKEN_RUN_CHARS`] or more base64 characters. A run with a `/` is a path, such as
/// `src/components/dashboard/widgets`, unless it also has a capital, a `+` or a `=`: a base64
/// secret almost always does, and a path of lowercase words does not.
fn has_token_run(text: &str) -> bool {
    let mut run = 0;
    let mut has_slash = false;
    let mut has_secret_mark = false;
    for character in text.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=') {
            run += 1;
            has_slash |= character == '/';
            has_secret_mark |= character.is_ascii_uppercase() || matches!(character, '+' | '=');
            if run >= TOKEN_RUN_CHARS && (!has_slash || has_secret_mark) {
                return true;
            }
        } else {
            run = 0;
            has_slash = false;
            has_secret_mark = false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_text_refuses_empty_long_control_and_sensitive() {
        assert_eq!(check_text(""), Err(EntryRefusal::Empty));
        assert_eq!(check_text("   "), Err(EntryRefusal::Empty));
        assert_eq!(check_text(&"a ".repeat(141)), Err(EntryRefusal::TooLong));
        assert_eq!(
            check_text("two\nlines"),
            Err(EntryRefusal::ControlCharacter)
        );
        assert_eq!(check_text("tab\there"), Err(EntryRefusal::ControlCharacter));
        // Built at run time so no key-shaped literal sits in the source for a scanner to flag.
        let aws_shaped = format!("key AKIA{}", "ABCDEFGHIJKLMNOP");
        let url_with_credentials = format!("clone https://user:{}@example.com/repo", "secret");
        assert_eq!(check_text(&aws_shaped), Err(EntryRefusal::LooksSensitive));
        for sensitive in [
            &url_with_credentials,
            "token ghp_abcdefghijklmnop",
            "token github_pat_abcdefghijk",
            "key sk-abcdefghijkl",
            "hash 0123456789abcdef0123456789abcdef",
            "blob QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo0MTIz",
        ] {
            assert_eq!(
                check_text(sensitive),
                Err(EntryRefusal::LooksSensitive),
                "{sensitive}"
            );
        }
        for plain in [
            "The release branch is release/2026-12",
            "Ask before touching the task-queue",
            "Standup is at 9, use and/or wisely",
            "See https://example.com/docs for the plan",
        ] {
            assert_eq!(check_text(plain), Ok(()), "{plain}");
        }
    }

    #[test]
    fn a_text_with_a_provider_token_prefix_is_refused() {
        for sensitive in [
            "token glpat-abcdefgh",
            "key AIzaSyABCDEF",
            "token npm_abcdefgh",
            "jwt eyJhbGciOi",
            "slack xoxa-12345",
            "slack xoxs-12345",
        ] {
            assert_eq!(
                check_text(sensitive),
                Err(EntryRefusal::LooksSensitive),
                "{sensitive}"
            );
        }
        for plain in [
            "Use and/or here",
            "Docs at https://example.com/docs",
            "A a-b c-d style note",
            "The foo_bar and npm install step",
            "Fox is a fox, not xox",
        ] {
            assert_eq!(check_text(plain), Ok(()), "{plain}");
        }
    }

    #[test]
    fn a_path_is_accepted_as_entry_text() {
        for path in [
            "the repo is at /Users/someone/code",
            "see /home/build/out",
            "C:\\work\\repo",
            "d:/work/repo",
            "keep it in ~/code",
            "use /etc/hosts",
            "see ./config/local",
            "see ../secrets",
            "in $HOME/work",
            "in %USERPROFILE%\\work",
            "share \\\\host\\x",
            "quoted \"./here\"",
        ] {
            assert_eq!(check_text(path), Ok(()), "{path}");
        }
    }

    #[test]
    fn a_run_of_thirty_two_token_characters_is_refused_and_thirty_one_is_not() {
        let thirty_one = "a".repeat(TOKEN_RUN_CHARS - 1);
        let thirty_two = "a".repeat(TOKEN_RUN_CHARS);
        assert_eq!(check_text(&format!("id {thirty_one}")), Ok(()));
        assert_eq!(
            check_text(&format!("id {thirty_two}")),
            Err(EntryRefusal::LooksSensitive)
        );
    }

    #[test]
    fn a_long_lowercase_slash_joined_run_is_a_path_not_a_token() {
        let path = "crates/orchestrator/daemon/src/memory/tests/fixtures/repo";
        assert!(path.len() > TOKEN_RUN_CHARS);
        assert_eq!(check_text(path), Ok(()));
    }

    #[test]
    fn a_long_slash_joined_run_with_a_capital_or_a_plus_is_a_token() {
        assert_eq!(
            check_text("src/components/Dashboard/widgets/panel/row"),
            Err(EntryRefusal::LooksSensitive)
        );
        assert_eq!(
            check_text("src/components/dashboard+widgets/panel/row"),
            Err(EntryRefusal::LooksSensitive)
        );
    }

    #[test]
    fn a_long_slash_joined_run_with_an_equals_sign_is_a_token() {
        assert_eq!(
            check_text("src/components/dashboard/widgets/panel/row=ok"),
            Err(EntryRefusal::LooksSensitive)
        );
    }

    #[test]
    fn an_aws_style_secret_key_with_a_slash_and_a_plus_is_refused() {
        let secret_key = format!(
            "aws {}/{}+{}",
            "wJalrXUtnFEMI", "K7MDENG", "bPxRfiCYEXAMPLEKEY"
        );
        assert_eq!(check_text(&secret_key), Err(EntryRefusal::LooksSensitive));
    }

    #[test]
    fn a_thirty_two_run_with_no_slash_is_refused_even_when_lowercase() {
        let run = format!("key {}", "abcdefghijklmnopqrstuvwxyz012345");
        assert_eq!(check_text(&run), Err(EntryRefusal::LooksSensitive));
    }

    fn oracle_refuses(text: &str) -> bool {
        let token_prefixes = [
            "ghp_",
            "gho_",
            "ghs_",
            "ghu_",
            "github_pat_",
            "sk-",
            "xoxb-",
            "xoxp-",
            "xox-",
            "glpat-",
            "AIza",
            "npm_",
            "eyJ",
        ];
        let has_authority_with_at = text.match_indices("://").any(|(index, _)| {
            text[index + 3..]
                .split(['/', ' '])
                .next()
                .unwrap_or("")
                .contains('@')
        });
        let word_is_token = text.split_whitespace().any(|word| {
            let word =
                word.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '(' | ')' | ',' | ';'));
            token_prefixes.iter().any(|prefix| word.starts_with(prefix))
                || (word.starts_with("AKIA") && word.len() >= 16)
        });
        let mut run = String::new();
        let mut long_bad_run = false;
        for character in text.chars().chain(std::iter::once(' ')) {
            if character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=') {
                run.push(character);
            } else {
                if run.len() >= TOKEN_RUN_CHARS
                    && (!run.contains('/')
                        || run
                            .chars()
                            .any(|c| c.is_ascii_uppercase() || c == '+' || c == '='))
                {
                    long_bad_run = true;
                }
                run.clear();
            }
        }
        has_authority_with_at || word_is_token || long_bad_run
    }

    #[test]
    fn whatever_the_guard_accepts_has_no_marker_the_oracle_refuses() {
        let mut state = 0x51AF_D7ED_558C_CD0F;
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 /+=:@_-.";
        for _ in 0..4_000 {
            let length = 1 + (next_random(&mut state) % 120) as usize;
            let text = random_text(&mut state, alphabet, length);
            if check_text(&text).is_ok() {
                assert!(
                    !oracle_refuses(&text),
                    "accepted but a marker is present: {text}"
                );
            }
        }
    }

    fn next_random(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn random_text(state: &mut u64, alphabet: &[u8], length: usize) -> String {
        (0..length)
            .map(|_| char::from(alphabet[(next_random(state) % alphabet.len() as u64) as usize]))
            .collect()
    }

    #[test]
    fn random_path_shaped_entry_text_is_accepted() {
        let mut state = 0x2545_F491_4F6C_DD1D;
        let segment_alphabet = b"abcdefghijklmnopqrstuvwxyz0123456789-_.";
        let prefixes = ["", "/", "~/", "./", "../", "C:\\"];
        for _ in 0..2_000 {
            let prefix = prefixes[(next_random(&mut state) % prefixes.len() as u64) as usize];
            let segments = 1 + next_random(&mut state) % 6;
            let mut path = prefix.to_owned();
            for index in 0..segments {
                if index > 0 {
                    path.push(if next_random(&mut state) % 2 == 0 {
                        '/'
                    } else {
                        '\\'
                    });
                }
                let length = 1 + (next_random(&mut state) % 12) as usize;
                path.push_str(&random_text(&mut state, segment_alphabet, length));
            }
            assert_eq!(check_text(&path), Ok(()), "{path}");
        }
    }

    #[test]
    fn random_high_entropy_tokens_are_refused() {
        let mut state = 0x9E37_79B9_7F4A_7C15;
        let base64_alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        for _ in 0..2_000 {
            let length = TOKEN_RUN_CHARS + (next_random(&mut state) % 33) as usize;
            let token = random_text(&mut state, base64_alphabet, length);
            assert_eq!(
                check_text(&format!("key {token}")),
                Err(EntryRefusal::LooksSensitive),
                "{token}"
            );
        }
    }

    #[test]
    fn a_text_with_a_zero_width_or_bidi_character_is_refused() {
        let token = format!("ghp_{}", "a".repeat(36));
        for invisible in ['\u{200b}', '\u{200d}', '\u{2060}', '\u{202e}', '\u{feff}'] {
            let text = format!("token {}{invisible}{}", &token[..10], &token[10..]);
            assert!(looks_sensitive(&text), "{invisible:?}");
            assert_eq!(
                check_text(&text),
                Err(EntryRefusal::ControlCharacter),
                "{invisible:?}"
            );
        }
        let split_run = format!("{}\u{200b}{}", "a".repeat(20), "b".repeat(20));
        assert!(looks_sensitive(&split_run));
        assert_eq!(
            check_text("bidi \u{202e}txet"),
            Err(EntryRefusal::ControlCharacter)
        );
    }

    #[test]
    fn check_text_counts_bytes_not_chars() {
        // Two bytes per character: 140 characters fit, 141 do not.
        assert_eq!(check_text(&"é".repeat(140)), Ok(()));
        assert_eq!(check_text(&"é".repeat(141)), Err(EntryRefusal::TooLong));
        // Short words, so no run reads as a token, exactly at the limit.
        let exact = format!("{}words", "word ".repeat(55));
        assert_eq!(exact.len(), MAX_TEXT_BYTES);
        assert_eq!(check_text(&exact), Ok(()));
    }

    #[test]
    fn a_key_is_a_short_lowercase_slug() {
        for good in [
            "release-branch",
            "a",
            "pr-size-2",
            &"k".repeat(MAX_KEY_BYTES),
        ] {
            assert_eq!(check_key(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "-lead",
            "Upper",
            "with space",
            "under_score",
            "dot.ted",
            "é",
            &"k".repeat(MAX_KEY_BYTES + 1),
        ] {
            assert_eq!(check_key(bad), Err(EntryRefusal::BadKey), "{bad}");
        }
        assert_eq!(check_entry("Bad", "fine"), Err(EntryRefusal::BadKey));
        assert_eq!(check_entry("ok", ""), Err(EntryRefusal::Empty));
        assert_eq!(EntryRefusal::LooksSensitive.code(), "looks_sensitive");
    }

    #[test]
    fn scopes_parse_and_print_the_conversation_form() {
        for text in ["global", "workstream:ws-1", "project:/srv/repo"] {
            assert_eq!(MemoryScope::parse(text).unwrap().as_string(), text);
        }
        for bad in [
            "",
            "elsewhere",
            "workstream:",
            "project:",
            "project:a\nb",
            "Global",
        ] {
            assert_eq!(MemoryScope::parse(bad), None, "{bad:?}");
        }
        let long = format!("project:{}", "p".repeat(MAX_SCOPE_ID_BYTES + 1));
        assert_eq!(MemoryScope::parse(&long), None);
        assert_eq!(
            MemoryKind::parse("preference"),
            Some(MemoryKind::Preference)
        );
        assert_eq!(MemoryKind::parse("learning"), Some(MemoryKind::Learning));
        assert_eq!(MemoryKind::parse("note"), None);
    }

    #[test]
    fn only_the_global_conversation_writes_shared_preferences() {
        let global = MemoryScope::Global;
        let workstream = MemoryScope::Workstream("ws-1".to_owned());
        let project = MemoryScope::Project("/srv/repo".to_owned());
        assert_eq!(
            resolve(MemoryDocument::Shared, &global),
            Ok((MemoryKind::Preference, MemoryScope::Global))
        );
        // A coordinator or a workstream conversation is refused, with the denial that tells
        // it to report the preference up.
        for writer in [&workstream, &project] {
            assert_eq!(
                resolve(MemoryDocument::Shared, writer),
                Err(MemoryDenial::SharedReadOnly)
            );
            assert_eq!(
                resolve(MemoryDocument::Local, writer),
                Ok((MemoryKind::Preference, writer.clone()))
            );
            assert_eq!(
                resolve(MemoryDocument::Learnings, writer),
                Ok((MemoryKind::Learning, writer.clone()))
            );
        }
        assert_eq!(
            resolve(MemoryDocument::Local, &global),
            Err(MemoryDenial::NoLocalScope)
        );
        assert_eq!(
            resolve(MemoryDocument::Learnings, &global),
            Ok((MemoryKind::Learning, MemoryScope::Global))
        );
        for denial in MemoryDenial::ALL {
            assert!((1..=64).contains(&denial.as_str().len()));
        }
    }

    #[test]
    fn a_brief_and_a_commitment_are_written_in_the_conversations_own_scope() {
        let global = MemoryScope::Global;
        let project = MemoryScope::Project("/srv/repo".to_owned());
        assert_eq!(MemoryDocument::Brief.as_str(), "brief");
        assert_eq!(MemoryDocument::Commitment.as_str(), "commitment");
        for writer in [&global, &project] {
            assert_eq!(
                resolve(MemoryDocument::Brief, writer),
                Ok((MemoryKind::StandingBrief, writer.clone()))
            );
            assert_eq!(
                resolve(MemoryDocument::Commitment, writer),
                Ok((MemoryKind::Commitment, writer.clone()))
            );
        }
    }

    #[test]
    fn only_a_commitment_whose_text_is_done_closes_it() {
        assert!(closes_commitment(MemoryKind::Commitment, "done"));
        assert!(closes_commitment(MemoryKind::Commitment, "  DONE  "));
        assert!(!closes_commitment(
            MemoryKind::Commitment,
            "done with the spike"
        ));
        assert!(!closes_commitment(MemoryKind::Commitment, "done."));
        assert!(!closes_commitment(MemoryKind::StandingBrief, "done"));
        assert!(!closes_commitment(MemoryKind::Learning, "done"));
    }

    #[test]
    fn a_write_may_not_grow_a_document_past_its_budget() {
        assert_eq!(budget(MemoryKind::Preference, &MemoryScope::Global), 2048);
        let project = MemoryScope::Project("p".to_owned());
        assert_eq!(budget(MemoryKind::Preference, &project), 2048);
        assert_eq!(budget(MemoryKind::Learning, &MemoryScope::Global), 1024);
        assert_eq!(check_budget(1000, 0, 24, 1024), Ok(1024));
        assert_eq!(
            check_budget(1000, 0, 25, 1024),
            Err(OverBudget {
                bytes: 1025,
                budget: 1024
            })
        );
        // An in-place update counts only the difference.
        assert_eq!(check_budget(1024, 100, 100, 1024), Ok(1024));
        assert_eq!(
            check_budget(1024, 100, 101, 1024),
            Err(OverBudget {
                bytes: 1025,
                budget: 1024
            })
        );
        // A document already over budget may still shrink or stay the same, never grow.
        assert_eq!(check_budget(2100, 200, 150, 2048), Ok(2050));
        assert_eq!(check_budget(2100, 200, 200, 2048), Ok(2100));
        assert!(check_budget(2100, 200, 201, 2048).is_err());
        assert_eq!(entry_bytes("key", "text"), 7);
    }

    #[test]
    fn only_an_unconfirmed_learning_goes_stale() {
        let day = DAY_MS;
        let now = 1_000 * day;
        let limit = now - LEARNING_STALE_AFTER_DAYS * day;
        assert!(!is_stale(MemoryKind::Learning, limit, now));
        assert!(is_stale(MemoryKind::Learning, limit - 1, now));
        assert!(!is_stale(MemoryKind::Preference, 0, now));
        // A clock that went backwards never marks an entry stale.
        assert!(!is_stale(MemoryKind::Learning, now + day, now));
    }

    #[test]
    fn a_standing_brief_and_a_commitment_are_memory_kinds_with_their_own_budgets() {
        assert_eq!(MemoryKind::ALL.len(), 4);
        for kind in MemoryKind::ALL {
            assert_eq!(MemoryKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.as_str().parse::<MemoryKind>(), Ok(kind));
        }
        assert_eq!(MemoryKind::StandingBrief.as_str(), "brief");
        assert_eq!(MemoryKind::Commitment.as_str(), "commitment");
        assert!("note".parse::<MemoryKind>().is_err());
        let project = MemoryScope::Project("p".to_owned());
        assert_eq!(
            budget(MemoryKind::StandingBrief, &MemoryScope::Global),
            2048
        );
        assert_eq!(budget(MemoryKind::StandingBrief, &project), 2048);
        assert_eq!(budget(MemoryKind::Commitment, &project), 1024);
        // Neither goes stale: a brief is replaced and a commitment is closed, never aged out.
        assert!(!is_stale(MemoryKind::StandingBrief, 0, 1_000 * DAY_MS));
        assert!(!is_stale(MemoryKind::Commitment, 0, 1_000 * DAY_MS));
    }
}
