# Application/cloud audit event v1

This contract implements the owner-approved application/cloud profile decision record in `application-cloud-profile-release-decisions.md`. It defines event structure and conformance semantics only. It does not register a deployed key registry, durable recorder, receiver, retention policy, IAM binding, or production release.

## Wire identity and envelope

- `profile_version`: `motif.audit.application-cloud/v1`.
- JSON Schema ID: `urn:motif:audit-event-contracts:application-cloud-event:v1`.
- Schema path: `schemas/application-cloud/v1/event.schema.json`.
- Event hash: `SHA-256(UTF8("motif.audit.application-cloud/v1\n") || CanonicalJSON(event))`.

Each event is one closed object with exactly these fields: `profile_version`, `event_type`, `category`, `event_id`, `stream_id`, `sequence`, `previous_event_hash`, `operation_id`, `supersedes_event_id`, `occurred_at_utc`, `source_day`, `requester`, `actor`, `producer`, `correlation`, `outcome`, and `detail`. `profile_version` is `motif.audit.application-cloud/v1`. Unknown fields are rejected at the top level, in identity/correlation objects, and in each event-specific `detail` object.

`event_id` identifies one append and is the replay identity. `operation_id` correlates transitions of one business operation; it is not an idempotency key. Distinct transition events MAY share one operation ID, including control accepted/delivered/applied events. Replaying an event ID with identical canonical event content is idempotent. The same event ID with different canonical content conflicts.

`stream_id` identifies one root-task stream, or an explicit server-configured partition for service-only work. `sequence` is a zero-based signed 64-bit nonnegative integer. Sequence zero has a null `previous_event_hash`; each later event contains the lowercase SHA-256 hex digest of the preceding complete event. The event has no self-hash field. Hash input includes the complete event, including its `previous_event_hash`, and the literal LF byte after the profile version.

Canonical JSON follows existing Go encoding/json signing form: recursively sorted object keys, compact UTF-8 JSON, no HTML escaping, and `\\u2028`/`\\u2029` escapes. Event numbers are bounded unsigned integers. Python raw input must pass `decode_raw_event` before canonicalization; it preserves integer values without float conversion and does not claim to canonicalize arbitrary JSON numbers.

The profile accepts only unsigned decimal integer tokens matching `0` or `[1-9][0-9]*`. The strict Python raw-event decoder rejects `-0`, negative integers, fractions, exponent notation, duplicate members, invalid UTF-8, and trailing JSON before constructing integers. These profile-specific checks do not change generic signed-batch-v2 token preservation or legacy v1 decoding.

`occurred_at_utc` is an RFC 3339 timestamp ending in `Z`, with at most nanosecond fractional precision. `source_day` is the calendar date of that timestamp in UTC, not a local or delivery date.

## Identity and trust boundaries

`requester` is either null or `{ "kind": "application-principal", "id": "requester:<key-version>:<64 lowercase hex>" }`. It is null for unauthenticated rejection and service-only work. An accepted authentication event has a requester. No event fabricates an identity to fill a null.

The requester reference is derived from verified gateway claims and a server-configured application namespace:

```text
preimage = UTF8("motif.audit.requester/v1\n")
           || CanonicalJSON({"application": configured_application_namespace,
                             "issuer": verified_issuer,
                             "subject": verified_subject})
requester_id = "requester:" || key_version || ":"
               || lowercase_hex(HMAC_SHA256(pseudonymization_key, preimage))
```

The key version is an opaque public registry label. The raw issuer, subject, token, audience, and claim set never enter an event. The caller cannot choose the application namespace or key. The reference function accepts already-verified values; it does not authenticate JWTs or prove registry membership.

`actor` is the principal performing the action and has one of three closed kinds: `application-principal`, `service`, or `agent`. An application-principal actor has its own pseudonymous requester-shaped ID and MAY equal the initiating `requester`; the two identities are distinct slots and may differ, for example when an authorized administrator acts on another user's task. An agent actor ID is `agent:<run_id>` and therefore binds structurally to the event's run. A service actor uses a bounded `service:<registry-id>` reference. `producer` is a separate required `{ "kind": "service", "id": "service:<registry-id>" }` object for the authenticated emitting service. Actor and producer may map to different trusted records.

JSON Schema and reference semantics validate identity shape and internal correlation only. They do not assert that a service/agent/profile ID is registered, that the producer authenticated as that service, that a different principal actor was authorized to act for the requester/task, or that issuer/application mapping was trusted. Those checks require server-owned registries and authenticated request context downstream. Never infer trust from a structurally valid event.

