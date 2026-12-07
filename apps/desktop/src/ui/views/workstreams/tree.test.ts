import { describe, expect, it } from "vitest";
import type { CoordinatorState, Workstream } from "../../../sources/surfaces/types";
import { countStates } from "../../../sources/surfaces/result";
import type { WsGroup, WsTask } from "./model";
import type { TaskState } from "../../../daemon/types";
import {
  childSummaryOf,
  nameDirectoryOf,
  nestUnderParents,
  openTasksOf,
  relativesOf,
  visibleGroups,
  workstreamPath,
  type TreeRow,
} from "./tree";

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

const task = (id: string, state: TaskState): WsTask => ({
  id,
  projectId: "/work/alpha",
  objectiveId: null,
  objective: "",
  state,
  agent: "codex",
  dependencies: [],
  workers: [],
  attempt: null,
  requiredEvidence: "",
  pendingDecision: false,
  stalled: false,
  openable: true,
  contract: null,
  permission: null,
});

const stream = (id: string, over: Partial<Workstream> = {}): Workstream => ({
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
  parentId: null,
  activeChildren: 0,
  capHits: { status: "unsupported", reason: "Not under test." },
  coordination: null,
  ...over,
});

const rowsOf = (rows: Array<TreeRow<WsGroup>>) => rows.map(({ item, nested }) => `${nested ? "  " : ""}${item.id}`);

describe("nestUnderParents", () => {
  it("lists each parent with its sub-workstreams directly under it, keeping list order at both levels", () => {
    const items = [
      group("a"),
      group("a1", { parentId: "a" }),
      group("b"),
      group("a2", { parentId: "a" }),
      group("b1", { parentId: "b" }),
    ];
    const rows = nestUnderParents(items, (item) => item.id, (item) => item.parentId);
    expect(rows.map(({ item, nested }) => [item.id, nested])).toEqual([
      ["a", false],
      ["a1", true],
      ["a2", true],
      ["b", false],
      ["b1", true],
    ]);
  });

  it("does not drop or duplicate a row whose parent is absent, and never nests below the second level", () => {
    const items = [group("orphan", { parentId: "gone" }), group("a"), group("a1", { parentId: "a" }), group("deep", { parentId: "a1" })];
    const rows = nestUnderParents(items, (item) => item.id, (item) => item.parentId);
    expect(rows.map(({ item, nested }) => [item.id, nested])).toEqual([
      ["orphan", false],
      ["a", false],
      ["a1", true],
      ["deep", false],
    ]);
  });
});

describe("visibleGroups", () => {
  const groups = [
    group("alpha", { title: "Alpha", activeChildren: 2 }),
    group("parser", { title: "Parser", parentId: "alpha", projectIds: ["/work/parser-lib"] }),
    group("docs", { title: "Docs", parentId: "alpha" }),
    group("beta", { title: "Beta" }),
  ];

  it("shows the two-level tree for the tab's state", () => {
    expect(rowsOf(visibleGroups(groups, "active", ""))).toEqual(["alpha", "  parser", "  docs", "beta"]);
    expect(visibleGroups(groups, "suspended", "")).toEqual([]);
  });

  it("keeps the parent in view when only a sub-workstream matches, and hides its other sub-workstreams", () => {
    expect(rowsOf(visibleGroups(groups, "active", "docs"))).toEqual(["alpha", "  docs"]);
    expect(rowsOf(visibleGroups(groups, "active", "PARSER-LIB"))).toEqual(["alpha", "  parser"]);
  });

  it("shows all sub-workstreams of a parent that matches, as context", () => {
    expect(rowsOf(visibleGroups(groups, "active", "alpha"))).toEqual(["alpha", "  parser", "  docs"]);
  });

  it("shows nothing when nothing matches", () => {
    expect(visibleGroups(groups, "active", "zzz")).toEqual([]);
  });

  it("lists a sub-workstream whose parent is archived or missing as a row of its own in its own tab", () => {
    const tree = [
      group("old", { title: "Old", state: "archived" }),
      group("kept", { title: "Kept", parentId: "old" }),
      group("lost", { title: "Lost", parentId: "never-listed" }),
      group("top", { title: "Top" }),
    ];
    const active = visibleGroups(tree, "active", "");
    expect(active.map(({ item, nested }) => [item.id, nested])).toEqual([
      ["kept", false],
      ["lost", false],
      ["top", false],
    ]);
    expect(rowsOf(visibleGroups(tree, "archived", ""))).toEqual(["old"]);
    // A search for the stranded row still finds it, with no parent row to keep.
    expect(rowsOf(visibleGroups(tree, "active", "lost"))).toEqual(["lost"]);
  });
});

