# Signed batch and receipt v2

This contract defines the closed signed-batch-v2 frame and its per-event receipt. It preserves signed-batch-v1 and its published bytes. This repository supplies schemas, fixtures, and conformance references only. It does not implement HTTP, key storage, event persistence, delivery, or publishing.

## Registered identities

| Artifact | Wire identity | JSON Schema ID |
| --- | --- | --- |
| Batch | `motif.audit.signed-batch/v2` in `schema` | `urn:motif:audit-event-contracts:signed-batch:v2` |
| Receipt | `motif.audit.signed-batch-receipt/v2` in `schema` | `urn:motif:audit-event-contracts:signed-batch-receipt:v2` |
| Legacy event profile | `mcao.siem.event/v1` in event `schema` | `urn:motif:audit-event-contracts:siem-event:v1` |
| Application/cloud event profile | `motif.audit.application-cloud/v1` in event `profile_version` | `urn:motif:audit-event-contracts:application-cloud-event:v1` |

Batch event schemas resolve only through a local registry keyed by these registered schema IDs. Validation must not fetch a schema over the network. An event selects exactly one discriminator. Legacy events retain `schema`; application/cloud events use `profile_version`, not a `schema` alias. Each profile's closed schema and semantic validator remain authoritative for that event shape.

## Batch frame

The batch is a closed JSON object with exactly these fields:

| Field | Rule |
| --- | --- |
| `schema` | Constant `motif.audit.signed-batch/v2`. |
| `batch_id` | 26 uppercase Crockford Base32 characters, matching `^[0-9A-HJKMNP-TV-Z]{26}$`. |
| `signing_principal_id` | Registered trusted recorder identity. ASCII identifier of 1 to 256 characters, beginning with an alphanumeric and then using only alphanumerics, `.`, `_`, `:`, `/`, or `-`. |
| `day_utc` | UTC calendar date `YYYY-MM-DD`, equal to the UTC date of `created_at_utc`. |
| `created_at_utc` | RFC 3339 timestamp in UTC, ending in `Z`. |
| `signing_key_id` | Registered Ed25519 key identifier using the same bounded ASCII identifier rule. |
| `signature` | Standard padded base64 encoding of exactly 64 Ed25519 signature bytes. |
| `events` | Ordered, nonempty array of at most 1,000 events. Event IDs are unique within the batch. |

The original body is limited to 4 MiB. JSON Schema cannot enforce body byte length or duplicate-name rules. Strict readers reject duplicate decoded member names at every nesting level, invalid UTF-8, escaped unpaired UTF-16 surrogates, invalid JSON number tokens, trailing values, non-object roots, and more than 64 nested arrays/objects. They decode exactly one object. The nesting limit counts the root object as the first container.

Use the existing frozen `CanonicalJSON` behavior. It sorts object keys recursively by Go string order, preserves array order, uses Go `encoding/json` escaping with HTML escaping disabled, escapes U+2028 and U+2029, emits no insignificant whitespace or trailing newline, and preserves each valid number token's literal spelling. This is not RFC 8785/JCS. Implementations must not round-trip numbers through a floating-point type. V2's stricter decoder does not change legacy v1 decoding.

Before producing or verifying a signature, reject duplicate event IDs and validate the closed outer frame. An event with `schema: mcao.siem.event/v1` is checked against the registered legacy schema and `spec/siem-event-v1.md` semantics. An event with `profile_version: motif.audit.application-cloud/v1` is checked against its registered application/cloud schema and semantic catalog. Unsupported or ambiguous discriminators fail. Apply trusted actor/producer authorization and profile cross-field checks as separate required validation; an outer-frame or signature pass alone never accepts an event.

`signing_principal_id` identifies the authenticated trusted signer and is bound to `signing_key_id` by the receiver's authenticated key registry. It does not identify or replace any event's producer. Validate each event producer according to its own profile and trusted emission path. The signer and event producers may differ. Do not infer an event producer from the signer or allow a batch signer to rewrite event identity.

## Canonical signing payload

`SigningPayloadV2` removes only the top-level `signature` member, then serializes the remaining validated frame with `CanonicalJSON`. Sign those exact bytes directly with Ed25519, without a prehash layer, and encode the 64-byte signature with standard padded base64. `batch_sha256` is lowercase-hex SHA-256 of those canonical unsigned bytes. The signature value does not participate in this digest. Preserve the event array order and all valid number-token spellings.

