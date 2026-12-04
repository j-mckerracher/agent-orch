//! User decisions: the pure text rules (DPES-1108 phase 3).
//!
//! A question is a decision held for the user, bound to one task. The orchestrator raises one
//! with `decision.ask`; a later phase lets a worker raise one. Only the user closes it, with
//! their own words (an answer) or with evidence that it no longer matters (a reconcile). Every
//! rule here refuses rather than strips: an answer is stored exactly as the user wrote it.
//! Migration 0064 enforces the same limits.

use crate::orchestrator_action::is_disallowed_objective_char;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// How orchestrators handle questions raised by workers, from always deciding
/// themselves and logging the decision to always escalating to the user review queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionStance {
    /// Always answer worker questions themselves and log the decision; never escalate to the user.
    AlwaysDecide,
    /// Answer when the orchestrator has the context; escalate to Global, then the user when unsure.
    DecideWhenConfident,
    /// Answer only straightforward factual questions; escalate judgment calls to Global and the user.
    EscalateUncertain,
    /// Send all worker questions straight to the user review queue without orchestrator interception.
    /// The default: a question reaches the user exactly as it did before routing existed.
    #[default]
    AlwaysAskUser,
}

impl QuestionStance {
    pub const ALL: [Self; 4] = [
        Self::AlwaysDecide,
        Self::DecideWhenConfident,
        Self::EscalateUncertain,
        Self::AlwaysAskUser,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AlwaysDecide => "always_decide",
            Self::DecideWhenConfident => "decide_when_confident",
            Self::EscalateUncertain => "escalate_uncertain",
            Self::AlwaysAskUser => "always_ask_user",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "always_decide" => Some(Self::AlwaysDecide),
            "decide_when_confident" => Some(Self::DecideWhenConfident),
            "escalate_uncertain" => Some(Self::EscalateUncertain),
            "always_ask_user" => Some(Self::AlwaysAskUser),
            _ => None,
        }
    }
}

/// Which tier currently owns an open decision question.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionRouting {
    /// Held for the dispatching project or workstream coordinator.
    DispatchingOrchestrator,
    /// Held for the parent of a sub-workstream, when the sub-workstream's coordinator cannot act.
    ParentWorkstream,
    /// Held for the global orchestrator (either dispatched by Global or escalated from a coordinator).
    GlobalOrchestrator,
    /// Surfaced on the user's Review & Decisions page.
    #[default]
    User,
}

impl QuestionRouting {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DispatchingOrchestrator => "dispatching_orchestrator",
            Self::ParentWorkstream => "parent_workstream",
            Self::GlobalOrchestrator => "global_orchestrator",
            Self::User => "user",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "dispatching_orchestrator" => Some(Self::DispatchingOrchestrator),
            "parent_workstream" => Some(Self::ParentWorkstream),
            "global_orchestrator" => Some(Self::GlobalOrchestrator),
            "user" => Some(Self::User),
            _ => None,
        }
    }
}

/// Initial routing tier when a worker raises a question.
pub const fn initial_question_routing(
    stance: QuestionStance,
    has_dispatching_coordinator: bool,
) -> QuestionRouting {
    match stance {
        QuestionStance::AlwaysAskUser => QuestionRouting::User,
        QuestionStance::AlwaysDecide
        | QuestionStance::DecideWhenConfident
        | QuestionStance::EscalateUncertain => {
            if has_dispatching_coordinator {
                QuestionRouting::DispatchingOrchestrator
            } else {
                QuestionRouting::GlobalOrchestrator
            }
        }
    }
}

/// The tier above `current`, whatever the stance. A dispatching tier sits under its parent
/// workstream when it has one, else under Global; `User` is the top of the chain.
pub const fn tier_above(current: QuestionRouting, has_parent: bool) -> QuestionRouting {
    match current {
        QuestionRouting::DispatchingOrchestrator if has_parent => QuestionRouting::ParentWorkstream,
        QuestionRouting::DispatchingOrchestrator | QuestionRouting::ParentWorkstream => {
            QuestionRouting::GlobalOrchestrator
        }
        QuestionRouting::GlobalOrchestrator | QuestionRouting::User => QuestionRouting::User,
    }
}

