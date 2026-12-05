# DPES-744 sandbox evidence for the audit enablement gate

Status: evidence run complete. One live run met its planned workload. The gate decision is open and held for the captain. No product code changed.

## Results

| Brief item | Result | Evidence |
| --- | --- | --- |
| 1. Lifecycle events enveloped, signed, delivered, visible, chain intact | Met. 600 of 600 events were accepted by receipt and are visible in the Cloud Logging read-back. 78 of 78 forwarded batches were accepted in full, and each signature verifies locally. The hash chain holds across all 599 links. | `all_planned_steps_delivered`, `every_forwarded_batch_accepted_in_full`, `every_forwarded_batch_signature_verifies_locally`, `hash_chain_intact` |
| 1a. In order | Met for sequence order: seq 0 to 599 is contiguous, and each seq carries its planned kind and session. Not met for arrival order: Cloud Logging receive order differs from seq order (see Finding 2). Consumers must order by `lineage.seq`. | `identity_matches_plan_per_seq` passes; `receive_order_monotonic_in_seq` fails |
| 2. Offline then reconnect | Met. A planned 90 second outage answered 9 POSTs with 503 and forwarded none. Events accumulated in the spool, and all 600 were delivered after the outage. No duplicate seq or insertId. The duplicate-receipt path was not exercised (see Limits). | `no_duplicate_seq`, `no_duplicate_insert_id` |
| 3. Replay after restart | Met. The exporter process was killed with SIGKILL during the outage, after 67 receipts (seq 0 to 66). The restarted process resumed at index 168. Its first accepted batch began at seq 67 and had 303 members (seq 67 to 369). | `replay_resumes_at_first_unacknowledged_seq` |
| 4. Refused batch retried per spec | Met. The first POST was answered 429 and not forwarded. The exporter paused and resent the same records 300.02 s later, and the receiver accepted them. The chain continues past the refusal. This exercises retry; the opt-in quarantine was not enabled. | `refused_batch_resent_after_pause_and_accepted` |
| 5. Latency against the five-minute budget | Exporter to receipt, the spec definition: p50 18.4 s, p95 98.0 s, p99 105.2 s, max 305.2 s; 599 of 600 within 300 s. Cloud Logging ingest, the sandbox end point: p50 85.2 s, p95 258.8 s, p99 277.5 s, max 306.8 s; 599 of 600 within 300 s (99.83%). The acceptance criterion (at least 95% within five minutes at ingest) is met. | Latency section |
| 6. Privacy read-back | Met. All 600 stored records were read back. Each has exactly the closed field set and the expected domains. The planted tool-command canary appears in none of them. | `privacy_records_clean`, `canary_absent_from_stored_records` |
| v2 section | Not run. The deployed receiver accepts v1 only until agentic-workflow-data-api PR 114 merges and deploys. The plan check found no v2 rows. The v2 producer is not part of this harness yet (see v2 follow-up). | Plan check: 0 v2 rows |
| Gate decision | Open. Held for the captain. | Open items |

## Open items for the gate review

1. Gate decision, held for the captain.
2. Arrival order at Cloud Logging. The receiver owner must decide whether arrival order is part of the contract. Until then, consumers order by `lineage.seq`.
3. Ingest backlog under replay bursts. Ingest p95 is 258.8 s. Decide whether the gate measures at receipt or at ingest, and whether the receiver write path needs work before Mayo repos come into scope.
4. Task lifecycle rows are not exported. `task.created`, `task.transition`, `attempt.created`, `attempt.state_changed`, `delivery.*` and `review.changes_requested` have no reviewed mapping, so the exported lifecycle is session-level only. The gate has to accept that scope.
5. The v2 follow-up runs after PR 114 deploys. The v2 producer must be built first (see v2 follow-up).
6. Paths not exercised: duplicate receipts and the opt-in quarantine.

## Method

This run reuses the DPES-740 method documented in `docs/siem-export.md` (Sandbox measurement). Planning, the trust record, the recording proxy, the read-only ADC read-back and the analysis are the same tools, with these changes:

