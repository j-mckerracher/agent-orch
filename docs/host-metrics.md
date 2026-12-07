# Host metrics (`host.metrics`)

Read-only daemon method that reports host CPU, memory, disk and GPU meters for
the operator console. Board item M7-04; plan:
`/Users/mckerracher.joshua/Code/agent-orch-worktrees/mckerracher-joshua-mclm-friendly-guide/docs/technical-implementation-plan.md`.

Code: crate `crates/orchestrator-host-metrics` (sampling, cache, wire types, and
the pure start decision in `src/admission.rs`), `crates/orchestrator-daemon`
(`src/api_host.rs` method; `src/admission.rs` start gate), and the `host`
capability in `crates/orchestrator-ipc`.

## Contract

| | |
|---|---|
| Method | `host.metrics` |
| Capability | `host` (negotiated at handshake; without it the call fails with the typed unsupported-capability error, code -32004) |
| Auth | Same token handshake as every method |
| Params | none: `null` or `{}`. Anything else is `InvalidParams` (-32602) |
| Client | `Client::host_metrics()` |

Result (`schema_version` 1):

```json
{
  "schema_version": 1,
  "sample_interval_ms": 2000,
  "meters": [
    {
      "meter": "cpu | memory | disk | gpu",
      "state": "ok | unavailable | unsupported",
      "kind": "utilization | capacity",
      "unit": "percent | bytes",
      "scope": "label of the device/volume/mount, or null",
      "value": 12.5,
      "total": null,
      "observed_at": "2026-11-10T18:38:53.359Z",
      "sample_interval_ms": 2000,
      "reason": null
    }
  ]
}
```

- Every field is always present; absent data is `null`.
- `cpu`: `utilization`, `percent` (0-100, all logical CPUs). The first sample
  after start has no baseline and is `unavailable`.
- `memory`: `capacity`, `bytes`; `value` is used, `total` is installed
  physical memory.
- `disk`: `capacity`, `bytes`; the volume that holds the daemon data
  directory. `value` = total - available (as `df` reports it); `total` is the
  volume size; `scope` is the mount point.
- `gpu`: `utilization`, `percent`, one meter per device, `scope` = device name.
- `state != ok` means `value`, `total` and `observed_at` are `null` and `reason`
  says why. A meter is never `0` because data is missing. `unsupported` means
  the platform has no vetted source; `unavailable` means a source exists but
  gave no usable reading (no sample yet, read failed, inconsistent numbers, or
  the sample is stale).
- All four resources are always listed, in the order cpu, memory, disk, gpu
  (gpu can have several entries).
