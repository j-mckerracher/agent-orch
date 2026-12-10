import { describe, expect, it } from "vitest";
import { mkTask } from "../test/fakeDaemon";
import { placementReasonLine } from "../ui/cloudOverflowCopy";
import { placementOfTask } from "./placement";
import type { PlacementReasonWire } from "./types";

const REASON = { source: "load", reason_code: "cpu_over_threshold", observed: 96, limit: 90, held_ms: 130000 } satisfies PlacementReasonWire;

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

  it("explains a cloud-first placement without inventing a machine load hold", () => {
    const task = {
      ...mkTask("t1", "/p", { state: "Queued" }),
      placement: "cloud",
      placement_reason: { source: "cloud_first" },
    } satisfies Parameters<typeof placementOfTask>[0];
    const placement = placementOfTask(task);
    expect(placement.kind === "cloud" && placementReasonLine(placement.reason, "queued")).toBe(
      "Queued for the cloud because the Workspace is set to try cloud first.",
    );
  });

  it("a task record without placement fields is local", () => {
    expect(placementOfTask(mkTask("t1", "/p", { state: "Running" }))).toEqual({ kind: "local" });
  });
});
