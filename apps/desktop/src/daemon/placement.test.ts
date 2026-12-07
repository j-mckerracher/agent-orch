import { describe, expect, it } from "vitest";
import { mkTask } from "../test/fakeDaemon";
import { placementOfTask } from "./placement";

const REASON = { source: "load", reason_code: "cpu_over_threshold", observed: 96, limit: 90, held_ms: 130000 };

describe("placementOfTask (DPES-1296)", () => {
  it("carries the runner from placement_target on a placed task record", () => {
    const task = {
      ...mkTask("t1", "/p", { state: "Queued" }),
      placement: "cloud",
      placement_reason: REASON,
      placement_target: { agent: "omp", model: "gpt-5", thinking: "high" },
    };
    expect(placementOfTask(task)).toEqual({
      kind: "cloud",
      reason: { source: "load", reasonCode: "cpu_over_threshold", observed: 96, limit: 90, heldMs: 130000 },
      target: { agent: "omp", model: "gpt-5", thinking: "high" },
    });
  });

  it("has no runner when placement_target is null", () => {
    const task = { ...mkTask("t1", "/p", { state: "Running" }), placement: "cloud", placement_reason: REASON, placement_target: null };
    expect(placementOfTask(task)).toMatchObject({ kind: "cloud", target: null });
  });

  it("a task record without placement fields is local", () => {
    expect(placementOfTask(mkTask("t1", "/p", { state: "Running" }))).toEqual({ kind: "local" });
  });
});
