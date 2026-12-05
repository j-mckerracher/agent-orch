import { describe, expect, it } from "vitest";
import type { ActionProposal, ProposalItem } from "../../../sources/surfaces/types";
import { questionOrigin, whereOf } from "./QueueRows";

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

  it("names a removed repository coordinator's card as removed, and keeps the Global origin", () => {
    expect(whereOf(item({ kind: "global" }), ENV)).toBe("Global orchestrator");
    expect(whereOf(item({ kind: "project", projectId: "/work/alpha" }), ENV)).toBe("Removed repository coordinator");
  });

  it("keeps the route's work after the removed origin of an old repository route", () => {
    const route = item({ kind: "project", projectId: "/work/alpha" }, "coordinator.route", { work: "Fix  the export." });
    expect(whereOf(route, ENV)).toBe("Removed repository coordinator · Fix the export.");
  });
});

describe("where a Review question came from", () => {
  it("names the workstream a question was raised in, as parent › child for a sub-workstream", () => {
    expect(questionOrigin("conversation:workstream:ws-c", ENV)).toBe("Platform › Export fixes");
    expect(questionOrigin("conversation:workstream:ws-p", ENV)).toBe("Platform");
  });

  it("reads an unloaded workstream as a gap and names nothing for Global, a removed repository chat or no scope", () => {
    expect(questionOrigin("conversation:workstream:ws-unlisted", ENV)).toBe("Workstream (name not available)");
    expect(questionOrigin("conversation:global", ENV)).toBeNull();
    expect(questionOrigin("conversation:project:/work/alpha", ENV)).toBeNull();
    expect(questionOrigin(null, ENV)).toBeNull();
  });
});
