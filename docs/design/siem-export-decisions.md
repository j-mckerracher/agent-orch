# ADR: SIEM export spool and signed batch v2 (DPES-740)

Status: accepted.

## Context

Audit events must reach a SIEM in order, survive a receiver outage, and verify against the AEC batch contract. The operator guide is [SIEM export](../siem-export.md).

## Decisions

### 1. One spool and one writer per home

Each home owns one `siem_spool` table and one cursor row, `siem_export_state`. Only the exporter appends to the spool. It gives each record the next contiguous `seq` and chains it to the previous record's canonical bytes (`prev_hash`).

- **Why:** a single writer makes `seq` and the chain deterministic, so a resend after a crash carries the same bytes in the same order. A concurrent writer would need coordination to keep the chain intact.
- **Cost:** one poison row stalls export head-of-line (see the guide). Projection commits the rows before the refused row, `run_once` delivers and acknowledges them, and only then returns the error. Nothing at or after the refused row is spooled or sent. Quarantine is opt-in (below).
- **Quarantine (opt-in):** `quarantine_poison_rows` in `siem-export.json` copies a row refused for its own content into `siem_quarantine` and moves the cursor past it. The default stays fail-closed, because skipping a row is a decision about audit integrity that the person owns.
  - **Why not a gap in `seq`:** a gap or a marker record would let the receiver see the skip, but the `mcao.siem.event/v1` contract has no such kind. The local table is the only record until the contract adds one.
  - **Why only content refusals:** a store failure may clear on the next run, and quarantining it would drop a row that projects fine.
  - **Why keep the payload:** the quarantine record explains the skip without a lookup in the journal.
  - **Why rotation refuses a quarantined row:** the audit chain over `durable_events` detects an edit to a row, and the `siem_quarantine` copy is outside that chain. Dropping the source row would leave an editable copy as the only record. Rotation through a quarantined sequence is refused until a follow-up adds a way to anchor or release quarantined rows. The cost is that one quarantined row holds the journal from that sequence onward.
- **Rotation:** once armed, rotation refuses to drop journal rows beyond `projected_through`, so the journal cannot lose an event before it is spooled. The cost is that rotation is blocked while export is paused or off after it has started. Re-enable export to drain, then rotate, or run `agent-orch siem-disarm`, which refuses while rows are unprojected and has no override. Accepting the loss of unprojected rows needs a recorded decision and a receiver-visible gap, so it is a follow-up.

### 2. Signed batch v2, receipt required

Batches use `motif.audit.signed-batch/v2`. v2 preserves v1 and the receiver accepts both, so the amendment adds nothing a v1 receiver rejects. The vendored v2 schemas are under `docs/audit-envelope/fixtures/aec-v2.0.0/schemas/batch/v2/`.

The cursor moves only after a 200 with a checksummed receipt that names this batch and reports `accepted` or `duplicate` for every record in order. Any other answer leaves the records in place.

- **Why:** an acknowledgement the receiver did not state could drop an event nobody received.
- **Redirects are refused** (`max_redirects(0)`). The endpoint check (https, or loopback http) would otherwise be bypassed by a redirect to cleartext.
- **Retry cap:** a 503 `Retry-After` is clamped to 120 s so a single backoff cannot use the 5 minute delivery budget.
- **Body limit:** a batch takes records until the contract's 4 MiB body limit, less a fixed reserve for the frame, and never splits a record. The limit is checked when signing, not only when decoding, so a conforming receiver never refuses an exporter batch for size. A record that alone exceeds the budget stops export at it.

### 3. Each spool record keeps the signing key ID it was written under

`siem_spool.signing_key_id` (migration 0124) holds the `signing_key_id` from `siem-export.json` at the time the exporter wrote the row. The exporter signs a batch only from the leading run of records whose key ID equals the one it holds. When the oldest unacknowledged record carries another key ID, the exporter returns `SigningKeyMismatch`, sends nothing, and its worker stops signing. The spool stays armed.

- **Why:** a batch is signed at send time, so a rotation between spooling and sending would otherwise sign old records under the new key and present them as written under it. Verification would pass and the receiver could not tell.
- **Why stop instead of retry:** the config is read once at start, so a retry sees the same mismatch. The worker stops signing and logs `signing_stopped`. The spool stays armed, and a daemon restart re-reads the config.
- **Why the armed flag stays set:** clearing it would let audit rotation drop journal rows the spool has not projected, which is the loss the flag exists to prevent. `siem-disarm` stays the only way to clear it, and it still refuses while rows are unprojected.
- **Why only a leading run:** with the old key ID restored, the records written under it drain in order, and the first record under another key ID stops the batch. A batch never mixes key IDs.
- **Why projection waits behind another key ID:** if projection kept spooling while the newest record carried another key ID, rotating to the new key and back to the old one would leave `[old, new, old]`, and each restart would drain one run and stop at the next, for as long as activity continued. `project_page` therefore spools nothing while the spool's newest record carries a key ID other than the configured one, in both projection modes. The unprojected journal rows wait, protected by the armed flag, and join the run of the key ID in force once the spool drains or its newest record matches. A spool then holds one key ID's run, and the leading-run rule is the guard for a spool that does not.
- **Legacy rows:** rows spooled before the migration have no key ID, and the migration invents none. The exporter stamps each of them with the key ID it starts with, once, and marks each as assumed (`signing_key_assumed`). That treats the key configured at the first start after the upgrade as the key they were written under, which is the best the spool can know. The cost is that rows spooled under an earlier key and still unsent at that start are signed under the configured one. The assumption is never hidden: `SqliteStore::siem_assumed_key_rows` returns the count, the `seq` range and the assumed key for the rows still in the spool, and the start logs them as `signing_key_assumed`. The maintainer chose to show this provenance and adopt the rows, over refusing them (which would stall every existing spool) or stamping them silently.
- **Cost:** a rotation with records still in the spool needs two restarts, one to drain under the old key and one to switch. Activity recorded in between is spooled late, under the key ID in force when it is spooled, not when it happened.
