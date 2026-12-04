import { describe, expect, it } from "vitest";
import type { ActionProposal, ProposalItem } from "../../../sources/surfaces/types";
import { whereOf } from "./QueueRows";

const at = "2026-12-04T10:00:00.000Z";

const item = (scope: ProposalItem["scope"], kind = "task.propose", params: Record<string, unknown> = {}): ProposalItem => ({
  scope,
  proposal: {
    id: "proposal-1",
    turnId: "turn-1",
    index: 0,
    kind,
    params,
    digest: "digest-1",
    dependsOn: null,
    state: "pending",
    resultRef: null,
    errorCode: null,
    denial: null,
    target: null,
    updatedAt: at,
  } satisfies ActionProposal,
});

const ENV = {
  names: new Map([
    ["ws-p", "Platform"],
    ["ws-c", "Export fixes"],
  ]),
  parents: new Map([["ws-c", "ws-p"]]),
};

describe("where a Review row came from", () => {
  it("names a top-level workstream by its title, not its id", () => {
    expect(whereOf(item({ kind: "workstream", workstreamId: "ws-p" }), ENV)).toBe("Platform");
  });

  it("reads parent › child for a sub-workstream", () => {
    expect(whereOf(item({ kind: "workstream", workstreamId: "ws-c" }), ENV)).toBe("Platform › Export fixes");
  });

  it("keeps the route's work after the origin", () => {
    const route = item({ kind: "workstream", workstreamId: "ws-c" }, "coordinator.route", { work: "Fix the   nightly export." });
    expect(whereOf(route, ENV)).toBe("Platform › Export fixes · Fix the nightly export.");
  });

  it("reads a workstream whose title is not loaded as a gap and never prints its id", () => {
    const origin = whereOf(item({ kind: "workstream", workstreamId: "ws-unlisted" }), ENV);
    expect(origin).toBe("Workstream (name not available)");
    expect(origin).not.toContain("ws-unlisted");
  });

  it("keeps the Global and repository origins as they were", () => {
    expect(whereOf(item({ kind: "global" }), ENV)).toBe("Global orchestrator");
    expect(whereOf(item({ kind: "project", projectId: "/work/alpha" }), ENV)).toBe("alpha coordinator");
  });
});
