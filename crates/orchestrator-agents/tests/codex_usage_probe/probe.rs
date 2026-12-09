use orchestrator_agents::{AgentEvent, Parser, UsageReport};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Version of this offline attribution probe.
pub const PROBE_VERSION: &str = "1";

/// Fixture contract versions recognized by this probe.
pub const SUPPORTED_FIXTURE_VERSIONS: &[&str] = &["1"];

/// Pre-resume baseline schema versions recognized by this probe.
pub const SUPPORTED_BASELINE_VERSIONS: &[&str] = &["1"];

// Explicit terminal-reading classification rules.
pub const RULE_UNSUPPORTED_FIXTURE_VERSION: &str = "UNSUPPORTED_FIXTURE_VERSION";
pub const RULE_PARSE_PROTOCOL_VIOLATION: &str = "PARSE_PROTOCOL_VIOLATION";
pub const RULE_TERMINAL_EVENT_MISSING: &str = "TERMINAL_EVENT_MISSING";
pub const RULE_TERMINAL_USAGE_MISSING_OR_INVALID: &str = "TERMINAL_USAGE_MISSING_OR_INVALID";
pub const RULE_THREAD_ID_MISMATCH: &str = "THREAD_ID_MISMATCH";
pub const RULE_SCOPE_UNDECLARED: &str = "SCOPE_UNDECLARED";
pub const RULE_SERIES_MISSING_FOR_SCOPE: &str = "SERIES_MISSING_FOR_SCOPE";
pub const RULE_SCOPE_CUMULATIVE_FRESH: &str = "SCOPE_CUMULATIVE_FRESH";
pub const RULE_SCOPE_CUMULATIVE_MONOTONIC: &str = "SCOPE_CUMULATIVE_MONOTONIC";
pub const RULE_SCOPE_RUN_DELTA_FRESH: &str = "SCOPE_RUN_DELTA_FRESH";
pub const RULE_SCOPE_RUN_DELTA_RESET: &str = "SCOPE_RUN_DELTA_RESET";
pub const RULE_SCOPE_SERIES_MISMATCH: &str = "SCOPE_SERIES_MISMATCH";
pub const RULE_SCOPE_SERIES_AMBIGUOUS: &str = "SCOPE_SERIES_AMBIGUOUS";

// Explicit pre-resume baseline rules.
pub const RULE_BASELINE_NOT_APPLICABLE_FRESH: &str = "BASELINE_NOT_APPLICABLE_FRESH";
pub const RULE_BASELINE_ABSENT: &str = "BASELINE_ABSENT";
pub const RULE_BASELINE_UNTRUSTED_NOT_BOUNDARY: &str = "BASELINE_UNTRUSTED_NOT_BOUNDARY";
pub const RULE_BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE: &str =
    "BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE";
pub const RULE_BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED: &str =
    "BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED";
pub const RULE_BASELINE_UNTRUSTED_VERSION: &str = "BASELINE_UNTRUSTED_VERSION";
pub const RULE_BASELINE_UNTRUSTED_COUNTERS_INVALID: &str = "BASELINE_UNTRUSTED_COUNTERS_INVALID";
pub const RULE_BASELINE_UNTRUSTED_BELOW_PRIOR_READING: &str =
    "BASELINE_UNTRUSTED_BELOW_PRIOR_READING";
pub const RULE_BASELINE_TRUSTED: &str = "BASELINE_TRUSTED";

// Explicit attribution verdict rules.
pub const RULE_VERDICT_YES_RUN_DELTA: &str = "VERDICT_YES_RUN_DELTA";
pub const RULE_VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE: &str =
    "VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE";
pub const RULE_VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE: &str =
    "VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE";
pub const RULE_VERDICT_UNKNOWN_UNRESOLVED_READING: &str = "VERDICT_UNKNOWN_UNRESOLVED_READING";

