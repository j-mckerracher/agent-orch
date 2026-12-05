# DPES-744 v2 follow-up: sandbox evidence for the v2 acceptance proof

Status: live run 1 complete. All 60 `mcao.siem.event/v2` events were receipted by the deployed sandbox receiver, and all 60 are visible in the Cloud Logging read-back. Twelve of thirteen integrity checks pass. The failing check is arrival order at Cloud Logging, a receiver-side finding reported below, not a product defect. The gate decision is open and held for the captain. No product code changed.

## Results

| Brief item | Result | Evidence |
| --- | --- | --- |
| 1. The deployed receiver accepts v2 | Met. 27 of 27 forwarded batches were accepted in full, and all 60 events were receipted. | `every_forwarded_batch_accepted_in_full` |
| 2. Entries visible in Cloud Logging | Met. The read-back returned 60 of 60 entries and 27 of 27 request-log POSTs. The first read, taken before ingest settled, returned 52 of 60. The second read, about 2.5 minutes later, returned all 60. | read-back, second read |
| 3. Records are the v2 task scope | Met. 60 records, all `mcao.siem.event/v2` with `data.scope` `task` and no session id. Kind counts match the plan (Run record). | `identity_matches_plan_per_seq`, `privacy_records_clean` |
| 4. Hash chain | Met in sequence order. seq 0 to 59 are contiguous, and all 59 links verify. This stream carries only v2 events, so the v1 to v2 boundary was not exercised (Method). | `hash_chain_intact` |
| 5. Arrival order at Cloud Logging | Not met (finding 1). 29 of 59 adjacent pairs arrived out of seq order. 19 of those inversions fall inside one POST, and the largest is 10.1 s. Consumers must order by `lineage.seq`. | `receive_order_monotonic_in_seq` (fails) |
| 6. Refused batch | Met. POST 1 was answered 429 and not forwarded. The same records were resent 300.03 s later and accepted. This is retry per spec, not quarantine. | `refused_batch_resent_after_pause_and_accepted` |
| 7. Outage and replay | Met. The nine POSTs answered 503 carried seq 50 to 59, and none was forwarded. The process was killed with SIGKILL 50 s after phase B started, with seq 50 to 59 unacknowledged. Phase C resumed at seq 50, directly after the last acknowledged seq 49. | `replay_resumes_at_first_unacknowledged_seq` |
| 8. Ingest latency against the five-minute budget | 59 of 60 events within 300 s (98.3%), which meets the DPES-744 criterion of at least 95%. The one over budget is seq 0 at 305.9 s, the planned 429 pause. p50 6.0 s, p95 102.8 s. | Figures |
| 9. Invalid v2 batch quarantined | Not exercised live. The exporter cannot produce an invalid v2 batch safely, and quarantine is opt-in and was not enabled. The released invalid-batch and tampered-batch vectors are covered by the receiver tests in agentic-workflow-data-api PR 114. | PR 114 Testing section |
| Privacy read-back | Met. All 60 records pass the closed key set, the schema, the kinds, the domains and the actor rules. The canary placed in approval parameters has zero stored hits. | `canary_absent_from_stored_records` |
| Gate decision | Open. Held for the captain. | Open items |

## Run record

