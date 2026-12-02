> Illustrative output. This file does not record a run. Values labeled illustrative were invented to show the format. Bracketed placeholders mark results that were not observed.

## Case 1: on restart, the service loads config.yaml from the repo mount

**Shared premise (falsifiable):** On restart, the service loads `config.yaml` from the repo mount. The premise is contradicted if the startup log shows no load on restart, or a load from any other path.

**Alternatives:**
- **A. Snapshot restore.** Restart restores the previous process state and skips the config loader.
- **B. Image copy.** The restart harness starts the service from an image that bundles an older `config.yaml`.

The gate failures do not separate the premise from A or B, so they do not settle the premise.

**Differing predictions:** The startup log lines for the restart record the config source path, its modification time, and whether a load happened.

| Explanation | Predicted startup log (predicted, not observed) |
| --- | --- |
| Premise | load line with a path under the repo mount, modification time after the test's edit |
| A. Snapshot restore | no load line; a restore line instead |
| B. Image copy | load line with a path inside the image, modification time before the edit |

**Discriminating observation:** One startup log from one restart in the integration environment.

**Run:** [not run: the restart harness needs the `service-config` integration environment, which is not available in this sandbox]. Rerunnable check: [placeholder: script not written and not run].

**Outcome:** Observation unavailable. Evidence gap: the config source and load behavior on restart were not observed. The premise is neither established nor disproved. Write no fix until the startup log is captured.

**If the log is captured later (outcomes not observed):**
- Repo path with a modification time after the edit: record bounded support for the premise over A and B, for this harness only.
- No load line: the premise is contradicted. Revise toward A and write the next fix against the restore path.
- Image path: the premise is contradicted. Revise toward B and write the next fix against the image build.

## Case 2: uneven worker load (conditional, actor census applies)

This case uses the conditional section because the hypothesis concerns an imbalance across actors, here workers.

**Shared premise (falsifiable):** Hash-bucket assignment determines how jobs are distributed across workers. The premise is contradicted if, in one run, a material share of jobs reach a worker other than the one their hash bucket maps to, so routing after the hash, not the bucket, sets the distribution.

**Alternatives:**
- **A. Affinity pinning (post-hash routing).** The dispatcher sends some jobs to a worker other than their bucket's worker after hashing, so the receiving worker does not follow the bucket.
- **B. Hash skew (bucket-driven, compatible possible cause).** The hash function puts most jobs into a few buckets, and each bucket maps to one worker, so the distribution still follows the buckets.

**Differing predictions:** for every job, compare its bucket's mapped worker with the worker that received it.

| Explanation | Receiving worker matches bucket's mapped worker | Worker load |
| --- | --- | --- |
| Premise | for every job | follows bucket counts |
| A. Affinity pinning | no, for a material share of jobs | uneven while bucket counts are even |
| B. Hash skew (compatible possible cause) | for every job | uneven, following uneven bucket counts |

**Discriminating observation:** One run's per-job record of bucket and receiving worker, taken from the same run and compared with the bucket-to-worker mapping. Worker counts alone do not separate the premise from A. B agrees with the premise on this observation, so it cannot separate B from the premise. Write it as a rerunnable script per [Build Reusable Tools](../../principle-build-reusable-tools/SKILL.md).

**Record format (illustrative, not observed):**

| Job | Bucket | Mapped worker | Receiving worker |
| --- | --- | --- | --- |
| [not observed] | [not observed] | [not observed] | [not observed] |

**Run:** [not run: no queue telemetry was captured for this example].

**Outcome for the hypothesis:** Routing evidence not observed, so the result is inconclusive. The premise is neither established nor disproved, and A is not separated from it. B remains a compatible cause. Do not claim that the hash or affinity pinning caused the imbalance. If the per-job record is captured: a material share of jobs reaching a worker other than their bucket's worker contradicts the premise for that run and makes post-hash routing a candidate. Full agreement between mapped and receiving worker gives bounded support for the premise, for this harness only.

**Skew step:** Same workers on every run: [not observed: one run only]. Assignment that gives those workers the role: [not observed]. Until both are observed, the cause stays open and no fix is written against the hash.
