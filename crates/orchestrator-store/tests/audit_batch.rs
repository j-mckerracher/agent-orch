//! Signed-batch-v2 conformance against the released AEC fixtures, plus tamper detection.

use std::fs;
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signature, SigningKey, VerifyingKey};
use orchestrator_store::audit_batch::{signing_payload, verify_signed_batch, BatchError};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../docs/audit-envelope/fixtures/aec-v2.0.0/fixtures/batches/v2")
        .join(name);
    fs::read(&path).expect("read signed-batch fixture")
}

fn vectors() -> Value {
    serde_json::from_slice(&fixture("vectors.json")).expect("parse vectors")
}

fn released_key() -> VerifyingKey {
    let encoded = vectors()["vectors"][0]["public_key_base64"]
        .as_str()
        .expect("public key text")
        .to_owned();
    let bytes: [u8; 32] = STANDARD
        .decode(encoded)
        .expect("base64 public key")
        .try_into()
        .expect("32-byte public key");
    VerifyingKey::from_bytes(&bytes).expect("valid Ed25519 public key")
}

/// The released positive batch after `mutate`, re-serialized as JSON.
fn mutated(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut batch: Value = serde_json::from_slice(&fixture("positive.json")).expect("parse batch");
    mutate(&mut batch);
    serde_json::to_vec(&batch).expect("serialize batch")
}

#[test]
fn released_batch_verifies_and_its_unsigned_bytes_match_the_reference() {
    let batch = fixture("positive.json");
    let (payload, _) = signing_payload(&batch).expect("released frame is valid");
    assert_eq!(payload, fixture("positive.payload.json"));
    let digest = format!("{:x}", Sha256::digest(&payload));
    assert_eq!(
        digest,
        vectors()["vectors"][0]["payload_sha256"]
            .as_str()
            .expect("payload digest text")
    );
    verify_signed_batch(&batch, &released_key()).expect("released batch verifies");
}

#[test]
fn every_released_vector_gets_its_recorded_signature_verdict() {
    for vector in vectors()["vectors"].as_array().expect("vectors array") {
        let name = vector["name"].as_str().expect("vector name");
        let payload = fixture(vector["payload"].as_str().expect("payload file"));
        assert_eq!(
            format!("{:x}", Sha256::digest(&payload)),
            vector["payload_sha256"].as_str().expect("payload digest"),
            "{name} digest"
        );
        let key_bytes: [u8; 32] = STANDARD
            .decode(vector["public_key_base64"].as_str().expect("public key"))
            .expect("base64 public key")
            .try_into()
            .expect("32-byte public key");
        let key = VerifyingKey::from_bytes(&key_bytes).expect("valid Ed25519 public key");
        let signature = Signature::from_slice(
            &STANDARD
                .decode(vector["signature_base64"].as_str().expect("signature"))
                .expect("base64 signature"),
        )
        .expect("64-byte signature");
        assert_eq!(
            key.verify_strict(&payload, &signature).is_ok(),
            vector["signature_valid"]
                .as_bool()
                .expect("signature verdict"),
            "{name} signature"
        );
    }
}

#[test]
fn changed_event_content_breaks_the_released_signature() {
    let batch = mutated(|batch| {
        let events = batch["events"].as_array_mut().expect("events");
        let finding = events
            .iter_mut()
            .find(|event| event["event_id"] == "audit.finding:a1")
            .expect("finding event");
        finding["data"]["finding_summary"] = json!("synthetic changed summary");
    });
    let (payload, _) = signing_payload(&batch).expect("mutated frame is still valid");
    assert_eq!(payload, fixture("negative.payload.json"));
    assert!(matches!(
        verify_signed_batch(&batch, &released_key()),
        Err(BatchError::SignatureInvalid)
    ));
}

#[test]
fn reordered_events_break_the_signature() {
    let batch = mutated(|batch| batch["events"].as_array_mut().expect("events").swap(0, 1));
    assert!(matches!(
        verify_signed_batch(&batch, &released_key()),
        Err(BatchError::SignatureInvalid)
    ));
}

#[test]
fn flipped_signature_bit_breaks_verification() {
    let batch = mutated(|batch| {
        let mut bytes = STANDARD
            .decode(batch["signature"].as_str().expect("signature text"))
            .expect("base64 signature");
        bytes[0] ^= 1;
        batch["signature"] = json!(STANDARD.encode(bytes));
    });
    assert!(matches!(
        verify_signed_batch(&batch, &released_key()),
        Err(BatchError::SignatureInvalid)
    ));
}

#[test]
fn changed_signed_fields_break_the_signature() {
    let changes: [fn(&mut Value); 3] = [
        |batch| batch["signing_key_id"] = json!("synthetic-ed25519-v2-2"),
        |batch| batch["signing_principal_id"] = json!("service:other-recorder"),
        |batch| batch["batch_id"] = json!("0123456789ABCDEFGHJKMNPQRS"),
    ];
    for change in changes {
        let batch = mutated(change);
        assert!(matches!(
            verify_signed_batch(&batch, &released_key()),
            Err(BatchError::SignatureInvalid)
        ));
    }
}

#[test]
fn wrong_public_key_is_rejected() {
    let other_key = SigningKey::from_bytes(&[9; 32]).verifying_key();
    assert!(matches!(
        verify_signed_batch(&fixture("positive.json"), &other_key),
        Err(BatchError::SignatureInvalid)
    ));
}

#[test]
fn frame_violations_are_refused_before_the_signature_is_checked() {
    let key = released_key();
    let day = mutated(|batch| batch["day_utc"] = json!("2026-01-04"));
    assert!(matches!(
        verify_signed_batch(&day, &key),
        Err(BatchError::Field("day_utc"))
    ));
    let duplicate = mutated(|batch| {
        let first = batch["events"][0]["event_id"].clone();
        batch["events"][1]["event_id"] = first;
    });
    assert!(matches!(
        verify_signed_batch(&duplicate, &key),
        Err(BatchError::Frame(_))
    ));
    let extra = mutated(|batch| batch["unexpected"] = json!(true));
    assert!(matches!(
        verify_signed_batch(&extra, &key),
        Err(BatchError::Frame(_))
    ));
    let unsigned = mutated(|batch| {
        batch.as_object_mut().expect("object").remove("signature");
    });
    assert!(matches!(
        verify_signed_batch(&unsigned, &key),
        Err(BatchError::Field("signature"))
    ));
}