| Item | Value |
| --- | --- |
| Run id | `aq-dpes744v2-20261205222005` |
| Run window (UTC) | 22:20:45.9 to 22:27:40.0, 414.1 s |
| Home id (new chain) | `55685560-4718-4025-93af-5ca850134642` |
| Manifest sha256 | `3e23a9a8383074911a29d8c7a2fa51079a2d98a637da059a27b0d9f2c6d0705b` |
| Plan check (no I/O) | 60 planned rows. 107 journal rows, of which 47 are walked past (`task.created` 21, `task.transition` 26). 60 rows project to `mcao.siem.event/v2`: `approval.requested` 20, `approval.approved` 10, `approval.superseded` 5, `approval.refused` 10, `approval.rejected` 5, `policy.changed` 5, `task.stalled` 5. 0 rows project to v1 and 0 are refused. 20 per-task batches, all verify. |
| Cross-check (audit-qualify, plan mode, no I/O) | Plan sha256 `3914868d0b5e60c61313c9177f4edf5dc6707fda67b8dff2b7e92cd15af74db2`. Its planned trust document id is the one the manifest writes. |
| Trust record | Create-only, HTTP 200. Document id `999f3f084b6b3f4f6707816ade8a4e0777e82561d7889468ac67ce689e3b76e8`. Allowed profiles `mcao.siem.event/v2` only. Valid 22:19:05Z to 23:00:05Z. |
| Exporter build | `ffc04b25` (origin/main). This branch changes no crate or app code. |
| Driver binary sha256 | `4b4b76fa4e4bcb1dd90517bd3b7fcaba9adac5765feaff4c60ddab14efe192b9` |
| Receiver | `us-central1-d-dataapi` in `dpe-platform-d`, log `mcao-audit`. Revision `us-central1-d-dataapi-00069-nuv`, image `dataapi` tag `d389191073434e82dcdabbef8d3a49c15d95c156` (PR 114 merge `d389191073`), 100% traffic. Checked with read-only `gcloud run services describe` before the run. |
| POST attempts | 37: 27 forwarded (all 200, all accepted in full), 1 planned 429, 9 planned 503 |
| Chain head | canonical sha256 of seq 59: `51c38a677eee822162b8e696e010e57a34dda5928b658fd1df475ab57f0cec79` |

Timeline (UTC):

| Time | Event |
| --- | --- |
| 22:20:45.9 | Proxy listening. Phase A starts. POST 1 is answered 429 (planned) and not forwarded. |
| 22:25:47.5 | Phase A ends: seq 0 was resent after the pause and accepted (resend gap 300.03 s). |
| 22:25:47.6 | Phase B starts at seq 1. The outage is planned from 22:26:07.6 to 22:27:37.6. |
| 22:26:07.6 | Outage window opens. Every POST is answered 503 with Retry-After 10 (planned). |
| 22:26:37.6 | Phase B killed with SIGKILL, 50 s after it started. seq 50 to 59 are unacknowledged. |
| 22:26:37.6 | Phase C starts at journaled row 60 (no new appends) and replays the spool. |
| 22:27:37.6 | Outage window closes. |
| 22:27:40.0 | All 60 receipts recorded. Phase C ends, and the proxy stops. No stop record was written. |

## Figures

Ingest latency is Cloud Logging receive time minus append time, corrected by the sender clock offset. The offset is -200.8 ms, with a per-POST error bound of 365.6 ms.

| Segment | n | p50 (s) | p95 (s) | max (s) |
| --- | --- | --- | --- | --- |
| Before outage | 52 | 5.5 | 100.5 | 305.9 |
| During outage | 8 | 100.3 | 106.5 | 106.5 |
| All delivered | 60 | 6.0 | 102.8 | 305.9 |

Within 300 s: 59 of 60 (98.3%). Members per accepted POST: min 1, median 2, max 10.

## Findings

These are reported separately from the gate decision.

