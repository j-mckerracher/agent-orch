# Signed batch v1

This extracts the existing data API ingest protocol. Source authority is the pinned
`internal/ingest` implementation in [provenance](../provenance/sources.json). The upstream prose
delegated canonicalization and receipt details to that implementation.

## Framing

A batch is a closed object with exactly these members:

| Member | Rule |
| --- | --- |
| `batch_id` | 26 uppercase Crockford characters matching `^[0-9A-HJKMNP-TV-Z]{26}$` |
| `home_id` | Nonempty identifier bound to the registered signing key |
| `day_utc` | Valid `YYYY-MM-DD` UTC calendar date used for the daily offline floor |
| `created_at_utc` | RFC 3339 UTC timestamp ending in `Z` |
| `home_key_id` | Nonempty HMAC home-key ID; current receiver checks shape only |
| `batch_signing_key_id` | Nonempty ID of the registered per-home Ed25519 public key |
| `signature` | Standard padded base64 of a 64-byte Ed25519 signature |
| `events` | Nonempty array of at most 1,000 events |

The existing HTTP body limit is 4 MiB. Split larger batches. A parsed-object JSON Schema cannot
enforce the original byte length. Framing/signature failures refuse a batch. Invalid event content
is reported per event, so batch `events.items` is unconstrained; producers validate events
separately. This extraction adds no date equality or age checks absent from the original receiver.

## Canonical signing bytes

Decode exactly one JSON object and preserve each number's literal spelling. Remove only the
top-level `signature` member, then serialize with the original Go `encoding/json` behavior:

1. Sort object keys recursively by Go string order. Preserve array order.
2. Emit no insignificant whitespace or trailing newline.
3. Use UTF-8 and Go's escaping of quotes, backslashes, and control characters.
4. Disable HTML escaping, retaining literal `<`, `>`, and `&`.
5. Escape U+2028 and U+2029 as `\u2028` and `\u2029`.
6. Keep number tokens unchanged. `1`, `1.0`, and `1e0` have different signed bytes.

Sign these bytes with Ed25519 without a prehash layer, then encode the 64-byte signature using
standard base64 with padding. The transmitted signature member is outside its own signed input.

This is not RFC 8785/JCS. A generic serializer or float round trip can change signed bytes. The
[golden vectors](../fixtures/README.md) qualify implementations against the
[verbatim Go test reference](../conformance/reference/canonical.go).

Legacy Go decoding keeps the last duplicate key and replaces invalid Unicode according to its
JSON library. Producers must emit unique keys and valid Unicode. This extraction does not claim
that the old receiver rejects those ambiguous inputs. Tightening its boundary requires a separate
compatibility/security change. The vectors cover normal valid-Unicode, unique-key output.

## Verification and key state

Resolve the signing key from a trusted server registry, bind it to `home_id`, and verify the
signature before exposing revocation state. HMAC and Ed25519 keys use separate material.
`home_key_id` proves neither user/tenant authorization nor HMAC key possession in this protocol.

Keep revoked key records with time, reason, and actor. After signature verification, reject batches
whose `created_at_utc` is at or after revocation as `signing_key_revoked`. Quarantine earlier
spooled batches and write none of their events. A signed producer timestamp does not independently
prove when a compromised key signed bytes. This is the existing rule, not a trusted time service.
Applications own key provisioning, rotation, authorization, and quarantine review.

## Receipts and delivery

The receiver exposes `POST /v1/ingest/audit-batches`. A receipt contains `batch_id`,
`receipt_sha256`, and `results` in batch order. Each result has `event_id`, `result`, and optional
machine-readable `reason`, which contains no field values. Results are `accepted`, `duplicate`,
`quarantined`, `rejected`, or `retryable`.

Receipt hash is lowercase hex SHA-256 of canonical JSON containing only `batch_id` and `results`.
It is a content checksum, not a server signature. Identical committed ID/content returns
`duplicate`; changed canonical content under the same ID returns `rejected` / `event_id_conflict`.

The old receiver writes the log before committing its deduplication record. A crash between them
can cause another write. `insertId` is best effort; this is not exactly-once delivery.

HTTP 200 does not confirm all events were delivered. Inspect every result. Any `retryable` makes
the response 503 with `Retry-After: 30`. Unconfigured ingest returns 503 `dependency_unavailable`.
Dependency failures can also make a whole batch retryable.

Spool has no expiry. Do not remove a segment merely because an HTTP call succeeded. Reconcile
confirmation for every event before deleting it. Rejected/quarantined events need explicit
handling; quarantine is not SIEM delivery. Applications own durable storage, bounded capacity,
backpressure, retries, and alerts. This repository contains no shipper.
