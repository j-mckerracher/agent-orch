# ADR: SIEM export spool and signed batch v2 (DPES-740)

Status: accepted.

## Context

Audit events must reach a SIEM in order, survive a receiver outage, and verify against the AEC batch contract. The operator guide is [SIEM export](../siem-export.md).

## Decisions

### 1. One spool and one writer per home

Each home owns one `siem_spool` table and one cursor row, `siem_export_state`. Only the exporter appends to the spool. It gives each record the next contiguous `seq` and chains it to the previous record's canonical bytes (`prev_hash`).

- **Why:** a single writer makes `seq` and the chain deterministic, so a resend after a crash carries the same bytes in the same order. A concurrent writer would need coordination to keep the chain intact.
- **Cost:** one poison row stalls export head-of-line (see the guide). Projection commits the rows before the refused row, `run_once` delivers and acknowledges them, and only then returns the error. Nothing at or after the refused row is spooled or sent. A quarantine or skip policy is a follow-up and needs a decision about audit integrity.
- **Rotation:** once armed, rotation refuses to drop journal rows beyond `projected_through`, so the journal cannot lose an event before it is spooled. The cost is that rotation is blocked while export is paused or off after it has started. Re-enable export to drain, then rotate, or run `agent-orch siem-disarm`, which refuses while rows are unprojected and has no override. Accepting the loss of unprojected rows needs a recorded decision and a receiver-visible gap, so it is a follow-up.

### 2. Signed batch v2, receipt required

Batches use `motif.audit.signed-batch/v2`. v2 preserves v1 and the receiver accepts both, so the amendment adds nothing a v1 receiver rejects. The vendored v2 schemas are under `docs/audit-envelope/fixtures/aec-v1.0.0/schemas/batch/v2/`.

The cursor moves only after a 200 with a checksummed receipt that names this batch and reports `accepted` or `duplicate` for every record in order. Any other answer leaves the records in place.

- **Why:** an acknowledgement the receiver did not state could drop an event nobody received.
- **Redirects are refused** (`max_redirects(0)`). The endpoint check (https, or loopback http) would otherwise be bypassed by a redirect to cleartext.
- **Retry cap:** a 503 `Retry-After` is clamped to 120 s so a single backoff cannot use the 5 minute delivery budget.
