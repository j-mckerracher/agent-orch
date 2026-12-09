//! Offline, versioned Codex usage attribution probe (DPES-1298).
//!
//! Runs exclusively against synthetic, versioned Codex `exec` JSONL fixtures
//! through the real `orchestrator_agents::Parser`. Never spawns `codex`,
//! reads the home directory, checks the clock, or touches the network.

#[path = "codex_usage_probe/probe.rs"]
mod probe;

use probe::{
    run_probe, AttributionVerdict, BaselineFixture, BaselineStatus, CounterLabel, FixtureContract,
    RunKind, SanitizedCounters, PROBE_VERSION, RULE_BASELINE_ABSENT,
    RULE_BASELINE_NOT_APPLICABLE_FRESH, RULE_BASELINE_TRUSTED,
    RULE_BASELINE_UNTRUSTED_COUNTERS_INVALID, RULE_BASELINE_UNTRUSTED_NOT_BOUNDARY,
    RULE_BASELINE_UNTRUSTED_BELOW_PRIOR_READING,
    RULE_BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE, RULE_BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED,
    RULE_BASELINE_UNTRUSTED_VERSION, RULE_PARSE_PROTOCOL_VIOLATION, RULE_SCOPE_CUMULATIVE_FRESH,
    RULE_SCOPE_CUMULATIVE_MONOTONIC, RULE_SCOPE_RUN_DELTA_FRESH, RULE_SCOPE_RUN_DELTA_RESET,
    RULE_SCOPE_SERIES_AMBIGUOUS, RULE_SCOPE_SERIES_MISMATCH, RULE_SCOPE_UNDECLARED,
    RULE_SERIES_MISSING_FOR_SCOPE, RULE_TERMINAL_EVENT_MISSING,
    RULE_TERMINAL_USAGE_MISSING_OR_INVALID, RULE_THREAD_ID_MISMATCH,
    RULE_UNSUPPORTED_FIXTURE_VERSION, RULE_VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE,
    RULE_VERDICT_UNKNOWN_UNRESOLVED_READING, RULE_VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE,
    RULE_VERDICT_YES_RUN_DELTA,
};

const CUMULATIVE_CONTRACT: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative/contract.json");
const CUMULATIVE_FRESH: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative/fresh_run.jsonl");
const CUMULATIVE_RESUMED: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative/resumed_run.jsonl");

const RUN_DELTA_CONTRACT: &str =
    include_str!("fixtures/codex_usage_probe/v1/run_delta/contract.json");
const RUN_DELTA_FRESH: &str =
    include_str!("fixtures/codex_usage_probe/v1/run_delta/fresh_run.jsonl");
const RUN_DELTA_RESUMED: &str =
    include_str!("fixtures/codex_usage_probe/v1/run_delta/resumed_run.jsonl");

const TRUSTED_BASELINE_CONTRACT: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative_trusted_baseline/contract.json");
const TRUSTED_BASELINE_FRESH: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative_trusted_baseline/fresh_run.jsonl");
const TRUSTED_BASELINE_RESUMED: &str =
    include_str!("fixtures/codex_usage_probe/v1/cumulative_trusted_baseline/resumed_run.jsonl");

const INVALID_MALFORMED_JSON: &str =
    include_str!("fixtures/codex_usage_probe/v1/invalid/malformed_json.jsonl");
const INVALID_MISSING_TERMINAL: &str =
    include_str!("fixtures/codex_usage_probe/v1/invalid/missing_terminal.jsonl");
const INVALID_INVERTED_USAGE: &str =
    include_str!("fixtures/codex_usage_probe/v1/invalid/inverted_usage.jsonl");
const INVALID_THREAD_MISMATCH: &str =
    include_str!("fixtures/codex_usage_probe/v1/invalid/thread_mismatch.jsonl");

fn parse_contract(raw: &str) -> FixtureContract {
    serde_json::from_str(raw).expect("valid synthetic fixture contract")
}

