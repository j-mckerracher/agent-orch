//! Signed batches for AEC `motif.audit.signed-batch/v2`.
//!
//! Builds the closed batch frame from rows the caller selected for one task, projects each row
//! into its released envelope, signs the canonical unsigned frame with Ed25519, and
//! verifies received bytes. Key storage, the receiver's authenticated key registry, and delivery
//! belong to their owners and are not implemented here. A passing verification checks the frame
//! and the signature only: it accepts no event, whose profile, producer, and authorization checks
//! stay separate. Verification admits `mcao.siem.event/v1` and `mcao.siem.event/v2` events, as the
//! v2.0.0 contract registers both. Building emits both profiles, as each row's scope selects.

use std::collections::{BTreeMap, BTreeSet};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use jiff::tz::TimeZone;
use jiff::Timestamp;
use orchestrator_core::contract::TaskContract;
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::audit_canonical::{self, CanonicalError, Json};
use crate::audit_envelope::{
    project_activity, ProjectedActivity, ProjectionError, TrustedContext, WriterFields,
};
use crate::TaskDurableEvent;

const SCHEMA: &str = "motif.audit.signed-batch/v2";
const LEGACY_PROFILE: &str = "mcao.siem.event/v1";
const SCOPED_PROFILE: &str = "mcao.siem.event/v2";
const APPLICATION_PROFILE: &str = "motif.audit.application-cloud/v1";
const MAX_EVENTS: usize = 1000;
const UNSIGNED_FIELDS: [&str; 7] = [
    "schema",
    "batch_id",
    "signing_principal_id",
    "day_utc",
    "created_at_utc",
    "signing_key_id",
    "events",
];

/// Frame fields the producer chooses. `day_utc` derives from `created_at_utc`.
#[derive(Debug, Clone, Copy)]
pub struct BatchHeader<'a> {
    /// 26 uppercase Crockford Base32 characters.
    pub batch_id: &'a str,
    /// RFC 3339 UTC timestamp ending in `Z`, with up to nine fractional digits.
    pub created_at_utc: &'a str,
    /// Authenticated trusted recorder identity, bound to `signing_key_id` by the receiver.
    pub signing_principal_id: &'a str,
    /// Registered Ed25519 key identifier.
    pub signing_key_id: &'a str,
}

