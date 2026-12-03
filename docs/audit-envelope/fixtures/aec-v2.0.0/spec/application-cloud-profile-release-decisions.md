# Application/cloud audit release decisions

**Status: owner-approved profile design.** The owner approved these concrete choices on 2026-11-11, America/Boise, for registered-schema and conformance implementation. This approval does not authorize deployment, establish deployed key/identity configuration, or publish a release. The merged [candidate](https://github.com/mc-innersource/motif-audit-event-contracts/blob/43755708e99486a380f33cd05ec7a78d4b4c7b89/spec/application-cloud-profile-candidate.md) remains historical provisional evidence. This decision record changes no existing v1 canonical bytes or fixtures.

In practical terms, this proposal keeps user identity pseudonymous, links root/child/attempt events across restarts, assigns ordering to a durable trusted recorder, and distinguishes receiver storage from final destination delivery. Existing integrations retain their v1 format.

## Approved design

Implement the approved choices below as one coherent profile. The implementation must register schemas, define the closed event catalog and semantic validators, add positive/negative and signature vectors, and produce an immutable release candidate. A green documentation check does not approve these choices. The approved immutable contract release precedes accepting-reader implementation. Deployed reader proof gates producer enablement, not creation of the contract artifact; this preserves the board dependency from A0-02 to A1-04.

| Decision | Recommendation | Reason |
| --- | --- | --- |
| Event wire identity | Use `motif.audit.application-cloud/v1` as the production `profile_version`. Register JSON Schema ID `urn:motif:audit-event-contracts:application-cloud-event:v1` in a new versioned schema path. | Distinguishes this profile from the extracted `mcao.siem.event/v1` and the unpublished fixture label. |
| Signed batch identity | Define a new `motif.audit.signed-batch/v2` profile and JSON Schema ID `urn:motif:audit-event-contracts:signed-batch:v2`. Preserve signed-batch-v1 for current consumers. | General applications/services must not invent a Firstmate home or reinterpret v1 home/key bindings. |
| First release | Prepare repository release `v1.0.0` containing legacy v1 artifacts and the approved new profiles, with a source commit and SHA-256 artifact checksums. | A repository release version is distinct from its contained wire versions. No producer fetches a moving branch. |
| Requester | Use a domain-separated HMAC-SHA-256 reference derived from verified application identity and an application namespace. | Same subject under different issuers or applications must not collapse; raw OIDC claims do not enter audit records. |
| Actor and producer | Keep distinct allowlisted kinds and opaque registry references. An agent actor is bound to its logical run; a service producer is bound to its authenticated emission path. | Requesting user, acting agent/service and emitting service have different authority. |
| Attempt cardinality | One application attempt owns one write fence and one concrete platform task/retry invocation. A retry, crash takeover or planned rollover allocates a new attempt and fence. | Makes stale-writer rejection and recovery boundaries explicit. |
| Sequence authority | Use a trusted durable recorder outside workers' model/checkpoint state. For Firstmate, the controller/audit recorder owns a transactional event ledger and delivery outbox. | Checkpoint rollback and ephemeral process loss must not reuse event IDs or stream positions. |
| Stream scope | One stream per root logical task across its controller, agent and helper events. Non-agent services use an explicit server-configured partition. | Preserves lineage continuity without requiring one global stream for all applications. |
| Hash input | `SHA-256(UTF8("motif.audit.application-cloud/v1\n") + CanonicalJSON(event))`; include sequence and previous hash, but no current-event hash field. | Domain separation and an unambiguous, non-self-referential input. Existing canonicalization rules and v1 signing vectors stay unchanged. |
| Source calendar | For this new profile, derive `source_day` from the event occurrence timestamp in UTC. Batch `day_utc` derives from batch creation in UTC. | Removes an unspecified timezone choice while retaining delayed-delivery distinction. Legacy v1 source-calendar meaning stays intact. |
| Keys | Separate requester-pseudonymization and Ed25519 signing keys, held by trusted services, with an authenticated key registry and explicit validity/revocation policy. | Neither model processes nor untrusted input select keys or signing authority. |
| Adoption | Readers accept both applicable old formats and the new registered formats before producers emit the new profile. | A valid outer frame or fake-backed receiver test is insufficient. |

In the hash formula, `+` means concatenation of byte strings, not numeric addition.

The identifiers and first release version above are approved design assignments. Register and verify them in the implementation and immutable artifact; this decision record alone does not claim a release or deployed reader exists.

## Requester, actor and producer

The trusted gateway verifies application issuer, subject, audience and expiry. The server, not task text or caller-supplied forwarding headers, selects the application namespace and maps the verified identity to authorization policy.

Proposed requester derivation:

```text
preimage = UTF8("motif.audit.requester/v1\n")
           || CanonicalJSON({"application": configured_application_namespace,
                             "issuer": verified_issuer,
                             "subject": verified_subject})
requester_id = "requester:" || pseudonymization_key_version || ":"
               || lowercase_hex(HMAC_SHA256(pseudonymization_key, preimage))
```

The preimage and raw identity claims are not persisted in audit events, diagnostic logs, model-visible state or artifacts. Key-version labels are opaque public registry identifiers, not secrets. Rotation creates a different reference; a separately authorized identity service may maintain any required continuity mapping outside the audit payload. This proposal does not grant access to such a mapping.

`requester` is the initiating application principal when one is known. It is null for unauthenticated rejections and service-only work; a nullable rejection never invents an authenticated user. `actor` is the principal performing the audited action: application principal, service, or agent. Actor may equal requester when that user performs the action. Agent actors bind to server-owned run identity; a child cannot claim a parent, sibling or unrelated actor. `producer` identifies the authenticated emitting service, not a caller-selected owner label. Namespace registries belong to the application/receiver configuration, with synthetic values only in public conformance fixtures.

Proposed identity objects retain separate `kind` and `id` fields. Production kinds are closed: requester `application-principal`; actor `application-principal`, `service`, or `agent`; producer `service`. Opaque service/agent references must map to trusted records. They must not contain email, display name, raw provider subject, repository/task text or credential material.

## Correlation and lifecycle invariants

Every event carries the same closed correlation object with explicit nullable keys. Requiredness below is checked by event type, not left to an agent to infer.

| Field | Proposed meaning and requiredness |
| --- | --- |
| `task_id` | Logical assignment identity, stable through its attempts. Each separately admitted child assignment has its own task identity. Required after task creation; null for rejection before any task identity has been allocated. |
| `run_id` | Logical executable run, stable through restart/rollover; graph thread identity equals this value. Required for run-scoped events. |
| `root_run_id` | Root of the admitted lineage; equals `run_id` for the root. Required whenever a run exists. This is a proposed addition beyond the candidate. |
| `attempt_id` | One application execution attempt, allocated durably before it can write. Required for attempt/agent/model/tool/checkpoint/continuation execution events. |
| `fence_id` | Ownership epoch authorizing writes for that attempt. Required with `attempt_id` for worker-execution events; never a model-supplied value. |
| `execution_id` | Opaque trusted reference to the platform execution, task index and task-retry invocation. Required for worker-execution events; a Cloud Run parent execution name alone does not distinguish retries. |
| `parent_run_id` | Immediate parent of the event's run; null for a root. Parent-side helper actions retain the parent run's own ancestry, rather than using this field for the targeted child. |
| `child_run_id` | Target child for parent-side helper actions. Null before child admission and on unrelated events; a non-null child must belong to the acting parent. Child-side lifecycle events use the child's own run identity and its actual parent pointer. |
| `tool_invocation_id` | Stable invocation identity for tool or command lifecycle events and associated model-visible results. Required for those events. |
| `checkpoint_id` | Identity of the controller-committed SQLite/workspace recovery pair. Required for commit/restore/continuation-commit events. A proposed pair that never committed must not use a committed identity. |
| `control_command_id` | Durable command identity for steer, queued follow-up, withdrawal and cancellation requests/receipts. Required on those events. This is a proposed addition beyond the candidate. |
| `publication_id` | Idempotent result-publication operation identity. Required for publication events. This is a proposed addition beyond the candidate. |

All non-null correlation IDs are bounded opaque identifiers, UUIDv7 where allocated by the application protocol; they are not external identifiers copied from task input. Platform names remain in protected state behind `execution_id`. A concrete schema change must define exact lexical constraints and validate the trusted mapping separately.

A planned handoff closes the old attempt before the successor writes. The task/run/root identities, child ledger, accepted control IDs and cumulative charges survive. A new attempt has a new fence and concrete execution reference. Parent continuation keeps children; final cancellation stops the applicable descendants. The contract records these facts but does not itself stop a process or prove the deployed boundary.

## Closed event catalog proposal

Outcome describes the named action, never the eventual success of a whole task unless that is the named action. For example, a successful start event means that start occurred, not that the task completed. Allowed outcomes are `success`, `failure`, `rejected`, `accepted`, `cancelled`, `unavailable`, and `not_applicable`; each row narrows that set.

`R` below means run correlation including task/root/parent semantics. `A` adds attempt, fence and execution. Required action-specific IDs are named explicitly. Identity rejected before a task exists may use null task/run correlation.

| Proposed event names | Category | Allowed outcomes | Required correlation or detail |
| --- | --- | --- | --- |
| `authentication.accepted`, `authentication.rejected` | `identity` | `success`, `rejected` respectively | Producer; verified requester only on acceptance; closed reason code. No token or raw claims. |
| `authorization.accepted`, `authorization.rejected` | `identity` | `success`, `rejected` respectively | Trusted requester/actor when known; target run when authorized lookup has established it; action and reason enums. |
| `task.admitted`, `task.rejected` | `admission` | `accepted`, `rejected` respectively | Logical operation identity; task/run/root on admission, but nullable on rejection before allocation; bounded resource-profile ID or reason code. |
| `run.dispatch.requested`, `run.dispatch.completed`, `run.dispatch.rejected` | `lifecycle` | `accepted`; `success` or `failure`; `rejected` | R; durable dispatch operation ID; allocated attempt when available. |
| `attempt.started`, `attempt.completed` | `execution` | `success`; `success`, `failure`, `cancelled`, or `unavailable` | A; terminal reason and bounded duration on completion. |
| `agent.started`, `agent.completed` | `execution` | `success`; `success`, `failure`, `cancelled`, or `unavailable` | A; approved agent/profile ID and terminal reason. No prompt, reasoning or response. |
| `model.completed` | `execution` | `success`, `failure`, `cancelled`, `unavailable` | A; approved model ID, bounded duration and nullable token-usage counts/error-class enum. No conversation content. |
| `tool.started`, `tool.completed`, `tool.rejected` | `tool` | `success`; `success`, `failure`, `cancelled`, or `unavailable`; `rejected` | A and tool invocation ID; allowlisted tool ID and bounded duration/exit classification. |
| `command.started`, `command.completed`, `command.rejected` | `tool` | `success`; `success`, `failure`, `cancelled`, or `unavailable`; `rejected` | A and invocation ID; no command body, arguments, stdout or stderr. |
| `checkpoint.committed`, `checkpoint.restored` | `checkpoint` | `success` | A and committed checkpoint-pair ID; immutable version/digest references from trusted state. |
| `checkpoint.rejected` | `checkpoint` | `rejected` | A; operation ID and closed reason. No invented committed pair ID. |
| `continuation.requested`, `continuation.committed`, `continuation.rejected` | `continuation` | `accepted`, `success`, `rejected` respectively | A; committed checkpoint-pair ID on commit; successor allocation recorded separately. |
| `helper.requested`, `helper.admitted`, `helper.rejected` | `delegation` | `accepted`, `success`, `rejected` respectively | Parent R and stable helper operation ID; child ID only after admission. Preserve the acting parent's own parent pointer; do not fabricate a child ID on refusal. |
| `helper.started`, `helper.completed` | `delegation` | `success`; `success`, `failure`, `cancelled`, or `unavailable` | Child A with immediate parent and root; no copied child report/body. |
| `helper.result.applied`, `helper.result.rejected` | `delegation` | `success`, `rejected` respectively | Parent A, child ID and verified result identity; explicit application decision. |
| `control.accepted`, `control.delivered`, `control.applied`, `control.withdrawn`, `control.rejected` | `control` | `accepted`; `success`; `success`; `success`; `rejected` | R and command ID, closed kind (`steer`, `queue_message`, `withdraw_message`, `cancel`); A on delivery/application. No message body. |
| `cancellation.requested`, `cancellation.completed` | `control` | `accepted`; `cancelled` or `unavailable` | R and command ID; completion only after trusted process/descendant reconciliation. |
| `result.publication.requested`, `result.publication.completed`, `result.publication.rejected` | `delivery` | `accepted`; `success` or `failure`; `rejected` | R and publication ID; immutable result reference/digest when committed; no signed URL. |

The concrete catalog must assign closed detail schemas and byte/number limits per row. The fields above are the recommended allowed detail set, not permission to serialize arbitrary object dictionaries. Unknown fields are rejected before persistence/export. Durations and token counts are bounded nonnegative integers; unavailable values are null rather than fabricated zeroes. Refusal reason and error-class enumerations require a finite registry in the implementation PR.

Interrupted work with no trustworthy completion gets an explicit `unavailable` completion observation during reconciliation. It never fabricates an exit code, successful result, acknowledgement or model usage. Idempotent reconciliation reuses the same logical observation identity. If authoritative completion evidence arrives later, append a new linked observation with its own event ID; never rewrite the unavailable event or deduplicate both observations under one operation ID.

## Durable ordering and replay

The trusted recorder allocates event ID, stream ID and sequence, binds the trusted actor/correlation context, and persists canonical event bytes with delivery work atomically. For Firstmate, admission/control state changes and their mandatory audit outbox entries share the appropriate durable transaction; no signing service or network delivery runs inside that transaction.

Each lifecycle transition has its own stable event identity. For example, accepted, delivered and applied observations share a control command ID but have three distinct event IDs. Scope append idempotency to that event/transition identity, not the entire command or dispatch operation. An append retry with the same event identity and same approved content returns the already committed event, sequence and hash. Changed content under the same identity conflicts. A worker restore cannot rewind this ledger. A stream starts at zero with null previous hash; later positions increment by one and reference the domain-separated hash of the preceding complete event. Cross-attempt and parent/helper vectors must retain continuity in the same root stream.

A missing sequence is an explicit incident/gap record requiring reconciliation, not permission to renumber or drop history. The recorder, durable outbox and receiver maintain separate persisted/attempted/acknowledged positions. Advance acknowledgement only from the receiver's agreed per-event durable receipts. HTTP 200, duplicate Cloud Logging insert IDs, quarantine and stdout are not acknowledgements.

## New signed batch profile and key ownership

Proposed v2 framing has closed fields `schema`, `batch_id`, `signing_principal_id`, `day_utc`, `created_at_utc`, `signing_key_id`, `signature`, and `events`. The `schema` is `motif.audit.signed-batch/v2`. `signing_principal_id` identifies the authenticated trusted recorder/signing service and is bound by the key registry; it need not equal each event's producer. It replaces neither v1's home identity nor its key meanings: v1 remains a separate supported format.

Use the existing canonicalization rules, remove only the top-level signature member before signing, and preserve event array order and number-token rules. For v2, reject duplicate JSON member names at every nesting level, invalid UTF-8, unpaired Unicode surrogates, duplicate event IDs within one batch, invalid JSON number tokens, and trailing content before canonicalization or signature verification. Decode exactly one object and preserve valid numeric token spelling; do not use a float round trip. Keep the 4 MiB body limit and 1,000-event ceiling as explicit v2 limits. Add independent v2 vectors because the frame's fields and wire ID change its signed bytes. These stricter v2 input rules do not claim to tighten the legacy v1 decoder. Validate each event against its own registered profile, plus actor/producer authorization and cross-field rules. An outer-frame pass alone never accepts an event.

Pseudonymization keys and signing keys have separate principals and access grants. Models cannot read either. Receiver key lookup uses an authenticated registry with explicit signing-principal bindings and validity/revocation metadata; caller-provided arbitrary key URLs are forbidden. Rotation preserves verifiability of retained records under the approved registry policy. Revoked keys cannot authorize newly accepted batches. Previously durable receipts remain attributable without silently reclassifying a new submission as accepted. The security/privacy review must approve concrete registry ownership, key lifecycle and retention configuration before deployment.

## V2 receipt and acknowledgement decision

Define receipt schema ID `urn:motif:audit-event-contracts:signed-batch-receipt:v2` with closed fields `schema`, `batch_id`, `batch_sha256`, `receipt_sha256`, and `results`. Its wire `schema` is `motif.audit.signed-batch-receipt/v2`. `batch_sha256` is lowercase-hex SHA-256 of the exact canonical unsigned batch used for signature verification, binding the reply to content rather than the batch ID alone. Results have the same order and length as the submitted event array, with closed fields `event_id`, `result`, and an optional finite machine-readable `reason`; no field values or raw payload excerpts appear in reasons.

Bind `(signing_principal_id, batch_id)` durably to one canonical unsigned batch digest. Reusing that batch identity with changed content is a batch conflict; it must not be accepted as an idempotent retry.

Use result states `accepted`, `duplicate`, `quarantined`, `rejected`, and `retryable`. Receipt hash is lowercase-hex SHA-256 of canonical JSON containing only `schema`, `batch_id`, `batch_sha256`, and `results`. The hash is a content checksum, not a server signature; the client must also authenticate the server/channel. A checksum alone is not authority.

`accepted` means the receiver committed the validated event and its destination-delivery outbox durably and atomically. `duplicate` means the same event ID and canonical content already have that durable commitment. A changed event under an existing ID is `rejected` with `event_id_conflict`. Neither accepted nor duplicate claims that Cloud Logging or another destination has already received the event. The receiver owns replay until destination acknowledgement, tracks a separate delivery cursor, and exposes backlog/gap/latency health.

The producer advances its receiver-acknowledged cursor only for correctly bound accepted/duplicate results. It retains rejected, quarantined and retryable records for explicit recovery. Any retryable result returns HTTP 503 and a bounded retry hint; HTTP 200 alone never advances an event cursor. A key-revocation quarantine is never converted into durable acceptance or destination delivery by a transport success.

## Reader-first release evidence

1. Approve this decision record and implement registered closed schemas/catalogs and semantic validation with synthetic positive, negative, canonical/hash and signature fixtures. Preserve every old v1 golden byte unchanged.
2. Build a deterministic release artifact from an immutable source commit, include a file/content manifest and SHA-256 checksums, and verify it independently. A provisional document never becomes released merely because it appears in an archive.
3. Implement accepting readers for the new event and batch profiles while retaining applicable v1 support. Pin the exact artifact/version/checksum in validators, production ingest wiring and key registry configuration.
4. Verify authenticated signed ingest, per-event durable receipts, replay/conflict/quarantine behavior, actual destination delivery and privacy/retention/IAM on the deployed reader.
5. Only then enable producers pinned to the same approved release. The first Deep Agents SDK invocation requires the durable writer, shared sanitization and event adapter; no audit-later interim path.

A0-02 cannot finish on this proposal alone. It must have the approved profile registration and immutable artifact. Application/receiver acceptance and deployed evidence remain their own board tasks; this record does not claim they happened or open any production gate.