#[derive(Debug, Clone, Deserialize)]
pub struct FixtureContract {
    pub fixture_version: String,
    #[serde(default)]
    pub declared_scope: Option<String>,
    #[serde(default)]
    pub allowed_baseline_sources: Vec<String>,
    #[serde(default)]
    pub pre_resume_baseline: Option<BaselineFixture>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BaselineFixture {
    pub source_id: String,
    pub version: String,
    pub captured_at_interrupted_boundary: bool,
    pub survives_process_restart: bool,
    pub counters: SanitizedCounters,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedCounters {
    pub input_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
}

impl SanitizedCounters {
    fn from_report(report: &UsageReport) -> Self {
        Self {
            input_tokens: report.input_tokens,
            cache_read_tokens: report.cache_read_tokens,
            cache_write_tokens: report.cache_write_tokens,
            output_tokens: report.output_tokens,
            reasoning_tokens: report.reasoning_tokens,
        }
    }

    /// True when input, cached input and output are all reported. Without the cached count the
    /// normalized input cannot be compared, so such a reading is rejected.
    fn has_required_primary_counters(&self) -> bool {
        self.input_tokens.is_some()
            && self.cache_read_tokens.is_some()
            && self.output_tokens.is_some()
    }

    /// True when every shared counter is non-decreasing and at least one increased.
    fn is_strictly_monotonic_after(&self, prior: &Self) -> bool {
        let pairs = [
            (prior.input_tokens, self.input_tokens),
            (prior.cache_read_tokens, self.cache_read_tokens),
            (prior.cache_write_tokens, self.cache_write_tokens),
            (prior.output_tokens, self.output_tokens),
            (prior.reasoning_tokens, self.reasoning_tokens),
        ];
        let mut any_increased = false;
        for (before, after) in pairs {
            if let (Some(b), Some(a)) = (before, after) {
                if a < b {
                    return false;
                }
                if a > b {
                    any_increased = true;
                }
            }
        }
        any_increased
    }

    /// True when at least one shared counter dropped below the prior value,
    /// proving the counter series reset rather than accumulated monotonically.
    fn has_counter_reset_after(&self, prior: &Self) -> bool {
        let pairs = [
            (prior.input_tokens, self.input_tokens),
            (prior.cache_read_tokens, self.cache_read_tokens),
            (prior.cache_write_tokens, self.cache_write_tokens),
            (prior.output_tokens, self.output_tokens),
            (prior.reasoning_tokens, self.reasoning_tokens),
        ];
        pairs
            .iter()
            .any(|(before, after)| matches!((before, after), (Some(b), Some(a)) if a < b))
    }

    /// Subtract an opening baseline from a closing cumulative reading.
    /// Returns `None` if any required counter is missing or would underflow.
    fn checked_sub(&self, opening: &Self) -> Option<Self> {
        let input_tokens = Some(self.input_tokens?.checked_sub(opening.input_tokens?)?);
        let output_tokens = Some(self.output_tokens?.checked_sub(opening.output_tokens?)?);
        let cache_read_tokens = sub_optional(self.cache_read_tokens, opening.cache_read_tokens)?;
        let cache_write_tokens = sub_optional(self.cache_write_tokens, opening.cache_write_tokens)?;
        let reasoning_tokens = sub_optional(self.reasoning_tokens, opening.reasoning_tokens)?;
        Some(Self {
            input_tokens,
            cache_read_tokens,
            cache_write_tokens,
            output_tokens,
            reasoning_tokens,
        })
    }
}

fn sub_optional(closing: Option<u64>, opening: Option<u64>) -> Option<Option<u64>> {
    match (closing, opening) {
        (Some(c), Some(o)) => Some(Some(c.checked_sub(o)?)),
        (None, None) => Some(None),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    Fresh,
    Resumed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CounterLabel {
    Cumulative,
    RunDelta,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineStatus {
    NotApplicable,
    Present,
    Absent,
    Untrusted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionVerdict {
    Yes,
    No,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BaselineReport {
    pub status: BaselineStatus,
    pub source_id: Option<String>,
    pub rule_id: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunReport {
    pub run_kind: RunKind,
    pub counters: Option<SanitizedCounters>,
    pub label: CounterLabel,
    pub rule_id: &'static str,
    pub reason: &'static str,
    pub pre_resume_baseline: BaselineReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProbeOutput {
    pub probe_version: &'static str,
    pub fixture_version: String,
    pub runs: Vec<RunReport>,
    pub attempt_delta: Option<SanitizedCounters>,
    pub verdict: AttributionVerdict,
    pub verdict_rule_id: &'static str,
    pub verdict_reason: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeclaredScope {
    Cumulative,
    RunDelta,
}

struct ParsedCapture {
    thread_id: Option<Uuid>,
    counters: Option<SanitizedCounters>,
    failure_rule: Option<(&'static str, &'static str)>,
}

fn parse_capture(jsonl: &str) -> ParsedCapture {
    let mut parser = Parser::new();
    let mut thread_id = None;
    for line in jsonl.lines() {
        if let Some(Ok(AgentEvent::SessionStarted { session_id })) = parser.feed(line) {
            thread_id = Some(session_id);
        }
    }
    if parser.violation().is_some() {
        return ParsedCapture {
            thread_id,
            counters: None,
            failure_rule: Some((
                RULE_PARSE_PROTOCOL_VIOLATION,
                "Capture failed Codex exec protocol parsing.",
            )),
        };
    }
    if !parser.turn_finished() {
        return ParsedCapture {
            thread_id,
            counters: None,
            failure_rule: Some((
                RULE_TERMINAL_EVENT_MISSING,
                "Capture ended without a terminal turn.completed event.",
            )),
        };
    }
    let reports = parser.take_usage();
    let Some(terminal) = reports.last() else {
        return ParsedCapture {
            thread_id,
            counters: None,
            failure_rule: Some((
                RULE_TERMINAL_USAGE_MISSING_OR_INVALID,
                "Terminal turn.completed event has missing or inconsistent usage counters.",
            )),
        };
    };
    let counters = SanitizedCounters::from_report(terminal);
    if !counters.has_required_primary_counters() {
        return ParsedCapture {
            thread_id,
            counters: Some(counters),
            failure_rule: Some((
                RULE_TERMINAL_USAGE_MISSING_OR_INVALID,
                "Terminal turn.completed event has missing or inconsistent usage counters.",
            )),
        };
    }
    ParsedCapture {
        thread_id,
        counters: Some(counters),
        failure_rule: None,
    }
}

fn parse_declared_scope(raw: Option<&str>) -> Option<DeclaredScope> {
    match raw {
        Some("cumulative") => Some(DeclaredScope::Cumulative),
        Some("run_delta") => Some(DeclaredScope::RunDelta),
        _ => None,
    }
}

fn sanitize_source_id(raw: &str) -> String {
    let valid = !raw.is_empty()
        && raw.len() <= 32
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if valid {
        raw.to_owned()
    } else {
        "redacted_invalid_source_id".to_owned()
    }
}

fn sanitize_version(raw: &str) -> String {
    let valid =
        !raw.is_empty() && raw.len() <= 16 && raw.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if valid {
        raw.to_owned()
    } else {
        "unrecognized".to_owned()
    }
}

fn classify_fresh(
    version_supported: bool,
    declared_scope: Option<DeclaredScope>,
    capture: &ParsedCapture,
) -> (CounterLabel, &'static str, &'static str) {
    if !version_supported {
        return (
            CounterLabel::Unknown,
            RULE_UNSUPPORTED_FIXTURE_VERSION,
            "Fixture contract version is not recognized by this probe.",
        );
    }
    if let Some((rule_id, reason)) = capture.failure_rule {
        return (CounterLabel::Unknown, rule_id, reason);
    }
    match declared_scope {
        Some(DeclaredScope::Cumulative) => (
            CounterLabel::Cumulative,
            RULE_SCOPE_CUMULATIVE_FRESH,
            "Fresh run has a valid terminal reading under a declared cumulative scope.",
        ),
        Some(DeclaredScope::RunDelta) => (
            CounterLabel::RunDelta,
            RULE_SCOPE_RUN_DELTA_FRESH,
            "Fresh run has a valid terminal reading under a declared run-delta scope.",
        ),
        None => (
            CounterLabel::Unknown,
            RULE_SCOPE_UNDECLARED,
            "Fixture contract does not declare a recognized usage scope.",
        ),
    }
}

fn classify_resumed(
    version_supported: bool,
    declared_scope: Option<DeclaredScope>,
    fresh: &ParsedCapture,
    resumed: &ParsedCapture,
) -> (CounterLabel, &'static str, &'static str) {
    if !version_supported {
        return (
            CounterLabel::Unknown,
            RULE_UNSUPPORTED_FIXTURE_VERSION,
            "Fixture contract version is not recognized by this probe.",
        );
    }
    if let Some((rule_id, reason)) = resumed.failure_rule {
        return (CounterLabel::Unknown, rule_id, reason);
    }
    if fresh.thread_id.is_some()
        && resumed.thread_id.is_some()
        && fresh.thread_id != resumed.thread_id
    {
        return (
            CounterLabel::Unknown,
            RULE_THREAD_ID_MISMATCH,
            "Resumed capture thread identifier does not match the prior run.",
        );
    }
    let Some(scope) = declared_scope else {
        return (
            CounterLabel::Unknown,
            RULE_SCOPE_UNDECLARED,
            "Fixture contract does not declare a recognized usage scope.",
        );
    };
    let (Some(prior), Some(current)) = (
        fresh.counters.filter(|_| fresh.failure_rule.is_none()),
        resumed.counters,
    ) else {
        return (
            CounterLabel::Unknown,
            RULE_SERIES_MISSING_FOR_SCOPE,
            "Resumed run cannot be checked against its declared scope without a valid prior reading.",
        );
    };
    match scope {
        DeclaredScope::Cumulative => {
            if current.is_strictly_monotonic_after(&prior) {
                (
                    CounterLabel::Cumulative,
                    RULE_SCOPE_CUMULATIVE_MONOTONIC,
                    "Resumed terminal reading is monotonically higher than the prior reading under a declared cumulative scope.",
                )
            } else {
                (
                    CounterLabel::Unknown,
                    RULE_SCOPE_SERIES_MISMATCH,
                    "Counter series disagrees with the declared cumulative scope.",
                )
            }
        }
        DeclaredScope::RunDelta => {
            if current.has_counter_reset_after(&prior) {
                (
                    CounterLabel::RunDelta,
                    RULE_SCOPE_RUN_DELTA_RESET,
                    "Resumed terminal reading reset below the prior reading, agreeing with a declared run-delta scope.",
                )
            } else {
                (
                    CounterLabel::Unknown,
                    RULE_SCOPE_SERIES_AMBIGUOUS,
                    "Resumed counter series does not distinguish run-delta from cumulative reporting.",
                )
            }
        }
    }
}

fn evaluate_baseline(
    contract: &FixtureContract,
    prior: Option<SanitizedCounters>,
    resumed_counters: Option<SanitizedCounters>,
) -> (BaselineReport, Option<SanitizedCounters>) {
    let Some(baseline) = &contract.pre_resume_baseline else {
        return (
            BaselineReport {
                status: BaselineStatus::Absent,
                source_id: None,
                rule_id: RULE_BASELINE_ABSENT,
            },
            None,
        );
    };
    let source_id = Some(sanitize_source_id(&baseline.source_id));
    if !baseline.captured_at_interrupted_boundary {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_NOT_BOUNDARY,
            },
            None,
        );
    }
    if !baseline.survives_process_restart {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE,
            },
            None,
        );
    }
    if !contract
        .allowed_baseline_sources
        .iter()
        .any(|allowed| allowed == &baseline.source_id)
    {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED,
            },
            None,
        );
    }
    if !SUPPORTED_BASELINE_VERSIONS.contains(&baseline.version.as_str()) {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_VERSION,
            },
            None,
        );
    }
    let delta = resumed_counters.and_then(|closing| closing.checked_sub(&baseline.counters));
    if !baseline.counters.has_required_primary_counters()
        || (resumed_counters.is_some() && delta.is_none())
    {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_COUNTERS_INVALID,
            },
            None,
        );
    }
    if prior.is_some_and(|prior| baseline.counters.has_counter_reset_after(&prior)) {
        return (
            BaselineReport {
                status: BaselineStatus::Untrusted,
                source_id,
                rule_id: RULE_BASELINE_UNTRUSTED_BELOW_PRIOR_READING,
            },
            None,
        );
    }
    (
        BaselineReport {
            status: BaselineStatus::Present,
            source_id,
            rule_id: RULE_BASELINE_TRUSTED,
        },
        delta,
    )
}

