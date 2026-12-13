import { describe, expect, it } from "vitest";
import { mkApproval, mkSession, mkTask } from "../../../test/fakeDaemon";
import { DaemonError } from "../../../daemon/errors";
import type { ProjectRow } from "../../../daemon/types";
import { textDependencies } from "./graph";
import { countStates, measured } from "../../../sources/surfaces/result";
import type { Workstream, WorkstreamTask } from "../../../sources/surfaces/types";
import { isWorktreeProject } from "../../repositoryPath";
import { addableRepositories, declaredRepositories, deriveLiveGroups, filterRepositories, groupsFromSource, isRegistered, progressOf, repositoryListState, requiredEvidence, selectableRepositories, touchedRepositories, workstreamStatus, type WsTask } from "./model";

const A = "/work/alpha";
const B = "/work/beta";

const ws = (id: string, dependencies: string[] = []): WsTask => ({
  id,
  projectId: A,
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
});

const link = (id: string, projectId: string, objectiveId: string | null = null, state: WorkstreamTask["state"] = "Queued"): WorkstreamTask => ({
  id,
  projectId,
  objectiveId,
  objective: "",
  state,
  agent: "unknown",
  dependencies: [],
});

const stream = (id: string, tasks: WorkstreamTask[], extra: Partial<Workstream> = {}): Workstream => ({
  id,
  title: `stream ${id}`,
  summary: "",
  state: "active",
  revision: 1,
  projectIds: [...new Set(tasks.map((task) => task.projectId))],
  repositories: [],
  tasks,
  counts: measured(countStates(tasks.map((task) => task.state)), { observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 }),
  objectives: { status: "ok", value: [], observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 },
  parentId: null,
  activeChildren: 0,
  capHits: { status: "unsupported", reason: "Not under test." },
  coordination: null,
  ...extra,
});

describe("deriveLiveGroups", () => {
  it("keeps D9 count measurements while joining fresher task records", () => {
    const t1 = mkTask("t1", A, { state: "Running", sessions: [mkSession("s1", { adapter: "codex", state: "Running" })] });
    const t2 = mkTask("t2", B, { state: "Failed", attempts: [{ attempt_number: 1, state: "Failed" }, { attempt_number: 2, state: "Failed" }] as never });
    const { groups, unlinked } = deriveLiveGroups(
      [stream("w1", [link("t1", A, "o1")], { revision: 4, state: "suspended" }), stream("w2", [link("t2", B, null, "Queued")])],
      [t1, t2],
      null,
      [],
    );
    expect(groups.map((group) => [group.id, group.state, group.revision])).toEqual([
      ["w1", "suspended", 4],
      ["w2", "active", 1],
    ]);
    expect(groups[0]!.tasks[0]).toMatchObject({ objectiveId: "o1", state: "Running", objective: "objective of t1" });
    expect(groups[0]!.tasks[0]!.workers).toEqual([{ sessionId: "s1", adapter: "codex", state: "Running" }]);
    expect(groups[1]!.tasks[0]!.attempt).toBe(2);
    expect(groups[1]!.counts).toMatchObject({ status: "ok", value: { Queued: 1, Failed: 0 } });
    expect(groups[0]!.counts).toMatchObject({ status: "ok", value: { Queued: 1, Running: 0 } });
    expect(unlinked).toEqual([]);
  });

  it("keeps D9 counts paired with their observation when AppData retains old tasks", () => {
    const sourceCounts = {
      status: "ok" as const,
      value: countStates(["Running"]),
      observedAt: "2026-01-01T11:59:55.000Z",
      ageMs: 5_000,
    };
    const source = stream("w1", [link("t1", A, null, "Running")], { counts: sourceCounts });
    const retainedTask = mkTask("t1", A, { state: "Failed" });
    const { groups } = deriveLiveGroups([source], [retainedTask], null, []);
    expect(groups[0]!.tasks[0]!.state).toBe("Failed");
    expect(groups[0]!.counts).toEqual(sourceCounts);
  });

  it("falls back to the daemon link when AppData has no record, and reports tasks no workstream links", () => {
    const { groups, unlinked } = deriveLiveGroups(
      [stream("w1", [link("t1", A, null, "Succeeded")]), stream("w2", [])],
      [mkTask("t9", B)],
      null,
      [],
    );
    expect(groups[0]!.tasks[0]).toMatchObject({ id: "t1", state: "Succeeded", workers: [], attempt: null, openable: true });
    expect(groups[1]!.tasks).toEqual([]);
    expect(unlinked.map((task) => [task.id, task.projectId, task.objectiveId])).toEqual([["t9", B, null]]);
  });

  it("does not guess unlinked tasks while a workstream is unread, since its tasks would look unlinked", () => {
    const unread = stream("w2", [], {
      counts: { status: "unknown", reason: "Details could not be read." },
      unreadReason: "Details could not be read.",
      objectives: { status: "unknown", reason: "Details could not be read." },
    });
    const { groups, unlinked, unlinkedKnown } = deriveLiveGroups(
      [stream("w1", [link("t1", A)]), unread],
      [mkTask("t1", A), mkTask("t2", B)],
      null,
      [],
    );
    expect(groups.map((group) => group.unreadReason)).toEqual([null, "Details could not be read."]);
    expect(unlinkedKnown).toBe(false);
    expect(groups[1]!.counts).toMatchObject({ status: "unknown", reason: "Details could not be read." });
    expect(groups[1]!.counts).not.toHaveProperty("value");
    expect(unlinked).toEqual([]);
  });

  it("reports no unlinked tasks while the task list is unloaded, and passes objectives through unchanged", () => {
    const objectives = { status: "unknown" as const, reason: "later" };
    const { groups, unlinked } = deriveLiveGroups([stream("w1", [], { objectives })], null, null, null);
    expect(unlinked).toEqual([]);
    expect(groups[0]!.objectives).toBe(objectives);
  });

  it("marks a task with a pending approval and ignores decided ones", () => {
    const { groups } = deriveLiveGroups(
      [stream("w1", [link("t1", A), link("t2", A)])],
      [mkTask("t1", A), mkTask("t2", A)],
      null,
      [mkApproval("a1", "t1"), mkApproval("a2", "t2", "approved")],
    );
    expect(groups[0]!.tasks.map((task) => task.pendingDecision)).toEqual([true, false]);
  });
});