/// Next routing tier when the current owner escalates a question.
/// Under `AlwaysDecide`, the global orchestrator cannot escalate to the user.
pub const fn escalate_question_routing(
    current: QuestionRouting,
    stance: QuestionStance,
    has_parent: bool,
) -> Result<QuestionRouting, &'static str> {
    match current {
        QuestionRouting::DispatchingOrchestrator | QuestionRouting::ParentWorkstream => {
            Ok(tier_above(current, has_parent))
        }
        QuestionRouting::GlobalOrchestrator => match stance {
            QuestionStance::AlwaysDecide => Err("always_decide_forbids_user_escalation"),
            QuestionStance::DecideWhenConfident
            | QuestionStance::EscalateUncertain
            | QuestionStance::AlwaysAskUser => Ok(QuestionRouting::User),
        },
        QuestionRouting::User => Err("already_at_user"),
    }
}

/// The tier that holds an open question now: `stored` when `is_available` says it can act, else the
/// first tier above it that can, skipping each unavailable one. The chain ends at `User`, which holds
/// the question whatever the stance, so no question waits on tiers that cannot act.
pub fn holding_tier(
    stored: QuestionRouting,
    has_parent: bool,
    is_available: impl Fn(QuestionRouting) -> bool,
) -> QuestionRouting {
    let mut tier = stored;
    while tier != QuestionRouting::User && !is_available(tier) {
        tier = tier_above(tier, has_parent);
    }
    tier
}

/// Longest question, in bytes.
pub const MAX_QUESTION_BYTES: usize = 1024;
/// Most options one question offers.
pub const MAX_OPTIONS: usize = 6;
/// Longest option, in bytes.
pub const MAX_OPTION_BYTES: usize = 200;
/// Longest option description, in bytes.
pub const MAX_OPTION_DESCRIPTION_BYTES: usize = 160;
/// Maximum serialized JSON size for `options_json` (matches migration 0064).
pub const MAX_OPTIONS_JSON_BYTES: usize = 2048;
/// Longest key, in characters: lowercase ASCII letters, digits and `-`.
pub const MAX_KEY_CHARS: usize = 64;
/// Longest answer or reconcile evidence, in bytes.
pub const MAX_REPLY_BYTES: usize = 4096;
/// Longest text of a message MCAO writes about a worker's pull request, in bytes. One message
/// gathers the events of a pull request, so it is longer than an answer (DPES-1108).
pub const MAX_PULL_REQUEST_TEXT_BYTES: usize = 16 * 1024;

/// The field a question or a reply was refused for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionField {
    Question,
    Options,
    Key,
    Recommended,
    /// The answer or the reconcile evidence.
    Reply,
}

impl QuestionField {
    /// The wire name of the field.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Options => "options",
            Self::Key => "key",
            Self::Recommended => "recommended",
            Self::Reply => "reply",
        }
    }
}

/// One suggested answer offered on a decision question.
///
/// Serializes as a plain string when `description` is `None` (backwards-compatible with
/// existing string arrays) and as `{"label": ..., "description": ...}` when a description is set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    pub description: Option<String>,
}

impl QuestionOption {
    pub fn simple(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            description: None,
        }
    }

    pub fn label(&self) -> &str {
        &self.label
    }
}

impl From<String> for QuestionOption {
    fn from(label: String) -> Self {
        Self::simple(label)
    }
}