## Correlation and lineage

`correlation` always contains all keys below. Use explicit null when a value is unavailable or not applicable. Non-null correlation identifiers are canonical lowercase UUIDv7 references generated by trusted application code; external platform names and caller text are not copied into them.

| Key | Meaning and use |
| --- | --- |
| `task_id` | Logical assignment identity, stable through attempts. A child assignment has its own task ID. Null before task creation. |
| `run_id` | Logical execution/thread identity, stable across restart and rollover. |
| `root_run_id` | Root lineage run. Equals `run_id` for a root and is required whenever a run exists. |
| `attempt_id` | One application attempt. A dispatch event MAY carry an allocated attempt ID before worker start. |
| `fence_id` | One write-ownership epoch. Required with `attempt_id` and `execution_id` on worker execution events. |
| `execution_id` | Opaque trusted reference to one concrete platform task/retry execution. It is not the raw platform execution name. |
| `parent_run_id` | Immediate parent of this event's run; null for a root. Parent-side helper events retain their own run ancestry. |
| `child_run_id` | Target child on helper admission/result actions. Null before admission and on child-side events. |
| `tool_invocation_id` | Stable invocation ID on tool and command lifecycle events. |
| `checkpoint_id` | Controller-committed checkpoint/workspace pair ID on commit, restore, and continuation commit. |
| `control_command_id` | Durable steer, queued-message, withdrawal, or cancellation command ID. |
| `publication_id` | Idempotent result-publication operation ID. |

Run-scoped events carry task, run, and root IDs. Root events have `run_id == root_run_id` and null `parent_run_id`. A child event carries its own `run_id`, its immediate `parent_run_id`, and the same `root_run_id` as its parent. `helper.admitted` is the parent-to-child binding; child-side lifecycle events use the child's own run, never the parent's run as their run ID. Parent-side helper actions keep the parent's actual parent pointer. Rejected or pre-admission actions do not invent a child ID.

Worker execution events carry `attempt_id`, `fence_id`, and `execution_id` together. `run.dispatch.*` may carry only a not-yet-started `attempt_id`; fence and execution remain null until `attempt.started`. A retry, takeover, or rollover uses a new attempt ID, fence ID, and execution ID. A later attempt starts only after the prior attempt has a completion observation. An event from a closed attempt cannot be treated as a write from its former owner.

Tool/command, checkpoint, control, and publication IDs are populated only for their applicable catalog rows. `operation_id` is required for admitted/rejected task operations, dispatch operations, continuation operations, helper operations/results, control/cancellation operations, and publication operations. Control `operation_id` is the durable command operation ID. Publication `operation_id` is the publication ID. It remains distinct from `event_id`.

## Outcomes and closed event catalog

Outcome describes the named action, not eventual task success. The profile-wide finite outcome enum is `success`, `failure`, `rejected`, `accepted`, `cancelled`, `unavailable`, and `not_applicable`; each event narrows it as shown. Each detail shape is closed and has only the listed fields. Reason codes and error classes are finite enums in the schema; the detail schemas narrow the applicable reason codes per row.