#[test]
fn probe_cumulative_without_allowed_baseline_reports_no_and_prints_json() {
    let contract = parse_contract(CUMULATIVE_CONTRACT);
    let output = run_probe(&contract, CUMULATIVE_FRESH, CUMULATIVE_RESUMED);

    let json = serde_json::to_string_pretty(&output).expect("serialize probe output");
    println!("{json}");

    assert_eq!(output.probe_version, PROBE_VERSION);
    assert_eq!(output.fixture_version, "1");
    assert_eq!(output.runs.len(), 2);

    let fresh = &output.runs[0];
    assert_eq!(fresh.run_kind, RunKind::Fresh);
    assert_eq!(fresh.label, CounterLabel::Cumulative);
    assert_eq!(fresh.rule_id, RULE_SCOPE_CUMULATIVE_FRESH);
    assert_eq!(
        fresh.counters,
        Some(SanitizedCounters {
            input_tokens: Some(800),
            cache_read_tokens: Some(400),
            cache_write_tokens: Some(0),
            output_tokens: Some(150),
            reasoning_tokens: Some(50),
        })
    );
    assert_eq!(
        fresh.pre_resume_baseline.status,
        BaselineStatus::NotApplicable
    );
    assert_eq!(fresh.pre_resume_baseline.source_id, None);
    assert_eq!(
        fresh.pre_resume_baseline.rule_id,
        RULE_BASELINE_NOT_APPLICABLE_FRESH
    );

    let resumed = &output.runs[1];
    assert_eq!(resumed.run_kind, RunKind::Resumed);
    assert_eq!(resumed.label, CounterLabel::Cumulative);
    assert_eq!(resumed.rule_id, RULE_SCOPE_CUMULATIVE_MONOTONIC);
    assert_eq!(
        resumed.counters,
        Some(SanitizedCounters {
            input_tokens: Some(1800),
            cache_read_tokens: Some(1000),
            cache_write_tokens: Some(0),
            output_tokens: Some(340),
            reasoning_tokens: Some(110),
        })
    );
    assert_eq!(resumed.pre_resume_baseline.status, BaselineStatus::Absent);
    assert_eq!(resumed.pre_resume_baseline.source_id, None);
    assert_eq!(resumed.pre_resume_baseline.rule_id, RULE_BASELINE_ABSENT);

    assert_eq!(output.attempt_delta, None);
    assert_eq!(output.verdict, AttributionVerdict::No);
    assert_eq!(
        output.verdict_rule_id,
        RULE_VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE
    );
}

#[test]
fn probe_run_delta_distinguishes_reset_series_and_reports_yes() {
    let contract = parse_contract(RUN_DELTA_CONTRACT);
    let output = run_probe(&contract, RUN_DELTA_FRESH, RUN_DELTA_RESUMED);

    assert_eq!(output.probe_version, PROBE_VERSION);
    assert_eq!(output.fixture_version, "1");
    assert_eq!(output.runs[0].label, CounterLabel::RunDelta);
    assert_eq!(output.runs[0].rule_id, RULE_SCOPE_RUN_DELTA_FRESH);
    assert_eq!(output.runs[1].label, CounterLabel::RunDelta);
    assert_eq!(output.runs[1].rule_id, RULE_SCOPE_RUN_DELTA_RESET);
    assert_eq!(
        output.runs[1].counters,
        Some(SanitizedCounters {
            input_tokens: Some(400),
            cache_read_tokens: Some(200),
            cache_write_tokens: Some(0),
            output_tokens: Some(80),
            reasoning_tokens: Some(20),
        })
    );
    assert_eq!(
        output.runs[1].pre_resume_baseline.status,
        BaselineStatus::Absent
    );
    assert_eq!(output.verdict, AttributionVerdict::Yes);
    assert_eq!(output.verdict_rule_id, RULE_VERDICT_YES_RUN_DELTA);
}

