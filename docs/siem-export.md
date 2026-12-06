# SIEM export

MCAO can export its audit events to a SIEM receiver. Export is off by default. Session-scoped events are projected into `mcao.siem.event/v1` records; task-only approval decisions, policy changes and task stalls are projected into `mcao.siem.event/v2` records with `data.scope` `task` (see [Audit envelope v1](audit-envelope/mcao.audit-envelope.v1.md)). Both are held in a durable local spool and sent in signed `motif.audit.signed-batch/v2` batches. If the receiver is down, the records stay in the spool and are resent in order.

## Turn it on

Create `siem-export.json` in the data directory. Without the file, or with `"enabled": false`, MCAO reads no key and opens no connection. A disabled file needs no other field.

```json
{
  "enabled": true,
  "endpoint": "https://ingest.example.com/v1/ingest/audit-batches",
  "signing_principal_id": "firstmate-prod",
  "signing_key_id": "ed25519-2026-1",
  "key_path": "/path/to/siem-signing.key",
  "home": {
    "home_id": "6f1c2a4e-9b3d-4c5e-8f60-718293a4b5c6",
    "timezone": "UTC",
    "user_id": "hmac-sha256:<64 lowercase hex>",
    "identity_source": "github_login",
    "role": "firstmate"
  }
}
```

