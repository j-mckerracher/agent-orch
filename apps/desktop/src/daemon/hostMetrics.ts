/**
 * Wire types of `host.metrics` (M7-04; capability `host`). Mirrors
 * `crates/orchestrator-host-metrics/src/model.rs` and `docs/host-metrics.md`; `admission` mirrors
 * the contract in the doc comment of `crates/orchestrator-daemon/src/api_host.rs`.
 * Every field except `admission` (DPES-866) is always present; absent data is `null`. Enum values stay
 * `string` so a variant added later is handled as unknown instead of coerced.
 */
export interface HostMeterWire {
  /** `cpu`, `memory`, `disk` or `gpu`. */
  meter: string;
  /** `ok`, `unavailable` or `unsupported`. */
  state: string;
  /** `utilization` or `capacity`. */
  kind: string;
  /** `percent` or `bytes`. */
  unit: string;
  /** Device, volume or CPU scope the reading covers. */
  scope: string | null;
  /** Present exactly when `state` is `ok`. */
  value: number | null;
  /** Capacity of `scope` in `unit`; set for `capacity` meters when `ok`. */
  total: number | null;
  /** RFC 3339 UTC time of the sampler's last attempt; null before the first sample. */
  observed_at: string | null;
  sample_interval_ms: number;
  /** Present exactly when `state` is not `ok`. */
  reason: string | null;
}

/** One start limit that the last decision exceeded (`admission.decision.breaches`). */
export interface HostBreachWire {
  reason_code: string;
  observed: number;
  threshold: number;
}

/** The last start decision (`admission.decision`). */
export interface HostDecisionWire {
  admitted: boolean;
  /** The first breach when deferred; otherwise `admitted` or `admitted_metric_unknown`. */
  reason_code: string;
  breaches: HostBreachWire[];
  /** Checked meters that could not be read. */
  unknown: string[];
}

/** The start gate: the `admission` object of `host.metrics`. */
export interface HostAdmissionWire {
  enabled: boolean;
  /** A null limit is off. */
  thresholds: {
    max_cpu_percent: number | null;
    max_memory_percent: number | null;
    max_disk_percent: number | null;
    max_running_agents: number | null;
  };
  /** Null before any start was considered. */
  decision: HostDecisionWire | null;
  /** Queued tasks the last start pass held back; empty when none wait. */
  deferred_task_ids: string[];
  /** The last check that held back `deferred_task_ids`; null when none wait. Additive (DPES-872); older daemons omit it. */
  deferred_decision?: HostDecisionWire | null;
}

export interface HostMetricsWire {
  schema_version: number;
  sample_interval_ms: number;
  meters: HostMeterWire[];
  /** Additive (DPES-866); older daemons omit it. */
  admission?: HostAdmissionWire;
}
