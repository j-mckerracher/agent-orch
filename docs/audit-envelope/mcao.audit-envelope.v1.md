# Agent-orch audit envelope v1

DPES-736. Repository contract as of 2026-11-16 UTC.

`mcao.audit-envelope.v1` describes source audit records for agent-orch. Its SIEM projection is
`audit.activity` in the released [AEC v1.0.0 event contract](https://github.com/mc-innersource/motif-audit-event-contracts/blob/9f93a59cccde8ec2165e785a0b64a5f03de26713/spec/siem-event-v1.md#mcao-activity-projection).
That release, commit `9f93a59cccde8ec2165e785a0b64a5f03de26713`, owns the wire schema and its closed
`data` and `lineage` objects. This document defines the repository's sources and correlation rules.
It does not change the released wire contract. The repository now pins the
[v2.0.0 release](#contract-release-pin), which leaves that contract byte-identical.

## Fields and provenance

The source schema is [mcao.audit-envelope.v1.schema.json](mcao.audit-envelope.v1.schema.json).
The projection is implemented by `orchestrator_store::audit_envelope::project_session_activity`.
The mapper accepts a recorded `TaskDurableEvent`, its owning `TaskContract`, explicit trusted
context, and explicit writer fields. It creates no identities, IDs, chain hashes, or timestamps.

| Source member | Repository source and rule | SIEM destination |
| --- | --- | --- |
| `schema` | Constant `mcao.audit-envelope.v1` | `source_route`; SIEM `schema` is `mcao.siem.event/v1` |
| `ts` | Writer-supplied original observed event instant, UTC RFC 3339 with exactly three fractional digits and `Z` | `occurred_at_utc`, unchanged |
| `event_id` | Writer-assigned UUIDv7, stable across retries | `lineage.event_id`; top-level `event_id` is `audit.activity:` followed by it |
| `home_id` | Trusted home-private configuration UUIDv4; not a user ID | `data.home_id` |
| `seq` | Writer-assigned nonnegative sequence per home | `lineage.seq` |
| `prev_hash` | Writer-supplied previous source-record hash, null exactly at sequence zero, otherwise `sha256:` plus 64 lowercase hex digits | `lineage.prev_hash` |
| `timezone` | Trusted runtime user's IANA timezone | Used to derive `day_key`; omitted from SIEM |
| `day_key` | Calendar date of `ts` in `timezone`, including daylight-saving rules | `data.day_key`; never substituted with the UTC batch date |
| `event` | `durable_events.kind`, unchanged | `data.event` |
| `category` | Explicit kind mapping below | `data.category` |
| `outcome` | `not_applicable` for the currently mapped lifecycle and manual-release facts | `data.outcome` |
| `platform` | Constant `mcao` | `data.platform` |
| `session_id` | Nonempty `durable_events.session_id` | `data.session_id` |
| `task_id` | `durable_events.task_id`; must equal the supplied contract's `id`; empty becomes null (unknown) | `data.task_id` |
| `agent.role` | Explicit trusted role: firstmate, secondmate, ship, or scout | `data.agent.role` |
| `agent.harness` | Owning `TaskContract.agent`; must be nonempty | `data.agent.harness` |
| `agent.model` | `TaskContract.model_selection.model`, or null when unrecorded; empty strings rejected | `data.agent.model` |
| `actor.type` | Explicit writer-supplied user, agent, or system classification | `data.actor.type` |
| `actor.id` | Explicit nonempty writer-supplied ID; for a user actor, exactly the resolved pseudonymous user ID | `data.actor.id` |
| `repo` | Null in this projection. A local project path is not a repository slug | `data.repo` |
| `pr` | Null in this projection. A local review ref is not a PR URL | `data.pr` |
| `commit` | Null in this projection. Session rows do not record a delivered commit | `data.commit` |
| `user.id` | Trusted identity resolver's `hmac-sha256:` pseudonym with 64 lowercase hex digits | `data.user.id` |
| `user.identity_source` | Trusted resolver's github_login, git_email, or local_account | `data.user.identity_source` |

`durable_events.created_at` is SQLite write time in UTC at whole-second precision. It is not an
original millisecond event instant and is not used as `ts`. A future writer must capture the event
instant at observation and persist it for retries. Projection or read time must never replace it.
The existing journal cannot retroactively supply missing source timestamps, identities, roles, or
chain values. Those omissions remain explicit, rather than being filled with plausible values.

The mapper validates identity, UUID versions, actor equality, chain-field shape, timestamp and
calendar validity, timezone, task ownership, session presence, harness, and model. Unresolved
identity returns `identity_unresolved`; the writer must refuse emission and alert. The mapper
does not resolve identity or decide where that alert is sent. `audit_identity::resolve_local_identity`
supplies the `local_account` pseudonym: an HMAC-SHA256 of the account name under a per-home key
(`local-identity.key` in the private directory) that is created once and never rotated.

## Journal correlation

`SqliteStore::task_events_after(task_id, after_sequence, limit)` makes one SQL query over
`durable_events`, with a task-constrained left join to `delivery_steps`. It returns the task's
ordered journal rows and recorded delivery lineage. Its `sequence` is the store-wide journal
cursor. Other tasks consume positions, so gaps in a task's results do not prove deletion. This
cursor is unrelated to the audit writer's per-home `seq` and must never become that sequence.

| Fact | Recorded correlation source | Projection treatment |
| --- | --- | --- |
| Task | Every row's `task_id` | `data.task_id` when the row can be projected |
| Dispatch attempt | `attempt.created` and `attempt.state_changed` payload `attempt_id`; `session.created` also records `attempt_id` | Retained in task-query payload; no invented SIEM lineage member |
| Session | Row `session_id`; `session.created` and `session.state_changed` payload `session_id` | `data.session_id` |
| Approval | `approval.*` payload `approval_id` | Retained in task-query payload; no invented session or SIEM lineage member |
| Delivery | `delivery.*` payload `step_id` joins `delivery_steps.id` within the same task | `delivery.approval_id`, `delivery.verification_run_id`, `delivery.candidate_sha` on the query result |
| Cancellation recovery | `cancellation.owner_manually_released` row session and payload attempt/session/generation | Session projects; payload remains local correlation evidence |
| Tool call | `tool.call_started` and `tool.call_finished` payload `tool_id` | Retained in the task-query payload; the projection carries `data.session_id`, and a finish carries `data.outcome` |

AEC activity lineage is closed and has exactly `event_id`, `seq`, and `prev_hash`. Attempt,
approval, delivery-step, verification-run, and candidate IDs cannot be inserted into that object.
They remain available through the task query. A delivery candidate SHA is not automatically the
commit executed by an earlier session. Payload contents, review destinations, and local paths are
not copied into audit output.

The recorded-stream integration test drives actual `SqliteStore` task admission, attempt creation,
session lifecycle, approval request/approval, and delivery recording. It then checks the single-query
correlation, pagination, task isolation, and session-to-fixture projection. Trusted and writer inputs
are explicitly synthetic test inputs. This is store integration evidence. It does not exercise the journal chain below.

## Journal hash chain

DPES-738. Migration `0088_audit_hash_chain.sql` chains every `durable_events` row appended
through `append_durable_event`. Each row stores `prev_hash` and `record_hash`, and the
single-row `audit_chain_anchor` table records the boundary and the pinned head. The hash covers
the stored sanitized payload text, never the raw input, and the writer fields `event_id` and
`observed_at` that the SIEM spool projects into each exported event's id and time (canonical form
`mcao.durable_events.chain.v2`). These are store-local journal hashes. They
are not the writer-supplied source `prev_hash` above, and the mapper does not read them.

`SqliteStore::verify_audit_chain` detects sequence gaps, broken links, hash mismatches, and a
removed tail. Each SIEM export cycle runs it and reports a break (see `docs/siem-export.md`).
`SqliteStore::rotate_audit_chain` verifies the whole chain, then deletes rows
through the given sequence and moves the anchor there. Rows written before the migration stay
outside the chain, behind the anchor. The chain is tamper evidence, not tamper proofing: a writer
who can rewrite the database can rewrite the head pin. The head is not signed; signed batches below
sign projected events, not the chain. The canonical
hash form, anchor semantics, and limits are documented in
`crates/orchestrator-store/src/audit_chain.rs`.

## Signed batches

DPES-884. `orchestrator_store::audit_batch` builds and verifies the released AEC
`motif.audit.signed-batch/v2` frame. `build_signed_batch` projects each supplied row with
`project_session_activity`, signs the canonical unsigned frame with Ed25519 (no prehash), and
returns the signed frame as CanonicalJSON. A row the projection refuses fails the whole batch.
`verify_signed_batch` strictly decodes received bytes and checks the closed frame and the
signature with `verify_strict` against one registered key. A pass accepts no event: profile,
producer, and authorization checks stay with the receiver. Key storage, the receiver's key
registry, and delivery are not implemented here. The strict decoder and encoder in
`audit_canonical.rs` match the released reference's CanonicalJSON, which is not RFC 8785.
The frame limits and signing input are owned by the AEC release.

## Kind mapping and refusals

| Journal kind | Category | Current activity support |
| --- | --- | --- |
| `session.created` | lifecycle | Projects its recorded session |
| `session.state_changed` | lifecycle | Projects its recorded session, including the cancellation-confirmation producer |
| `cancellation.owner_manually_released` | supervision | Projects its recorded session; a user actor must use the resolved pseudonym |
| `session.relaunch_requested` | supervision | Projects its recorded session |
| `task.relaunch_requested` | supervision | Task-scoped `mcao.siem.event/v2`, outcome `not_applicable`. Journaled when the newest attempt being retried never spawned a session, so no session can be attached; carries the attempt id. |
| `tool.call_started` | status | Projects its recorded session; outcome `not_applicable` |
| `tool.call_finished` | status | Projects its recorded session; outcome `success` or `failure` from the adapter's flag; refused with `MissingToolSuccess` without one |
| `daemon.health`, `watcher.health`, `tool.call_finished` in `process_audit` | none | Journal only, never projected: these facts have no session. Daemon and watcher rows are written on each state change and once per hour while the state holds. A watcher row's `state` includes `stopped`, written once the landing thread joins cleanly on daemon shutdown; a crash writes no row. Conversation-turn tool rows are described in `tool-activity-coverage.md`. |
| `settings.changed`, `decision_hold.set`, `standing_grant.created`, `standing_grant.revoked`, `standing_grant.deleted` in `process_audit`; `decision_hold.released` in `process_audit` for a proposal hold | none | Journal only, never projected: machine-level posture settings, holds on proposals, and standing grants have no session (DPES-739). Each row names the home's local account as `by` with `actor_kind` `user`. A repeat write of the same value, or a repeat release, revoke or delete, journals nothing. |
| `task.created`, `task.transition`, `workspace.added` | Unassigned | Task-only and not projected: the spool walks past these rows without a record. No reviewed mapping exists yet. |
| `attempt.created`, `attempt.state_changed` | Unassigned | Task-only and not projected: walked past. Attempt identity has no member in the v2 task scope. |
| `approval.requested`, `approval.superseded` | `supervision` | Task-scoped `mcao.siem.event/v2` (`data.scope` `task`), outcome `not_applicable`. `data.user` is the home's trusted requester pseudonym. `actor` is `agent` with the agent identifier when an agent made the request or supersession. A request or supersession filed under the local account's policy is recorded by the daemon, because the journal does not record who initiated it. No raw approver name is emitted. |
| `approval.approved` | `supervision` | Task-scoped `mcao.siem.event/v2` (`data.scope` `task`), outcome `not_applicable`. `data.user` is the home's trusted requester pseudonym. `actor` is `user` with that pseudonym for an approval the daemon's local account decided. Any other approver is recorded by the daemon, and no raw approver name is emitted. |
| `approval.rejected`, `approval.refused` | `supervision` | Task-scoped `mcao.siem.event/v2`, outcome `rejected`. `actor` is `user` with the home's trusted pseudonym for a rejection or refused decision by the local account, and `agent` with the agent identifier for a refused agent. A refusal records its raw actor id and that actor's kind. A refusal journaled before its kind was recorded, and an agent whose id is the local account's name, are recorded by the daemon. Any other actor is recorded by the daemon. |
| `delivery.*`, `review.changes_requested` | Unassigned | Task-only and not projected: walked past. Delivery categories and the `commit` member need their own review. |
| `policy.changed` | `supervision` | Task-scoped `mcao.siem.event/v2` on the replaced task, outcome `not_applicable`. The journal names no policy, so `scope` `policy` is not used and the replacement task is not carried. |
| `task.stalled` | `supervision` | Task-scoped `mcao.siem.event/v2`, outcome `not_applicable`. The dedupe key stays in the journal. |
| `task.force_stop_requested`, `task.force_stop_proved`, `task.force_stop_unconfirmed` | `supervision` | Task-scoped `mcao.siem.event/v2`. Outcome `not_applicable` for the request (journaled before any signal or cloud call), `success` when the service confirms a cloud run is cancelled, and `failure` when termination is unconfirmed. Local process stops are best effort and do not prove termination. The payload carries the proof code, the unconfirmed reason code, and only a recognized cloud state when available. The actor is the home's trusted user pseudonym when that identity is resolved (DPES-940). |
| `decision_hold.set`, `decision_hold.released` on an approval hold | Unassigned | Task-only and not projected: walked past. An approval hold names a task, so its row joins `durable_events`; a proposal hold has no task and goes to `process_audit` instead (DPES-739). |
| Any new session-scoped kind | Unassigned | Refused with `UnmappedKind` until reviewed mapping exists |
| Any new task-only kind | Unassigned | Walked past without a record until reviewed mapping exists |

A task can have multiple attempts and sessions. The mapper must not attach the latest session to a
task-only fact or mint a session ID to make that fact fit the released activity schema. Task-only
facts use the v2 task scope instead, which names the task and carries no session. Missing session
provenance on any other fact still requires a producer change or an authoritative contract decision.

## Compatibility and privacy

Version 1 source readers ignore unknown extension members. Known fields still require their
declared type and semantic validity. The released SIEM projection is a strict allowlist and drops
source-only material. It carries chain values but cannot verify or reconstruct the original source
hash input. Source serialization, source-chain verification and transport remain owned by their
existing contracts; batching and batch signing are described under Signed batches.

The schema accepts nullable repo, PR and commit references for future trusted producers; this
mapper emits null because the selected session facts lack those sources. It never forwards the
raw journal payload. The store sanitizes every `durable_events` payload before the row is written
(`crates/orchestrator-store/src/audit_sanitize.rs`). Only allowlisted keys, such as ids, kinds,
states, counts and hashes, keep their values. Any other string is stored as `<key>_bytes`, its
byte length, and any other value is dropped. The operator's `reason` text is kept with credentials
masked by `orchestrator_diagnostics::redact`. Rows written before this change are not rewritten.
Caller-owned sanitization must still run before durable audit spooling or sending;
schema validation alone does not establish that strings are safe. Never include prompts, messages,
tool inputs/results, credentials, tokens, signed URLs, request bodies, or raw user identities.
Operational diagnostics and traces are not durable audit delivery evidence.

## Verification

Use the vendored v2.0.0 release tree, `docs/audit-envelope/fixtures/aec-v2.0.0`, or an immutable AEC
release checkout. From this repository root:

```sh
cargo test --locked -p orchestrator-store
python docs/audit-envelope/validate_released_v1.py \
  --release docs/audit-envelope/fixtures/aec-v2.0.0 \
  --fixtures docs/audit-envelope/fixtures
```

The release's own conformance suites run over the vendored tree in the `aec-contract` workflow,
with the invocation the release documents (`spec/release-process.md`). Its `requirements-test.txt`
provides the validator dependencies.

The fixture check
validates native positive and negative fixtures, checks rejection on the intended field, and validates
SIEM fixtures with both the released JSON Schema and the release's semantic validator. Each SIEM
fixture must also equal the allowlisted projection of its same-named source fixture. The native
`repo-pr-commit-present` fixture exercises the source schema for future trusted producers; the
current Rust journal mapper intentionally emits null for those references. The Rust test
compares projections of recorded session rows with those SIEM fixtures. The `batches` and
`canonical` fixtures are part of the vendored AEC release; the store's `audit_batch` and
`audit_canonical` tests check signatures and CanonicalJSON against them. Midnight fixtures cross the
local day boundary in America/Chicago; UTC batch-day behavior remains independent.

`cargo test --locked -p orchestrator-store --test audit_envelope_released` checks the vendored
`fixtures/events` corpus (`audit.activity` cases) and the SIEM goldens against
`schemas/v1/event.schema.json`, using the released rejection reasons. `--test audit_contract_v2`
runs every case in the v1 and v2 event corpora and requires its recorded verdict, checks that
signed-batch framing admits exactly the valid `mcao.siem.event/v2` events and still rejects
application/cloud v2 events, and checks the vendored tree against the release manifest.
The `audit_batch` tests check every signing vector, and a unit test signs the released batch with
the vectors' key (Ed25519 seed `0..31`) and requires the released bytes exactly.

## Contract release pin

The repository pins motif-audit-event-contracts `v2.0.0` (source commit
`93705c18140168b73a983dc1bd4e898091c25377`, published 2026-11-27), archive
`motif-audit-contracts-v2.0.0-merged.tar.gz`. `fixtures/aec-v2.0.0.SHA256SUMS` is the release's
`SHA256SUMS-merged` verbatim, and `fixtures/aec-v2.0.0.pin.json` records the tag, commit and archive
digest. `fixtures/aec-v2.0.0` is the extracted archive, byte for byte, and `.gitattributes` keeps
every platform from rewriting it. The `audit_contract_v2` test compares the tree with the
release's `manifest.json`, so any edit or missing file fails CI.

Reproduce the pin with an account that can read the release:

```sh
gh release download v2.0.0 -R mc-innersource/motif-audit-event-contracts \
  -p motif-audit-contracts-v2.0.0-merged.tar.gz -p SHA256SUMS-merged
shasum -a 256 -c SHA256SUMS-merged
mkdir extracted && tar -xzf motif-audit-contracts-v2.0.0-merged.tar.gz -C extracted
diff -r extracted docs/audit-envelope/fixtures/aec-v2.0.0
```

Exporter impact of v2.0.0:

- **Emission gains task-scoped events (DPES-739).** Session-scoped rows still emit
  `mcao.siem.event/v1`. Task-only approval decisions, policy changes and task stalls emit
  `mcao.siem.event/v2` with `scope` `task` in the same `motif.audit.signed-batch/v2` frames. v1 is
  byte-identical in v2.0.0, so the v1 corpus, canonical cases and batch vectors still apply.
- **Chain semantics already hold.** The spool hashes the exact stored canonical bytes of the
  previous entry, with a `sha256:` prefix and no domain prefix, from `seq` 0 with a null `prev_hash`.
  That is the hash input the v2 specification states for both versions.
- **Batch verification admits `mcao.siem.event/v2`.** v2.0.0 registers the profile in signed-batch
  framing, so `audit_batch::verify_signed_batch` and `signing_payload` now accept it and enforce the
  scope presence rules (`session`, `task`, `policy`). Without this change a conformant batch with a
  v2 event fails frame validation. Application/cloud v2 events are still refused, as the release
  states.
- **Producer mapping and adoption (DPES-739).** The release leaves the category of `approval.*`,
  `policy.changed` and `task.stalled` to the producer. This repository uses `supervision`, with
  outcome `rejected` for a rejected or refused approval. Under the reader-first adoption sequence, a
  receiver must accept `mcao.siem.event/v2` before a home runs this build. The spool is one ordered,
  hash-chained stream per home, and the exporter resends stored bytes unchanged. A receiver that
  answers a v2 record with `rejected` or `quarantined`, or refuses the batch, leaves the cursor in
  place, so every later record, including v1 session events, waits behind it. Reverting this release
  does not remove the stored record. Recovery requires a receiver that accepts the queued
  `mcao.siem.event/v2` records. `siem-disarm` does not help, since it leaves the spool and cursor
  untouched, and `quarantine_poison_rows` covers only rows MCAO refuses itself (see
  `docs/siem-export.md`).
