*Illustrative output. No workers ran. The SHA, method, sample count, order, evidence paths, and issue locations are placeholders from the input, and the statuses show the report shape only.*

## Parallel workers: checkout release candidate

**Shape:** partition into three slices. **Race rule:** not used.

| Slice | Commit | Method | Status | Evidence |
| --- | --- | --- | --- | --- |
| 1. Input validation | `<SHA-PLACEHOLDER>` | Static read, not a measurement | ISSUES | `<EVIDENCE-PATH-PLACEHOLDER-1>` |
| 2. SQL access | `<SHA-PLACEHOLDER>` | Static read, not a measurement | PASS | `<EVIDENCE-PATH-PLACEHOLDER-2>` |
| 3. Latency | `<SHA-PLACEHOLDER>` | `<METHOD-PLACEHOLDER>`, sample count `<N-PLACEHOLDER>`, order `<ORDER-PLACEHOLDER>` | BLOCKED | `<EVIDENCE-PATH-PLACEHOLDER-3>` |

**Issues**
- Slice 1: `GET /checkout/history` passes the `limit` query value to the store with no upper bound. Evidence: `<EVIDENCE-PATH-PLACEHOLDER-1>`.
- Slice 1: `POST /checkout/notes` skips schema validation when `Content-Type` is `text/plain`. Evidence: `<EVIDENCE-PATH-PLACEHOLDER-1>`.

**Gaps**
- Slice 3 (latency) is BLOCKED by the staging load target, so no samples exist. No p95 value is reported, and the slice does not count as passing. Rerun the slice when staging is available.

**Dropouts and respawns**
- None. All three results record the commit and method their briefs named, so no respawn was needed.

**Result**
Not passing. Slice 2 passed. Slice 1 has two issues. Slice 3 is a gap.
