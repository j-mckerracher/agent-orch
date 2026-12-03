# SIEM audit event format

Status: **format contract only** (DPES-788, parent DPES-735).

Nothing in this document is deployed. The DPES-786 log-ingest endpoint (`POST /v1/ingest/audit-batches`) and its verification layer are in the repository and tested with fakes only. No Cloud Logging writer adapter, producer, mapper, log bucket, sink, IAM binding, or credential exists yet. Values marked *planned* are targets for later work: DPES-785 (mapper) and the Cloud Logging adapter and GCP resources in §7.

## 1. Scope

Derived from the existing data-api audit routes and the sanitized evidence envelope. Each of the four data-api event types maps to one audit-family route, and its fields are exactly that route's wire allowlist. `audit.activity` is the exception: it maps to one MCAO audit envelope record and has no route (§3.1).

| Event type | Source route (PRD §9.8) | Allowlist (`internal/transport/audit_egress.go`) |
|---|---|---|
| `audit.finding` | `GET /v1/audits` | `auditRouteAudits` |
| `audit.overview` | `GET /v1/audit-overview` | `auditRouteOverview` |
| `audit.recommendation` | `GET /v1/audit-recommendations` | `auditRouteRecommendations` |
| `audit.selection` | `GET /v1/audit-selections` | `auditRouteSelections` |
| `audit.activity` | None. Source is an MCAO audit envelope v1 record (`mcao.audit-envelope.v1`). | §3.1 (planned, not in `audit_egress.go`) |

Excluded: `GET /v1/audits/coverage` and `GET /v1/audits/backlog`. These return aggregates or queues, not per-event records.

Not the same as service logs. The Cloud Logging JSON handler in `internal/telemetry` emits application logs. Do not reuse it as the audit event stream.

Other sources of truth:

- `internal/transport/audit.go`: `queryAuditRows`, `unknown` coercion.
- `api/openapi.yaml`: `AuditRow`, `AuditEnvelope`.
- `collector/docs/ARCHITECTURE.md`: source envelope contract (E04-01).
- `collector/src/awopt/warehouse/schema.py`: `curated.fct_audits` DDL.
- `docs/audit-envelope.md` and `docs/audit-envelope.v1.schema.json` in `mc-innersource/motif-hve-multi-agent-orchestrator`: MCAO audit envelope v1 contract (DPES-736). Input to `audit.activity`.

## 2. Destination (planned)

Cloud Logging is the SIEM. No separate security SIEM exists. Splunk and `mcao_audit_v2` are moot and are not targets.

| Setting | Planned value |
|---|---|
| GCP project | `dpe-platform-d` |
| Log ID | `mcao-audit` |
| `logName` | `projects/dpe-platform-d/logs/mcao-audit` |
| Monitored resource type | `cloud_run_revision` |
| Log bucket and sink | `mcao-audit-365d`, `us-central1` |
| Retention | 365 days |
| Writer | data-api runtime service account, role `roles/logging.logWriter` (service account existence unverified, see O-2) |

## 3. Event envelope

One event per source row (one per envelope record for `audit.activity`). Field names match the wire allowlists exactly. Producers must not emit any other key.

```json
{
  "schema": "mcao.siem.event/v1",
  "event_type": "audit.finding",
  "event_id": "audit.finding:a1",
  "occurred_at_utc": "2026-01-03T00:00:00Z",
  "source_route": "GET /v1/audits",
  "lineage": {
    "source_envelope_id": "env-a1",
    "source_payload_sha256": "sha-a1",
    "row_sha256": "row-a1"
  },
  "data": {
    "audit_id": "a1",
    "run_id": "r1",
    "workflow_key": "wf-a",
    "audit_type": "finding",
    "finding_severity": "info",
    "finding_summary": "token [REDACTED] and key [REDACTED]",
    "audited_at_utc": "2026-01-03T00:00:00Z",
    "source_envelope_id": "env-a1",
    "source_payload_sha256": "sha-a1",
    "row_sha256": "row-a1"
  }
}
```

The example is synthetic. Values are adapted from the golden fixture `internal/contracttest/fixtures/golden/audit-egress/audits-base.json`.

Field rules:

