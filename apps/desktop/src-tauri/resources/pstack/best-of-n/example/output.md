*Illustrative output. No candidates ran and no judge scored anything. The base choice, scores, grafts, rejections, and verification result show the contract shape only. Runner and judge IDs, the artifact path, and the latency check are placeholders. Seat IDs, roles, outcomes, and identity fields follow the host panel record format and are illustrative.*

## Best of N: order-status concurrency

**Artifact:** `<ARTIFACT-PATH-PLACEHOLDER>`, one synthesized design note.

**Base:** Candidate 1 (`<RUNNER-1-PLACEHOLDER>`), provisional. It has the smallest surface and meets criteria 2 and 3. On criterion 4 it is conditional: it meets only once criterion 1 is verified. Criterion 1 (write latency) is unverified for both candidates and is not used for this choice. It writes the audit row in the same transaction as the status change, so a committed change cannot lack its record. Its retry bound is explicit, but a bounded retry count does not by itself establish latency under contention, so this note does not support the latency claim, and the base stays provisional until latency is verified.

**Cross-judge verdict:** `<JUDGE-PLACEHOLDER>` (judge seat, illustrative) recommends Candidate 1 as base. Its base agrees with the synthesis pick, so the pick stands. The judge scores every candidate that produced output in one pass. The host `judges` field names one judged seat, and the host contract does not say how a judge of several candidates maps to seat records, so no judge record is shown. Its identity is a placeholder. A judge whose identity is unknown is not proven separate from the candidate seats.

Judge scores per criterion (illustrative):

| Criterion | Candidate 1 | Candidate 2 |
| --- | --- | --- |
| 1. Write latency | unverified | unverified |
| 2. Audit | meets | partial: audit row is written after commit, so a crash between the two loses the record |
| 3. Failure | meets | meets |
| 4. Surface | conditional: meets only once criterion 1 is verified | partial: adds a second table and a background writer |

Candidate 3 produced no output, so it has no row.

**Candidates**

Each candidate seat resolves to its requested model, so no fallback reason is needed. Observed family is unknown for every candidate seat, so the synthesis makes no diversity claim across candidates.

- Candidate 1 (`<RUNNER-1-PLACEHOLDER>`, seat `c1`, role `runner`, seat kind `candidate`, outcome `completed`, illustrative): optimistic locking with a version column, bounded retries, and the audit row in the same transaction. Rejected pessimistic row locks because they queue under contention, and rejected event sourcing because its storage and replay cost exceeds the v1 surface.
- Candidate 2 (`<RUNNER-2-PLACEHOLDER>`, seat `c2`, role `runner`, seat kind `candidate`, outcome `completed`, illustrative): optimistic locking with bounded retries and an audit table written after commit. Rejected pessimistic row locks for the same queueing reason, and rejected event sourcing.
- Candidate 3 (`<RUNNER-3-PLACEHOLDER>`, seat `c3`, role `runner`, seat kind `candidate`, outcome `missing`, illustrative): no output at its path. Named as a coverage gap under Dropouts.

**Grafts**
- From Candidate 2: jittered retry backoff. Candidate 1 retries on a fixed interval, so contending writers can retry in step. Folded into Candidate 1's retry loop by hand, not pasted.
- From Candidate 2, rejected: the after-commit audit table. It fails criterion 2, as the table shows.
- From Candidate 3: none. It produced no output to read.

**Convergence:** Candidates 1 and 2 converge on optimistic locking with bounded retries. The synthesized note keeps that shape unchanged.

**Dropouts:** Candidate 3 produced no output at its path. Seat `c3` is named as a coverage gap with outcome `missing`, and the completed outputs of seats `c1` and `c2` stay listed beside it. The run proceeded with two completed candidates. Two candidates make a thin comparison, so the base choice rests mainly on criteria 2 and 4.

**Verification (illustrative):** The design-level check passes criteria 2 and 3. Criterion 4 passes conditionally: the note has a mechanism for it, one table change, but it counts as met only once criterion 1 is verified. Each mechanism is in the note: the same-transaction audit row for criterion 2, rollback to the last valid state for criterion 3, and one table change for criterion 4. Criterion 1 is not verified. The note states the latency budget, but no measurement backs it. The check that would back it is `<LATENCY-CHECK-PLACEHOLDER>`, and it has not been run, so the note does not yet support the latency claim and the base choice remains provisional.
