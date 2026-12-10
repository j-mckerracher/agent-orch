import { afterEach, describe, expect, it } from "vitest";
import { ALL_CAPABILITIES } from "../../daemon/types";
import { FakeDaemon } from "../../test/fakeDaemon";
import { ALPHA, BETA, WORKSTREAM_STATE, connect, populate } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

async function live(fake: FakeDaemon) {
  const connected = await connect(fake);
  stops.push(connected.stop);
  return connected.surfaces.workstreams;
}

const keyOf = (call: { params: unknown }) => (call.params as { idempotency_key: string }).idempotency_key;
const paramsOf = (fake: FakeDaemon, method: string) => fake.callsTo(method).map((call) => call.params as Record<string, unknown>);

describe("live workstreams adapter", () => {
  it("requests the workstreams capability", () => {
    expect(ALL_CAPABILITIES).toContain("workstreams");
  });

  it("reads through workstreams.list, workstreams.get per workstream and tasks.list", async () => {
    const fake = populate(new FakeDaemon());
    await (await live(fake)).workstreams();
    expect(fake.callsTo("workstreams.list")).toHaveLength(1);
    expect(paramsOf(fake, "workstreams.get").map((params) => params.workstream_id)).toEqual(["ws-1", "ws-2"]);
    expect(fake.callsTo("tasks.list")).toHaveLength(1);
  });

  it("shares one read between concurrent calls, then reads again once it settles", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const [first, second] = await Promise.all([source.workstreams(), source.workstreams()]);
    expect(second).toBe(first);
    expect(fake.callsTo("workstreams.list")).toHaveLength(1);
    await source.workstreams();
    expect(fake.callsTo("workstreams.list")).toHaveLength(2);
  });

  it("is unsupported, with daemon provenance, when the daemon lacks the workstreams methods", async () => {
    const fake = new FakeDaemon();
    fake.projects = [];
    const result = await (await live(fake)).workstreams();
    expect(result).toMatchObject({ status: "unsupported", provenance: { kind: "daemon", id: "D9" } });
    expect(result).not.toHaveProperty("data");
  });

  it("does not call the daemon when the capability was not negotiated", async () => {
    const fake = populate(new FakeDaemon());
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "workstreams");
    const source = await live(fake);
    const result = await source.workstreams();
    expect(result.status).toBe("unsupported");
    expect(result.provenance.kind).toBe("daemon");
    expect(fake.callsTo("workstreams.list")).toHaveLength(0);
    await expect(source.create("x")).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(fake.callsTo("workstreams.create")).toHaveLength(0);
    await expect(source.prioritize("ws-1")).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(fake.callsTo("workstreams.prioritize")).toHaveLength(0);
  });

  it("keeps M5 activity when daemon refuses optional M7 capabilities", async () => {
    const fake = populate(new FakeDaemon());
    fake.unknownCapabilities = ["queue", "host", "workstreams"];
    const connected = await connect(fake);
    stops.push(connected.stop);
    expect(connected.connection.getSnapshot().status).toBe("connected");
    for (const capability of ["queue", "host", "workstreams"] as const) {
      expect(connected.connection.getSnapshot().capabilities).not.toContain(capability);
    }
    expect(await connected.surfaces.workstreams.workstreams()).toMatchObject({ status: "unsupported", provenance: { kind: "daemon" } });
    expect(await connected.surfaces.metrics.metrics()).toMatchObject({ status: "unsupported", provenance: { kind: "daemon" } });
    const activity = await connected.surfaces.activity.activity();
    if (activity.status !== "ok") throw new Error(`expected activity fallback, got ${activity.status}`);
    expect(activity.data.running.map((task) => task.taskId)).toEqual(["t-run"]);
    expect(activity.data.queued.map((task) => task.taskId).sort()).toEqual(["t-free", "t-wait"]);
    expect(activity.data.slots).toMatchObject({ status: "unsupported" });
    expect(activity.data.upNext).toMatchObject({ status: "unknown" });
    expect(activity.data.dispatchPaused).toMatchObject({ status: "unsupported" });
    expect(fake.callsTo("workstreams.list")).toHaveLength(0);
    expect(fake.callsTo("host.metrics")).toHaveLength(0);
    expect(fake.callsTo("queue.snapshot")).toHaveLength(0);
    expect(fake.callsTo("tasks.list")).toHaveLength(1);
    expect(fake.callsTo("approvals.list")).toHaveLength(1);
  });

  it("creates a workstream and returns the daemon's id and revision", async () => {
    const fake = populate(new FakeDaemon());
    const receipt = await (await live(fake)).create("Gamma", "why");
    expect(receipt).toMatchObject({ revision: 1 });
    expect(receipt.id).toMatch(/^ws-/);
    expect(paramsOf(fake, "workstreams.create")).toEqual([{ title: "Gamma", summary: "why", idempotency_key: expect.any(String) }]);
  });

  it("prioritizes a workstream and the next read lists it first", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const before = await source.workstreams();
    if (before.status !== "ok") throw new Error(`expected ok, got ${before.status}`);
    const last = before.data[before.data.length - 1]!.id;
    const receipt = await source.prioritize(last);
    expect(receipt).toMatchObject({ id: last });
    expect(paramsOf(fake, "workstreams.prioritize")).toEqual([{ workstream_id: last, idempotency_key: expect.any(String) }]);
    const after = await source.workstreams();
    if (after.status !== "ok") throw new Error(`expected ok, got ${after.status}`);
    expect(after.data[0]!.id).toBe(last);
  });

  it("passes the revision the caller read and maps camelCase fields to the wire", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await source.update({ id: "ws-1", revision: 2 }, { state: "suspended" });
    await source.addObjective("ws-1", { title: "New", description: "d", gates: ["g1"] });
    await source.reviseObjective({ id: "obj-1", revision: 3 }, { title: "T", addGates: ["g3"] });
    await source.setGate({ id: "obj-1", revision: 4 }, "gate-2", "verified", "t-run");
    await source.linkTask("ws-1", "t-free", "obj-1");
    await source.unlinkTask("ws-1", "t-free");
    const strip = ({ idempotency_key: _key, ...rest }: Record<string, unknown>) => rest;
    expect(paramsOf(fake, "workstreams.update").map(strip)).toEqual([{ workstream_id: "ws-1", expected_revision: 2, state: "suspended" }]);
    expect(paramsOf(fake, "workstreams.add_objective").map(strip)).toEqual([
      { workstream_id: "ws-1", title: "New", description: "d", gates: [{ description: "g1" }] },
    ]);
    expect(paramsOf(fake, "workstreams.revise_objective").map(strip)).toEqual([
      { objective_id: "obj-1", expected_revision: 3, title: "T", add_gates: [{ description: "g3" }] },
    ]);
    expect(paramsOf(fake, "workstreams.set_gate").map(strip)).toEqual([
      { objective_id: "obj-1", expected_revision: 4, gate_id: "gate-2", state: "verified", evidence_task_id: "t-run" },
    ]);
    expect(paramsOf(fake, "workstreams.link_task").map(strip)).toEqual([{ workstream_id: "ws-1", task_id: "t-free", objective_id: "obj-1" }]);
    expect(paramsOf(fake, "workstreams.unlink_task").map(strip)).toEqual([{ workstream_id: "ws-1", task_id: "t-free" }]);
    for (const method of ["update", "add_objective", "revise_objective", "set_gate", "link_task", "unlink_task"]) {
      expect(paramsOf(fake, `workstreams.${method}`)[0]!.idempotency_key).toEqual(expect.any(String));
    }
  });

  it("declares and removes repositories with the revision the caller read", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const added = await source.addRepository({ id: "ws-1", revision: 2 }, ALPHA);
    expect(added).toMatchObject({ id: "ws-1", revision: 3 });
    await source.removeRepository({ id: "ws-1", revision: 3 }, ALPHA);
    const strip = ({ idempotency_key: _key, ...rest }: Record<string, unknown>) => rest;
    expect(paramsOf(fake, "workstreams.add_repository").map(strip)).toEqual([{ workstream_id: "ws-1", project_id: ALPHA, expected_revision: 2 }]);
    expect(paramsOf(fake, "workstreams.remove_repository").map(strip)).toEqual([{ workstream_id: "ws-1", project_id: ALPHA, expected_revision: 3 }]);
    expect(WORKSTREAM_STATE.get(fake)!.workstreams[0]!.repositories).toEqual([]);
  });

  it("maps refused repository writes to conflict or not-found and leaves the declared list unchanged", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await expect(source.addRepository({ id: "ws-1", revision: 1 }, ALPHA)).rejects.toMatchObject({ kind: "conflict" });
    await expect(source.addRepository({ id: "ws-1", revision: 2 }, "/repos/gamma")).rejects.toMatchObject({ kind: "not-found" });
    await source.addRepository({ id: "ws-1", revision: 2 }, ALPHA);
    await expect(source.addRepository({ id: "ws-1", revision: 3 }, ALPHA)).rejects.toMatchObject({ kind: "conflict" });
    await expect(source.removeRepository({ id: "ws-1", revision: 3 }, BETA)).rejects.toMatchObject({ kind: "conflict" });
    expect(WORKSTREAM_STATE.get(fake)!.workstreams[0]!.repositories).toEqual([ALPHA]);
  });

  it("creates a workstream that declares the repositories it names, sorted by the daemon", async () => {
    const fake = populate(new FakeDaemon());
    const receipt = await (await live(fake)).create("Gamma", undefined, [BETA, ALPHA]);
    expect(receipt).toMatchObject({ revision: 1 });
    expect(paramsOf(fake, "workstreams.create")[0]).toMatchObject({ title: "Gamma", repositories: [BETA, ALPHA] });
    expect(WORKSTREAM_STATE.get(fake)!.workstreams.at(-1)!.repositories).toEqual([ALPHA, BETA]);
  });

  it("maps each workstream's declared repositories and keeps them apart from the projects its tasks touch", async () => {
    const fake = populate(new FakeDaemon());
    WORKSTREAM_STATE.get(fake)!.workstreams[0]!.repositories = [ALPHA];
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    expect(result.data.map((item) => [item.id, item.repositories, item.projectIds])).toEqual([
      ["ws-1", [ALPHA], [ALPHA, BETA]],
      ["ws-2", [], []],
    ]);
  });

  it("maps each plan edit to its workstreams method, sending only the fields given", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const strip = ({ idempotency_key: _key, ...rest }: Record<string, unknown>) => rest;
    const added = await source.addTask("ws-1", { projectId: ALPHA, objective: "Add a REPL", kind: "Investigate", agent: "codex", objectiveId: "obj-1" });
    expect(added).toMatchObject({ id: added.created[0], replaced: [] });
    const policy = await source.setTaskPolicy("ws-1", "t-wait", { permission: "auto", maxRetries: 3 });
    expect(policy.replaced).toEqual(["t-wait"]);
    const moved = await source.reassignTask("ws-1", policy.id, "claude-code");
    const split = await source.splitTask("ws-1", moved.id, ["Parse", "Print"]);
    expect(split.created).toHaveLength(2);
    const combined = await source.combineTasks("ws-1", split.created, "Parse and print");
    await expect(source.removeTask("ws-1", combined.id)).resolves.toMatchObject({ id: combined.id, cancelled: true });

    expect(paramsOf(fake, "workstreams.add_task").map(strip)).toEqual([
      {
        workstream_id: "ws-1",
        objective_id: "obj-1",
        contract: {
          project_id: ALPHA,
          parent_id: null,
          objective: "Add a REPL",
          kind: "Investigate",
          agent: "codex",
          profile: "standard",
          dependencies: [],
          verification: "None",
          delivery: "LocalReview",
          execution_target: "local",
          autonomy: "ApprovalRequired",
          max_retries: 1,
          max_repairs: 1,
        },
      },
    ]);
    expect(paramsOf(fake, "workstreams.set_task_policy").map(strip)).toEqual([
      { workstream_id: "ws-1", task_id: "t-wait", permission: "auto", max_retries: 3 },
    ]);
    expect(paramsOf(fake, "workstreams.reassign_task").map(strip)).toEqual([{ workstream_id: "ws-1", task_id: policy.id, agent: "claude-code" }]);
    expect(paramsOf(fake, "workstreams.split_task").map(strip)).toEqual([
      { workstream_id: "ws-1", task_id: moved.id, objectives: ["Parse", "Print"] },
    ]);
    expect(paramsOf(fake, "workstreams.combine_tasks").map(strip)).toEqual([
      { workstream_id: "ws-1", task_ids: split.created, objective: "Parse and print" },
    ]);
    expect(paramsOf(fake, "workstreams.remove_task").map(strip)).toEqual([{ workstream_id: "ws-1", task_id: combined.id }]);
    const keys = ["add_task", "set_task_policy", "reassign_task", "split_task", "combine_tasks", "remove_task"].map(
      (method) => paramsOf(fake, `workstreams.${method}`)[0]!.idempotency_key,
    );
    expect(new Set(keys).size).toBe(6);
  });

  it("never sends a fixture id: it refuses before any request", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const refusals = [
      source.update({ id: "fixture:ws-auth", revision: 1 }, { state: "suspended" }),
      source.addObjective("fixture:ws-auth", { title: "x" }),
      source.reviseObjective({ id: "fixture:obj-1", revision: 1 }, { title: "x" }),
      source.setGate({ id: "obj-1", revision: 3 }, "gate-2", "verified", "fixture:task-1"),
      source.setGate({ id: "fixture:obj-1", revision: 3 }, "gate-2", "verified"),
      source.setGate({ id: "obj-1", revision: 3 }, "fixture:gate-1", "verified"),
      source.linkTask("ws-1", "fixture:task-1"),
      source.linkTask("fixture:ws-auth", "t-free"),
      source.linkTask("ws-1", "t-free", "fixture:obj-1"),
      source.unlinkTask("fixture:ws-auth", "t-run"),
      source.addTask("ws-1", { projectId: "fixture:project", objective: "x", kind: "Implement", agent: "codex" }),
      source.combineTasks("ws-1", ["t-wait", "fixture:task-1"], "x"),
      source.reassignTask("fixture:ws-auth", "t-wait", "codex"),
    ];
    for (const refusal of refusals) await expect(refusal).rejects.toMatchObject({ kind: "invalid-params" });
    for (const call of fake.calls) expect(JSON.stringify(call.params ?? null)).not.toContain("fixture:");
    expect(fake.calls.filter((call) => /^workstreams\.(create|update|add_|revise_|set_|link_|unlink_|split_|combine_|remove_|reassign_)/.test(call.method))).toEqual([]);
  });

  it("reuses the idempotency key after an indeterminate failure and applies the write once", async () => {
    const fake = populate(new FakeDaemon());
    fake.failNext("workstreams.update", "hang");
    const source = await live(fake);
    const change = { state: "suspended" } as const;
    await expect(source.update({ id: "ws-1", revision: 2 }, change)).rejects.toMatchObject({ kind: "timeout" });
    await source.update({ id: "ws-1", revision: 2 }, change);
    const keys = fake.callsTo("workstreams.update").map(keyOf);
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
    expect(WORKSTREAM_STATE.get(fake)!.applied.filter((entry) => entry.method === "workstreams.update")).toHaveLength(1);
  });

  it("mints a fresh key after a definitive failure, and for different parameters", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    // Stale revision: the daemon answers with a conflict, which is definitive.
    await expect(source.update({ id: "ws-1", revision: 1 }, { state: "suspended" })).rejects.toMatchObject({ kind: "conflict" });
    await source.update({ id: "ws-1", revision: 2 }, { state: "suspended" });
    await source.update({ id: "ws-1", revision: 3 }, { state: "active" });
    const keys = fake.callsTo("workstreams.update").map(keyOf);
    expect(new Set(keys).size).toBe(3);
  });

  it("maps daemon errors: conflict, not-found and invalid params", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await expect(source.setGate({ id: "obj-1", revision: 99 }, "gate-2", "verified")).rejects.toMatchObject({ kind: "conflict" });
    await expect(source.setGate({ id: "obj-missing", revision: 1 }, "gate-2", "verified")).rejects.toMatchObject({ kind: "not-found" });
    await expect(source.setGate({ id: "obj-1", revision: 3 }, "gate-1", "pending", "t-run")).rejects.toMatchObject({ kind: "invalid-params" });
    await expect(source.setGate({ id: "obj-1", revision: 3 }, "gate-1", "verified")).rejects.toMatchObject({ kind: "conflict" });
  });

  it("surfaces a task already linked elsewhere as a conflict and leaves the link alone", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await expect(source.linkTask("ws-2", "t-run")).rejects.toMatchObject({ kind: "conflict" });
    expect(WORKSTREAM_STATE.get(fake)!.links.find((link) => link.task_id === "t-run")?.workstream_id).toBe("ws-1");
  });

  it("does not report success when unlinking a task that was never linked to the workstream", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    const before = [...WORKSTREAM_STATE.get(fake)!.links];
    await expect(source.unlinkTask("ws-1", "t-free")).rejects.toMatchObject({ kind: "not-found" });
    await expect(source.unlinkTask("ws-2", "t-run")).rejects.toMatchObject({ kind: "not-found" });
    expect(fake.callsTo("workstreams.unlink_task")).toHaveLength(2);
    expect(WORKSTREAM_STATE.get(fake)!.links).toEqual(before);
    // A real link still unlinks and reports success.
    await expect(source.unlinkTask("ws-1", "t-run")).resolves.toMatchObject({ id: "t-run" });
  });

  it("marks one workstream whose detail read failed as unknown and keeps the others", async () => {
    const fake = populate(new FakeDaemon());
    const state = WORKSTREAM_STATE.get(fake)!;
    const ghost = { id: "ws-ghost", title: "Unreadable", summary: "listed only", state: "active" as const, revision: 7, repositories: [] };
    fake.stub("workstreams.list", () => [...state.workstreams, ghost]);
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    const [first, , unread] = result.data;
    expect(result.data.map((item) => item.id)).toEqual(["ws-1", "ws-2", "ws-ghost"]);
    expect(first!.unreadReason).toBeUndefined();
    expect(first!.tasks.length).toBeGreaterThan(0);
    expect(unread).toMatchObject({ title: "Unreadable", revision: 7, tasks: [], objectives: { status: "unknown" } });
    expect(unread!.counts).toMatchObject({ status: "unknown", reason: expect.stringMatching(/could not be read/i) });
    expect(unread!.counts).not.toHaveProperty("value");
    expect(unread!.unreadReason).toMatch(/could not be read.*not-found/);
  });

  it("carries the parent, the sub-workstream count, the cap hits and a sub-workstream's requests and reports", async () => {
    const fake = populate(new FakeDaemon());
    const state = WORKSTREAM_STATE.get(fake)!;
    state.workstreams.push({ id: "ws-sub", title: "Export fixes", summary: "", state: "active", revision: 1, repositories: [], parent_id: "ws-1" });
    state.coordination["ws-sub"] = {
      scope_sentence: null,
      open_tasks: 0,
      open_requests: 2,
      routed_requests: [{ id: "r-0123456789abcdef", work: "Fix the export.", answered: false, created_at: "2026-12-04T10:00:00Z" }],
      reports: [{ id: "rep-1", author: "coordinator", verb: "caveat", request_id: null, task_id: null, key: null, note: "Slow", created_at: "2026-12-04T11:00:00Z" }],
    };
    state.capHits["ws-1"] = { depth: 1, breadth: 3, last_hit_at_ms: 1_700_000_000_000 };
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    const byId = new Map(result.data.map((item) => [item.id, item]));
    expect(byId.get("ws-1")).toMatchObject({
      parentId: null,
      activeChildren: 1,
      coordination: null,
      capHits: { status: "ok", value: { depth: 1, breadth: 3, lastHitAtMs: 1_700_000_000_000 } },
    });
    expect(byId.get("ws-sub")).toMatchObject({
      parentId: "ws-1",
      activeChildren: 0,
      coordination: {
        status: "ok",
        value: {
          openRequests: 2,
          routedRequests: [{ id: "r-0123456789abcdef", work: "Fix the export.", answered: false, createdAt: "2026-12-04T10:00:00Z" }],
          reports: [{ id: "rep-1", verb: "caveat", note: "Slow", createdAt: "2026-12-04T11:00:00Z" }],
        },
      },
    });
  });

  it("counts only sub-workstreams that are not archived", async () => {
    const fake = populate(new FakeDaemon());
    const state = WORKSTREAM_STATE.get(fake)!;
    state.workstreams.push(
      { id: "ws-live", title: "Live", summary: "", state: "active", revision: 1, repositories: [], parent_id: "ws-1" },
      { id: "ws-done", title: "Done", summary: "", state: "archived", revision: 1, repositories: [], parent_id: "ws-1" },
    );
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    expect(result.data.find((item) => item.id === "ws-1")).toMatchObject({ activeChildren: 1 });
  });

  it("reads fields an older daemon does not send as unsupported, never as zero", async () => {
    const fake = populate(new FakeDaemon());
    const old = { id: "ws-sub", title: "Export fixes", summary: "", state: "active", revision: 1, repositories: [], parent_id: "ws-1" };
    fake.stub("workstreams.list", () => [old]);
    fake.stub("workstreams.get", () => ({ workstream: old, objectives: [], tasks: [], project_ids: [] }));
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    const [sub] = result.data;
    expect(sub).toMatchObject({
      parentId: "ws-1",
      activeChildren: null,
      capHits: { status: "unsupported" },
      coordination: { status: "unsupported" },
    });
    expect(sub!.capHits).not.toHaveProperty("value");
    expect(sub!.coordination).not.toHaveProperty("value");
  });

  it("keeps the parent from the list and reads cap hits and coordination as unknown when a sub-workstream's detail failed", async () => {
    const fake = populate(new FakeDaemon());
    const state = WORKSTREAM_STATE.get(fake)!;
    const ghost = { id: "ws-ghost", title: "Unreadable", summary: "", state: "active" as const, revision: 7, repositories: [], parent_id: "ws-1", active_children: 0 };
    fake.stub("workstreams.list", () => [...state.workstreams, ghost]);
    const result = await (await live(fake)).workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    const unread = result.data.find((item) => item.id === "ws-ghost");
    expect(unread).toMatchObject({
      parentId: "ws-1",
      activeChildren: 0,
      capHits: { status: "unknown" },
      coordination: { status: "unknown" },
    });
  });

  it("fails the read when every detail read fails or the failure is not about one record", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("workstreams.list", () => [{ id: "ws-ghost", title: "x", summary: "", state: "active", revision: 1 }]);
    expect(await (await live(fake)).workstreams()).toMatchObject({ status: "unavailable" });

    const second = populate(new FakeDaemon());
    second.failNext("workstreams.get", { code: -32602, message: "bad" });
    expect((await (await live(second)).workstreams()).status).toBe("unavailable");
  });

  it("refuses to unlink a task that a gate cites as evidence", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await expect(source.unlinkTask("ws-1", "t-done")).rejects.toMatchObject({ kind: "conflict" });
    await expect(source.linkTask("ws-1", "t-free", "obj-missing")).rejects.toMatchObject({ kind: "not-found" });
    expect(WORKSTREAM_STATE.get(fake)!.links.some((link) => link.task_id === "t-done")).toBe(true);
  });

  it("treats re-linking the identical link as a no-op success", async () => {
    const fake = populate(new FakeDaemon());
    const source = await live(fake);
    await source.linkTask("ws-1", "t-run", "obj-1");
    expect(WORKSTREAM_STATE.get(fake)!.links.filter((link) => link.task_id === "t-run")).toHaveLength(1);
  });

  it("never answers a failed live read with fixture data", async () => {
    const fake = populate(new FakeDaemon());
    fake.failNext("tasks.list", { code: -32603, message: "boom" });
    const result = await (await live(fake)).workstreams();
    expect(result).toMatchObject({ status: "unavailable", provenance: { kind: "daemon" } });
    expect(JSON.stringify(result)).not.toContain("fixture:");
  });
});
