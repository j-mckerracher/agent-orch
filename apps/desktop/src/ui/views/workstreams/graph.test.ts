import { describe, expect, it } from "vitest";
import { agentKeyOf, layoutGraph, stationVisualStateOf, type StationVisualState } from "./graph";
import type { WsTask } from "./model";

const task = (id: string, dependencies: string[] = [], overrides: Partial<WsTask> = {}): WsTask => ({
  id,
  projectId: "/work/alpha",
  objectiveId: null,
  objective: `do ${id}`,
  state: "Queued",
  agent: "codex",
  dependencies,
  workers: [],
  attempt: null,
  requiredEvidence: "",
  pendingDecision: false,
  stalled: false,
  openable: true,
  contract: null,
  permission: null,
  ...overrides,
});

describe("layoutGraph", () => {
  it("puts independent tasks at depth 0, in order, each ready to start", () => {
    const layout = layoutGraph([task("a"), task("b"), task("c")]);
    expect(layout.nodes.map((node) => node.task.id)).toEqual(["a", "b", "c"]);
    expect(layout.nodes.map((node) => node.layer)).toEqual([0, 0, 0]);
    expect(layout.nodes.map((node) => node.visualState)).toEqual(["ready", "ready", "ready"]);
    expect(layout.total).toBe(3);
    expect(layout.done).toBe(0);
    expect(layout.criticalCount).toBe(0);
  });

  it("wraps a depth into sub-columns of four stations", () => {
    const layout = layoutGraph([task("a"), task("b"), task("c"), task("d"), task("e")]);
    const byId = new Map(layout.nodes.map((node) => [node.task.id, node]));
    expect(byId.get("e")).toMatchObject({ subCol: 1, subRow: 0 });
    expect(byId.get("d")).toMatchObject({ subCol: 0, subRow: 3 });
  });

  it("places a chain left to right and draws each dependency as a cubic Bezier", () => {
    const layout = layoutGraph([task("a"), task("b", ["a"]), task("c", ["b"])]);
    const byId = new Map(layout.nodes.map((node) => [node.task.id, node]));
    expect(byId.get("a")!.x).toBeLessThan(byId.get("b")!.x);
    expect(byId.get("b")!.x).toBeLessThan(byId.get("c")!.x);
    expect(layout.edges.map((edge) => [edge.from, edge.to])).toEqual([
      ["a", "b"],
      ["b", "c"],
    ]);
    for (const edge of layout.edges) expect(edge.path).toMatch(/^M \d+ \d+ C \d+ \d+, \d+ \d+, \d+ \d+$/);
  });

  it("caps the drawing at 80 stations and still counts every task", () => {
    const layout = layoutGraph(Array.from({ length: 150 }, (_, index) => task(`t${index}`)));
    expect(layout.nodes).toHaveLength(80);
    expect(layout.omitted).toBe(70);
    expect(layout.total).toBe(150);
    expect(layout.stateCounts.ready).toBe(150);
  });

  it("marks only the longest open chain as critical", () => {
    const layout = layoutGraph([
      task("doneRoot", [], { state: "Succeeded" }),
      task("a", ["doneRoot"], { state: "Running" }),
      task("b", ["a"]),
      task("c", ["b"]),
      task("d", ["doneRoot"]),
    ]);
    expect(
      layout.nodes
        .filter((node) => node.criticalPath)
        .map((node) => node.task.id)
        .sort(),
    ).toEqual(["a", "b", "c"]);
    expect(layout.criticalCount).toBe(3);
    expect(Object.fromEntries(layout.edges.map((edge) => [`${edge.from}>${edge.to}`, edge.criticalPath]))).toEqual({
      "doneRoot>a": false,
      "doneRoot>d": false,
      "a>b": true,
      "b>c": true,
    });
  });

  it("reports a dependency cycle and still gives every task a station", () => {
    const layout = layoutGraph([task("a", ["b"]), task("b", ["a"])]);
    expect(layout.cyclic).toBe(true);
    expect(layout.nodes.map((node) => node.task.id).sort()).toEqual(["a", "b"]);
  });

  it("counts every task by agent, most tasks first", () => {
    const layout = layoutGraph([task("a", [], { agent: "codex" }), task("b", [], { agent: "codex" }), task("c", [], { agent: "claude" })]);
    expect(layout.agents).toEqual([
      { key: "codex", count: 2 },
      { key: "claude", count: 1 },
    ]);
  });
});

describe("stationVisualStateOf", () => {
  it.each<[string, WsTask, WsTask[], StationVisualState]>([
    ["a Succeeded task is succeeded", task("t", [], { state: "Succeeded" }), [], "succeeded"],
    ["a Running task is running", task("t", [], { state: "Running" }), [], "running"],
    ["a Running task the daemon reports as stalled is stalled", task("t", [], { state: "Running", stalled: true }), [], "stalled"],
    ["a Verifying task is verifying", task("t", [], { state: "Verifying" }), [], "verifying"],
    ["a Waiting task is waiting", task("t", [], { state: "Waiting" }), [], "waiting"],
    ["a queued task with a pending decision is waiting", task("t", [], { pendingDecision: true }), [], "waiting"],
    ["a VerificationFailed task is verification_failed", task("t", [], { state: "VerificationFailed" }), [], "verification_failed"],
    ["a Failed task is failed", task("t", [], { state: "Failed" }), [], "failed"],
    ["a Cancelled task is cancelled", task("t", [], { state: "Cancelled" }), [], "cancelled"],
    ["a queued task whose only predecessor succeeded is ready", task("t", ["p"]), [task("p", [], { state: "Succeeded" })], "ready"],
    ["a queued task whose only predecessor is running is queued", task("t", ["p"]), [task("p", [], { state: "Running" })], "queued"],
    ["a queued task whose predecessor is outside the list is queued", task("t", ["ghost"]), [], "queued"],
  ])("%s", (_name, subject, others, expected) => {
    expect(stationVisualStateOf(subject, new Map(others.map((other) => [other.id, other])))).toBe(expected);
  });
});

describe("agentKeyOf", () => {
  it("names the adapter that ran the task last", () => {
    const worked = task("t", [], {
      agent: "claude",
      workers: [
        { sessionId: "s1", adapter: "claude", state: "Succeeded" },
        { sessionId: "s2", adapter: "codex", state: "Running" },
      ],
    });
    expect(agentKeyOf(worked)).toBe("codex");
  });

  it("falls back to the agent the contract asks for when no session ran", () => {
    expect(agentKeyOf(task("t", [], { agent: "claude" }))).toBe("claude");
  });

  it("names a task with a blank agent unassigned", () => {
    expect(agentKeyOf(task("t", [], { agent: "  " }))).toBe("unassigned");
  });
});

describe("criticalPath edges", () => {
  it("marks only edges on the selected longest open chain, not shortcut edges between critical endpoints", () => {
    const a = task("a", [], { state: "Running" });
    const b = task("b", ["a"], { state: "Queued" });
    const c = task("c", ["a", "b"], { state: "Queued" });
    const layout = layoutGraph([a, b, c]);
    const edgeByKey = new Map(layout.edges.map((e) => [`${e.from}>${e.to}`, e.criticalPath]));
    expect(edgeByKey.get("a>b")).toBe(true);
    expect(edgeByKey.get("b>c")).toBe(true);
    expect(edgeByKey.get("a>c")).toBe(false);
  });
});
