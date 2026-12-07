import { describe, expect, it } from "vitest";
import {
  agentKeyOf,
  LANE_GAP,
  layoutCompletionGrid,
  layoutGraph,
  layoutMultiLaneGraph,
  progressLanesOf,
  stationVisualStateOf,
  TILE_SIZE,
  type StationVisualState,
  type SubwayLaneInput,
} from "./graph";
import type { WsGroup, WsTask } from "./model";
import { countStates } from "../../../sources/surfaces/result";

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

const OBSERVED = { observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 };
const group = (id: string, over: Partial<WsGroup> = {}): WsGroup => ({
  id,
  title: id,
  summary: "",
  state: "active",
  revision: 1,
  projectIds: [],
  repositories: [],
  tasks: [],
  counts: { status: "ok", value: countStates([]), ...OBSERVED },
  objectives: { status: "ok", value: [], ...OBSERVED },
  unreadReason: null,
  parentId: null,
  activeChildren: 0,
  capHits: { status: "ok", value: { depth: 0, breadth: 0, lastHitAtMs: null }, ...OBSERVED },
  coordination: null,
  ...over,
});
const lane = (id: string, tasks: WsTask[], over: Partial<SubwayLaneInput> = {}): SubwayLaneInput => ({
  id,
  title: id,
  tasks,
  unreadReason: null,
  isChild: false,
  ...over,
});

describe("layoutMultiLaneGraph", () => {
  it("AC1: a child's depth column lines up with the parent's, and the child lane sits one gap below the parent band", () => {
    const layout = layoutMultiLaneGraph([
      lane("parent", [task("a", [], { state: "Succeeded" }), task("b", ["a"])]),
      lane("child", [task("c", ["a"], { state: "Succeeded" }), task("d", [], { state: "Succeeded" })], { isChild: true }),
    ]);
    const byId = new Map(layout.nodes.map((node) => [node.task.id, node]));
    // Depth 1 starts at 220 + 104 + 40, so both depth-1 stations sit there.
    expect(byId.get("b")!.x).toBe(364);
    expect(byId.get("c")!.x).toBe(byId.get("b")!.x);
    expect(layout.lanes[1].topY).toBe(layout.lanes[0].height + LANE_GAP);
    expect(layout.lanes.map((placed) => [placed.done, placed.total, placed.pct])).toEqual([
      [1, 2, 50],
      [2, 2, 100],
    ]);
  });

  it("AC2: a dependency on a task in another lane is a cross-lane edge, and it is never critical", () => {
    const layout = layoutMultiLaneGraph([
      lane("parent", [task("a", [], { state: "Running" }), task("b", ["a"])]),
      lane("child", [task("c", ["a"])], { isChild: true }),
    ]);
    const edgeOf = (from: string, to: string) => layout.edges.find((edge) => edge.from === from && edge.to === to)!;
    expect(edgeOf("a", "b").criticalPath).toBe(true);
    expect(edgeOf("a", "c")).toMatchObject({ crossLane: true, criticalPath: false });
    expect(edgeOf("a", "c").path).toMatch(/^M \d+ \d+ C/);
  });

  it("AC3: an unreadable child lane keeps its reason, has null counts, and draws no stations", () => {
    const layout = layoutMultiLaneGraph([
      lane("parent", [task("a")]),
      lane("child", [], { unreadReason: "daemon refused", isChild: true }),
    ]);
    expect(layout.lanes[1]).toMatchObject({ unreadReason: "daemon refused", done: null, total: null, pct: null });
    expect(layout.nodes.filter((node) => node.laneId === "child")).toEqual([]);
  });

  it("caps the drawing at 80 stations across lanes, giving the first lane its tasks first", () => {
    const layout = layoutMultiLaneGraph([
      lane("parent", Array.from({ length: 50 }, (_, index) => task(`p${index}`))),
      lane("child", Array.from({ length: 50 }, (_, index) => task(`c${index}`)), { isChild: true }),
    ]);
    expect(layout.nodes).toHaveLength(80);
    expect(layout.nodes.filter((node) => node.laneId === "parent")).toHaveLength(50);
    expect(layout.omitted).toBe(20);
  });

  it("lays a task that two lanes name out once, in the first lane", () => {
    const layout = layoutMultiLaneGraph([
      lane("parent", [task("a"), task("b")]),
      lane("child", [task("b"), task("c")], { isChild: true }),
    ]);
    expect(layout.nodes.filter((node) => node.task.id === "b").map((node) => node.laneId)).toEqual(["parent"]);
    expect(layout.lanes[1].total).toBe(1);
    expect(layout.total).toBe(3);
  });
});