- `schema`: fixed string `mcao.siem.event/v1`. Bump on any breaking change.
- `event_type`: one of the types in §1.
- `event_id`: `<event_type>:<key>`, where `<key>` is the source primary key:
  - `audit_id` for `audit.finding` and `audit.overview`.
  - `<audit_id>#<rec_index>` for `audit.recommendation`.
  - `selection_id` for `audit.selection`.
  - Envelope `event_id` for `audit.activity` (§3.1).
  
  Used as the Cloud Logging `insertId` (best-effort dedupe).
- `occurred_at_utc`: RFC 3339, UTC. Source is `audited_at_utc` for `audit.finding`, `requested_at_utc` for `audit.selection`, and the envelope `ts` for `audit.activity`. Null for `audit.overview` and `audit.recommendation`, whose allowlists carry no time anchor (see O-6).
- `source_route`: the route pattern the row was projected through. For `audit.activity`, the envelope schema id `mcao.audit-envelope.v1` (§3.1).
- `lineage`: for the four data-api types, present only where the allowlist carries these fields. `audit.selection` has no lineage. Their lineage references the collector envelope (`envelope_id`, E04-01) and the payload hash. `audit.activity` has its own lineage object (§3.1). Payload bytes never appear.
- `data`: exactly the allowlist of the event's source, in contract order. For the four data-api types that is the route allowlist. For `audit.activity` it is the §3.1 table. Null means unknown, never zero.

Per-type `data` fields (from the allowlists):

- `audit.finding`: `audit_id`, `run_id`, `workflow_key`, `audit_type`, `finding_severity`, `finding_summary`, `audited_at_utc`, `source_envelope_id`, `source_payload_sha256`, `row_sha256`.
- `audit.overview`: `audit_id`, `run_id`, `no_ops`, `missing_tools_count`, `mcp_failures`, `policy_summary` (nested object), `classification` (always `restricted`), `source_envelope_id`, `row_sha256`.
- `audit.recommendation`: `row_sha256`, `audit_id`, `rec_index`, `run_id`, `summary_sanitized`, `priority`, `source_envelope_id`, `recommendation_ref`.
- `audit.selection`: `selection_id`, `run_id`, `repo_id`, `workflow_key`, `reasons`, `priority`, `status`, `budget_dimension`, `selection_day`, `requested_at_utc`, `collected_audit_id`.
- `audit.activity`: see §3.1.

### 3.1 `audit.activity` (envelope activity, planned)

Status: format only. The ingest endpoint does not accept this type at this commit (§7).

Source: one MCAO audit envelope v1 record, `"schema": "mcao.audit-envelope.v1"`, defined in `docs/audit-envelope.md` of `mc-innersource/motif-hve-multi-agent-orchestrator` (DPES-736). One event per record. The envelope `event` member is a dotted lowercase name, such as `task.dispatched`, `task.status`, `task.pr_ready`, `task.merged`, or `task.cleaned_up`.

Adding this type is additive. The four data-api types keep their envelope, allowlists, and meanings, so the schema stays `mcao.siem.event/v1`.

Top-level members:

- `event_type`: `audit.activity`.
- `source_route`: `mcao.audit-envelope.v1`. It names the source contract, not an HTTP route.
- `event_id`: `audit.activity:<envelope event_id>`. The envelope `event_id` is a UUIDv7 unique to its record, so the key is unique per event. It is also the `insertId` (§4).
- `occurred_at_utc`: the envelope `ts`, unchanged. It is never null, because every envelope record carries `ts`. The time is not repeated in `data`.
- `lineage`: the chain fields below.

`lineage` is a closed object with three members:

- `event_id`: the envelope `event_id`.
- `seq`: the envelope `seq`, an integer. Numbering is per home.
- `prev_hash`: the envelope `prev_hash`. Null exactly when `seq` is `0`.

A chain check groups events by `data.home_id` and orders them by `seq`. This type carries the chain values. It does not recompute `prev_hash`, because canonical serialization is the writer's rule (DPES-738, `docs/audit-writer.md` in the same repository). The collector lineage fields (`source_envelope_id`, `source_payload_sha256`, `row_sha256`) do not apply to this type.

`data` maps each envelope member as follows. A listed member is copied unchanged unless the rule says otherwise.

