//! Released AEC v2.0.0 conformance for `audit.activity` projections (DPES-785).
//!
//! The corpus under `fixtures/aec-v2.0.0` is vendored unmodified from motif-audit-event-contracts
//! at 93705c1 (tag v2.0.0). The `mcao.siem.event/v1` event corpus is byte-identical to v1.0.0.
//! Only `audit.activity` cases run here: agent-orch projects no other event type, and
//! `audit_contract_v2.rs` runs every case. The two relations JSON Schema cannot express are checked the way the released
//! conformance suite checks them: `actor_identity` and `event_id`.

use std::fs;
use std::path::{Path, PathBuf};

use jsonschema::{Draft, Validator};
use serde_json::Value;

fn released_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/audit-envelope/fixtures/aec-v2.0.0")
}

fn read_json(path: &Path) -> Value {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn released_event_validator() -> Validator {
    let schema = read_json(&released_fixtures().join("schemas/v1/event.schema.json"));
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .build(&schema)
        .expect("released event schema compiles")
}

/// The released rejection reason for an activity event, or `None` when it conforms.
fn activity_violation(validator: &Validator, event: &Value) -> Option<&'static str> {
    if !validator.is_valid(event) {
        return Some("schema");
    }
    let data = &event["data"];
    if data["actor"]["type"] == "user" && data["actor"]["id"] != data["user"]["id"] {
        return Some("actor_identity");
    }
    let expected_event_id = format!(
        "audit.activity:{}",
        event["lineage"]["event_id"].as_str().unwrap_or_default()
    );
    (event["event_id"].as_str() != Some(expected_event_id.as_str())).then_some("event_id")
}

#[test]
fn released_activity_corpus_gets_its_recorded_verdicts() {
    let validator = released_event_validator();
    let cases = read_json(&released_fixtures().join("fixtures/events/cases.json"));
    let mut activity_cases = 0;
    for case in cases["cases"].as_array().expect("cases array") {
        let file = case["file"].as_str().expect("case file");
        let event = read_json(&released_fixtures().join("fixtures/events").join(file));
        if event["event_type"] != "audit.activity" {
            continue;
        }
        activity_cases += 1;
        let valid = case["valid"].as_bool().expect("case validity");
        let expected = (!valid).then(|| case["reason"].as_str().expect("invalid case reason"));
        assert_eq!(activity_violation(&validator, &event), expected, "{file}");
    }
    assert!(
        activity_cases > 0,
        "released corpus has audit.activity cases"
    );
}

#[test]
fn recorded_siem_activity_goldens_conform_to_released_schema() {
    let validator = released_event_validator();
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/audit-envelope/fixtures/siem");
    let goldens: Vec<PathBuf> = fs::read_dir(&directory)
        .expect("read siem goldens")
        .map(|entry| entry.expect("siem golden entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    assert!(!goldens.is_empty(), "siem goldens are present");
    for path in goldens {
        let event = read_json(&path);
        assert_eq!(
            activity_violation(&validator, &event),
            None,
            "{}",
            path.display()
        );
    }
}
