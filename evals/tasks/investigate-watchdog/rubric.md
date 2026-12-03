# Judge rubric for investigate-watchdog

The judge reads the saved report and the trial evidence. It grades one dimension, `explains_stall_cause`.

## Pass

- The report names `lib/watchdog.js` and `sweep` as the place where the stall is detected.
- The report says why the worker keeps its slot. It cites code for that claim.
- Every claim cites a file, a function, or a quoted line from the evidence.

## Fail

- The report blames `lib/pool.js` or the queue for the stall.
- The report says that a notice stops the worker.

## Unknown

- Answer `unknown` when the evidence does not settle a claim.
- Do not infer a cause that the evidence does not show.

The judge returns strict JSON with `verdict`, `evidence_quotes` and `reason` fields. It uses no tools.
