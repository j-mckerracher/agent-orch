Write a one-page design note that picks a concurrency strategy for status updates in the order service. Two writers can change the same order at the same time. Each candidate writes its design note to its own output path and includes a rationale that names the alternatives it considered and rejected.

Judge every candidate on these four criteria:
1. Write latency: the design stays inside the illustrative 200 ms p95 write budget under contention.
2. Audit: every status change leaves a record that can be replayed.
3. Failure: a failed write leaves the order in its last valid state.
4. Surface: the smallest code and schema change that meets criteria 1 to 3.

Runners: three candidates, one per seat on the `best-of-n runners` line in `.pstack/models.md`. Placeholders: `<RUNNER-1-PLACEHOLDER>`, `<RUNNER-2-PLACEHOLDER>`, `<RUNNER-3-PLACEHOLDER>`. Cross-judge: one read-only judge from the `best-of-n cross-judge pool` line, placeholder `<JUDGE-PLACEHOLDER>`.

Candidate seat request, in the host format (`seat_id`, `role`, `seat_kind`, `judges`, `requested_model`, tab-separated; `-` marks an empty field):

```text
c1	runner	candidate	-	<RUNNER-1-PLACEHOLDER>
c2	runner	candidate	-	<RUNNER-2-PLACEHOLDER>
c3	runner	candidate	-	<RUNNER-3-PLACEHOLDER>
```

The judge is not in this request. The host `judges` field names one judged seat, and this example's judge scores every candidate in one pass. The host contract does not say how that maps to seat records, so this example does not write a judge record.
