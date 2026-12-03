//! Conformance of the pinned motif-audit-event-contracts v2.0.0 release (DPES-740).
//!
//! The release under `docs/audit-envelope/fixtures/aec-v2.0.0` is vendored byte for byte. These
//! tests prove the vendored bytes are the pinned release, run every event fixture the exporter's
//! wire shapes cover and require its recorded verdict, and check the exporter's signed-batch
//! framing against the same vectors. The release's own Python and Go suites run over the same
//! tree in the `aec-contract` workflow, and cover the application/cloud profiles the exporter
//! does not emit.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use jsonschema::{Draft, Registry, Validator};
use orchestrator_store::audit_batch::signing_payload;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const SIEM_V1: &str = "urn:motif:audit-event-contracts:siem-event:v1";
const SIEM_V2: &str = "urn:motif:audit-event-contracts:siem-event:v2";
const APPLICATION_V1: &str = "urn:motif:audit-event-contracts:application-cloud-event:v1";

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/audit-envelope/fixtures")
}

fn release() -> PathBuf {
    fixtures_dir().join("aec-v2.0.0")
}

fn read_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

fn read_json(path: &Path) -> Value {
    serde_json::from_slice(&read_bytes(path))
        .unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn release_json(relative: &str) -> Value {
    read_json(&release().join(relative))
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn event_validator(schema: &str) -> Validator {
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .build(&release_json(schema))
        .unwrap_or_else(|error| panic!("{schema} compiles: {error}"))
}

fn batch_validator() -> Validator {
    let registry = Registry::new()
        .add(SIEM_V1, release_json("schemas/v1/event.schema.json"))
        .expect("register siem event v1")
        .add(SIEM_V2, release_json("schemas/v2/event.schema.json"))
        .expect("register siem event v2")
        .add(
            APPLICATION_V1,
            release_json("schemas/application-cloud/v1/event.schema.json"),
        )
        .expect("register application-cloud event v1")
        .prepare()
        .expect("prepare schema registry");
    jsonschema::options()
        .with_draft(Draft::Draft202012)
        .should_validate_formats(true)
        .with_registry(&registry)
        .build(&release_json("schemas/batch/v2/batch.schema.json"))
        .expect("signed-batch v2 schema compiles")
}

/// Whole seconds equal and fractions equal once trailing zeros are dropped.
fn same_instant(left: &str, right: &str) -> bool {
    let split = |text: &str| {
        let body = text.trim_end_matches('Z');
        let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
        (whole.to_owned(), fraction.trim_end_matches('0').to_owned())
    };
    split(left) == split(right)
}

/// The relations JSON Schema cannot express, as the release's `semantic_error` checks them.
fn semantic_violation(event: &Value) -> Option<&'static str> {
    let kind = event["event_type"].as_str().expect("event_type");
    let data = &event["data"];
    let key = match kind {
        "audit.activity" => {
            if data["actor"]["type"] == "user" && data["actor"]["id"] != data["user"]["id"] {
                return Some("actor_identity");
            }
            event["lineage"]["event_id"]
                .as_str()
                .expect("lineage event_id")
                .to_owned()
        }
        "audit.selection" => data["selection_id"]
            .as_str()
            .expect("selection_id")
            .to_owned(),
        _ => {
            let audit_id = data["audit_id"].as_str().expect("audit_id");
            if kind == "audit.recommendation" {
                format!(
                    "{audit_id}#{}",
                    data["rec_index"].as_i64().expect("rec_index")
                )
            } else {
                audit_id.to_owned()
            }
        }
    };
    if event["event_id"].as_str() != Some(format!("{kind}:{key}").as_str()) {
        return Some("event_id");
    }
    let time_field = match kind {
        "audit.finding" => Some("audited_at_utc"),
        "audit.selection" => Some("requested_at_utc"),
        _ => None,
    };
    time_field
        .filter(|field| {
            !same_instant(
                event["occurred_at_utc"].as_str().expect("occurred_at_utc"),
                data[*field].as_str().expect("data time"),
            )
        })
        .map(|_| "occurred_at_utc")
}

/// The released rejection reason, or `None` when the event conforms.
fn verdict(validator: &Validator, event: &Value) -> Option<&'static str> {
    if validator.is_valid(event) {
        semantic_violation(event)
    } else {
        Some("schema")
    }
}

/// Every file below `directory`, as `/`-separated paths relative to it. Python's generated
/// `__pycache__` directories are skipped: running the release's own suite creates them.
fn files_below(directory: &Path) -> BTreeSet<String> {
    fn walk(directory: &Path, prefix: &str, found: &mut BTreeSet<String>) {
        for entry in fs::read_dir(directory).expect("read directory") {
            let entry = entry.expect("directory entry");
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if entry.path().is_dir() {
                if entry.file_name() == "__pycache__" {
                    continue;
                }
                walk(&entry.path(), &format!("{name}/"), found);
            } else {
                found.insert(name);
            }
        }
    }
    let mut found = BTreeSet::new();
    walk(directory, "", &mut found);
    found
}