- Event set: five journal rows per session, all session-scoped and all projecting to `mcao.siem.event/v1`. They are `session.created` (Spawning), `session.state_changed` (Running), `tool.call_started`, `tool.call_finished` (success) and `session.state_changed` (Exited). The run has 120 sessions and 600 events.
- Producer: the store calls that the daemon's session and tool recorders use (`add_session`, `update_session_state`, `record_tool_call_started`, `record_tool_call_finished`), on a throwaway store per run, through the production exporter (`siem_export::start`). The daemon process and its RPC layer were not started.
- Faults: planned and labelled by the proxy. POST 1 is answered 429 and not forwarded. A 90 second window answers every POST with 503 and Retry-After 10, and forwards nothing. Any other non-200 answer, or a receipt that does not accept every member, stops the run, as in DPES-740.
- Phases end on delivery evidence, not on sleeps. Phase A ends at the first accepted receipt. Phase C ends when all 600 planned events are accepted.
- Signature: each forwarded batch is checked locally with openssl over the canonical unsigned frame. Batch bodies are not kept.
- Chain: `prev_hash` of seq n is recomputed as sha256 over the canonical stored event for seq n minus 1. The canonical form is sorted keys, no whitespace and literal integers, as `siem_spool.rs` hashes it.
- Phases: A seeds the task and appends index 0. B resumes at index 1 and is killed with SIGKILL 30 seconds into the outage. C resumes at the first unjournaled step (index 168), with no seed.

## Run record

| Item | Value |
| --- | --- |
| Run id | `aq-dpes744-20261205195350` |
| Run window (UTC) | 19:54:29 to 20:02:36, 487.2 s |
| Manifest sha256 | `37aa00c003f8af3505d62832a303570f13d547af4efbad95350b1e0a38046e68` |
| Plan check (no I/O) | 600 planned steps; 605 journal rows; 600 projected to v1 (`session.created` 120, `session.state_changed` 240, `tool.call_started` 120, `tool.call_finished` 120); 5 walked past (`task.created` 1, `task.transition` 2, `attempt.created` 1, `attempt.state_changed` 1); 0 v2 rows; 0 refused; batch of 600 events, 539464 bytes, signature verifies |
| Audit cross-check (no I/O) | `audit-qualify` plan, sha256 `d3389d3e05080d9539156a32168b74234597601bead3fac04c575bca8a3268fd`: same trust document id and field set as the manifest |
| Trust record | Create-only, status 200. Document id `627ad0a3d3bb3afecd75f9204dfedf127459b65afeb296d91de7a28077ce9de4`. Valid 19:52:50 to 20:33:50 UTC |
| Exporter build | `ffc04b25` (origin/main at branch cut) |
| Driver binary sha256 | `12fdb30e0a9492df21f708c39b3e99b910eac42ccf060f00da2547002c2b8f1d` |
| Receiver | Pinned sandbox receiver, Cloud Run service us-central1-d-dataapi, project dpe-platform-d, log mcao-audit |
| POST attempts | 88: 78 forwarded (all 200, all accepted in full), 1 refused 429 (planned), 9 refused 503 (planned) |
| Chain head | canonical sha256 of seq 599: `638b47efd743eb3f3a2911c79561bb1b6a89c39b88e503d8f8f7ee385bf6cb75` |

Timeline (UTC):

| Time | Event |
| --- | --- |
| 19:54:29.2 | Proxy listening; phase A starts |
| 19:54:29 | POST 1 answered 429 (planned). The exporter pauses for 300 s |
| 19:59:35.2 | Resend of seq 0 accepted, 300.02 s after the refusal. Phase A ends |
| 19:59:35.3 | Phase B starts |
| 19:59:55.2 | Outage window opens (90 s) |
| 20:00:25.3 | Phase B killed with SIGKILL, with 67 receipts (seq 0 to 66). Phase C starts at index 168 |
| 20:01:25.2 | Outage window closes |
| 20:01:25.7 | First accepted batch after restart: seq 67 to 369, 303 members |
| 20:02:36.4 | All 600 receipts recorded. Phase C ends and the proxy stops |