`DecodeV2Object` is the strict JSON boundary used by the v2 reference. It preserves number tokens as `json.Number`; `SigningPayloadV2` validates frame structure, profile discriminator allowlisting, event-ID uniqueness, and signature encoding before returning payload bytes. Neither helper replaces profile schema/semantic validation or registry authorization.

## Key ownership, rotation, and revocation

Requester-pseudonymization and Ed25519 signing keys have separate principals and access grants. Models and event payloads cannot select keys or access key material. Receivers obtain public keys only from an authenticated registry that binds key ID to signing principal and carries validity/revocation state. Never accept caller-selected key URLs.

Rotation uses a new registered key ID and retains the material/metadata required to verify already accepted records under the approved retention policy. A revoked key cannot authorize a newly accepted batch. Preserve prior durable receipts and attribution; do not turn a new replay into acceptance merely because an earlier receipt exists. Registry ownership, validity windows, revocation timing, and retained-key policy remain explicit integration and security-review requirements, not schema defaults.

## Receipt frame and digest

A receipt is a closed object with exactly `schema`, `batch_id`, `batch_sha256`, `receipt_sha256`, and `results`:

- `schema` is `motif.audit.signed-batch-receipt/v2`.
- `batch_id` is the submitted batch identifier.
- `batch_sha256` is lowercase-hex SHA-256 of the canonical unsigned batch payload used for signature verification.
- `receipt_sha256` is lowercase-hex SHA-256 of canonical JSON containing only `schema`, `batch_id`, `batch_sha256`, and `results`.
- `results` has exactly one result per submitted event, in the same order, with the same `event_id`.

Each result is closed with required `event_id` and `result`, plus optional `reason`. The finite result set is `accepted`, `duplicate`, `quarantined`, `rejected`, and `retryable`. The finite reason set is `event_invalid`, `unsupported_profile`, `producer_unauthorized`, `event_id_conflict`, `batch_id_conflict`, `signing_principal_unauthorized`, `signing_key_revoked`, `policy_quarantine`, `dependency_unavailable`, `key_registry_unavailable`, `capacity_exhausted`, and `temporarily_unavailable`. Reasons contain no field values or payload excerpts.

`accepted` and `duplicate` have no reason. Both mean the receiver durably and atomically committed the validated event together with its destination-delivery outbox entry. `duplicate` applies only to the same event ID and canonical content already durably committed. A changed event under an existing event ID is `rejected` with `event_id_conflict`. Changed canonical content under the same `(signing_principal_id, batch_id)` binding is a batch conflict, not an idempotent replay; report `rejected` with `batch_id_conflict` for each result. These statuses do not claim that the final destination has received an event.

`quarantined` is not durable acceptance or destination delivery. Use `signing_key_revoked` for revocation quarantine and `policy_quarantine` for another approved quarantine condition. A `retryable` result uses one of `dependency_unavailable`, `key_registry_unavailable`, `capacity_exhausted`, or `temporarily_unavailable`. Any retryable result requires HTTP 503 and an integer `Retry-After` hint from 1 through 300 seconds. These transport requirements do not add fields to the receipt.

The receiver owns replay until destination acknowledgement and tracks destination delivery separately from durable receipt. The producer advances its acknowledged cursor only for correctly bound `accepted` or `duplicate` results. HTTP success, a receipt checksum, quarantine, stdout, or destination insert IDs alone are not acknowledgement. Retain rejected, quarantined, and retryable records for explicit recovery. A checksum binds content; it does not authenticate the server. Authenticate the server/channel independently.

## Replay and reader-first release

Bind `(signing_principal_id, batch_id)` durably to exactly one canonical unsigned batch digest. Same binding and same digest is a replay of that content. Same binding with a changed digest conflicts. Event-ID content conflicts are distinct from batch-ID content conflicts. `fixtures/batches/v2/replay-conflict.json` records these expected decisions as contract vectors; it is not evidence of a persistence implementation.

Publish an immutable artifact with source revision and checksums. Accepting readers must support applicable v1 and v2 contracts and pin the exact local artifact before producers emit v2. Preserve v1 schemas, fixture bytes, signatures, and decoder behavior. Receiver key-registry authorization, event validation, durable receipts, atomic event/outbox commitment, retry handling, and destination delivery require their own implementation and deployed evidence. This contract grants no deployment authority and implements none of those runtime services.
