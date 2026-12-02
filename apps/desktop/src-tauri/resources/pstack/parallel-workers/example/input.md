Verify the checkout service release candidate before the cut. Partition the work into three slices and run one worker per slice in parallel. Shape: partition. No race.

Target commit: `<SHA-PLACEHOLDER>`. Replace it with the release-candidate SHA before running.

Slices:
1. Input validation: every route in `src/checkout/routes/` validates request bodies before use. Static read of the code at the target commit, not a measurement.
2. SQL access: every query in `src/checkout/store/` uses bound parameters. Static read of the code at the target commit, not a measurement.
3. Latency: warm-cache p95 of `POST /checkout` at the target commit. Method: `<METHOD-PLACEHOLDER>`, with sample count `<N-PLACEHOLDER>`, one sample equal to one `POST /checkout` request with the fixture cart, and order `<ORDER-PLACEHOLDER>`.

Each worker verifies the target commit, records that SHA and its method in its result, and reports PASS, ISSUES, or BLOCKED with an evidence pointer. A worker that can prove a defect lists every defect it can prove.

The run is done when every slice has a terminal row. A missing or blocked slice is a gap. Worker model: the `parallel workers` line in `.pstack/models.md` (placeholder `<MODEL-PLACEHOLDER>`).