describe("stalled tasks", () => {
  it("marks only the running task the daemon reports as stalled", () => {
    const { groups } = deriveLiveGroups(
      [stream("w1", [link("t1", A, null, "Running"), link("t2", A, null, "Running")])],
      [mkTask("t1", A, { state: "Running", stalled: { for_ms: 120000 } }), mkTask("t2", A, { state: "Running" })],
      null,
      [],
    );
    const [first, second] = groups[0]!.tasks;
    expect(first).toMatchObject({ id: "t1", state: "Running", stalled: true });
    expect(second).toMatchObject({ id: "t2", state: "Running", stalled: false });
  });

  it("never marks a fixture task as stalled, even while it is running", () => {
    const [group] = groupsFromSource([stream("w1", [link("t1", A, null, "Running")])]);
    expect(group!.tasks.map((task) => [task.id, task.state, task.stalled])).toEqual([["t1", "Running", false]]);
  });
});

describe("requiredEvidence", () => {
  const byId = new Map<string, { state: "Succeeded" | "Queued" }>([
    ["done", { state: "Succeeded" }],
    ["waiting", { state: "Queued" }],
  ]);
  const evidence = (state: Parameters<typeof requiredEvidence>[0]["state"], dependencies: string[] = [], approvals = []) =>
    requiredEvidence({ id: "t", state, dependencies }, byId, approvals);

  it("names unmet predecessors, treating unknown ones as unmet", () => {
    expect(evidence("Queued", ["done", "waiting", "ghost"])).toBe("Predecessors to succeed: waiting, ghost");
    expect(evidence("Created", ["done"])).toBe("None until dispatched");
  });

  it("derives from the state otherwise", () => {
    expect(evidence("Running")).toMatch(/running attempt/);
    expect(evidence("Verifying")).toMatch(/Verification result/);
    expect(evidence("Succeeded")).toMatch(/None: task succeeded/);
    expect(evidence("VerificationFailed")).toMatch(/Repair or retry/);
    expect(evidence("Failed")).toMatch(/Retry or investigation/);
    expect(evidence("Cancelled")).toMatch(/canceled/);
  });

  it("lets a pending approval take precedence and says when approvals are not loaded", () => {
    expect(requiredEvidence({ id: "t1", state: "Verifying", dependencies: [] }, byId, [mkApproval("a", "t1")])).toBe(
      "Operator decision on LocalReviewMerge approval for candidate abc123",
    );
    expect(requiredEvidence({ id: "t1", state: "Running", dependencies: [] }, byId, null)).toMatch(/approval state not loaded/);
  });
});