| Envelope member | Maps to | Rule |
|---|---|---|
| `schema` | none | Not copied. The event `schema` is `mcao.siem.event/v1`. |
| `event_id` | `event_id` (suffix), `lineage.event_id` | Copied. |
| `seq` | `lineage.seq` | Copied. |
| `ts` | `occurred_at_utc` | Copied. Not repeated in `data`. |
| `prev_hash` | `lineage.prev_hash` | Copied. Null only when `seq` is `0`. |
| `event` | `data.event` | Copied. |
| `category` | `data.category` | Copied. |
| `outcome` | `data.outcome` | Copied. |
| `platform` | `data.platform` | Copied. Constant `mcao`. |
| `home_id` | `data.home_id` | Copied. A UUIDv4 for the home, not a user identity. |
| `day_key` | `data.day_key` | Copied. Calendar date in the user's timezone. |
| `session_id` | `data.session_id` | Copied. |
| `task_id` | `data.task_id` | Copied. Null when the envelope omits it. |
| `agent` | `data.agent` | Object with `role`, `harness`, and `model` only. `model` may be null. |
| `actor` | `data.actor` | Object with `type` and `id` only. When `type` is `user`, `id` equals `user.id`, so only the pseudonym is emitted. |
| `repo` | `data.repo` | Copied. May be null. |
| `pr` | `data.pr` | Copied. May be null. |
| `commit` | `data.commit` | Copied. May be null. |
| `user.id` | `data.user.id` | Copied. HMAC pseudonym. The raw identity is never emitted. |
| `user.identity_source` | `data.user.identity_source` | Copied. Enum: `github_login`, `git_email`, or `local_account`. |
| `user.timezone` | none | Not emitted. `day_key` carries the date the SIEM needs. |

The `data` allowlist is closed. `agent`, `actor`, and `user` are closed objects with exactly the members above. Projection is fail-closed: a member not in this table is never emitted, including a member a later envelope version adds. A record whose `schema` is not `mcao.audit-envelope.v1` is not projected as this type. Only `task_id`, `agent.model`, `repo`, `pr`, and `commit` may be null in `data`. Null means unknown, never zero.

Synthetic example. All values are made up.

```json
{
  "schema": "mcao.siem.event/v1",
  "event_type": "audit.activity",
  "event_id": "audit.activity:0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f",
  "occurred_at_utc": "2026-01-03T00:00:00.000Z",
  "source_route": "mcao.audit-envelope.v1",
  "lineage": {
    "event_id": "0190a6f0-7c1d-7e2a-9b3c-0a1b2c3d4e5f",
    "seq": 1,
    "prev_hash": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
  },
  "data": {
    "event": "task.dispatched",
    "category": "lifecycle",
    "outcome": "success",
    "platform": "mcao",
    "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
    "day_key": "2026-01-02",
    "session_id": "synthetic-session-1",
    "task_id": "example-task-1",
    "agent": { "role": "firstmate", "harness": "example-harness", "model": null },
    "actor": { "type": "user", "id": "hmac-sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210" },
    "repo": "example-org/example-repo",
    "pr": null,
    "commit": null,
    "user": {
      "id": "hmac-sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210",
      "identity_source": "github_login"
    }
  }
}
```

## 4. Cloud Logging mapping (planned)

| `LogEntry` field | Source |
|---|---|
| `logName` | `projects/dpe-platform-d/logs/mcao-audit` |
| `resource.type` | `cloud_run_revision` |
| `jsonPayload` | the event envelope (§3) |
| `timestamp` | `occurred_at_utc`. Omitted when null, so Cloud Logging stamps receive time. |
| `insertId` | `event_id` |
| `severity` | `audit.finding` only: `info`→INFO, `warning`→WARNING, `critical`→CRITICAL, `unknown`→DEFAULT. Other types: DEFAULT. |

For `audit.activity` (§3.1): `timestamp` is `occurred_at_utc` (the envelope `ts`, never null). `insertId` is `event_id`, `audit.activity:<envelope event_id>`. `severity` is DEFAULT for every outcome. The outcome stays in `data.outcome`.

## 5. Sanitization

