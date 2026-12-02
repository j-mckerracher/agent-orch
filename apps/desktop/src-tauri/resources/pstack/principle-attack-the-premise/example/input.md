# Case 1: two fixes share a premise (no actor census)

Two fixes have failed the same gate. Both assume the same premise.

- **Gate:** `test_log_level_survives_restart` in the `service-config` suite. It sets `log_level: debug` in `config.yaml`, restarts the service, and asserts that the running process reports `debug`.
- **Fix 1:** Add a file watcher on `config.yaml` so edits apply without a restart. Gate result: the process still reports `info` after restart.
- **Fix 2:** Call the config loader again in the restart hook, before the listener starts. Gate result: the process still reports `info` after restart.

Both fixes assume the same premise: on restart, the service loads `config.yaml` from the repo mount. Apply the attack-the-premise procedure before writing fix 3.

# Case 2: hypothesis about actors (conditional example)

The job queue shows uneven work. A few workers appear to handle most jobs. Two fixes changed the hash function that maps jobs to buckets. Both failed the balance gate, `test_jobs_spread_across_workers`. Both assume that hash-bucket assignment is what spreads jobs across workers.

No census output has been captured for this example.