#[test]
fn probe_cumulative_with_trusted_baseline_computes_attempt_delta_and_reports_yes() {
    let contract = parse_contract(TRUSTED_BASELINE_CONTRACT);
    let output = run_probe(&contract, TRUSTED_BASELINE_FRESH, TRUSTED_BASELINE_RESUMED);

    assert_eq!(output.runs[1].label, CounterLabel::Cumulative);
    assert_eq!(
        output.runs[1].pre_resume_baseline.status,
        BaselineStatus::Present
    );
    assert_eq!(
        output.runs[1].pre_resume_baseline.source_id.as_deref(),
        Some("synthetic_boundary_counter")
    );
    assert_eq!(
        output.runs[1].pre_resume_baseline.rule_id,
        RULE_BASELINE_TRUSTED
    );
    assert_eq!(
        output.attempt_delta,
        Some(SanitizedCounters {
            input_tokens: Some(700),
            cache_read_tokens: Some(400),
            cache_write_tokens: Some(0),
            output_tokens: Some(130),
            reasoning_tokens: Some(40),
        })
    );
    assert_eq!(output.verdict, AttributionVerdict::Yes);
    assert_eq!(
        output.verdict_rule_id,
        RULE_VERDICT_YES_CUMULATIVE_WITH_TRUSTED_BASELINE
    );
}

#[test]
fn probe_untrusted_baselines_fail_closed_to_no_under_cumulative_scope() {
    let base_contract = parse_contract(TRUSTED_BASELINE_CONTRACT);
    let base_baseline = base_contract
        .pre_resume_baseline
        .clone()
        .expect("trusted baseline fixture");

    let cases: [(&str, BaselineFixture, Vec<String>, &str); 6] = [
        (
            "not_boundary",
            BaselineFixture {
                captured_at_interrupted_boundary: false,
                ..base_baseline.clone()
            },
            base_contract.allowed_baseline_sources.clone(),
            RULE_BASELINE_UNTRUSTED_NOT_BOUNDARY,
        ),
        (
            "no_restart_persistence",
            BaselineFixture {
                survives_process_restart: false,
                ..base_baseline.clone()
            },
            base_contract.allowed_baseline_sources.clone(),
            RULE_BASELINE_UNTRUSTED_NO_RESTART_PERSISTENCE,
        ),
        (
            "source_not_allowed",
            BaselineFixture {
                source_id: "codeburn".to_owned(),
                ..base_baseline.clone()
            },
            vec![],
            RULE_BASELINE_UNTRUSTED_SOURCE_NOT_ALLOWED,
        ),
        (
            "unrecognized_version",
            BaselineFixture {
                version: "99".to_owned(),
                ..base_baseline.clone()
            },
            base_contract.allowed_baseline_sources.clone(),
            RULE_BASELINE_UNTRUSTED_VERSION,
        ),
        (
            "opening_below_prior_reading",
            BaselineFixture {
                counters: SanitizedCounters {
                    input_tokens: Some(0),
                    cache_read_tokens: Some(0),
                    cache_write_tokens: Some(0),
                    output_tokens: Some(0),
                    reasoning_tokens: Some(0),
                },
                ..base_baseline.clone()
            },
            base_contract.allowed_baseline_sources.clone(),
            RULE_BASELINE_UNTRUSTED_BELOW_PRIOR_READING,
        ),
        (
            "opening_exceeds_closing",
            BaselineFixture {
                counters: SanitizedCounters {
                    input_tokens: Some(9_999),
                    ..base_baseline.counters
                },
                ..base_baseline
            },
            base_contract.allowed_baseline_sources.clone(),
            RULE_BASELINE_UNTRUSTED_COUNTERS_INVALID,
        ),
    ];

    for (name, baseline, allowed, expected_rule) in cases {
        let contract = FixtureContract {
            allowed_baseline_sources: allowed,
            pre_resume_baseline: Some(baseline),
            ..base_contract.clone()
        };
        let output = run_probe(&contract, TRUSTED_BASELINE_FRESH, TRUSTED_BASELINE_RESUMED);
        assert_eq!(
            output.runs[1].pre_resume_baseline.status,
            BaselineStatus::Untrusted,
            "{name}"
        );
        assert_eq!(
            output.runs[1].pre_resume_baseline.rule_id, expected_rule,
            "{name}"
        );
        assert_eq!(output.attempt_delta, None, "{name}");
        assert_eq!(output.verdict, AttributionVerdict::No, "{name}");
        assert_eq!(
            output.verdict_rule_id, RULE_VERDICT_NO_CUMULATIVE_WITHOUT_TRUSTED_BASELINE,
            "{name}"
        );
    }
}