pub fn run_probe(
    contract: &FixtureContract,
    fresh_jsonl: &str,
    resumed_jsonl: &str,
) -> ProbeOutput {
    let version_supported = SUPPORTED_FIXTURE_VERSIONS.contains(&contract.fixture_version.as_str());
    let declared_scope = parse_declared_scope(contract.declared_scope.as_deref());
    let fresh_parsed = parse_capture(fresh_jsonl);
    let resumed_parsed = parse_capture(resumed_jsonl);

    let (fresh_label, fresh_rule_id, fresh_reason) =
        classify_fresh(version_supported, declared_scope, &fresh_parsed);
    let (resumed_label, resumed_rule_id, resumed_reason) = classify_resumed(
        version_supported,
        declared_scope,
        &fresh_parsed,
        &resumed_parsed,
    );

    let prior = fresh_parsed.counters.filter(|_| fresh_parsed.failure_rule.is_none());
    let (baseline_report, computed_delta) =
        evaluate_baseline(contract, prior, resumed_parsed.counters);

    let (verdict, verdict_rule_id, verdict_reason, attempt_delta) = match resumed_label {
        CounterLabel::RunDelta => (
            AttributionVerdict::Yes,
            RULE_VERDICT_YES_RUN_DELTA,
            "Resumed terminal reading is a consistent run delta, so it covers one attempt.",
            None,
        ),
        CounterLabel::Cumulative if baseline_report.status == BaselineStatus::Present => (
            AttributionVerdict::Yes,
            RULE_VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE,
            "Resumed terminal reading is cumulative and a trusted pre-resume baseline allows subtracting prior usage.",
            computed_delta,
        ),
        CounterLabel::Cumulative => (
            AttributionVerdict::No,
            RULE_VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE,
            "Resumed terminal reading is cumulative and no trusted pre-resume baseline exists to remove prior usage.",
            None,
        ),
        CounterLabel::Unknown => (
            AttributionVerdict::Unknown,
            RULE_VERDICT_UNKNOWN_UNRESOLVED_READING,
            "Resumed terminal reading scope is unknown, so single-attempt attribution cannot be determined.",
            None,
        ),
    };

    ProbeOutput {
        probe_version: PROBE_VERSION,
        fixture_version: sanitize_version(&contract.fixture_version),
        runs: vec![
            RunReport {
                run_kind: RunKind::Fresh,
                counters: fresh_parsed.counters,
                label: fresh_label,
                rule_id: fresh_rule_id,
                reason: fresh_reason,
                pre_resume_baseline: BaselineReport {
                    status: BaselineStatus::NotApplicable,
                    source_id: None,
                    rule_id: RULE_BASELINE_NOT_APPLICABLE_FRESH,
                },
            },
            RunReport {
                run_kind: RunKind::Resumed,
                counters: resumed_parsed.counters,
                label: resumed_label,
                rule_id: resumed_rule_id,
                reason: resumed_reason,
                pre_resume_baseline: baseline_report,
            },
        ],
        attempt_delta,
        verdict,
        verdict_rule_id,
        verdict_reason,
    }
}