| Event | Category | Outcome | Required correlation / detail |
| --- | --- | --- | --- |
| `authentication.accepted` | identity | success | Producer; verified requester; `reason_code=identity_verified`. |
| `authentication.rejected` | identity | rejected | Producer; requester null; reason code from authentication rejection enum. |
| `authorization.accepted` | identity | success | Requester/actor when known; target run only when established; closed `action`; `reason_code=policy_allowed`. |
| `authorization.rejected` | identity | rejected | Requester/actor when known; target run only when established; closed `action` and rejection reason. |
| `task.admitted` | admission | accepted | `operation_id`, task/run/root; bounded `resource_profile_id`. |
| `task.rejected` | admission | rejected | `operation_id`, nullable task/run lineage when not allocated; closed rejection reason. |
| `run.dispatch.requested` | lifecycle | accepted | `operation_id`, task/run/root; attempt ID when allocated; empty detail. |
| `run.dispatch.completed` | lifecycle | success or failure | `operation_id`, task/run/root; attempt ID when allocated; duration, reason, nullable error class. |
| `run.dispatch.rejected` | lifecycle | rejected | `operation_id`, task/run/root; closed rejection reason. |
| `attempt.started` | execution | success | Full attempt/fence/execution and run lineage; empty detail. |
| `attempt.completed` | execution | success, failure, cancelled, or unavailable | Full attempt/fence/execution; bounded/null duration and terminal reason. |
| `agent.started` | execution | success | Full attempt/fence/execution; bounded `agent_profile_id`. |
| `agent.completed` | execution | success, failure, cancelled, or unavailable | Full attempt/fence/execution; agent profile, bounded/null duration, terminal reason, nullable error class. |
| `model.completed` | execution | success, failure, cancelled, or unavailable | Full attempt/fence/execution; model ID, bounded/null duration and token counts, terminal reason, nullable error class. |
| `tool.started` | tool | success | Full attempt/fence/execution and `tool_invocation_id`; allowlisted `tool_id`. |
| `tool.completed` | tool | success, failure, cancelled, or unavailable | Full attempt/fence/execution and invocation ID; tool ID, bounded/null duration, exit class, reason, nullable error class. |
| `tool.rejected` | tool | rejected | Full attempt/fence/execution and invocation ID; tool ID and closed rejection reason. |
| `command.started` | tool | success | Full attempt/fence/execution and invocation ID; finite `command_class`, never command text. |
| `command.completed` | tool | success, failure, cancelled, or unavailable | Full attempt/fence/execution and invocation ID; bounded/null duration, exit class, reason, nullable error class. |
| `command.rejected` | tool | rejected | Full attempt/fence/execution and invocation ID; closed rejection reason. |
| `checkpoint.committed` | checkpoint | success | Full attempt/fence/execution and committed `checkpoint_id`; pair versions and SHA-256 digests. |
| `checkpoint.restored` | checkpoint | success | Full attempt/fence/execution and committed `checkpoint_id`; pair versions and SHA-256 digests. |
| `checkpoint.rejected` | checkpoint | rejected | Full attempt/fence/execution, operation ID, null checkpoint ID, closed reason. |
| `continuation.requested` | continuation | accepted | Full attempt/fence/execution and operation ID; empty detail. |
| `continuation.committed` | continuation | success | Full attempt/fence/execution, operation ID, committed checkpoint ID; successor allocation is a separate event. |
| `continuation.rejected` | continuation | rejected | Full attempt/fence/execution, operation ID, closed reason. |
| `helper.requested` | delegation | accepted | Parent run lineage and helper operation ID; no child ID; finite helper class. |
| `helper.admitted` | delegation | success | Parent run lineage, helper operation ID, child ID; finite helper class. |
| `helper.rejected` | delegation | rejected | Parent run lineage and helper operation ID; no child ID; helper class and closed reason. |
| `helper.started` | delegation | success | Child full attempt/fence/execution, immediate parent and root; finite helper class. |
| `helper.completed` | delegation | success, failure, cancelled, or unavailable | Child full attempt/fence/execution, immediate parent and root; helper class, bounded/null duration, terminal reason, nullable error class. |
| `helper.result.applied` | delegation | success | Parent full attempt/fence/execution; admitted child ID and opaque verified `result_id`. |
| `helper.result.rejected` | delegation | rejected | Parent full attempt/fence/execution; admitted child ID, result ID, closed rejection reason. |
| `control.accepted` | control | accepted | Run lineage, control command ID/operation ID; finite command kind. |
| `control.delivered` | control | success | Run lineage, control command ID/operation ID and full attempt/fence/execution; command kind. |
| `control.applied` | control | success | Run lineage, control command ID/operation ID and full attempt/fence/execution; command kind. |
| `control.withdrawn` | control | success | Run lineage, control command ID/operation ID; command kind. |
| `control.rejected` | control | rejected | Run lineage, control command ID/operation ID; command kind and closed reason. |
| `cancellation.requested` | control | accepted | Run lineage and control command ID/operation ID; empty detail. |
| `cancellation.completed` | control | cancelled or unavailable | Run lineage and control command ID/operation ID; confirmed/unavailable termination, bounded/null stopped-descendant count, reason. |
| `result.publication.requested` | delivery | accepted | Run lineage and publication ID/operation ID; empty detail. |
| `result.publication.completed` | delivery | success or failure | Run lineage and publication ID/operation ID; success requires committed result ID/digest. Failure has finite reason/error and null result references before commit; references are paired when a result was committed. |
| `result.publication.rejected` | delivery | rejected | Run lineage and publication ID/operation ID; closed rejection reason. |