Read-back: four successive Cloud Logging reads returned 392, 424, 575 and then 600 entries for the run prefix. The request-log POST entries number 78, matching the forwarded POSTs.

## Figures

Latency, by the append time of each event:

| Segment | n | Receipt p50 / p95 / max (s) | Ingest p50 / p95 / max (s) |
| --- | --- | --- | --- |
| Before outage | 68 | 2.3 / 10.3 / 305.2 | 13.2 / 40.6 / 306.8 |
| During outage | 300 | 61.5 / 101.9 / 106.4 | 88.1 / 217.5 / 255.7 |
| After outage | 232 | 1.3 / 16.5 / 19.6 | 151.9 / 272.8 / 291.6 |
| All events | 600 | 18.4 / 98.0 / 305.2 | 85.2 / 258.8 / 306.8 |

Receipt to ingest gap (Cloud Logging receive time minus receipt, all 600): p50 30.7 s, p95 257.6 s, max 287.2 s, min minus 9.3 s. A few entries reached Cloud Logging before the exporter recorded the receipt.

Receiver processing time, from the proxy's upstream times and the Cloud Run request log: a 2 to 3 member POST takes about 0.75 s at the proxy (about 0.25 s at the receiver). The 54 member POST took 3.7 s at the proxy (3.0 s at the receiver). The 303 member replay POST took 16.1 s at the proxy (15.2 s at the receiver).

Clock: the sender clock is offset from Google by a median of minus 273.6 ms. The per-POST error bound is 2476 ms, set by one slow first POST (5.2 s round trip). The receipt figures do not use the offset.

## Findings

1. Cloud Logging ingest lagged receipts after the replay burst. Events appended after the outage were receipted with a median of 1.3 s, but reached Cloud Logging with a median of 151.9 s. The lag cleared gradually across the four reads.
2. Arrival order at Cloud Logging is not seq order. 295 of 599 adjacent pairs arrived out of seq order, the largest by 251.5 s. 249 of those inversions are inside a single POST. The exporter sends each batch in seq order, and the chain is intact in seq order. The reordering happens after the exporter, in the receiver's logging path or in Cloud Logging ingestion. The receiver is outside this repository.
3. Receiver cost scales with batch size. About 50 ms per member, from the 303 and 54 member POSTs. Exporter batches are capped at 500 members, so a full batch is an estimated 25 s at the receiver.
4. The refused batch is the only event over five minutes. Seq 0 was receipted at 305.2 s and reached Cloud Logging at 306.8 s, as the 429 pause predicts. The other 599 events met the budget.
5. Task lifecycle rows do not reach the SIEM. Of the 605 journal rows in the plan, 600 are session-scoped and projected. The five task-level rows were walked past, because those kinds have no reviewed mapping.
6. No product defect was found. The exporter behaved to spec in every phase: the 429 pause, the 503 retries, the replay after SIGKILL, and the chain. Two harness defects were found in rehearsal only and fixed in the scratch tooling before the live run: rehearsal phases initially ended on fixed sleeps (changed to end on delivery evidence for the live run), and the rehearsal proxy's upstream timeout (25 s) was shorter than the exporter's request timeout (30 s) (raised to 45 s for the live run). Neither is a product change, so this PR has no code commit.

## Rehearsals (harness validation, not evidence)

- `aq-dpes744-rehearsal-20261205191635`, 100 events, loopback. It failed on the fixed-sleep defect in phase C, which is fixed.
- `aq-dpes744-rehearsal-20261205194447`, 600 events, loopback, with a fake receiver that performs the same openssl signature check. All checks passed. Replay resumed at seq 53, and the refused batch was resent after 300.01 s. It sent nothing to Google Cloud.

## Commands