/// Why a batch cannot be built or does not verify. Messages name structure, never values.
#[derive(Debug, Error)]
pub enum BatchError {
    #[error(transparent)]
    Canonical(#[from] CanonicalError),
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    Serialize(#[from] serde_json::Error),
    #[error("invalid batch field {0}")]
    Field(&'static str),
    #[error("invalid batch frame: {0}")]
    Frame(&'static str),
    #[error("batch signature does not verify")]
    SignatureInvalid,
}

/// Builds and signs one batch from rows the caller selected for it, each paired with the writer
/// fields its envelope needs. A row the projection refuses fails the whole batch, so no partial
/// batch is ever signed. Returns the signed frame as CanonicalJSON.
pub fn build_signed_batch(
    contract: &TaskContract,
    context: &TrustedContext,
    header: &BatchHeader<'_>,
    events: &[(&TaskDurableEvent, &WriterFields)],
    key: &SigningKey,
) -> Result<Vec<u8>, BatchError> {
    let mut projected = Vec::with_capacity(events.len());
    for (row, writer) in events {
        let activity = project_activity(row, contract, context, writer)?;
        projected.push(from_value(&serde_json::to_value(&activity)?));
    }
    Ok(sign_canonical_events(header, projected, key)?.frame)
}

/// A signed frame and the SHA-256 of the canonical unsigned bytes its signature covers. The
/// receipt must echo that digest.
pub(crate) struct SignedBatch {
    pub(crate) frame: Vec<u8>,
    pub(crate) batch_sha256: String,
}

/// Signs already-projected events. Each event is a canonical object in a registered
/// `mcao.siem.event` profile.
pub(crate) fn sign_canonical_events(
    header: &BatchHeader<'_>,
    events: Vec<Json>,
    key: &SigningKey,
) -> Result<SignedBatch, BatchError> {
    let mut frame = unsigned_frame(header, events)?;
    let unsigned = audit_canonical::canonical_members(&frame);
    let signature = key.sign(&unsigned);
    frame.insert(
        "signature".to_owned(),
        Json::String(STANDARD.encode(signature.to_bytes())),
    );
    let frame = audit_canonical::canonical_members(&frame);
    if frame.len() > audit_canonical::MAX_BODY_BYTES {
        return Err(BatchError::Frame(
            "signed batch body exceeds the 4 MiB limit",
        ));
    }
    Ok(SignedBatch {
        frame,
        batch_sha256: format!("{:x}", Sha256::digest(&unsigned)),
    })
}

/// Signs spooled canonical events. Each entry is one event object exactly as the spool stored it.
pub(crate) fn sign_canonical_bytes<'a>(
    header: &BatchHeader<'_>,
    events: impl Iterator<Item = &'a [u8]>,
    key: &SigningKey,
) -> Result<SignedBatch, BatchError> {
    let members = events
        .map(|raw| -> Result<Json, BatchError> {
            Ok(Json::Object(audit_canonical::decode_object(raw)?))
        })
        .collect::<Result<Vec<Json>, BatchError>>()?;
    sign_canonical_events(header, members, key)
}

/// Canonical bytes of one projected activity: the form the spool stores and the batch carries.
pub(crate) fn canonical_activity(activity: &ProjectedActivity) -> Result<Vec<u8>, BatchError> {
    match from_value(&serde_json::to_value(activity)?) {
        Json::Object(members) => Ok(audit_canonical::canonical_members(&members)),
        _ => Err(BatchError::Frame("event is not an object")),
    }
}

/// Strictly decodes a received batch and returns the canonical unsigned bytes its signature
/// covers, with the decoded signature.
pub fn signing_payload(raw: &[u8]) -> Result<(Vec<u8>, Signature), BatchError> {
    let mut frame = audit_canonical::decode_object(raw)?;
    let signature = take_signature(&mut frame)?;
    validate_unsigned(&frame)?;
    Ok((audit_canonical::canonical_members(&frame), signature))
}

/// Verifies a received batch against one registered Ed25519 key: the closed frame, the canonical
/// unsigned bytes, and the signature. A pass accepts no event by itself.
pub fn verify_signed_batch(raw: &[u8], key: &VerifyingKey) -> Result<(), BatchError> {
    let (payload, signature) = signing_payload(raw)?;
    key.verify_strict(&payload, &signature)
        .map_err(|_| BatchError::SignatureInvalid)
}

fn unsigned_frame(
    header: &BatchHeader<'_>,
    events: Vec<Json>,
) -> Result<BTreeMap<String, Json>, BatchError> {
    let frame = BTreeMap::from([
        ("schema".to_owned(), json_string(SCHEMA)),
        ("batch_id".to_owned(), json_string(header.batch_id)),
        (
            "signing_principal_id".to_owned(),
            json_string(header.signing_principal_id),
        ),
        (
            "day_utc".to_owned(),
            json_string(&utc_day(header.created_at_utc)?),
        ),
        (
            "created_at_utc".to_owned(),
            json_string(header.created_at_utc),
        ),
        (
            "signing_key_id".to_owned(),
            json_string(header.signing_key_id),
        ),
        ("events".to_owned(), Json::Array(events)),
    ]);
    validate_unsigned(&frame)?;
    Ok(frame)
}

fn json_string(value: &str) -> Json {
    Json::String(value.to_owned())
}

/// Removes the `signature` member and decodes it: standard padded base64 that re-encodes to the
/// same text and carries exactly 64 bytes.
fn take_signature(frame: &mut BTreeMap<String, Json>) -> Result<Signature, BatchError> {
    let Some(Json::String(text)) = frame.remove("signature") else {
        return Err(BatchError::Field("signature"));
    };
    let bytes = STANDARD
        .decode(&text)
        .map_err(|_| BatchError::Field("signature"))?;
    if STANDARD.encode(&bytes) != text {
        return Err(BatchError::Field("signature"));
    }
    Signature::from_slice(&bytes).map_err(|_| BatchError::Field("signature"))
}

/// Checks the seven unsigned fields and the event list. The signature is checked separately.
fn validate_unsigned(frame: &BTreeMap<String, Json>) -> Result<(), BatchError> {
    if frame.len() != UNSIGNED_FIELDS.len()
        || !UNSIGNED_FIELDS.iter().all(|name| frame.contains_key(*name))
    {
        return Err(BatchError::Frame(
            "batch must contain exactly the seven unsigned v2 fields and a signature",
        ));
    }
    if string_field(frame, "schema")? != SCHEMA {
        return Err(BatchError::Field("schema"));
    }
    if !is_batch_id(string_field(frame, "batch_id")?) {
        return Err(BatchError::Field("batch_id"));
    }
    for field in ["signing_principal_id", "signing_key_id"] {
        if !is_identifier(string_field(frame, field)?) {
            return Err(BatchError::Field(field));
        }
    }
    let created_at = string_field(frame, "created_at_utc")?;
    if string_field(frame, "day_utc")? != utc_day(created_at)? {
        return Err(BatchError::Field("day_utc"));
    }
    let Some(Json::Array(events)) = frame.get("events") else {
        return Err(BatchError::Field("events"));
    };
    if !(1..=MAX_EVENTS).contains(&events.len()) {
        return Err(BatchError::Field("events"));
    }
    let mut event_ids = BTreeSet::new();
    for event in events {
        let Json::Object(members) = event else {
            return Err(BatchError::Field("events"));
        };
        if !has_registered_profile(members) {
            return Err(BatchError::Frame("event has no single registered profile"));
        }
        let is_scoped = matches!(members.get("schema"), Some(Json::String(profile)) if profile == SCOPED_PROFILE);
        if is_scoped && !has_valid_scope(members) {
            return Err(BatchError::Frame("event scope is invalid for its profile"));
        }
        let Some(Json::String(event_id)) = members.get("event_id") else {
            return Err(BatchError::Frame("event has no event_id"));
        };
        if event_id.is_empty() || !event_ids.insert(event_id.as_str()) {
            return Err(BatchError::Frame(
                "event_id values must be non-empty and unique",
            ));
        }
    }
    Ok(())
}

/// Exactly one discriminator: `schema` for a siem event or `profile_version` for an
/// application/cloud event. Both or neither is ambiguous; an unknown value is unregistered.
fn has_registered_profile(members: &BTreeMap<String, Json>) -> bool {
    match (members.get("schema"), members.get("profile_version")) {
        (Some(Json::String(profile)), None) => {
            profile == LEGACY_PROFILE || profile == SCOPED_PROFILE
        }
        (None, Some(Json::String(profile))) => profile == APPLICATION_PROFILE,
        _ => false,
    }
}

/// The presence rules of the `mcao.siem.event/v2` scope table. JSON Schema stays normative for
/// member types and patterns.
fn has_valid_scope(event: &BTreeMap<String, Json>) -> bool {
    let Some(Json::Object(data)) = event.get("data") else {
        return false;
    };
    let present = |name: &str| data.contains_key(name);
    let named = |name: &str| matches!(data.get(name), Some(Json::String(text)) if !text.is_empty());
    match data.get("scope") {
        Some(Json::String(scope)) => match scope.as_str() {
            "session" => named("session_id") && present("task_id") && !present("policy_id"),
            "task" => named("task_id") && !present("session_id") && !present("policy_id"),
            "policy" => named("policy_id") && !present("session_id") && !present("task_id"),
            _ => false,
        },
        _ => false,
    }
}

fn string_field<'a>(
    frame: &'a BTreeMap<String, Json>,
    field: &'static str,
) -> Result<&'a str, BatchError> {
    match frame.get(field) {
        Some(Json::String(text)) => Ok(text.as_str()),
        _ => Err(BatchError::Field(field)),
    }
}

/// UTC calendar date (`YYYY-MM-DD`) of an RFC 3339 `Z` timestamp.
fn utc_day(created_at: &str) -> Result<String, BatchError> {
    if !is_rfc3339_utc(created_at) {
        return Err(BatchError::Field("created_at_utc"));
    }
    let instant: Timestamp = created_at
        .parse()
        .map_err(|_| BatchError::Field("created_at_utc"))?;
    Ok(instant.to_zoned(TimeZone::UTC).date().to_string())
}

/// Shape `YYYY-MM-DDTHH:MM:SS[.1-9 digits]Z`, the pattern the v2 contract pins. jiff then rejects
/// impossible dates and times.
fn is_rfc3339_utc(text: &str) -> bool {
    let Some(body) = text.strip_suffix('Z') else {
        return false;
    };
    let (whole, fraction) = match body.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (body, None),
    };
    let fraction_ok = fraction.is_none_or(|digits| {
        (1..=9).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
    });
    let whole_ok = whole.len() == 19
        && whole.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            _ => byte.is_ascii_digit(),
        });
    whole_ok && fraction_ok
}