describe("relativesOf", () => {
  const groups = [
    group("p", { activeChildren: 2 }),
    group("c1", { parentId: "p" }),
    group("c2", { parentId: "p" }),
    group("done", { parentId: "p", state: "archived" }),
    group("other"),
  ];

  it("gives a parent its non-archived sub-workstreams and a sub-workstream its parent", () => {
    expect(relativesOf(groups, groups[0]!).children.map((child) => child.id)).toEqual(["c1", "c2"]);
    expect(relativesOf(groups, groups[1]!).parent?.id).toBe("p");
    expect(relativesOf(groups, groups[4]!)).toEqual({ parent: null, children: [] });
  });

  it("gives no parent when the parent is not in the list, so the view can say it was not found", () => {
    expect(relativesOf(groups, group("lost", { parentId: "never-listed" })).parent).toBeNull();
  });
});

describe("childSummaryOf", () => {
  const coordination = (over: Partial<CoordinatorState> = {}): WsGroup["coordination"] => ({
    status: "ok",
    value: { scopeSentence: null, openTasks: 0, openRequests: 0, routedRequests: [], reports: [], ...over },
    ...OBSERVED,
  });
  const report = (id: string, verb: string, note: string | null) => ({
    id,
    author: "coordinator",
    verb,
    requestId: null,
    taskId: null,
    key: null,
    note,
    createdAt: "2026-01-01T00:00:00.000Z",
  });

  it("counts open tasks from the task counts and reads open requests and the newest report from the coordination", () => {
    const child = group("c", {
      parentId: "p",
      tasks: [task("t1", "Created"), task("t2", "Running"), task("t3", "Running"), task("t4", "Succeeded"), task("t5", "Failed")],
      coordination: coordination({ openRequests: 2, reports: [report("r2", "blocked", "Waiting on a review"), report("r1", "caveat", null)] }),
    });
    const summary = childSummaryOf(child);
    expect(summary.openTasks).toBe(3);
    expect(summary.openRequests).toBe(2);
    expect(summary.newestReport).toEqual({ kind: "report", report: report("r2", "blocked", "Waiting on a review") });
  });

  it("keeps a real zero apart from an unknown count", () => {
    const quiet = childSummaryOf(group("c", { parentId: "p", coordination: coordination() }));
    expect(quiet).toMatchObject({ openTasks: 0, openRequests: 0, newestReport: { kind: "none" } });

    const unread = childSummaryOf(
      group("c", {
        parentId: "p",
        unreadReason: "Details could not be read.",
        counts: { status: "unknown", reason: "Details could not be read." },
        coordination: { status: "unknown", reason: "Details could not be read." },
      }),
    );
    expect(unread).toMatchObject({
      openTasks: null,
      openRequests: null,
      newestReport: { kind: "unknown", reason: "Details could not be read." },
    });
  });
});

describe("openTasksOf", () => {
  it("is null while the tasks could not be read, and a real zero when there are none", () => {
    expect(openTasksOf(group("c", { unreadReason: "Details could not be read." }))).toBeNull();
    expect(openTasksOf(group("c"))).toBe(0);
  });

  it("follows the live task rows, so a task that finishes lowers it while the counts snapshot is stale", () => {
    const stale = group("c", {
      counts: { status: "ok", value: { ...countStates([]), Running: 2 }, ...OBSERVED },
      tasks: [task("t1", "Running"), task("t2", "Running")],
    });
    expect(openTasksOf(stale)).toBe(2);
    // The same snapshot of counts, after one task finished.
    expect(openTasksOf({ ...stale, tasks: [task("t1", "Succeeded"), task("t2", "Running")] })).toBe(1);
    expect(openTasksOf({ ...stale, tasks: [task("t1", "Succeeded"), task("t2", "Failed")] })).toBe(0);
  });
});

describe("name directory", () => {
  const list = [
    stream("p", { title: "Alpha stream", objectives: { status: "ok", value: [{ id: "obj-1", title: "Plan the fixes", description: "", revision: 1, gates: [] }], ...OBSERVED } }),
    stream("c", { title: "Export fixes", parentId: "p" }),
  ];

  it("names workstreams and objectives by id and records each sub-workstream's parent", () => {
    const directory = nameDirectoryOf(list);
    expect(directory.names.get("p")).toBe("Alpha stream");
    expect(directory.names.get("obj-1")).toBe("Plan the fixes");
    expect([...directory.parents]).toEqual([["c", "p"]]);
  });

  it("writes a sub-workstream as parent › child and a top-level workstream as its title", () => {
    const directory = nameDirectoryOf(list);
    expect(workstreamPath("c", directory)).toBe("Alpha stream › Export fixes");
    expect(workstreamPath("p", directory)).toBe("Alpha stream");
  });

  it("reads an unloaded title as a gap and never prints the id", () => {
    const parents = new Map([["c", "p"]]);
    expect(workstreamPath("c", { names: new Map([["p", "Alpha stream"]]), parents })).toBe("Alpha stream › Sub-workstream (name not available)");
    expect(workstreamPath("c", { names: new Map([["c", "Export fixes"]]), parents })).toBe("Parent workstream (name not available) › Export fixes");
    expect(workstreamPath("unlisted-id", { names: new Map(), parents: new Map() })).toBe("Workstream (name not available)");
  });
});