/// Runs every case of `cases.json` under `corpus` through `validator` and requires the recorded
/// verdict. Returns the event types of the valid cases. A fixture file no case lists fails the
/// test, so a corpus addition cannot go unrun.
fn assert_recorded_verdicts(validator: &Validator, corpus: &str) -> BTreeSet<String> {
    let directory = release().join(corpus);
    let index = read_json(&directory.join("cases.json"));
    let mut listed = BTreeSet::new();
    let mut accepted_types = BTreeSet::new();
    let (mut accepted, mut rejected) = (0, 0);
    for case in index["cases"].as_array().expect("cases array") {
        let file = case["file"].as_str().expect("case file");
        let event = read_json(&directory.join(file));
        let valid = case["valid"].as_bool().expect("case validity");
        let expected = (!valid).then(|| case["reason"].as_str().expect("invalid case reason"));
        assert_eq!(verdict(validator, &event), expected, "{corpus}/{file}");
        listed.insert(file.to_owned());
        if valid {
            accepted += 1;
            accepted_types.insert(event["event_type"].as_str().expect("event_type").to_owned());
        } else {
            rejected += 1;
        }
    }
    assert!(accepted > 0 && rejected > 0, "{corpus} has both verdicts");
    let on_disk: BTreeSet<String> = files_below(&directory)
        .into_iter()
        .filter(|name| name != "cases.json" && !name.starts_with("v2/"))
        .collect();
    assert_eq!(listed, on_disk, "{corpus} cases list every fixture file");
    accepted_types
}

#[test]
fn vendored_tree_is_the_pinned_release_byte_for_byte() {
    let pin = read_json(&fixtures_dir().join("aec-v2.0.0.pin.json"));
    let archive = pin["archive"].as_str().expect("pinned archive");
    let digest = pin["archive_sha256"].as_str().expect("pinned digest");
    let sums = fs::read_to_string(fixtures_dir().join(pin["checksums"].as_str().expect("sums")))
        .expect("read the release SHA256SUMS");
    assert_eq!(
        sums,
        format!("{digest}  {archive}\n"),
        "SHA256SUMS names the pinned archive"
    );
    assert_eq!(pin["tag"], "v2.0.0");

    assert_eq!(
        sha256_hex(&read_bytes(&release().join("manifest.json"))),
        pin["manifest_sha256"].as_str().expect("pinned manifest digest"),
        "manifest.json differs from the pinned release"
    );
    let manifest = release_json("manifest.json");
    assert_eq!(manifest["source_revision"], pin["source_commit"]);
    assert_eq!(manifest["selection"], pin["tag"]);
    let mut expected = BTreeSet::from(["manifest.json".to_owned()]);
    for file in manifest["files"].as_array().expect("manifest files") {
        let path = file["path"].as_str().expect("manifest path");
        assert_eq!(
            sha256_hex(&read_bytes(&release().join(path))),
            file["sha256"].as_str().expect("manifest digest"),
            "{path} differs from the release"
        );
        expected.insert(path.to_owned());
    }
    assert_eq!(
        files_below(&release()),
        expected,
        "vendored tree has exactly the released files"
    );
}

#[test]
fn every_released_siem_v1_event_fixture_gets_its_recorded_verdict() {
    let validator = event_validator("schemas/v1/event.schema.json");
    let accepted_types = assert_recorded_verdicts(&validator, "fixtures/events");
    let defined: BTreeSet<String> = release_json("schemas/v1/event.schema.json")["$defs"]
        .as_object()
        .expect("schema definitions")
        .keys()
        .map(|name| format!("audit.{name}"))
        .collect();
    assert_eq!(
        accepted_types, defined,
        "every v1 event type has a valid fixture"
    );
}

#[test]
fn every_released_siem_v2_event_fixture_gets_its_recorded_verdict() {
    let validator = event_validator("schemas/v2/event.schema.json");
    let accepted_types = assert_recorded_verdicts(&validator, "fixtures/events/v2");
    assert_eq!(
        accepted_types,
        BTreeSet::from(["audit.activity".to_owned()])
    );
}

fn batch_with(events: Vec<Value>) -> Vec<u8> {
    let mut batch = release_json("fixtures/batches/v2/positive.json");
    batch["events"] = Value::Array(events);
    serde_json::to_vec(&batch).expect("serialize batch")
}

#[test]
fn signed_batch_admits_exactly_the_valid_siem_v2_events() {
    let schema = batch_validator();
    let index = release_json("fixtures/events/v2/cases.json");
    for case in index["cases"].as_array().expect("cases array") {
        let file = case["file"].as_str().expect("case file");
        let valid = case["valid"].as_bool().expect("case validity");
        let batch = batch_with(vec![release_json(&format!("fixtures/events/v2/{file}"))]);
        let decoded: Value = serde_json::from_slice(&batch).expect("batch is JSON");
        assert_eq!(schema.is_valid(&decoded), valid, "batch schema, {file}");
        assert_eq!(signing_payload(&batch).is_ok(), valid, "framing, {file}");
    }
}

#[test]
fn signed_batch_still_rejects_application_cloud_v2_events() {
    let schema = batch_validator();
    for name in [
        "audit-gap",
        "authentication-accepted-run",
        "authentication.accepted",
    ] {
        let event = release_json(&format!("fixtures/application-cloud/v2/events/{name}.json"));
        assert_eq!(
            event["profile_version"],
            json!("motif.audit.application-cloud/v2"),
            "{name}"
        );
        let batch = batch_with(vec![event]);
        let decoded: Value = serde_json::from_slice(&batch).expect("batch is JSON");
        assert!(!schema.is_valid(&decoded), "batch schema, {name}");
        assert!(signing_payload(&batch).is_err(), "framing, {name}");
    }
}