#[test]
fn probe_invalid_captures_and_scope_conflicts_stay_unknown() {
    let cumulative = parse_contract(CUMULATIVE_CONTRACT);

    // Malformed JSONL -> protocol violation.
    let malformed = run_probe(&cumulative, CUMULATIVE_FRESH, INVALID_MALFORMED_JSON);
    assert_eq!(malformed.runs[1].label, CounterLabel::Unknown);
    assert_eq!(malformed.runs[1].rule_id, RULE_PARSE_PROTOCOL_VIOLATION);
    assert_eq!(malformed.verdict, AttributionVerdict::Unknown);
    assert_eq!(
        malformed.verdict_rule_id,
        RULE_VERDICT_UNKNOWN_UNRESOLVED_READING
    );

    // Interrupted capture without turn.completed -> terminal event missing.
    let missing_terminal = run_probe(&cumulative, CUMULATIVE_FRESH, INVALID_MISSING_TERMINAL);
    assert_eq!(missing_terminal.runs[1].label, CounterLabel::Unknown);
    assert_eq!(
        missing_terminal.runs[1].rule_id,
        RULE_TERMINAL_EVENT_MISSING
    );
    assert_eq!(missing_terminal.verdict, AttributionVerdict::Unknown);

    // Inverted cached_input_tokens > input_tokens -> invalid terminal usage.
    let inverted = run_probe(&cumulative, CUMULATIVE_FRESH, INVALID_INVERTED_USAGE);
    assert_eq!(inverted.runs[1].label, CounterLabel::Unknown);
    assert_eq!(
        inverted.runs[1].rule_id,
        RULE_TERMINAL_USAGE_MISSING_OR_INVALID
    );
    assert_eq!(inverted.verdict, AttributionVerdict::Unknown);

    // Resumed capture on a different thread_id -> thread mismatch.
    let mismatch = run_probe(&cumulative, CUMULATIVE_FRESH, INVALID_THREAD_MISMATCH);
    assert_eq!(mismatch.runs[1].label, CounterLabel::Unknown);
    assert_eq!(mismatch.runs[1].rule_id, RULE_THREAD_ID_MISMATCH);
    assert_eq!(mismatch.verdict, AttributionVerdict::Unknown);

    // Missing prior reading (fresh run failed) -> resumed cannot be checked.
    let missing_prior = run_probe(&cumulative, INVALID_MISSING_TERMINAL, CUMULATIVE_RESUMED);
    assert_eq!(missing_prior.runs[0].label, CounterLabel::Unknown);
    assert_eq!(missing_prior.runs[1].label, CounterLabel::Unknown);
    assert_eq!(missing_prior.runs[1].rule_id, RULE_SERIES_MISSING_FOR_SCOPE);
    assert_eq!(missing_prior.verdict, AttributionVerdict::Unknown);

    // Missing declared scope -> unknown.
    let undeclared_contract = FixtureContract {
        declared_scope: None,
        ..cumulative.clone()
    };
    let undeclared = run_probe(&undeclared_contract, CUMULATIVE_FRESH, CUMULATIVE_RESUMED);
    assert_eq!(undeclared.runs[0].label, CounterLabel::Unknown);
    assert_eq!(undeclared.runs[0].rule_id, RULE_SCOPE_UNDECLARED);
    assert_eq!(undeclared.runs[1].label, CounterLabel::Unknown);
    assert_eq!(undeclared.runs[1].rule_id, RULE_SCOPE_UNDECLARED);
    assert_eq!(undeclared.verdict, AttributionVerdict::Unknown);

    // Declared cumulative but resumed series dropped -> scope-series mismatch.
    let scope_mismatch = run_probe(&cumulative, RUN_DELTA_FRESH, RUN_DELTA_RESUMED);
    assert_eq!(scope_mismatch.runs[1].label, CounterLabel::Unknown);
    assert_eq!(scope_mismatch.runs[1].rule_id, RULE_SCOPE_SERIES_MISMATCH);
    assert_eq!(scope_mismatch.verdict, AttributionVerdict::Unknown);

    // Declared run_delta but resumed series is monotonic -> ambiguous, stays unknown.
    let run_delta = parse_contract(RUN_DELTA_CONTRACT);
    let ambiguous = run_probe(&run_delta, CUMULATIVE_FRESH, CUMULATIVE_RESUMED);
    assert_eq!(ambiguous.runs[1].label, CounterLabel::Unknown);
    assert_eq!(ambiguous.runs[1].rule_id, RULE_SCOPE_SERIES_AMBIGUOUS);
    assert_eq!(ambiguous.verdict, AttributionVerdict::Unknown);

    // Unsupported fixture version -> unknown.
    let unsupported_version = FixtureContract {
        fixture_version: "99".to_owned(),
        ..cumulative
    };
    let bad_ver = run_probe(&unsupported_version, CUMULATIVE_FRESH, CUMULATIVE_RESUMED);
    assert_eq!(bad_ver.runs[0].label, CounterLabel::Unknown);
    assert_eq!(bad_ver.runs[0].rule_id, RULE_UNSUPPORTED_FIXTURE_VERSION);
    assert_eq!(bad_ver.runs[1].label, CounterLabel::Unknown);
    assert_eq!(bad_ver.runs[1].rule_id, RULE_UNSUPPORTED_FIXTURE_VERSION);
    assert_eq!(bad_ver.verdict, AttributionVerdict::Unknown);
}