1. **Arrival order at Cloud Logging (receiver side, outside this repository).** 29 of 59 adjacent pairs arrived out of seq order. 19 of the 29 are inside a single POST, and the largest inversion is 10.1 s. The chain is intact in seq order. This is the same behaviour as DPES-744 v1 (Finding 2 in the v1 report). Whether arrival order is part of the contract is for the receiver owner to decide. Until then, consumers order by `lineage.seq`.
2. **Approval attribution (gate-relevant).** Only decisions by the daemon's local account are recorded as `user`. In this run, decisions by the approvers `user-1` and `reviewer-1` are recorded as `system` with the id `mcao-daemon`, so the stored record cannot show who approved. The projection never emits a raw approver name, by design. The v2 spec allows `actor.type` `user` only with `actor.id` equal to `user.id`, so only the local account can be attributed. Agent-requested and agent-refused rows carry `agent` with the agent id. The gate must decide whether daemon attribution is acceptable for allowlisted approvers, or whether each approver needs a pseudonym. Either choice is a product change, and none was made here.
3. **Category and outcome of task-scope rows.** The mapping on main is `supervision` with `not_applicable` for requests, approvals, superseding, policy changes and stalls, and `supervision` with `rejected` for rejections and refusals. The v2 spec leaves this mapping to the producer and asks for review by its owner. The gate should review it.
4. **Scope of exported kinds.** The seven v2 kinds are exported. The other task-level rows in the plan (`task.created` 21, `task.transition` 26) are walked past, as they were in v1 (Finding 5 in the v1 report).
5. **No exporter, projection or stream defect found.** Every phase behaved to spec: the 429 pause, the 503 retries, the SIGKILL replay, the chain and the privacy rules.

## Open items for the gate review

1. Gate decision: held for the captain.
2. Arrival order at Cloud Logging (finding 1). The receiver owner decides whether it is part of the contract.
3. Approval attribution (finding 2). The captain decides whether daemon attribution is acceptable for allowlisted approvers.
4. Review of the category and outcome mapping for the v2 task kinds (finding 3).
5. Scope of exported kinds (finding 4). The gate must accept that the other task-level rows are not exported.
6. Not exercised live: the v1 to v2 boundary on one chain, duplicate receipts, the opt-in quarantine, and an invalid v2 batch.

## Method

- **Producer.** The store calls that the daemon's approval, policy and stall paths make, run on a throwaway store per run and sent through the production exporter (`siem_export::start`). The daemon process and its RPC layer were not started, and no agent session ran. Each 12-row cycle does this: a delivery request for task f1 by an agent, then an approval by the user (approved); a second request for f1 with a changed commit, which supersedes the first (`approval.superseded`); an agent rejection of the second request (refused); a delivery request for task f2 by an agent, an approval by an outsider (refused), and a rejection by the user (rejected); a policy-change request by the user, approved by the reviewer; a replacement of a not-started source task (`policy.changed`); and a wake record that stalls task f1 (`task.stalled`). Five cycles give 60 rows. The approval parameters carry a canary that the projection never exports.
- **Stream.** The run uses a new home id, which is a new chain for `data.home_id`, and carries only v2 events. The data-API format document states that a stream carries one profile version (section 6.1). This run reads that rule as applying to its stream and keeps the stream v2-only. The v1 to v2 boundary on one chain was therefore not exercised.
- **Key.** A new create-only trust record lists `mcao.siem.event/v2` only. The format document requires a signing key to list the profile before it can sign v2 activity. No producer or actor registry changed, and there were no IAM, Terraform, bucket or sink changes.
- **Planned faults, labelled by the proxy.** POST 1 is answered 429 and not forwarded, so the exporter pauses 300 s and resends. From phase B plus 20 s, a 90 s window answers every POST with 503 and Retry-After 10, and forwards nothing. Phase B is killed with SIGKILL 30 s into that window, and phase C restarts from the spool.
- **Bounds.** 60 events (limit 200), 37 POST attempts (limit 60) and a 414 s run (limit 1200 s). The stop rule, which ends the run on any unplanned non-200 or receipt not accepted in full, did not fire.
- **Pacing.** Rows are appended every 400 ms. The exporter sends pending records at once and sleeps `IDLE_POLL`, 5 s, when nothing is pending, so each POST carries the rows of the preceding interval. In the first rehearsal, at 200 ms, every row was acknowledged before the outage, which left nothing to replay. At 400 ms, rows appended during the outage stayed unacknowledged at the kill.
- **Read-back.** Read-only ADC reads, with the DPES-744 checks adapted to v2: the closed key set with `scope` in place of `session_id`, the schema `mcao.siem.event/v2`, the seven kinds, `category` `supervision`, the outcomes `rejected` and `not_applicable`, the task prefix, and the actor rules. The rules are `agent` with the agent id, `system` with `mcao-daemon`, and `user` only with `actor.id` equal to `user.id`. The ADC token was never printed or saved.