describe("textDependencies", () => {
  it("lists in-workstream predecessors, external ones and consumers", () => {
    const rows = textDependencies([ws("a"), ws("b", ["a", "ghost"])]);
    expect(rows[1]!.predecessors.map((task) => task.id)).toEqual(["a"]);
    expect(rows[1]!.external).toEqual(["ghost"]);
    expect(rows[0]!.consumers.map((task) => task.id)).toEqual(["b"]);
  });
});

describe("progressOf", () => {
  it("counts succeeded tasks out of all tasks", () => {
    const tasks = [{ ...ws("a"), state: "Succeeded" as const }, ws("b"), { ...ws("c"), state: "Failed" as const }];
    expect(progressOf({ tasks, unreadReason: null })).toEqual({ done: 1, total: 3 });
    expect(progressOf({ tasks: [], unreadReason: null })).toEqual({ done: 0, total: 0 });
  });

  it("is null, never zero, when the tasks could not be read", () => {
    expect(progressOf({ tasks: [], unreadReason: "tasks refresh failed" })).toBeNull();
  });
});

describe("workstreamStatus", () => {
  const group = (state: "active" | "suspended" | "archived", tasks: WsTask[] = [], unreadReason: string | null = null) => ({ state, tasks, unreadReason });

  it("reports On track for an active workstream with no pending decision", () => {
    expect(workstreamStatus(group("active", [ws("a")]))).toEqual({ label: "On track", tone: "ok" });
  });

  it("reports Needs attention when any task has a pending decision", () => {
    expect(workstreamStatus(group("active", [ws("a"), { ...ws("b"), pendingDecision: true }]))).toEqual({ label: "Needs attention", tone: "warn" });
  });

  it("lets Archived and Suspended win over a pending decision and over unreadable tasks", () => {
    const pending = [{ ...ws("a"), pendingDecision: true }];
    expect(workstreamStatus(group("archived", pending, "x"))).toEqual({ label: "Archived", tone: "neutral" });
    expect(workstreamStatus(group("suspended", pending, "x"))).toEqual({ label: "Suspended", tone: "warn" });
  });

  it("reports Tasks unknown for an active workstream whose tasks could not be read", () => {
    expect(workstreamStatus(group("active", [], "tasks refresh failed"))).toEqual({ label: "Tasks unknown", tone: "neutral" });
  });
});