| Field | Meaning |
| --- | --- |
| `enabled` | `true` to export. Default `false`. |
| `required` | `true` holds pull request delivery until the spool is armed and writable. Default `false`. See [Required sink](#required-sink). |
| `quarantine_poison_rows` | `true` sets aside a journal row that cannot be projected and exports the rows after it. Default `false`. See [Stalls are deliberate](#stalls-are-deliberate). |
| `endpoint` | Receiver URL. `https`, or `http` only to `127.0.0.1`, `localhost`, or `[::1]`. No user name or password in the URL. |
| `signing_principal_id`, `signing_key_id` | Written into each batch header so the receiver can pick the verification key. `signing_key_id` is 1 to 256 ASCII characters, starting with a letter or digit, then letters, digits, or `.` `_` `:` `/` `-`; any other value stops export from starting, before a record is stamped with it. Each spool record also keeps the `signing_key_id` that was configured when it was written. See [Rotate the signing key](#rotate-the-signing-key). |
| `key_path` | File holding the base64 of a 32-byte Ed25519 seed. The file holds the key; the config never does. |
| `home` | Trusted context for each record: home ID, timezone, resolved user identity and its source, and the agent role. The journal records none of these. |

An unknown field is an error. The error names the line, never a value.

The key file must be owner-only (mode `0600` on macOS and Linux). A file readable by group or others is refused and export does not start.

## Rotate the signing key

Each record in the spool carries the `signing_key_id` that was configured when the exporter wrote it. A batch is signed only with the key whose ID its records carry, so a record is never signed under a key ID it was not written under.

- **Rotation with an empty spool:** change `signing_key_id` and `key_path` together and restart. Records written from then on carry the new key ID.
- **Rotation with records still in the spool:** the exporter refuses to sign them under the new key. It logs a `siem_export` `signing_stopped` error that names the first spool record, sends nothing, and the export worker exits. The spool stays armed (this is not `siem-disarm`), so audit rotation still refuses to drop journal rows the spool has not projected. The configuration is read once at start, so changing it has no effect until the daemon restarts. To recover, put the previous `signing_key_id` and `key_path` back and restart the daemon. The exporter drains every record written under that key ID, in order, and stops at the first record written under another one. Then set the new key ID and `key_path` and restart.
- **Activity while a rotation waits:** while the newest record in the spool was written under another key ID than the one configured, the exporter projects no new journal rows, in either projection mode, so a spool never holds `[old, new, old]` runs that would take one restart per run to drain. The unprojected rows stay in the journal, and the armed spool still stops audit rotation from dropping them. They are spooled once the spool drains or its newest record carries the configured key ID: with the old key ID restored they join the old run, and after the switch they carry the new key ID.
- **Spools from before the key ID was recorded:** their records have no key ID. The exporter gives each of them the `signing_key_id` it starts with, once, and marks each as assumed (`siem_spool.signing_key_assumed`), because the key ID is a guess about what was configured when the record was written, not a record of it. At that start it logs a `siem_export` `signing_key_assumed` warning with the count (`rows`), the spool `seq` range (`first_seq`, `last_seq`), and the assumed `signing_key_id`. A rotation that happened before that start is invisible, and the assumed records are signed under the key ID the exporter then held. Rotate the key only after such a spool has drained if those records must be signed under the key that was configured when they were written.

## What happens when delivery fails

- **Network error, timeout, or HTTP 5xx:** the records stay in the spool. MCAO retries after the `Retry-After` value, clamped to 1 to 120 seconds, or after 30 seconds when the receiver gives none. A 503 can therefore never hold a batch for more than 2 minutes.
- **HTTP 4xx (including 429), a redirect, or a receipt MCAO refuses:** MCAO pauses export for 5 minutes, logs the reason, and then resends the same records. Redirects are never followed, so a receiver cannot move a batch to another host. A receipt is accepted only when it carries a valid checksum, names the batch, and reports `accepted` or `duplicate` for every record in order, with no reason and no other member on those results. Anything else, such as `retryable`, `quarantined`, or `rejected`, leaves the cursor where it was.
- **Idle:** with nothing to send, MCAO checks again every 5 seconds.

Each attempt gets a new batch ID. The receiver recognises a resent record by its event ID.

## Stalls are deliberate

Export fails closed and keeps strict order, so one bad item blocks everything after it, but never the records before it:

- A journal row that cannot be projected (for example, a stored task contract with an empty agent) or whose task row is missing stops projection at that row. Rows before it stay spooled and are still delivered and acknowledged, in order. Nothing at or after the refused row is spooled or sent. The refusal is logged and retried every 5 minutes until the row can be projected.
- A record the receiver answers with `quarantined` or `rejected` is resent every 5 minutes.
- A record larger than one signed batch body (4 MiB, the contract's limit) cannot be sent, and it is never split. Export pauses at it, logs `paused` with the record's `seq`, and retries every 5 minutes.

### Quarantine a poison row (opt in)

Set `"quarantine_poison_rows": true` to stop one bad row from blocking export. A row MCAO refuses for its own content (a missing event ID or timestamp, a stored contract that does not project, a missing or unreadable task row) is copied into the `siem_quarantine` table with the refusal reason, and export carries on with the next row. MCAO logs an `siem_export` `row_quarantined` error with the journal sequence, the event kind, and the reason.

- **The receiver never sees a quarantined row.** Spool `seq` and the hash chain stay contiguous, so the receiver cannot detect the gap. `siem_quarantine` is the only record that the row was skipped. Check it, and tell your SIEM team, when you turn this on.
- **The row is kept.** The table holds the journal payload. A quarantined row is never retried or resent. Reading it back is `SqliteStore::siem_quarantined`.
- **Rotation is blocked at a quarantined row.** Audit rotation refuses to drop a quarantined journal row, so the audit chain keeps covering it and an edit to it is detected. Rotating through that sequence or a later one fails, and a command to release a quarantined row is a follow-up. `siem_quarantine` itself is outside the audit chain.
- **A store failure is not quarantined.** A failed read or write stops export at that row, because the same row may project on the next run.
- **Off by default.** Without the setting the stall above applies, and nothing is skipped.

## Local audit chain check

The exporter verifies the local audit chain over `durable_events` (`SqliteStore::verify_audit_chain`) before it projects or sends, on the first cycle and then at most once every 60 seconds (or on the next cycle after a 5-minute pause). The check covers every record after the rotation anchor and the pinned head. A record that was edited or deleted since it was written, including one that was already exported, is a finding on the next verification.

| Change to the local journal | Finding |
| --- | --- |
| A record's payload, `event_id`, or `observed_at` is edited | `audit record hash mismatch at sequence N`, or `audit chain link broken at sequence N` when the stored link was edited |
| A record in the middle of the chain is deleted | `audit chain gap: expected sequence N, found M` |
| The newest records are deleted | `audit chain ends at sequence N, head is pinned at M` |

Rotation (`rotate_audit_chain`) keeps the check meaningful. It verifies the chain before it removes anything and pins the last removed record's hash as the anchor, so the retained records are still checked against that boundary. An edit or a deleted record after a rotation is reported the same way. A tampered chain cannot be rotated: rotation refuses it until the chain verifies. Rows at or below the anchor are never read, so rows removed by an earlier rotation are not rechecked.

- **Where you see it:** the daemon logs an `siem_export` `audit_chain_broken` error with the first break's reason immediately after verification, before projection or delivery runs. It logs once when the finding appears or changes, not on every check, and logs `audit_chain_recovered` if the chain verifies again. Once the exporter starts, logs are the only place the finding is surfaced, because the running exporter owns itself and nothing can call `Exporter::audit_chain_finding` on it. That method serves code that drives an `Exporter` directly, such as tests. The log line and the finding carry sequence numbers only, never payload values.
- **Export carries on.** A finding does not stop projection or delivery. Processing continues for subsequent rows, though edits made after projection are not replayed into the spool, rows deleted before projection cannot be delivered, and malformed edits may still be refused or quarantined. Treat a finding as a reason to compare the receiver's copy with the local journal. Holding export on a finding, and a command to accept a broken chain so it can be rotated, are follow-ups.
- **A failed check is an error, not a pass.** If the store cannot be read, the cycle fails like any other store failure, is logged as `paused`, and is retried after 5 minutes.
- **Cost:** each verification re-reads and re-hashes the whole retained chain, so rotating the chain keeps it short. In the daemon loop, full rechecks are paced to at most once every 60 seconds so backlog catch-up and 5-second idle polls do not re-hash the entire journal on every batch or tick. The cost per scan has not been measured at large journal sizes.
- **Limit:** this is tamper evidence, not tamper proofing. A writer who can rewrite the database can rewrite the head pin and every hash after an edit, and the check cannot see that. See `crates/orchestrator-store/src/audit_chain.rs`.

## Audit rotation and export

Once export has started, audit rotation refuses to drop journal rows the spool has not yet projected. To prune the journal after export was turned off or paused, either set `"enabled": true` again and let the exporter run until the journal is projected, then rotate, or disarm export.

## Disarm export

`agent-orch siem-disarm` clears the armed flag, so audit rotation may drop journal rows again. Records in the spool, the cursors, and the chain head are untouched, so arming again later resumes the same chain.

```sh
agent-orch siem-disarm
```

- **Rows not yet projected:** the command refuses and leaves export armed, and the error gives the row count. There is no override. Re-enable export with `"enabled": true` and let the exporter project the journal, then run the command again.
- **Rows added after the disarm:** while the spool is disarmed, rotation may drop rows the exporter has not projected. Export them by starting the daemon with export enabled before you rotate.
- **Already disarmed:** the command reports it and changes nothing, so it is safe to repeat.
- **Daemon running:** the command takes the data-directory lock like the other commands, so it refuses while a daemon or another command owns the store. Stop the daemon first.
- **Arms again on start:** the exporter arms the spool each time the daemon starts with `"enabled": true`. To keep export off, set `"enabled": false` in `siem-export.json`.
- **Required sink:** with `"required": true` and `"enabled": true`, a disarmed spool holds pull requests (`NotArmed`) until the daemon starts again. See [Required sink](#required-sink).

Dropping unexported rows is not supported. Recording an accepted loss, with its journal range visible to the receiver, is a follow-up.

## Required sink

With `"enabled": true` and `"required": true`, MCAO refuses to open a pull request until the spool is armed and the store accepts a write. The refusal reason is `audit_sink_unavailable`, and MCAO tries again after 30 seconds. The check reads no remote, so a receiver outage never holds a pull request: records wait in the spool as they do now.

- **Armed:** the exporter sets the flag when it starts. The daemon starts the exporter only at start-up, so turning export on in a running daemon holds pull requests (`NotArmed`) until the daemon restarts. Only `agent-orch siem-disarm` clears the flag, so it shows that export has started on this home, not that the export thread is running now.
- **Unknown configuration:** a file that cannot be read or parsed holds pull requests, whatever `required` says. So does a file that repeats `enabled`, or has an `enabled` that is not a boolean, or, while `enabled` is `true`, a `required` that is repeated or not a boolean. The daemon refuses to start on those files, so this applies only to an edit made while it runs.
- **Disabled file:** never holds a pull request. A disabled file with an invalid `required` still starts the daemon.
- **Landing pass:** while a required sink is held, the pull request worker settles no receipt, reads no host, and refuses each eligible candidate with `audit_sink_unavailable` before any remote read. A granted pull request is refused at the gate before any push.

## Delivery latency

Delivery latency runs from the append of an audit event (its `observed_at`) to the first receipt that accepts the record (`accepted` or `duplicate`). A batch the receiver refuses delivers nothing, so its records keep waiting and the wait counts. A percentile covers delivered events only, so read it with the undelivered count.

The two local figures come from one exporter on two receiver behaviours, not from two exporter behaviours:

| Run | Receiver | p50 | p95 | Max | What the events waited for |
| --- | --- | --- | --- | --- | --- |
| Accept path, 600 events in 34 batches | accepts every batch on the first try | 2.6 s | 4.9 s | 5.2 s | the idle poll (`IDLE_POLL`, 5 s) |
| Back-off, 582 events (earlier run) | first batch refused with a long `Retry-After`, clamped to 120 s (reconstructed) | not recorded | 114 s | 120 s | one 120 s back-off |

- **Accept path.** An empty spool sends nothing and waits `IDLE_POLL`, so each event waits for the next poll. That wait is spread evenly over 0 to 5 s: p50 near 2.5 s, p95 near 4.75 s, maximum near 5 s. The measured figures sit 0.1 to 0.2 s above that, most likely the time one send takes (signing, HTTP, receipt check, store write). The fake clock does not model send time.
- **Back-off.** A 503 with a `Retry-After` of 120 s or more waits 120 s (`MAX_RETRY_SECONDS`). Every event appended during the wait is delivered when it ends, so the waits spread evenly over 0 to 120 s: p95 near 114 s, maximum 120 s. The earlier run did not record its receiver script or arrival times. This is the reconstruction that matches its figures.
- **Batch size** sets neither figure. `BATCH_EVENTS` caps a batch at 500 records. The accept-path batches held about 17 events each because the poll sets their size. A backlog above 500 costs one more send right after the first, with no extra wait.
- **Clock.** Both figures use the host clock for the append time. The earlier fake receiver ran on the same host, so it carries no skew. A sandbox figure must end at the SIEM's ingest time, not at the receipt, and skew between the two hosts adds to every sample.

`delivery_latency_on_a_healthy_receiver_is_the_idle_poll_wait`, `a_120_second_back_off_holds_every_event_that_arrives_during_it` and `three_back_offs_push_half_of_a_steady_stream_past_the_five_minute_budget` in `crates/orchestrator-store/tests/siem_export.rs` run the real exporter against the fake receiver on a simulated clock, at stated arrival rates.

The five-minute budget is the design's delivery target ([decisions](design/siem-export-decisions.md)). Two consecutive 503s with the maximum hint delay a batch 240 s; a third delays it 360 s, past the budget. A 4xx or 429 pauses export for 300 s, so the events in the refused batch reach the SIEM 300 s or more after they were appended.

Not measured offline: SIEM ingest lag, the network round trip to a real endpoint, clock skew, and the chain check's cost at large journal sizes. The sandbox runs are in the next section. The complete 600-event run is recorded there.

## Sandbox measurement

Acceptance for DPES-740 AC1: at least 95% of audit events reach the SIEM within five minutes, measured in the sandbox.

Result: met. The second run (aq-dpes740-p95-202612051823) delivered all 600 synthetic `audit.activity` events to Cloud Logging, and all 600 arrived within 300 s of append. A first run stopped at its 40-batch bound after 178 events. Its stop record is kept below.

| Figure | Value (second run, complete) |
| --- | --- |
| Events appended, delivered to Cloud Logging | 600, 600 |
| Share within 300 s of append | 100 % (600 of 600) |
| p50, p95, p99, max | 7.22, 13.51, 18.61, 22.21 s |
| Receiver batches (all HTTP 200, all members accepted) | 139 (1 to 6 events, median 4) |
| Clock offset, sending host minus Google (median, IQR, error bound) | -294.7 ms (-303.9 to -288.5 ms; ±433.3 ms) |
| Append time versus driver clock, max absolute difference | 3.0 ms |
| Manifest sha256 (second run) | d3763d0f6916e7ee9ff4be97705f68bd299679ee03c8c0a975cf536fe2e8b9b2 |
| Exporter build | 14dc8c3a87 |

### Second run (complete), UTC

- 18:24:32 trust record created, HTTP 200, document `6cdf1982185d67eda9afbb5905d721b2513b5476886979f3e1e6d76d8779c6b8`.
- 18:24:44.781 driver started. The first receiver POST was sent at the same time (one event, HTTP 200).
- 18:26:46.094 the last receiver POST returned HTTP 200. The driver ended at 18:28:14 after its 90 s drain.
- No stop, no refused attempt, no non-200 response, and no receipt short of full acceptance. Attempts: 139, under the bound of 150.

### First run (stop record, kept)

- 18:11:44 trust record created, HTTP 200, document `c1543e7f007f718b0e9b7d746c9d7a8ccfb26a46a4f8bcab8ffaa0354d314e00`.
- 18:12:07 driver started.
- 18:12:08.216 first receiver POST sent; HTTP 200, batch accepted in full.
- 18:12:43.753 the fortieth receiver POST returned HTTP 200, with every member accepted.
- 18:12:43.764 attempt 41 arrived. The proxy refused it with HTTP 503 and did not forward it, so the receiver never saw it.
- 18:12:43.768 the proxy stopped the run, reason `over_batch_bound`, and sent SIGTERM to the driver. The four events in attempt 41 were never delivered.
- The first run's partial figures (178 appended, 174 delivered, p95 16.96 s, 97.75 % within 300 s) are not the result. They agree with the second run's latency shape.

### Why the first run stopped

The exporter sends whenever events are pending. Each POST took 0.77 to 1.18 s upstream. The recording proxy opens a new TLS connection for every POST. With an event every 200 ms, the exporter sent back to back in batches of four to six. At that batch size, 600 events need 100 to 150 batches. The 40-batch bound was my own guardrail, set from a loopback round trip and the 5-second idle poll, and that estimate was wrong. The second run kept the same workload and raised the bound to 150, as approved after the first stop.

### Setup

- Receiver: Cloud Run service `us-central1-d-dataapi`, project `dpe-platform-d`, route `POST /v1/ingest/audit-batches`. Entries land in `projects/dpe-platform-d/logs/mcao-audit`. Each entry's payload is the event envelope, and its `insertId` is the event id.
- Exporter: the `siem_export::start` worker at build `14dc8c3a87`, configured by `siem-export.json` in a scratch data directory. Its endpoint is a loopback recording proxy. The proxy forwards each batch body byte for byte, records send and return times on the sending host, keeps ids, times, and result counts only, and stops the run on the first failure.
- Receipts: the receiver names each batch member by its wire `event_id`, `audit.activity:<id>`. The exporter checks receipts against that value. Before build `14dc8c3a87` it checked the bare id, so a conforming receipt was refused.
- Driver: a scratch harness, not committed. It journals one session event per interval through `SqliteStore::add_session`, so every event takes the production projection, spool, and signing path. A small launcher starts it and records its real pid, so the proxy can stop it.
- Trust record: one create-only document per run, in `audit_signing_keys`, for that run's Ed25519 key. `audit.activity` needs no producer or actor binding, so this is the only registry write. `audit-qualify --mode=plan` for the same run id gives the same document id and field set.
- Workload: 600 synthetic `audit.activity` events, one every 200 ms (the offline back-off test's cadence), with session ids prefixed by the run id. Bounds: 600 events; 40 batches for the first run and 150 for the second, the second approved after the first stopped at its bound.

### Method

1. Append time: the event's `occurred_at_utc`, the journal's observed instant on the sending host, at millisecond precision. The driver also records its own clock around each append as a cross-check.
2. Ingest time: `receiveTimestamp` of the `mcao-audit` entry whose `insertId` is the event id. That is when Cloud Logging received the entry. It is not the occurred time. The measurement ends there.
3. Clock offset between the sending host and Google: for each POST, `(sent + returned) / 2 - request_start - latency / 2`. `sent` and `returned` are the proxy's clock readings around the upstream call. `request_start` and `latency` come from the Cloud Run request log entry for that POST. The run offset is the median over POSTs. Leaving out `latency / 2` overstates the offset by half the server latency. Each POST's error is at most half its non-server round trip.
4. Latency: `receiveTimestamp - (occurred_at_utc - offset)`. Percentiles are nearest rank. An event with no `mcao-audit` entry is a miss in the within-five-minutes share, which is taken over every appended event.

The figures are end to end, from append to Cloud Logging receive. They do not split the latency into append-to-send and send-to-ingest, so they do not show how much of it is exporter queueing, the POST round trip, or Cloud Logging ingest lag.

### Commands (second run)

The first run used the same commands in `runs/live`, with run id `aq-dpes740-p95-202612051810` and a bound of 40. The helper scripts are scratch files kept with the measurement record, not in this repository.

```sh
# 1. Plan, no cloud I/O: keys, siem-export.json, manifest.json. Prints the manifest sha256.
python3 make_run.py runs/live2 live 18741 https://us-central1-d-dataapi-vhsnosd6zq-uc.a.run.app/v1/ingest/audit-batches 600 200 90 <expected principal> <driver binary>
# 2. Cross-check, plan mode only, same run id, no I/O.
audit-qualify --mode=plan --event-type=audit.activity --run-id=aq-dpes740-p95-202612051823 --run-start-utc=<UTC> --expected-principal=<expected principal> --receiver-auth=none
# 3. Trust record: one create-only Firestore document under ADC. Refuses a manifest whose sha256 differs from the reviewed value, or an ADC principal other than the expected one.
python3 create_trust_doc.py runs/live2/manifest.json <manifest sha256>
# 4. Recording proxy: stops on the first non-200, on a receipt that does not accept every member, or on attempt 151.
python3 proxy.py 18741 https://us-central1-d-dataapi-vhsnosd6zq-uc.a.run.app/v1/ingest/audit-batches runs/live2/proxy.jsonl runs/live2/driver.pid 150
# 5. One driver run. The launcher records the driver's real pid for the proxy.
python3 drive.py <driver binary> runs/live2 aq-dpes740-p95-202612051823 600 200 90
# 6. Read only, ADC: ingest entries and receiver request-log POSTs in the run's window.
python3 read_logs.py runs/live2 aq-dpes740-p95-202612051823
# 7. Figures. Exits 3 above 600 events or 150 attempts, and 2 if receiver POSTs and request-log POSTs differ.
python3 analyze.py runs/live2 300 600 150
```

Not covered: the receiver's outbox and anything beyond Cloud Logging's receive time. Neither is part of this measurement.