The schema's exact row-specific reason enums are the authority. Their finite union is: `identity_verified`, `credentials_missing`, `credentials_invalid`, `issuer_untrusted`, `audience_mismatch`, `token_expired`, `key_unavailable`, `policy_allowed`, `policy_denied`, `target_not_found`, `principal_unauthorized`, `invalid_request`, `resource_limit`, `capacity_unavailable`, `unsupported_profile`, `idempotency_conflict`, `dispatch_completed`, `dispatch_failed`, `attempt_completed`, `attempt_failed`, `agent_completed`, `agent_failed`, `model_completed`, `model_failed`, `tool_completed`, `tool_failed`, `command_completed`, `command_failed`, `checkpoint_completed`, `checkpoint_failed`, `continuation_accepted`, `continuation_failed`, `helper_completed`, `helper_failed`, `result_applied`, `result_rejected`, `control_accepted`, `control_delivered`, `control_applied`, `control_withdrawn`, `control_rejected`, `cancelled`, `execution_unavailable`, `process_unconfirmed`, `publication_completed`, `publication_failed`, and `internal_error`.

The finite `error_class` enum is `authentication`, `authorization`, `capacity`, `dispatch`, `execution`, `model`, `tool`, `command`, `checkpoint`, `continuation`, `helper`, `control`, `cancellation`, `publication`, `transport`, `storage`, and `internal`. On successful outcomes error class is null. Unknown or raw error strings are never included.

## Bounds and privacy

- UUID references are lowercase canonical UUIDv7 text, exactly 36 bytes. Service references are `service:` plus 1–64 lowercase ASCII letters, digits, dot, underscore, or hyphen. Requester key-version labels are 1–32 lowercase ASCII token characters; requester digests are exactly 64 lowercase hex bytes.
- Private HMAC inputs are unchanged UTF-8 strings. Application namespace is 1–256 bytes; verified issuer and subject are each 1–1024 bytes. Inputs are bounded and UTF-8 checked, never normalized, persisted, or included in errors.
- General profile/model/tool/version identifiers are 1–64 lowercase ASCII token bytes. Opaque result references are 1–128 lowercase ASCII token bytes. No free-form text fields exist.
- Canonical event size is at most 32 KiB; raw event JSON is at most 64 KiB. Timestamp text is at most 35 bytes. SHA-256 values are 64 lowercase hex bytes.
- Sequence is `0..2^63-1`. Duration is `0..604800000` milliseconds (seven days) or null when unavailable. Input/output token counts are `0..1000000000` or null when unavailable. Stopped-descendant count is `0..1000` or null when unobserved.
- Every numeric field is an unsigned canonical JSON integer token within its schema bound; floats, NaN, infinities, signed zero, negative values, and exponent/fraction spellings are rejected. Null means not observed or not applicable; it never means zero.
- Detail objects may contain only schema-defined fields. Do not serialize prompts, reasoning, response text, messages, command bodies/arguments, stdout/stderr, source/request/result bodies, logs, raw claims, credentials, tokens, URLs, signed URLs, or arbitrary maps. Result/checkpoint hashes and opaque references do not authorize logging the underlying content.

## Cross-event reference semantics

`conformance/application_cloud_v1.py` separates single-event structure/semantics, ordered stream checks, and replay comparison. These functions are conformance references, not durable persistence or a production recorder.

A stream starts at sequence zero with null previous hash, preserves exact sequence and hash continuity, and uses one stream ID. Hash each complete event with the profile prefix and Go-compatible canonical JSON. Root/child checks build the parent map from `helper.admitted`; every child event retains its immediate parent and root. Parent helper result actions target only an admitted direct child. Run/task identity is stable within a run. Each run's attempt IDs, fences, and execution IDs are unique, and worker events use the active attempt tuple. A new attempt follows completion of the prior attempt.

`fixtures/application-cloud/v1/vectors.json` freezes complete `raw_events[].event`, `invalid_events[].event`, `streams[].events`, `streams[].event_hashes`, and `canonical_hash_vectors[]`. Canonical goldens use `canonical_utf8` and `event_hash`; event-backed entries point to `event_file`, while Unicode and large-integer probes carry `event_json`. The latter are canonicalization probes, not accepted event payloads, because profile text fields are deliberately closed.

An unavailable terminal observation is immutable. A later authoritative observation uses a new event ID and `supersedes_event_id` pointing to the earlier unavailable event. It preserves the same event type, execution correlations, and business `operation_id`, including null when no operation ID exists. The event ID and supersedes link distinguish the observation; operation ID does not. It cannot supersede a success/failure/cancelled event. Both observations remain separate stream entries.

Requester HMAC vectors use synthetic keys and claims only. They prove domain separation across issuer and application namespace, not claim verification, key custody, or registry state. No vector contains real identities or production credentials.
