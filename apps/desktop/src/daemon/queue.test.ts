import { describe, expect, it } from "vitest";
import { FakeDaemon, mkTask } from "../test/fakeDaemon";
import { fakeQueueSnapshot, DEFAULT_QUEUE_SETTINGS } from "../test/queueSnapshot";
import { DaemonApi } from "./api";
import { parseQueueSnapshot } from "./queue";
import { DaemonSession } from "./session";
import { ALL_CAPABILITIES, M5_03_CAPABILITIES } from "./types";

const valid = () => fakeQueueSnapshot([mkTask("r1", "/p", { state: "Running" }), mkTask("q1", "/p", { state: "Queued" })], DEFAULT_QUEUE_SETTINGS);

const REASON = { source: "load", reason_code: "cpu_over_threshold", observed: 96.4, limit: 90, held_ms: 130000 };
const TARGET = { agent: "omp", model: "gpt-5", thinking: "high" };

/** A valid snapshot whose first running entry carries the given placement fields. */
function runningWith(fields: Record<string, unknown>) {
  const wire = valid() as unknown as { running: Array<Record<string, unknown>> };
  Object.assign(wire.running[0]!, fields);
  return wire;
}

/** A valid snapshot whose first queued entry carries the given placement fields. */
function queuedWith(fields: Record<string, unknown>) {
  const wire = valid() as unknown as { queued: Array<Record<string, unknown>> };
  Object.assign(wire.queued[0]!, fields);
  return wire;
}

describe("parseQueueSnapshot", () => {
  it("accepts the daemon shape and keeps unknown reasons as text", () => {
    const wire = valid();
    wire.queued[0]!.waiting_reason = "future_reason";
    const parsed = parseQueueSnapshot(wire);
    expect(parsed.limits).toEqual({ max_concurrent_workers: 2, max_workers_per_project: 2 });
    expect(parsed.running).toEqual([{
      task_id: "r1",
      project_id: "/p",
      agent: "fake-agent",
      placementReported: true,
      placement: { kind: "local" },
    }]);
    expect(parsed.queued[0]).toMatchObject({ task_id: "q1", waiting_reason: "future_reason", position: 1 });
  });

  it("treats a missing position or waiting detail as null, never as a number", () => {
    const wire = valid() as unknown as { queued: Array<Record<string, unknown>> };
    delete wire.queued[0]!.position;
    delete wire.queued[0]!.waiting_detail;
    expect(parseQueueSnapshot(wire).queued[0]).toMatchObject({ position: null, waiting_detail: null });
  });

  it("keeps a running entry's stall as its silence in milliseconds", () => {
    const wire = valid() as unknown as { running: Array<Record<string, unknown>> };
    wire.running[0]!.stalled = { for_ms: 600000 };
    expect(parseQueueSnapshot(wire).running[0]).toEqual({
      task_id: "r1",
      project_id: "/p",
      agent: "fake-agent",
      stalled: { for_ms: 600000 },
      placementReported: true,
      placement: { kind: "local" },
    });
  });

  it("rejects a stall whose silence is not a whole number of milliseconds", () => {
    const wire = valid() as unknown as { running: Array<Record<string, unknown>> };
    wire.running[0]!.stalled = { for_ms: -1 };
    expect(() => parseQueueSnapshot(wire)).toThrowError(expect.objectContaining({ kind: "protocol" }));
  });

  it("a_load_wait_is_parsed_and_an_entry_without_one_has_no_load_field", () => {
    const wire = valid() as unknown as { queued: Array<Record<string, unknown>> };
    wire.queued.push({ ...wire.queued[0]!, task_id: "q2", waiting_reason: "load", load: { meter: "cpu", mean_percent: 91, limit_percent: 80, reopen_percent: 70 } });
    const parsed = parseQueueSnapshot(wire);
    expect(parsed.queued[0]).not.toHaveProperty("load");
    expect(parsed.queued[1]).toMatchObject({ waiting_reason: "load", load: { meter: "cpu", mean_percent: 91, limit_percent: 80, reopen_percent: 70 } });
  });

  it.each([
    ["a load wait that is not an object", "cpu"],
    ["a load wait without a meter", { mean_percent: 91, limit_percent: 80, reopen_percent: 70 }],
    ["a load wait with a negative mean", { meter: "cpu", mean_percent: -1, limit_percent: 80, reopen_percent: 70 }],
    ["a load wait with a string limit", { meter: "cpu", mean_percent: 91, limit_percent: "80", reopen_percent: 70 }],
    ["a load wait without a reopen level", { meter: "cpu", mean_percent: 91, limit_percent: 80 }],
  ])("rejects %s as a protocol error", (_label, load) => {
    const wire = valid() as unknown as { queued: Array<Record<string, unknown>> };
    wire.queued[0]!.load = load;
    expect(() => parseQueueSnapshot(wire)).toThrowError(expect.objectContaining({ kind: "protocol" }));
  });

  it.each([
    ["a non-object", null],
    ["a missing limits block", { ...valid(), limits: undefined }],
    ["a string limit", { ...valid(), limits: { max_concurrent_workers: "2", max_workers_per_project: 2 } }],
    ["a negative limit", { ...valid(), limits: { max_concurrent_workers: -1, max_workers_per_project: 2 } }],
    ["an invalid cloud run limit", { ...valid(), cloud: { running: 0, queued: 0, max_concurrent_runs: "37" } }],
    ["a missing dispatch_blocked", { ...valid(), dispatch_blocked: undefined }],
    ["a missing running list", { ...valid(), running: undefined }],
    ["a running entry without an agent", { ...valid(), running: [{ task_id: "r1", project_id: "/p" }] }],
    ["a queued entry without a reason", { ...valid(), queued: [{ task_id: "q1", project_id: "/p", position: 1 }] }],
  ])("rejects %s as a protocol error", (_label, value) => {
    expect(() => parseQueueSnapshot(value)).toThrowError(expect.objectContaining({ kind: "protocol" }));
  });
});