- Projection is fail-closed. Only allowlisted keys are emitted, mirroring `enforceAuditFieldAllowlist`. A new warehouse column must not leak into events.
- Never include prompt, message, tool, source, or response bodies, request bodies, credentials, or tokens. Payload is identified by `source_payload_sha256` only.
- Free-text fields (`finding_summary`, `summary_sanitized`, `policy_summary`) are already redacted at API egress (§14.2). The SIEM producer has no API egress in its path, so it must apply equivalent redaction before spooling or sending. For envelope-sourced events (`audit.activity`), the redaction owner is the DPES-737 sanitization boundary, `docs/audit-sanitization.md` in `mc-innersource/motif-hve-multi-agent-orchestrator`. DPES-785 reuses that boundary and writes no second engine. The redaction owner for the four data-api types is open (O-7).
- `audit_type` and `finding_severity` are never null on the wire. A null source value becomes `unknown`.
- Synthetic examples only, in docs and tests.

## 6. Batch and signing (format facts for DPES-786)

```json
{
  "batch_id": "<ulid>",
  "home_id": "<home identifier>",
  "day_utc": "2026-01-03",
  "created_at_utc": "2026-01-03T00:05:00Z",
  "home_key_id": "<HMAC home key id>",
  "batch_signing_key_id": "<Ed25519 key id>",
  "signature": "<Ed25519 signature over canonical batch bytes>",
  "events": []
}
```

- Two separate secrets: the HMAC home key and the Ed25519 batch-signing key. They are never the same key material. Key ids are identifiers, not secrets. The HMAC transport mechanism and the batch canonicalization rule are DPES-786's contract, not defined here.
- `day_utc` uses a UTC day boundary. The daily offline floor is keyed on it.
- Revocation: a revoked key is marked `revoked` with `revoked_at_utc`, `reason`, and `actor`. The record is never deleted. The server rejects new batches signed by a revoked key. Late spooled batches signed by a revoked key go to quarantine.
- Spool: no expiry. A spool segment is deleted only after the data-api confirms every event in it.
- Server retry: engineering proposal for DPES-786, not defined here.

## 7. Compatibility

| Stage | Owner | Input | Output |
|---|---|---|---|
| Source envelope | Collector (E04-01 source envelope, `collector/docs/ARCHITECTURE.md`) | Raw payloads | Envelope with `envelope_id`, `payload_sha256` |
| MCAO audit envelope | Per-home writer (DPES-738, `docs/audit-writer.md` in `mc-innersource/motif-hve-multi-agent-orchestrator`) | Envelope v1 records (DPES-736, `docs/audit-envelope.md` in the same repository) | §3.1 `audit.activity` event |
| Audit routes | Data-api `/v1/audit*` | `curated.fct_audits` and related | Allowlisted rows (§3) |
| Mapper | DPES-785 | §3 event | §4 `LogEntry` |
| Push transport | DPES-786 | §6 batch | `POST /v1/ingest/audit-batches` (in repo, not deployed; Cloud Logging writer adapter *planned*) |

The DPES-736 envelope v1 contract is not in this repository. It is `docs/audit-envelope.md` and `docs/audit-envelope.v1.schema.json` in `mc-innersource/motif-hve-multi-agent-orchestrator`, and §3.1 is projected from it. The four data-api types rely only on the fields the collector envelope references (`envelope_id`, `payload_sha256`), as documented in E04-01.

Verified at this commit: `POST /v1/ingest/audit-batches` is in `api/openapi.yaml` and mounted by `internal/transport`, backed by `internal/ingest` with fake seams only. It is not deployed, and no Cloud Logging writer exists. The endpoint accepts only the four data-api types. An `audit.activity` event in a batch is returned as `rejected` with reason `event_type` and is not written. Accepting it needs ingest changes beyond the current route-keyed rules: a `source_route` value, a lineage check on `event_id`, `seq`, and `prev_hash`, and a time rule that reads the envelope `ts`. That work is follow-up, not part of this change.

## 8. Open owner notes

These are not decided here. Do not treat them as implemented or settled.

- **O-1** Where the ingest credential lives.
- **O-2** Whether the data-api runtime service account exists live.
- **O-3** Org policy on custom log buckets.
- **O-4** Mayo field-level privacy owner.
- **O-5** Machine-key revocation policy, Mayo privacy policy, data residency, and log-source approval.
- **O-6** `occurred_at_utc` for `audit.overview` and `audit.recommendation`. The wire carries no time anchor. Options: keep null (current), or the producer joins the parent `audited_at_utc`. Decision belongs to DPES-785.
- **O-7** Redaction owner for the four data-api types. §5 names the DPES-737 boundary for envelope-sourced events only.