describe("workstream repositories", () => {
  const registered = [{ id: A }, { id: B }, { id: "/work/gone", archived: true as const }];

  it("names each declared repository by its folder and marks it removed when the list no longer holds it", () => {
    expect(declaredRepositories([A, "/work/old"], registered)).toEqual([
      { id: A, name: "alpha", removed: false },
      { id: "/work/old", name: "old", removed: true },
    ]);
  });

  it("marks an archived repository removed, and marks nothing while the registered list is unread", () => {
    expect(declaredRepositories(["/work/gone"], registered)).toEqual([{ id: "/work/gone", name: "gone", removed: true }]);
    expect(declaredRepositories(["/work/gone", "/work/old"], null)).toEqual([
      { id: "/work/gone", name: "gone", removed: false },
      { id: "/work/old", name: "old", removed: false },
    ]);
  });

  it("offers only registered repositories that are not archived and not declared yet", () => {
    expect(addableRepositories([A], registered).map((row) => row.id)).toEqual([B]);
    expect(addableRepositories([], registered).map((row) => row.id)).toEqual([A, B]);
  });

  it("flags a linked worktree by its daemon flag or known pool container, and keeps primary checkouts under a generic worktrees folder", () => {
    expect(isWorktreeProject({ id: "/work/alpha-wt", root_state: "linked_worktree" })).toBe(true);
    expect(isWorktreeProject({ id: "/Users/me/.treehouse/motif-mcao-2e14bb/12/motif-mcao" })).toBe(true);
    expect(isWorktreeProject({ id: "/Users/me/.local/share/agent-orch/worktrees/t-1/" })).toBe(true);
    expect(isWorktreeProject({ id: "/work/alpha/.claude/worktrees/fix-parser/" })).toBe(true);
    expect(isWorktreeProject({ id: "/work/alpha/.git/worktrees/slot-1" })).toBe(true);
    expect(isWorktreeProject({ id: "/work/alpha/.Worktrees/fix" })).toBe(true);
    expect(isWorktreeProject({ id: "/work/alpha/.worktrees/fix" })).toBe(true);
    expect(isWorktreeProject({ id: "C:\\src\\alpha\\.treehouse\\slot-3" })).toBe(true);
    expect(isWorktreeProject({ id: "/code/worktrees/service" })).toBe(false);
    expect(isWorktreeProject({ id: "/work/worktrees" })).toBe(false);
    expect(isWorktreeProject({ id: "C:\\work\\worktrees\\" })).toBe(false);
    expect(isWorktreeProject({ id: A, root_state: "not_git" })).toBe(false);
  });

  it("offers only registered repositories that are not archived and not worktrees", () => {
    const rows: ProjectRow[] = [
      { id: A },
      { id: "/work/alpha-wt", root_state: "linked_worktree" },
      { id: "/work/alpha/.treehouse/slot-3" },
      { id: "/work/alpha/.claude/worktrees/fix" },
      { id: "/code/worktrees/service" },
      { id: "/work/worktrees" },
      { id: B },
      { id: "/work/gone", archived: true },
    ];
    expect(selectableRepositories(rows).map((row) => row.id)).toEqual([A, "/code/worktrees/service", "/work/worktrees", B]);
  });

  it("filters repositories by folder name or path, ignoring case and surrounding spaces, and keeps them all for a blank query", () => {
    const rows: ProjectRow[] = [{ id: "/Work/Alpha" }, { id: B }, { id: "/code/Gamma-Service" }];
    expect(filterRepositories(rows, "   ").map((row) => row.id)).toEqual(["/Work/Alpha", B, "/code/Gamma-Service"]);
    expect(filterRepositories(rows, "  ALPHA ").map((row) => row.id)).toEqual(["/Work/Alpha"]);
    expect(filterRepositories(rows, "/work/").map((row) => row.id)).toEqual(["/Work/Alpha", B]);
    expect(filterRepositories(rows, "nothing-here")).toEqual([]);
  });

  it("never offers a linked worktree as an addable repository", () => {
    const rows: ProjectRow[] = [{ id: A }, { id: B }, { id: "/work/beta/.treehouse/slot-1" }];
    expect(addableRepositories([], rows).map((row) => row.id)).toEqual([A, B]);
    expect(addableRepositories([A], rows).map((row) => row.id)).toEqual([B]);
  });

  it("lists the touched repositories the workstream does not declare", () => {
    expect(touchedRepositories({ projectIds: [A, B], repositories: [A] })).toEqual([B]);
    expect(touchedRepositories({ projectIds: [], repositories: [A] })).toEqual([]);
  });

  it("counts a repository as registered only while its row is listed and not archived", () => {
    expect(isRegistered(A, registered)).toBe(true);
    expect(isRegistered("/work/gone", registered)).toBe(false);
    expect(isRegistered("/work/old", registered)).toBe(false);
  });

  it("reads the repository list as loading, failed, stale or ready", () => {
    const failure = new DaemonError("disconnected", "connection lost");
    expect(repositoryListState({ status: "idle", data: null, error: null })).toBe("loading");
    expect(repositoryListState({ status: "loading", data: null, error: null })).toBe("loading");
    expect(repositoryListState({ status: "error", data: null, error: failure })).toBe("failed");
    expect(repositoryListState({ status: "error", data: registered, error: failure })).toBe("stale");
    expect(repositoryListState({ status: "loading", data: registered, error: null })).toBe("ready");
    expect(repositoryListState({ status: "ready", data: registered, error: null })).toBe("ready");
  });

  it("carries each workstream's declared repositories onto its group", () => {
    const [group] = deriveLiveGroups([stream("w1", [link("t1", A)], { repositories: [A] })], [], null, null).groups;
    expect(group!.repositories).toEqual([A]);
  });
});