/// `^[0-9A-HJKMNP-TV-Z]{26}$`: 26 uppercase Crockford Base32 characters.
fn is_batch_id(text: &str) -> bool {
    text.len() == 26
        && text.bytes().all(|byte| {
            matches!(
                byte,
                b'0'..=b'9' | b'A'..=b'H' | b'J' | b'K' | b'M' | b'N' | b'P'..=b'T' | b'V'..=b'Z'
            )
        })
}

/// Refuses a `signing_key_id` the batch header would refuse, so a bad ID is caught before any
/// spool row is stamped with it.
pub(crate) fn validate_signing_key_id(signing_key_id: &str) -> Result<(), BatchError> {
    if is_identifier(signing_key_id) {
        Ok(())
    } else {
        Err(BatchError::Field("signing_key_id"))
    }
}

/// 1 to 256 ASCII characters, starting alphanumeric, then alphanumerics or `.`, `_`, `:`, `/`, `-`.
fn is_identifier(text: &str) -> bool {
    text.len() <= 256
        && text
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'/' | b'-')
        })
}

/// Converts a serde value built by this crate. The envelope holds integers and strings only, so
/// each number's text is exact.
fn from_value(value: &Value) -> Json {
    match value {
        Value::Null => Json::Null,
        Value::Bool(flag) => Json::Bool(*flag),
        Value::Number(number) => Json::Number(number.to_string()),
        Value::String(text) => Json::String(text.clone()),
        Value::Array(items) => Json::Array(items.iter().map(from_value).collect()),
        Value::Object(members) => Json::Object(
            members
                .iter()
                .map(|(name, member)| (name.clone(), from_value(member)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BATCHES: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/audit-envelope/fixtures/aec-v2.0.0/fixtures/batches"
    );

    fn released(relative: &str) -> Vec<u8> {
        std::fs::read(format!("{BATCHES}/{relative}"))
            .unwrap_or_else(|error| panic!("read {relative}: {error}"))
    }

    /// Every released vector is signed by the Ed25519 key whose seed is the bytes 0 through 31.
    fn released_signing_key() -> SigningKey {
        SigningKey::from_bytes(&std::array::from_fn(|index| index as u8))
    }

    fn vectors(relative: &str) -> Vec<Value> {
        let file: Value = serde_json::from_slice(&released(relative)).expect("parse vectors");
        file["vectors"].as_array().expect("vectors array").clone()
    }

    fn text<'a>(value: &'a Value, member: &str) -> &'a str {
        value[member].as_str().unwrap_or_else(|| panic!("{member}"))
    }

    #[test]
    fn producer_signs_the_released_batch_to_the_exact_released_bytes() {
        let batch = audit_canonical::decode_object(&released("v2/positive.json"))
            .expect("released batch decodes");
        let field = |name: &str| match batch.get(name) {
            Some(Json::String(value)) => value.clone(),
            _ => panic!("released batch has no {name}"),
        };
        let Some(Json::Array(events)) = batch.get("events") else {
            panic!("released batch has no events");
        };
        let (batch_id, created_at, principal, key_id) = (
            field("batch_id"),
            field("created_at_utc"),
            field("signing_principal_id"),
            field("signing_key_id"),
        );
        let header = BatchHeader {
            batch_id: &batch_id,
            created_at_utc: &created_at,
            signing_principal_id: &principal,
            signing_key_id: &key_id,
        };
        let signed = sign_canonical_events(&header, events.clone(), &released_signing_key())
            .expect("released events sign");
        assert_eq!(signed.frame, audit_canonical::canonical_members(&batch));
        let positive = &vectors("v2/vectors.json")[0];
        assert_eq!(signed.batch_sha256, text(positive, "payload_sha256"));
        assert_eq!(
            field("signature"),
            text(positive, "signature_base64"),
            "released batch carries the released signature"
        );
    }

    #[test]
    fn producer_reproduces_every_released_v1_batch_signature() {
        let key = released_signing_key();
        for vector in vectors("vectors.json") {
            let name = text(&vector, "name");
            let mut batch = audit_canonical::decode_object(&released(text(&vector, "batch")))
                .expect("released batch decodes");
            batch.remove("signature");
            let payload = audit_canonical::canonical_members(&batch);
            assert_eq!(
                payload,
                released(text(&vector, "payload")),
                "{name} payload"
            );
            assert_eq!(
                format!("{:x}", Sha256::digest(&payload)),
                text(&vector, "payload_sha256"),
                "{name} digest"
            );
            assert_eq!(
                STANDARD.encode(key.sign(&payload).to_bytes()),
                text(&vector, "signature_base64"),
                "{name} signature"
            );
        }
    }

    #[test]
    fn signed_batch_over_the_four_mib_body_limit_is_refused_before_it_is_sent() {
        let padding = "x".repeat(1 << 20);
        let events: Vec<Json> = (0..5)
            .map(|index| {
                Json::Object(BTreeMap::from([
                    ("schema".to_owned(), json_string(LEGACY_PROFILE)),
                    (
                        "event_id".to_owned(),
                        json_string(&format!("event-{index}")),
                    ),
                    ("padding".to_owned(), json_string(&padding)),
                ]))
            })
            .collect();
        let header = BatchHeader {
            batch_id: "01234567890123456789ABCDEF",
            created_at_utc: "2026-12-02T00:00:00Z",
            signing_principal_id: "recorder",
            signing_key_id: "key-1",
        };
        let key = SigningKey::from_bytes(&[7; 32]);
        assert!(matches!(
            sign_canonical_events(&header, events, &key),
            Err(BatchError::Frame(_))
        ));
    }
}