- `admission` is a second object beside `meters`; see [Admission](#admission).

## Admission

`host.metrics` also returns `admission`: the state of the start gate that holds
agent launches back while a host limit is exceeded. It is additive;
`schema_version` stays 1. A held task stays `Queued` and is reconsidered on the
next scheduling pass. Running agents are never touched.

```json
{
  "enabled": true,
  "thresholds": {
    "max_cpu_percent": 90.0,
    "max_memory_percent": null,
    "max_disk_percent": null,
    "max_running_agents": 3
  },
  "decision": {
    "admitted": false,
    "reason_code": "cpu_over_threshold",
    "breaches": [{ "reason_code": "cpu_over_threshold", "observed": 96.1, "threshold": 90.0 }],
    "unknown": []
  },
  "deferred_task_ids": ["task-id"],
  "deferred_decision": {
    "admitted": false,
    "reason_code": "cpu_over_threshold",
    "breaches": [{ "reason_code": "cpu_over_threshold", "observed": 96.1, "threshold": 90.0 }],
    "unknown": []
  }
}
```

| Field | Value |
| --- | --- |
| `enabled` | `true` when at least one threshold is set; `false` otherwise, and when the daemon has no executor. |
| `thresholds` | `max_cpu_percent`, `max_memory_percent` and `max_disk_percent` (0 to 100), `max_running_agents` (0 or more). Each is a number or `null` (off). Without an executor it is `{}`. |
| `decision` | `null` until a start was considered. Otherwise the last check made by the latest pass that considered a start; a pass with no start candidate keeps it. |
| `deferred_task_ids` | Tasks the latest scheduling pass held back. `[]` when none. |
| `deferred_decision` | The last check that held back `deferred_task_ids`. Same shape as `decision`, with `admitted` false. `null` exactly when `deferred_task_ids` is empty. |

`decision` and `deferred_decision` are `{admitted, reason_code, breaches, unknown}`:

- `admitted`: `true` when `breaches` is empty.
- `reason_code`: the first breach when held back. Otherwise `admitted_metric_unknown` when a metric with a threshold had no usable reading, else `admitted`.
- `breaches`: every exceeded limit as `{reason_code, observed, threshold}`, in the order running agents, cpu, memory, disk. Running-agent values are counts, the others percentages. CPU, memory and disk breach only when strictly above their threshold.
- `unknown`: metrics with a threshold and no usable reading (`cpu`, `memory`, `disk`). A meter is unusable when its state is not `ok`, it has no finite value, or, for memory and disk, it has no positive total. Unknown never holds a start back.

| `reason_code` | `admitted` | Meaning |
| --- | --- | --- |
| `admitted` | true | Start allowed. No breach and no unknown metric; also the result when no limit is set. |
| `admitted_metric_unknown` | true | Start allowed (fails open) because a metric with a threshold had no usable reading. |
| `running_agents_at_limit` | false | Running agents at or above `max_running_agents`. `0` holds back every start. |
| `cpu_over_threshold` | false | CPU utilization above `max_cpu_percent`. |
| `memory_over_threshold` | false | Used memory percent above `max_memory_percent`. |
| `disk_over_threshold` | false | Used disk percent above `max_disk_percent`. |

A later start in the same pass can be admitted after an earlier one was held back,
for example when a new sample lands between the two checks. `decision` then reads
`admitted`, and `deferred_decision` is the only place the reason remains.

Limits come from the daemon environment and are validated at startup. An unset name leaves
that limit off; with none set, the gate reads no host meter. A value that is not a valid limit
refuses the daemon start: it exits with `daemon_failed` naming the variable, before it creates
anything in the data directory.

- `AGENT_ORCH_ADMISSION_MAX_CPU_PERCENT`, `AGENT_ORCH_ADMISSION_MAX_MEMORY_PERCENT`, `AGENT_ORCH_ADMISSION_MAX_DISK_PERCENT`: 0 to 100.
- `AGENT_ORCH_ADMISSION_MAX_RUNNING_AGENTS`: 0 or more.

The gate has its own sampler, started by its first check that needs a metric, so its
readings can differ slightly from `meters` taken at the same moment. That first check
waits up to two sample intervals (4 s at the default interval) for the first sample, so
a start is judged on data rather than an empty cache. If no sample arrives in that time,
the daemon logs `first_sample_missing` (`warn`) and the check fails open as usual. Later
checks never wait; they read the sampler's cache.

The first sample has no CPU baseline, so `cpu` is `unavailable` until the second sample
(one interval later). A first start with a CPU limit therefore still fails open on CPU;
memory and disk are judged on the first sample.

## Cloud overflow

A held task can move to the cloud. [Cloud overflow](cloud-overflow.md) describes the operator view, and the notes below describe how the two gates feed it.

- The causes are the four reason codes in the admission table. They are `cpu_over_threshold`, `memory_over_threshold`, `disk_over_threshold` and `running_agents_at_limit`. The machine load gate reports CPU, memory and disk holds. The admission gate reports all four.
- A held task becomes a candidate once its hold has lasted for the wait. The wait is `cloud_overflow.after_seconds`, 120 seconds by default and at least 30. The clock starts on the first scheduling pass that holds the task. One pass without a hold keeps the clock running. Two passes in a row without a hold reset it.
- A closed machine load gate holds every queued task that could otherwise start, except a force-started task. Each one becomes a candidate once its wait has passed. The hold names the meter that closed the gate, with its mean over the last 60 seconds and its limit. The stored reason records which gate held the task. Its `source` is `load` or `admission`.
- Unknown metrics stay local. A meter with no usable reading does not hold a task, so that task never becomes a candidate.
- Worker caps, dependencies, approvals and other scheduler holds never move a task. Overflow does not change any limit.

## Sampling

A background thread (`host-metrics`) samples every 2 s (floor 500 ms) outside
any lock and stores the result. `host.metrics` copies that cache, so it never
runs a probe, never waits on one and cannot block another RPC. Before the first
sample every meter is `unavailable` ("no sample has completed yet"). A sample
older than 5 intervals is reported `unavailable` ("stale") so a wedged probe is
visible rather than silently serving old numbers. Dropping the service stops
the thread without joining it.

A caller in the same process that needs every sample, not only the latest (the
daemon's machine load gate averages over a window), starts the sampler with
`HostMetrics::start_observed(probe, interval, observer)`. `start` is the same
call with an observer that does nothing, so `host.metrics` behaves as above
either way. The observer is called once per sample, on the `host-metrics`
thread, after the cache holds the sample and with no lock held. It sees the
meters the cache holds, in the order cpu, memory, disk, gpu. A meter that is
`unavailable` or `unsupported` has its `state` and `reason` and no `value` or
`total`, so an observer leaves it out instead of reading it as zero.
`observed_at` is `null` and `sample_interval_ms` is `0` in what the observer
sees (a snapshot fills them in), so an observer that needs a time takes its
own. A panic inside it is caught and the sampler goes on.

The observer runs on the sampler thread, so the next sample waits for it. A
slow observer does not make `host.metrics` wait and does not delay dropping the
service. It does stop the cache from refreshing, though: once no sample has
completed for more than 5 intervals, `host.metrics` reports every meter that was `ok` as
`unavailable` ("stale") until the observer returns and the sampler completes
another sample. An observer must therefore do a short, non-blocking hand-off
only (push the readings to a queue or channel and return) and never wait on a
lock, a file, the network or another thread. A sample that finishes after the
service is dropped is not delivered, but a delivery already under way is not
recalled.

The machine load gate also holds a cloud candidate's local check (DPES-1296).
While the gate is closed, the check claims no check slot and provisions no
workspace, and the candidate waits queued until the gate opens. Checks already
running are not affected.

## Library choice: sysinfo 0.40.1

- License MIT. MSRV 1.95 (workspace toolchain 1.95+).
- `default-features = false`, features `system` and `disk` only (no
  network/component/user crates). On macOS also `gpu`.
- Platform sources are sysinfo's own native APIs (no shelling out). On macOS
  the GPU meter comes from IOKit "Device Utilization %"; sysinfo's Windows GPU
  path (PDH "GPU Engine" counters) exists but is not used.
- GPU policy: the macOS source was compared with `ioreg` (below) and is
  vetted. sysinfo's Windows GPU path (PDH "GPU Engine" counters) has not been
  compared with Task Manager, so Windows and every other target report GPU as
  `unsupported` rather than guessing.

## Manual comparison

Run `cargo run -p orchestrator-host-metrics --example dump -- <data-dir>` and
compare with the OS tool at the same moment.

Tolerance: CPU within 15 percentage points under fluctuating load (the OS tools
average different windows), within 5 on a steady load; memory within 5% of
installed memory; disk within 1% of volume size; GPU within 10 percentage
points.

macOS (M3 Pro, 36 GiB), 2026-11-10:

| Meter | host.metrics | Reference |
|---|---|---|
| CPU | 98.3 / 50.4 / 53.3 % (three runs) | `top`: ~94 / ~55 / ~55 % over the same seconds |
| Memory | 28.24 GB used of 38.65 GB | `vm_stat`: anonymous 13.45 + wired 3.31 + compressor 11.90 = 28.66 GB (Activity Monitor "Memory Used" formula), 1.1% of installed apart |
| Disk | 450.7 GB used of 494.4 GB on `/` | `df -k`: 494.4 GB total, 42.8 GB available (same container; `df` "used" excludes other APFS volumes) |
| GPU | 47-54 % ("Apple M3 Pro") | `ioreg -r -d 1 -c IOAccelerator`: "Device Utilization %" 47-48 |

On APFS the data directory resolves to the `/` mount because the firmlinked
Data volume is not a path prefix; both share one container, so total and
available match `df` for the Data volume.

Windows Task Manager comparison: not yet done (see the implementation report).