## Commands

The live run used these commands in order. `<…>` values are in the run record above. The scratch tools live in the firstmate task data directory, not in this repository.

```sh
# 0. Receiver, read-only, before the run
gcloud run services describe us-central1-d-dataapi --project dpe-platform-d --region us-central1

# 1. Driver, built from a scratch example out of tree, then removed from the worktree
CARGO_TARGET_DIR=$HOME/cargo-target/motif-mcao cargo build -p orchestrator-store --example siem_sandbox_v2

# 2. Rehearsals against the loopback fake receiver (no network): rehearsal_v2.sh <name> 60

# 3. Plan: manifest, keys and siem-export.json (prints the manifest sha256)
AQ_BUILD=ffc04b25 python3 tools/make_run.py runs/live live 18744 <receiver> 60 400 <expected principal> <driver>

# 4. Plan-mode check of the planned set (no I/O)
<driver> plan <run_id> 60 <home_id> <user_id> <scratch>/plan-store > runs/live/plan-check.json

# 5. Cross-check, plan mode (no I/O)
audit-qualify -mode plan -event-type audit.activity -run-id <run_id> -run-start-utc <UTC> -expected-principal <principal> -receiver-auth none -key-lifetime 40m

# 6. Trust record: dry run, then the one create-only write
python3 tools/create_trust_doc.py runs/live/manifest.json <manifest sha256> --dry-run
python3 tools/create_trust_doc.py runs/live/manifest.json <manifest sha256>

# 7. Live run: proxy, then phases A, B (killed) and C
python3 tools/orchestrate.py runs/live <driver> 18744 <receiver> 60 400 runs/live/public.pem

# 8. Read-back with read-only ADC reads, repeated until all entries are indexed
python3 tools/read_logs.py runs/live <run_id>

# 9. Figures and checks
python3 tools/analyze.py runs/live 300
```

Analysis exited 4, which means one integrity check failed. That check is `receive_order_monotonic_in_seq` (finding 1). The other twelve pass.

## Rehearsals (harness validation, not evidence)

Both rehearsals used the loopback fake receiver and sent nothing to Google Cloud.

- `aq-dpes744v2-rehearsal-20261205220340`, 200 ms. All 60 were delivered and the chain held, but the replay was not exercised, because every row was acknowledged before the outage. The privacy check rejected the agent-typed rows, because the first version of the rule required `system` for every row. Both were harness defects, fixed in the scratch tooling. Neither is a product change.
- `aq-dpes744v2-rehearsal-20261205221207`, 400 ms. Every check passed. The replay resumed at seq 41, directly after the last acknowledged seq 40. Nine outage POSTs were answered 503. Privacy was clean.

## Limits

- The daemon process and its RPC layer were not started, and no agent session ran. The events come from the store calls the daemon's recorders make.
- The receiver's signature verification is authoritative. The local openssl check uses the same canonical frame, and it does not replace the receiver's check.
- Duplicate receipts, the opt-in quarantine and an invalid v2 batch were not exercised.
- The sender clock offset carries a per-POST error bound of 365.6 ms. The figures use the median offset.
- The first Cloud Logging read was taken before ingest settled. The figures use the second, complete read.

## Record location

The scratch material is kept outside this repository, in the firstmate task data directory `DPES-744_v2-followup`. It holds the manifests, the plan checks, the proxy records (no batch bodies), the reduced read-back files, the analysis JSON, the timeline and the tool hashes. The private signing seeds were deleted after the run.