describe("parseQueueSnapshot cloud placement (DPES-1296)", () => {
  it("parses a cloud placement with its reason and target on a running entry", () => {
    const parsed = parseQueueSnapshot(runningWith({ placement: "cloud", placement_reason: REASON, placement_target: TARGET }));
    expect(parsed.running[0]!.placement).toEqual({
      kind: "cloud",
      reason: { source: "load", reasonCode: "cpu_over_threshold", observed: 96.4, limit: 90, heldMs: 130000 },
      target: { agent: "omp", model: "gpt-5", thinking: "high" },
    });
  });

  it("parses a placed queued entry with an admission reason", () => {
    const parsed = parseQueueSnapshot(
      queuedWith({
        placement: "cloud",
        placement_reason: { source: "admission", reason_code: "running_agents_at_limit", observed: 4, limit: 4, held_ms: 45000 },
        placement_target: TARGET,
      }),
    );
    expect(parsed.queued[0]!.placement).toEqual({
      kind: "cloud",
      reason: { source: "admission", reasonCode: "running_agents_at_limit", observed: 4, limit: 4, heldMs: 45000 },
      target: TARGET,
    });
  });

  it("displays missing placement as local without treating it as reported placement", () => {
    const parsed = parseQueueSnapshot(runningWith({ placement: undefined }));
    expect(parsed.running[0]!.placement).toEqual({ kind: "local" });
    expect(parsed.running[0]!.placementReported).toBeUndefined();
    expect(parsed.queued[0]!.placement).toEqual({ kind: "local" });
  });

  it("treats an explicit null placement as local", () => {
    expect(parseQueueSnapshot(runningWith({ placement: null })).running[0]!.placement).toEqual({ kind: "local" });
  });

  it("degrades an unknown placement to unrecognised, never to cloud or local", () => {
    const placement = parseQueueSnapshot(runningWith({ placement: "gpu", placement_reason: REASON })).running[0]!.placement;
    expect(placement).toEqual({ kind: "unrecognised" });
    expect(placement.kind).not.toBe("cloud");
    expect(placement.kind).not.toBe("local");
  });

  it("keeps an unknown reason_code as text for the copy module to word generically", () => {
    const parsed = parseQueueSnapshot(queuedWith({ placement: "cloud", placement_reason: { ...REASON, reason_code: "gpu_over_threshold" }, placement_target: TARGET }));
    expect(parsed.queued[0]!.placement).toMatchObject({ kind: "cloud", reason: { reasonCode: "gpu_over_threshold" } });
  });

  it("says no reason when a placed entry has no placement_reason", () => {
    const parsed = parseQueueSnapshot(runningWith({ placement: "cloud", placement_target: TARGET }));
    expect(parsed.running[0]!.placement).toMatchObject({ kind: "cloud", reason: null, target: TARGET });
  });

  it.each([
    ["a source that is neither load nor admission", { ...REASON, source: "budget" }],
    ["a reason without a code", { ...REASON, reason_code: "" }],
    ["an observed value that is not a number", { ...REASON, observed: "96" }],
    ["a limit that is missing", { source: "load", reason_code: "cpu_over_threshold", observed: 96, held_ms: 1000 }],
    ["a negative held time", { ...REASON, held_ms: -1 }],
    ["a fractional held time", { ...REASON, held_ms: 1.5 }],
    ["a reason that is not an object", "cpu_over_threshold"],
  ])("a malformed reason with %s is no reason, and invents no numbers", (_label, reason) => {
    const parsed = parseQueueSnapshot(runningWith({ placement: "cloud", placement_reason: reason, placement_target: TARGET }));
    expect(parsed.running[0]!.placement).toMatchObject({ kind: "cloud", reason: null });
  });

  it("a target with a missing name is no target", () => {
    const parsed = parseQueueSnapshot(runningWith({ placement: "cloud", placement_reason: REASON, placement_target: { agent: "omp", model: "gpt-5" } }));
    expect(parsed.running[0]!.placement).toMatchObject({ kind: "cloud", target: null });
  });

  it("a placed entry keeps its wait fields as the daemon sent them", () => {
    const parsed = parseQueueSnapshot(
      queuedWith({
        placement: "cloud",
        placement_reason: REASON,
        placement_target: TARGET,
        position: null,
        waiting_reason: "other",
        waiting_detail: "cloud_pending",
        waiting_on: null,
      }),
    );
    expect(parsed.queued[0]).toMatchObject({ position: null, waiting_reason: "other", waiting_detail: "cloud_pending", waiting_on: null });
  });

  it("parses cloud queue summary and optional wait_reason", () => {
    const parsed = parseQueueSnapshot({
      ...queuedWith({}),
      cloud: { running: 0, queued: 1, wait_reason: "cloud_sign_in_required" },
    });
    expect(parsed.cloud).toEqual({ running: 0, queued: 1, wait_reason: "cloud_sign_in_required" });
  });
});

describe("queue capability", () => {
  it("is part of the capability request", () => {
    expect(ALL_CAPABILITIES).toContain("queue");
    expect(M5_03_CAPABILITIES).toContain("queue");
  });

  it("requests queue.snapshot through the queue capability and parses the result", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("r1", "/p", { state: "Running" })];
    const api = new DaemonApi(new DaemonSession(await fake.open(M5_03_CAPABILITIES), { requestTimeoutMs: 200 }));
    const snapshot = await api.queueSnapshot();
    expect(snapshot.running.map((entry) => entry.task_id)).toEqual(["r1"]);
    expect(fake.callsTo("queue.snapshot")[0]?.params ?? {}).toEqual({});
  });

  it("refuses to call queue.snapshot when the capability was not negotiated", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ["tasks"];
    const api = new DaemonApi(new DaemonSession(await fake.open(M5_03_CAPABILITIES), { requestTimeoutMs: 200 }));
    await expect(api.queueSnapshot()).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(fake.callsTo("queue.snapshot")).toHaveLength(0);
  });
});