#[test]
fn probe_missing_cached_input_count_stays_unknown_instead_of_reporting_a_reset() {
    let contract = parse_contract(RUN_DELTA_CONTRACT);
    // Without cached_input_tokens the normalized input is not comparable: 1200 would look like a
    // reset to 700 under a run-delta contract, but no reset is evidenced.
    let fresh = r#"{"type":"thread.started","thread_id":"00000000-0000-4000-8000-000000000404"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Synthetic fresh response without a cache count."}}
{"type":"turn.completed","usage":{"input_tokens":1200,"cache_write_input_tokens":0,"output_tokens":150,"reasoning_output_tokens":50}}"#;
    let resumed = r#"{"type":"thread.started","thread_id":"00000000-0000-4000-8000-000000000404"}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"Synthetic resumed response with a cache count."}}
{"type":"turn.completed","usage":{"input_tokens":1400,"cached_input_tokens":700,"cache_write_input_tokens":0,"output_tokens":80,"reasoning_output_tokens":20}}"#;
    let output = run_probe(&contract, fresh, resumed);

    assert_eq!(output.runs[0].label, CounterLabel::Unknown);
    assert_eq!(output.runs[0].rule_id, RULE_TERMINAL_USAGE_MISSING_OR_INVALID);
    assert_eq!(output.runs[1].label, CounterLabel::Unknown);
    assert_eq!(output.verdict, AttributionVerdict::Unknown);
}

#[test]
fn probe_output_contains_no_free_text_from_fixtures() {
    let mut contract = parse_contract(CUMULATIVE_CONTRACT);
    contract.pre_resume_baseline = Some(BaselineFixture {
        source_id: "FREE TEXT SOURCE CANARY /secret/path".to_owned(),
        version: "1".to_owned(),
        captured_at_interrupted_boundary: true,
        survives_process_restart: true,
        counters: SanitizedCounters {
            input_tokens: Some(1100),
            cache_read_tokens: Some(600),
            cache_write_tokens: Some(0),
            output_tokens: Some(210),
            reasoning_tokens: Some(70),
        },
    });
    let output = run_probe(&contract, CUMULATIVE_FRESH, CUMULATIVE_RESUMED);
    let json = serde_json::to_string(&output).expect("serialize probe output");

    for forbidden in [
        "SYNTHETIC_FREE_TEXT_FRESH_REASONING_CANARY",
        "SYNTHETIC_FREE_TEXT_FRESH_MESSAGE_CANARY",
        "SYNTHETIC_FREE_TEXT_RESUMED_REASONING_CANARY",
        "SYNTHETIC_FREE_TEXT_RESUMED_MESSAGE_CANARY",
        "SYNTHETIC_CONTRACT_NOTE_CANARY_MUST_NOT_LEAK",
        "FREE TEXT SOURCE CANARY",
        "/secret/path",
        "00000000-0000-4000-8000-000000000101",
    ] {
        assert!(
            !json.contains(forbidden),
            "free text leaked into probe output: {forbidden}\noutput: {json}"
        );
    }
    assert_eq!(
        output.runs[1].pre_resume_baseline.source_id.as_deref(),
        Some("redacted_invalid_source_id")
    );
}