describe("layoutGraph as one self lane", () => {
  it("AC6: a chain keeps the DPES-1290 coordinates, with depth columns at 220, 364 and 508 and one row at y 30", () => {
    // Depth d starts at 220 + 144 * d, where 144 = SUB_COL_W + DEPTH_GAP. One row is 30 + 54 + 28 = 112 tall.
    // Width is max(680, 220 + 3 * 144 + 24) = 680.
    const layout = layoutGraph([task("a"), task("b", ["a"]), task("c", ["b"])]);
    expect(layout.nodes.map((node) => [node.task.id, node.x, node.y, node.laneId])).toEqual([
      ["a", 220, 30, "self"],
      ["b", 364, 30, "self"],
      ["c", 508, 30, "self"],
    ]);
    expect(layout.edges.every((edge) => !edge.crossLane)).toBe(true);
    expect(layout.width).toBe(680);
    expect(layout.height).toBe(112);
  });

  it("D7: an empty workstream is one empty 72px lane of width 680, not 0x0", () => {
    expect(layoutGraph([])).toMatchObject({ nodes: [], edges: [], width: 680, height: 72, total: 0 });
  });
});

describe("progressLanesOf", () => {
  it("omits the workstream's own lane when it has no tasks and an active child exists (D4)", () => {
    const lanes = progressLanesOf(group("parent"), [group("child", { parentId: "parent", tasks: [task("x")] })]);
    expect(lanes.map((placed) => [placed.id, placed.isChild])).toEqual([["child", true]]);
  });

  it("keeps the workstream's own lane when no child is active", () => {
    const lanes = progressLanesOf(group("parent"), [group("gone", { state: "archived" })]);
    expect(lanes.map((placed) => placed.id)).toEqual(["parent"]);
  });

  it("leaves archived children out, and keeps an unreadable child with its reason", () => {
    const lanes = progressLanesOf(group("parent", { tasks: [task("a")] }), [
      group("live"),
      group("done", { state: "archived" }),
      group("broken", { unreadReason: "daemon refused" }),
    ]);
    expect(lanes.map((placed) => placed.id)).toEqual(["parent", "live", "broken"]);
    expect(lanes[2]).toMatchObject({ isChild: true, unreadReason: "daemon refused" });
  });
});

describe("layoutCompletionGrid", () => {
  it("wraps tiles at the column boundary, and derives each position from the grid formulas", () => {
    // A 240px body fits 11 columns of 22px: (240 + 4) / 22 rounds down to 11.
    const tasks = Array.from({ length: 12 }, (_, index) => task(`t${index}`));
    const layout = layoutCompletionGrid([lane("p", tasks)], 240);
    const [section] = layout.sections;
    const at = (index: number) => [section.tiles[index].x, section.tiles[index].y];
    expect(at(0)).toEqual([16, 42]); // x 16 + 0 * 22; y 16 + 26 + 0 * 22
    expect(at(10)).toEqual([236, 42]); // x 16 + 10 * 22
    expect(at(11)).toEqual([16, 64]); // second row: x 16; y 16 + 26 + 1 * 22
    expect(section.height).toBe(82); // 26 + 2 rows * 22 + 12
    expect(layout.height).toBe(116); // 16 + 82 + LANE_GAP 10 + 8
  });

  it("counts done and percent per section, and gives an unreadable section no tiles and a 48px height", () => {
    const layout = layoutCompletionGrid([
      lane("p", [task("a", [], { state: "Succeeded" }), task("b"), task("c"), task("d")]),
      lane("broken", [], { unreadReason: "boom", isChild: true }),
    ]);
    expect(layout.sections[0]).toMatchObject({ done: 1, total: 4, pct: 25, topY: 16, height: 60 });
    expect(layout.sections[1]).toMatchObject({ tiles: [], done: null, total: null, pct: null, topY: 86, height: 48 });
  });

  it("gives each tile its station's state and agent, and draws every task with no cap", () => {
    const running = task("r", [], { state: "Running", agent: "claude" });
    const waiting = task("w", ["r"]);
    const byId = new Map([running, waiting].map((item) => [item.id, item]));
    const [first, second] = layoutCompletionGrid([lane("p", [running, waiting])]).sections[0].tiles;
    expect(first).toMatchObject({ visualState: "running", agentKey: "claude", size: TILE_SIZE });
    expect(first.visualState).toBe(stationVisualStateOf(running, byId));
    expect(second.visualState).toBe(stationVisualStateOf(waiting, byId));
    expect(second.agentKey).toBe(agentKeyOf(waiting));
    const many = layoutCompletionGrid([lane("p", Array.from({ length: 100 }, (_, index) => task(`t${index}`)))]);
    expect(many.sections[0].tiles).toHaveLength(100);
  });
});
