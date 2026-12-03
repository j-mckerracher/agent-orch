# SIEM event v1

This is the extracted producer contract for `mcao.siem.event/v1`. Sources are pinned in
[provenance](../provenance/sources.json), including a [verbatim format snapshot](../provenance/upstream/siem-event-format.md).
The schemas encode the original format and producer types from the source OpenAPI and activity
mapper. They do not reproduce every permissive behavior of the existing receiver.

## Event fields

An event is a closed object with `schema`, `event_type`, `event_id`, `occurred_at_utc`,
`source_route`, `data`, and the per-type `lineage` rule below. Other keys are forbidden.
Schema is always `mcao.siem.event/v1`. Null means unknown, never zero.

| Type | `source_route` | ID suffix after `<event_type>:` | `occurred_at_utc` |
| --- | --- | --- | --- |
| `audit.finding` | `GET /v1/audits` | `data.audit_id` | Same instant as `data.audited_at_utc` |
| `audit.overview` | `GET /v1/audit-overview` | `data.audit_id` | null |
| `audit.recommendation` | `GET /v1/audit-recommendations` | `<data.audit_id>#<data.rec_index>` | null |
| `audit.selection` | `GET /v1/audit-selections` | `data.selection_id` | Same instant as `data.requested_at_utc` |
| `audit.activity` | `mcao.audit-envelope.v1` | `lineage.event_id` | Source envelope `ts`, unchanged |

Non-null times are RFC 3339 UTC strings ending in `Z`. Activity retains source millisecond
precision. Overview and recommendation have no time anchor; never invent one. Event IDs stay
stable across retries. Recommendation index is an integer, as in `audit.recommendation:a1#2`.

## Data API projections

Each `data` object contains exactly these keys. See the schema for source row types/nullability.

| Type | Exact keys |
| --- | --- |
| `audit.finding` | `audit_id`, `run_id`, `workflow_key`, `audit_type`, `finding_severity`, `finding_summary`, `audited_at_utc`, `source_envelope_id`, `source_payload_sha256`, `row_sha256` |
| `audit.overview` | `audit_id`, `run_id`, `no_ops`, `missing_tools_count`, `mcp_failures`, `policy_summary`, `classification`, `source_envelope_id`, `row_sha256` |
| `audit.recommendation` | `row_sha256`, `audit_id`, `rec_index`, `run_id`, `summary_sanitized`, `priority`, `source_envelope_id`, `recommendation_ref` |
| `audit.selection` | `selection_id`, `run_id`, `repo_id`, `workflow_key`, `reasons`, `priority`, `status`, `budget_dimension`, `selection_day`, `requested_at_utc`, `collected_audit_id` |

Finding `audit_type` and `finding_severity` are never null; null source values become `unknown`.
Severity is `info`, `warning`, `critical`, or `unknown`. Overview classification is always
`restricted`. `policy_summary` is an object or null; the source did not close its nested keys.
Sanitization still applies to all its content. The API flattening variant `policy_summary_json`
is not a SIEM data field.

Finding, overview, and recommendation require closed `lineage` with exactly those of
`source_envelope_id`, `source_payload_sha256`, and `row_sha256` present in their data allowlist.
Lineage values are nonempty strings. The original receiver allows nulls in corresponding data
fields; this extraction adds no lineage/data equality check that the source never defined.
Selection has no lineage; legacy wire input permits omission or null.

## MCAO activity projection

Only `mcao.audit-envelope.v1` source records map to activity. The source envelope and chain writer
remain owned by Firstmate. The closed SIEM `data` object contains exactly `event`, `category`,
`outcome`, `platform`, `home_id`, `day_key`, `session_id`, `task_id`, `agent`, `actor`, `repo`, `pr`,
`commit`, and `user`. Values are copied unchanged except omitted source `task_id` becomes null.

| Member | Rule |
| --- | --- |
| `event` | Dotted lowercase name, such as `task.dispatched` |
| `category` | `lifecycle`, `delivery`, `status`, `supervision`, or `identity` |
| `outcome` | `success`, `failure`, `rejected`, or `not_applicable` |
| `platform` | Constant `mcao` |
| `home_id` | Source UUIDv4 for the home, not a user identity |
| `day_key` | Source calendar date in the user's timezone, unchanged |
| `session_id` | Nonempty source session identifier |
| `task_id` | Nonempty source task ID, or null |
| `agent` | Closed object with `role`, `harness`, and `model` |
| `actor` | Closed object with `type` and `id` |
| `repo`, `pr`, `commit` | Source repository, PR URL, commit SHA; may be null |
| `user` | Closed object with `id` and `identity_source`; timezone excluded |

Role is `firstmate`, `secondmate`, `ship`, or `scout`. Harness is nonempty; model is nonempty or
null. Actor type is `user`, `agent`, or `system`, and ID is nonempty. For a user actor, `actor.id`
equals `user.id`. User ID has the form `hmac-sha256:<64 lowercase hex characters>`. Identity source
is `github_login`, `git_email`, or `local_account`. Never emit raw user identities.

Only `task_id`, `agent.model`, `repo`, `pr`, and `commit` may be null in activity data.

Activity `lineage` has exactly `event_id`, `seq`, and `prev_hash`. Event ID is the source UUIDv7
and equals the suffix of the top-level event ID. Sequence is a nonnegative integer per home.
Previous hash is null exactly at sequence zero; otherwise it is `sha256:<64 lowercase hex>`.

Chain verification groups events by `data.home_id` and orders by `seq`. The projection drops source
fields, so it cannot reconstruct the original hash input. It carries chain values and does not
recompute them. Source-chain serialization belongs to the Firstmate writer and is separate from
batch canonicalization.

Activity local `day_key` and batch `day_utc` are independent. Fixtures include a local date before
the UTC date. Never convert local day to batch day.

## Privacy and logging

Project through allowlists and sanitize before durable spooling or sending. A JSON Schema cannot
prove text is safe. Never include prompts, messages, tool arguments/results, source payloads,
request/response bodies, credentials, tokens, or signed URLs. Payload hashes do not authorize
logging payload content. Use synthetic examples.

Firstmate's existing sanitization boundary owns activity redaction. This repository contains no
second redaction engine. The four data API projections still need an integration owner for
redaction. HMAC pseudonymization keys and Ed25519 signing keys use separate material.

Operational diagnostics and model traces stay separate from audit events. They must not bypass
privacy rules or act as evidence of durable audit delivery.

## Cloud Logging adapter mapping

Use the whole event as `jsonPayload` and its event ID as `insertId` for best-effort deduplication.
Use `occurred_at_utc` as timestamp; omit timestamp when null to use destination receive time.
Finding severity maps `info` to `INFO`, `warning` to `WARNING`, `critical` to `CRITICAL`, and
`unknown` to `DEFAULT`. All other types use `DEFAULT`, including unsuccessful activities. Their
outcome stays in `data.outcome`.

The original receiver's planned target is `projects/dpe-platform-d/logs/mcao-audit`, resource type
`cloud_run_revision`, bucket/sink `mcao-audit-365d`, region `us-central1`, and 365-day retention.
These are deployment targets, not universal contract settings. Consumers own destination
configuration, resource attribution, IAM, retention, and evidence of actual deployment.
