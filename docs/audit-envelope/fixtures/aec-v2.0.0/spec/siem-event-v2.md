# SIEM event v2

`mcao.siem.event/v2` is a new wire version for `audit.activity` events. Version 1 requires a
nonempty `data.session_id` on every activity event, so approval decisions, `policy.changed`, and
`task.stalled` events, which belong to a task or a policy, cannot be enveloped. Version 2 replaces
that requirement with an explicit `data.scope` and keeps every other activity member as defined in
[siem-event-v1](siem-event-v1.md).

Version 2 does not change version 1. `mcao.siem.event/v1`, its schema, fixtures, and spec stay
byte-identical. Accepting readers keep v1 available during adoption; see
[compatibility](compatibility.md).

## Identity

| Artifact | Value |
| --- | --- |
| Event `schema` | `mcao.siem.event/v2` |
| Schema ID | `urn:motif:audit-event-contracts:siem-event:v2` |
| Schema | [`schemas/v2/event.schema.json`](../schemas/v2/event.schema.json) |
| Vectors | [`fixtures/events/v2/cases.json`](../fixtures/events/v2/cases.json) |

## Scope

Only `audit.activity` is defined in v2. Findings, overviews, recommendations, and selections have
no session requirement and remain `mcao.siem.event/v1`.

`data.scope` is required and selects exactly one applicable identifier:

| `scope` | Applicable identifier | Members that must be absent |
| --- | --- | --- |
| `session` | `session_id`, nonempty; `task_id` as in v1 (string or null) | `policy_id` |
| `task` | `task_id`, nonempty string (null is invalid) | `session_id`, `policy_id` |
| `policy` | `policy_id`, nonempty string | `session_id`, `task_id` |

"Must be absent" means the member is not present. Identifiers must be nonempty strings: a null,
empty, or placeholder `session_id`, `task_id` under `task` scope, or `policy_id` is invalid. A
task-scoped event therefore cannot carry a session identifier, not even a placeholder that would
corrupt session correlation downstream.

## Changes from v1

- Required members: `data.scope` is new and required. `data.session_id` is required only for
  `session` scope. `data.task_id` must be present for `session` and `task` scope and absent for
  `policy` scope.
- Closed-object fields: `data.scope` and `data.policy_id` are new. `data.session_id` and
  `data.task_id` become conditional as in the table above.
- Enums: `data.scope` is a new enum with values `session`, `task`, and `policy`.

Everything else is identical to v1: top-level members; the `event_id` form
(`audit.activity:` plus `lineage.event_id`); `occurred_at_utc`; `source_route` (still
`mcao.audit-envelope.v1`); `data.event`; `category`; `outcome`; `platform`; `home_id`; `day_key`;
`agent`; `actor`; `repo`; `pr`; `commit`; `user`; and `lineage`.

## Policy identifier

This repository's version 1 schema, spec, fixtures, and conformance code define no policy
identifier, so version 2 defines `data.policy_id` as a nonempty string. The producer owns its
format and must supply a stable identifier for the policy subject. A producer must not derive it
from a session or task, and must not use a placeholder.

## Chain semantics

`lineage.seq` and `lineage.prev_hash` keep their version 1 meaning and constraints. This section
states that meaning for both versions. Version 1 files are not edited, so the chain paragraph in
[siem-event-v1](siem-event-v1.md) still says a consumer cannot reconstruct the hash input. Where
that paragraph and this section differ, this section gives the hash input.

### Hash input

Each `data.home_id` has one chain. The chain holds that home's `audit.activity` events.

- `seq` is a nonnegative integer. The first entry has `seq` 0. Each later entry has the previous
  `seq` plus 1. No `seq` value is reused, skipped, or left without an entry.
- `prev_hash` is null at `seq` 0. For `seq` n greater than 0, it is `sha256:` followed by 64
  lowercase hex digits. Those digits are the SHA-256 digest of the exact stored bytes of the entry
  at `seq` n-1. The digest has no domain prefix.
- The stored bytes are canonical JSON in the form that
  [canonical signing bytes](signed-batch-v1.md#canonical-signing-bytes) defines, applied to the
  entry itself. They include the entry's own `seq` and `prev_hash`.
- A producer may re-encode a stored entry for transport only through canonical decode and encode.
  The result must equal the stored bytes. The producer must not project the entry again.

### Verifier procedure

A verifier that holds the entries of one home:

1. Groups the entries by `data.home_id`.
2. Orders each group by `lineage.seq`.
3. Requires the `seq` values to be unique and contiguous from 0.
4. Requires `lineage.prev_hash` to be null at `seq` 0. At each later `seq` n, requires it to equal
   the SHA-256 digest of the stored bytes of the entry at `seq` n-1, as the receiver stores them.

The verifier hashes those bytes exactly as stored. It must not parse and re-serialize an entry
first, because a different serializer can produce different bytes for the same entry.

An edit to an entry is detected when its digest no longer matches the `prev_hash` of the successor
as the receiver stored it. The last entry has no successor, so the chain cannot detect an edit to it.

### Outside the chain

The chain does not detect:

- An edit made before an entry's first delivery. The rewritten chain is internally consistent.
- Tail truncation. A shorter chain still verifies.
- A projection failure. Projection stops at the failed row and writes no gap marker, so the chain
  looks the same as one that was truncated.
- A reset of the spool database. The new database starts a second chain under the same
  `data.home_id`.
- A compromised batch signing key. Signatures are not part of any hash input.
- An edit to the last entry of a chain. No successor contradicts it.

Rotating the batch signing key changes no hash.

## Producer mapping

Version 2 keeps the version 1 `category` enum and adds no categories. This contract does not map
journal kinds to categories. The mapping for `approval.*`, `task.stalled`, and `policy.changed` is
producer-owned and needs review by its owner. Ownership checks, such as confirming that a
`task_id` names a task the actor may see, are outside JSON Schema.

## Validation

Schema validation enforces the [scope](#scope) table. The version 1 cross-field rules still apply
to activity: `event_id` must equal `audit.activity:` plus `lineage.event_id`, and when
`actor.type` is `user`, `actor.id` must equal `user.id`. The Python conformance suite runs these
rules on the v2 vectors. The Go reference framing enforces the presence rules of the scope table
on the same vectors; JSON Schema stays normative for member types and patterns.

Signed-batch framing admits `mcao.siem.event/v2` as a registered event profile. The batch schema
validates each v2 event against the v2 schema. See [signed-batch-v2](signed-batch-v2.md). Canonical
bytes and signature rules do not change.

## Adoption

1. Publish this contract: schema, spec, vectors, and batch v2 admission, in an immutable release.
2. Update accepting readers and validators to accept both `mcao.siem.event/v1` and
   `mcao.siem.event/v2`, and verify them against the shared vectors.
3. Only then let producers emit `mcao.siem.event/v2`.

A closed validator that knows only v1 rejects v2 events by design, so step 2 must precede step 3.