The live run used these commands in order. `<expected principal>` is the ADC principal. `<driver>` is the built driver. `<receiver>` is the pinned sandbox receiver URL. The scratch tools live in the firstmate task data directory, not in this repository.

```sh
# 1. Build the driver from the branch head (scratch example, removed after the build)
CARGO_TARGET_DIR=$HOME/cargo-target/motif-mcao cargo build -p orchestrator-store --example siem_sandbox_latency

# 2. Plan: keys, siem-export.json and manifest (prints the manifest sha256)
AQ_BUILD=ffc04b25 python3 tools/make_run.py runs/live live 18744 <receiver> 600 300 <expected principal> <driver>

# 3. Plan-mode check of the planned event set (no I/O)
<driver> plan <run_id> 600 <home_id> <user_id> <scratch dir>/store > runs/live/plan-check.json

# 4. Cross-check with audit-qualify, plan mode only (no I/O)
audit-qualify -mode plan -event-type audit.activity -run-id <run_id> -run-start-utc <UTC> -expected-principal <expected principal> -receiver-auth none -key-lifetime 40m

# 5. Trust record: dry run, then the one create-only write
python3 tools/create_trust_doc.py runs/live/manifest.json <manifest sha256> --dry-run
python3 tools/create_trust_doc.py runs/live/manifest.json <manifest sha256>

# 6. Live run: proxy, then phases A, B (killed) and C
python3 tools/orchestrate.py runs/live <driver> 18744 <receiver> 600 300 runs/live/public.pem

# 7. Read-back with read-only ADC reads; run again if entries are still indexing
python3 tools/read_logs.py runs/live <run_id>

# 8. Figures and checks
python3 tools/analyze.py runs/live 300
```

Rehearsals run the same planner, orchestrator and analysis against a loopback fake receiver: `python3 tools/rehearsal.sh <name> <events>`.

## v2 follow-up (not run)

Precondition: agentic-workflow-data-api PR 114 is merged and deployed, and the deployed receiver accepts v2 batches. Until then, a v2 record stored by the receiver would block the ordered chain, so no v2 record may be produced.

The exact command is not yet defined, because the harness has no v2 producer. The approval, policy and stall rows need a producer before the follow-up can run:

- `approval.requested` and `approval.approved`: `request_approval` and `approve_approval`.
- `policy.changed`: `replace_tasks` with `journal_policy_change`.
- `task.stalled`: a wake record with `stalled_task_id`.

Building that producer is the first step of the follow-up.

Expected results once it runs:

- Plan check, no I/O: the v2 rows project to `mcao.siem.event/v2` with `data.scope` set to `task`, carry `task_id` and no `session_id`, and the batch verifies. No v1 row is produced for these kinds.
- Live: every v2 batch is accepted with receipts. The read-back shows the records with `data.scope` set to `task`. The chain continues across the v1 to v2 boundary.
- Stop condition: if the receiver answers a v2 batch with a non-200 answer, or with a receipt that does not accept every member, the proxy stops the run. Do not retry; investigate first.

## Limits

- The daemon process and its RPC layer were not started, and no agent session ran. The events come from the store calls that the daemon's recorders make.
- The receiver's signature verification is authoritative. The local openssl check uses the same canonical frame as the rehearsal receiver; it does not replace the receiver's check.
- Duplicate receipts were not exercised. No forwarded batch was in flight when the process was killed, because the outage forwarded nothing.
- The opt-in quarantine path was not enabled.
- Cloud Logging reads are rate limited. One read returned HTTP 429 and was retried after a wait. The figures use the final read only.
- The sender clock offset has a per-POST error bound of 2476 ms, from one slow first POST. The receipt figures do not use the offset.

## Record location

The scratch material is kept outside this repository, as DPES-740 did. The firstmate task data directory `DPES-744_sandbox-evidence` holds the manifests, plan checks, proxy records, reduced read-back files, analysis JSON, the timeline and the tool hashes. The private signing seeds were deleted after the run.