impl From<&str> for QuestionOption {
    fn from(label: &str) -> Self {
        Self::simple(label)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct OptionObject {
    label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

impl Serialize for QuestionOption {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match &self.description {
            None => serializer.serialize_str(&self.label),
            Some(description) => OptionObject {
                label: self.label.clone(),
                description: Some(description.clone()),
            }
            .serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for QuestionOption {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Plain(String),
            Detailed(OptionObject),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Plain(label) => Ok(Self {
                label,
                description: None,
            }),
            Wire::Detailed(obj) => Ok(Self {
                label: obj.label,
                description: obj.description,
            }),
        }
    }
}

/// Checks what a question is raised with: the text, up to [`MAX_OPTIONS`] options and an
/// optional key. Text is non-blank, bounded and free of control, bidi and invisible characters
/// other than tab and line breaks; an option is one line.
pub fn check_question(
    question: &str,
    options: &[String],
    key: Option<&str>,
) -> Result<(), QuestionField> {
    let wrapped: Vec<QuestionOption> = options.iter().cloned().map(QuestionOption::from).collect();
    check_question_detailed(question, &wrapped, None, key)
}

/// Checks a question with structured options and an optional recommended option index.
pub fn check_question_detailed(
    question: &str,
    options: &[QuestionOption],
    recommended: Option<usize>,
    key: Option<&str>,
) -> Result<(), QuestionField> {
    if !is_text(question, MAX_QUESTION_BYTES) {
        return Err(QuestionField::Question);
    }
    let valid_option = |option: &QuestionOption| {
        let label_ok =
            is_text(&option.label, MAX_OPTION_BYTES) && !option.label.contains(['\n', '\r']);
        let desc_ok = option.description.as_deref().is_none_or(|desc| {
            is_text(desc, MAX_OPTION_DESCRIPTION_BYTES) && !desc.contains(['\n', '\r'])
        });
        label_ok && desc_ok
    };
    if options.len() > MAX_OPTIONS || !options.iter().all(valid_option) {
        return Err(QuestionField::Options);
    }
    if serde_json::to_string(options).map_or(true, |encoded| encoded.len() > MAX_OPTIONS_JSON_BYTES)
    {
        return Err(QuestionField::Options);
    }
    if let Some(index) = recommended {
        if index >= options.len() {
            return Err(QuestionField::Recommended);
        }
    }
    if let Some(key) = key {
        let shaped = (1..=MAX_KEY_CHARS).contains(&key.len())
            && key
                .bytes()
                .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !shaped {
            return Err(QuestionField::Key);
        }
    }
    Ok(())
}

/// Checks an answer or reconcile evidence. It is kept verbatim, so nothing is trimmed: it must
/// hold a visible character and pass the same character rule as a question.
pub fn check_reply(text: &str) -> Result<(), QuestionField> {
    if is_text(text, MAX_REPLY_BYTES) {
        Ok(())
    } else {
        Err(QuestionField::Reply)
    }
}

/// Checks the text of a pull request message: the same character rule, under its own byte limit.
pub fn check_pull_request_text(text: &str) -> Result<(), QuestionField> {
    if is_text(text, MAX_PULL_REQUEST_TEXT_BYTES) {
        Ok(())
    } else {
        Err(QuestionField::Reply)
    }
}

fn is_text(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max_bytes
        && !text.chars().any(is_disallowed_objective_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_needs_bounded_visible_text() {
        assert_eq!(check_question("Use A or B?", &[], None), Ok(()));
        assert_eq!(
            check_question(" \n", &[], None),
            Err(QuestionField::Question)
        );
        let long = "x".repeat(MAX_QUESTION_BYTES + 1);
        assert_eq!(
            check_question(&long, &[], None),
            Err(QuestionField::Question)
        );
        assert_eq!(
            check_question("a\u{202E}b", &[], None),
            Err(QuestionField::Question)
        );
        assert_eq!(
            check_question("a\u{200B}b", &[], None),
            Err(QuestionField::Question)
        );
    }

    #[test]
    fn options_are_few_and_one_line_each() {
        let two = vec!["A".to_owned(), "B".to_owned()];
        assert_eq!(check_question("Which?", &two, None), Ok(()));
        let many = vec!["A".to_owned(); MAX_OPTIONS + 1];
        assert_eq!(
            check_question("Which?", &many, None),
            Err(QuestionField::Options)
        );
        let lines = vec!["A\nB".to_owned()];
        assert_eq!(
            check_question("Which?", &lines, None),
            Err(QuestionField::Options)
        );
        assert_eq!(
            check_question("Which?", &[String::new()], None),
            Err(QuestionField::Options)
        );
    }

    #[test]
    fn a_key_is_a_short_lowercase_slug() {
        assert_eq!(check_question("Q?", &[], Some("db-choice-2")), Ok(()));
        let long = "k".repeat(MAX_KEY_CHARS + 1);
        for bad in ["", "Upper", "has space", "under_score", long.as_str()] {
            assert_eq!(
                check_question("Q?", &[], Some(bad)),
                Err(QuestionField::Key),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_reply_is_kept_verbatim_but_must_be_visible() {
        assert_eq!(check_reply("  use B, not A\n"), Ok(()));
        assert_eq!(check_reply("\t\n "), Err(QuestionField::Reply));
        assert_eq!(
            check_reply(&"x".repeat(MAX_REPLY_BYTES + 1)),
            Err(QuestionField::Reply)
        );
        assert_eq!(check_reply("ok\u{0007}"), Err(QuestionField::Reply));
    }

    #[test]
    fn a_pull_request_message_takes_more_than_an_answer_but_no_more_than_its_own_limit() {
        let longer_than_an_answer = "x".repeat(MAX_REPLY_BYTES + 1);
        assert_eq!(check_pull_request_text(&longer_than_an_answer), Ok(()));
        assert_eq!(
            check_pull_request_text(&"x".repeat(MAX_PULL_REQUEST_TEXT_BYTES)),
            Ok(())
        );
        assert_eq!(
            check_pull_request_text(&"x".repeat(MAX_PULL_REQUEST_TEXT_BYTES + 1)),
            Err(QuestionField::Reply)
        );
        assert_eq!(
            check_pull_request_text(&"é".repeat(MAX_PULL_REQUEST_TEXT_BYTES / 2 + 1)),
            Err(QuestionField::Reply),
            "the limit counts bytes, not characters"
        );
        assert_eq!(check_pull_request_text("\t\n "), Err(QuestionField::Reply));
    }

    #[test]
    fn structured_options_and_recommended_validate_and_round_trip() {
        let options = vec![
            QuestionOption {
                label: "Send follow-up".to_owned(),
                description: Some("Queue the DPES-1038 task now".to_owned()),
            },
            QuestionOption::simple("Wait"),
        ];
        assert_eq!(
            check_question_detailed("Send DPES-1038?", &options, Some(0), Some("dpes-1038")),
            Ok(())
        );
        assert_eq!(
            check_question_detailed("Send DPES-1038?", &options, Some(2), None),
            Err(QuestionField::Recommended)
        );
        let encoded = serde_json::to_string(&options).unwrap();
        assert_eq!(
            encoded,
            r#"[{"label":"Send follow-up","description":"Queue the DPES-1038 task now"},"Wait"]"#
        );
        let decoded: Vec<QuestionOption> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, options);
    }

    #[test]
    fn question_stance_and_routing_round_trip() {
        assert_eq!(QuestionStance::default(), QuestionStance::AlwaysAskUser);
        for stance in QuestionStance::ALL {
            assert_eq!(QuestionStance::parse(stance.as_str()), Some(stance));
        }
        assert_eq!(QuestionStance::parse("unknown"), None);
        for routing in [
            QuestionRouting::DispatchingOrchestrator,
            QuestionRouting::GlobalOrchestrator,
            QuestionRouting::User,
        ] {
            assert_eq!(QuestionRouting::parse(routing.as_str()), Some(routing));
        }
        assert_eq!(QuestionRouting::parse("nope"), None);
    }

    #[test]
    fn initial_routing_follows_stance_and_coordinator_presence() {
        for stance in [
            QuestionStance::AlwaysDecide,
            QuestionStance::DecideWhenConfident,
            QuestionStance::EscalateUncertain,
        ] {
            assert_eq!(
                initial_question_routing(stance, true),
                QuestionRouting::DispatchingOrchestrator
            );
            assert_eq!(
                initial_question_routing(stance, false),
                QuestionRouting::GlobalOrchestrator
            );
        }
        assert_eq!(
            initial_question_routing(QuestionStance::AlwaysAskUser, true),
            QuestionRouting::User
        );
        assert_eq!(
            initial_question_routing(QuestionStance::AlwaysAskUser, false),
            QuestionRouting::User
        );
    }

    #[test]
    fn escalation_climbs_child_parent_global_then_user_unless_always_decide() {
        assert_eq!(
            escalate_question_routing(
                QuestionRouting::DispatchingOrchestrator,
                QuestionStance::AlwaysDecide,
                true
            ),
            Ok(QuestionRouting::ParentWorkstream)
        );
        assert_eq!(
            escalate_question_routing(
                QuestionRouting::ParentWorkstream,
                QuestionStance::AlwaysDecide,
                true
            ),
            Ok(QuestionRouting::GlobalOrchestrator)
        );
        assert!(escalate_question_routing(
            QuestionRouting::GlobalOrchestrator,
            QuestionStance::AlwaysDecide,
            true
        )
        .is_err());
        assert_eq!(
            escalate_question_routing(
                QuestionRouting::GlobalOrchestrator,
                QuestionStance::DecideWhenConfident,
                true
            ),
            Ok(QuestionRouting::User)
        );
        assert!(escalate_question_routing(
            QuestionRouting::User,
            QuestionStance::DecideWhenConfident,
            false
        )
        .is_err());
    }

    #[test]
    fn a_top_level_dispatching_question_escalates_straight_to_global() {
        assert_eq!(
            escalate_question_routing(
                QuestionRouting::DispatchingOrchestrator,
                QuestionStance::DecideWhenConfident,
                false
            ),
            Ok(QuestionRouting::GlobalOrchestrator)
        );
    }

    #[test]
    fn holding_tier_skips_each_unavailable_tier_to_the_first_that_can_act() {
        let child_down = |tier| tier != QuestionRouting::DispatchingOrchestrator;
        assert_eq!(
            holding_tier(QuestionRouting::DispatchingOrchestrator, true, child_down),
            QuestionRouting::ParentWorkstream
        );
        let parent_down = |tier| {
            !matches!(
                tier,
                QuestionRouting::DispatchingOrchestrator | QuestionRouting::ParentWorkstream
            )
        };
        assert_eq!(
            holding_tier(QuestionRouting::DispatchingOrchestrator, true, parent_down),
            QuestionRouting::GlobalOrchestrator
        );
        assert_eq!(
            holding_tier(QuestionRouting::DispatchingOrchestrator, true, |_| true),
            QuestionRouting::DispatchingOrchestrator
        );
    }

    #[test]
    fn holding_tier_reaches_the_user_when_every_orchestrator_tier_is_down() {
        assert_eq!(
            holding_tier(QuestionRouting::DispatchingOrchestrator, true, |_| false),
            QuestionRouting::User
        );
        assert_eq!(
            holding_tier(QuestionRouting::GlobalOrchestrator, false, |_| false),
            QuestionRouting::User
        );
    }

    #[test]
    fn parent_workstream_is_stored_under_its_own_name() {
        assert_eq!(
            QuestionRouting::parse("parent_workstream"),
            Some(QuestionRouting::ParentWorkstream)
        );
        assert_eq!(
            QuestionRouting::ParentWorkstream.as_str(),
            "parent_workstream"
        );
    }
}
