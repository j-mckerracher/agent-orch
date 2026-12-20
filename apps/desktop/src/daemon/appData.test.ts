import { afterEach, describe, expect, it, vi } from "vitest";
import { AppData, PROPOSALS_REFRESH_MS, timelineKey } from "./appData";
import { ConnectionManager } from "./connection";
import { DaemonError } from "./errors";
import { M5_03_CAPABILITIES, OPTIONAL_CAPABILITIES, type OutputLine, type TaskSubmission } from "./types";
import { FakeDaemon, mkEvent, mkSession, mkTask, until } from "../test/fakeDaemon";

const submission: TaskSubmission = {
  project_id: "/repo",
  parent_id: null,
  objective: "do it",
  kind: "Implement",
  profile: "standard",
  agent: "fake-agent",
  dependencies: [],
  verification: "None",
  delivery: "LocalReview",
  autonomy: "ApprovalRequired",
  max_retries: 1,
  max_repairs: 1,
};

const disposables: Array<() => void> = [];
afterEach(() => {
  while (disposables.length) disposables.pop()!();
});

function setup(fake: FakeDaemon, options: { maxAutoAttempts?: number } = {}) {
  const connection = new ConnectionManager({
    connector: fake,
    backoffMs: [5],
    requestTimeoutMs: 100,
    ...options,
  });
  const data = new AppData(connection, { coalesceMs: 10 });
  disposables.push(() => {
    connection.stop();
    data.dispose();
  });
  return { connection, data };
}

const status = (c: ConnectionManager) => c.getSnapshot().status;

describe("ConnectionManager", () => {
  it("connects, records negotiated capabilities, and tracks the last sequence", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null), mkEvent(2, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    await until(() => connection.getSnapshot().lastSequence === 2);
    expect(connection.getSnapshot().capabilities).toContain("tasks");
    expect(connection.getSnapshot().lastEventAt).not.toBeNull();
  });

  it("does not retry an authentication failure", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("auth", "bad token", -32001);
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "auth-failed");
    await new Promise((r) => setTimeout(r, 40));
    expect(status(connection)).toBe("auth-failed");
    expect(fake.channels).toHaveLength(0);
  });

  it.each([
    ["version", -32003],
    ["capability-unavailable", -32002],
  ] as const)("reports %s as incompatible and does not retry", async (kind, code) => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError(kind, "nope", code);
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "incompatible");
    await new Promise((r) => setTimeout(r, 40));
    expect(status(connection)).toBe("incompatible");
  });

  it("requests every capability first and makes one handshake when the daemon offers them all", async () => {
    const fake = new FakeDaemon();
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    expect(fake.openRequests).toHaveLength(1);
    for (const capability of OPTIONAL_CAPABILITIES) {
      expect(fake.openRequests[0]).toContain(capability);
      expect(connection.getSnapshot().capabilities).toContain(capability);
    }
  });

  it("stays connected without the optional capabilities an older daemon refuses", async () => {
    const fake = new FakeDaemon();
    fake.unknownCapabilities = ["queue", "host", "workstreams"];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    expect(fake.openRequests[0]).toEqual(expect.arrayContaining([...OPTIONAL_CAPABILITIES]));
    const final = fake.openRequests[fake.openRequests.length - 1];
    for (const capability of ["queue", "host", "workstreams"] as const) {
      expect(final).not.toContain(capability);
      expect(connection.getSnapshot().capabilities).not.toContain(capability);
    }
    expect(final).toContain("tasks");
    expect(connection.getSnapshot().capabilities).toContain("tasks");
  });

  it("keeps the supported optional capabilities when the daemon refuses only conversation_images", async () => {
    const fake = new FakeDaemon();
    fake.unknownCapabilities = ["conversation_images"];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const { capabilities } = connection.getSnapshot();
    expect(capabilities).not.toContain("conversation_images");
    for (const capability of OPTIONAL_CAPABILITIES.filter((name) => name !== "conversation_images")) {
      expect(capabilities).toContain(capability);
    }
    expect(fake.live).toHaveLength(1);
  });

  it("survives the live-channel cap while probing optional capabilities sequentially", async () => {
    const fake = new FakeDaemon();
    fake.maxLiveChannels = 8;
    fake.closeDelayMs = 0;
    fake.unknownCapabilities = ["queue", "host", "workstreams"];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    expect(fake.capRefusals).toBe(0);
    const { capabilities } = connection.getSnapshot();
    for (const capability of M5_03_CAPABILITIES.filter((c) => !OPTIONAL_CAPABILITIES.includes(c))) {
      expect(capabilities).toContain(capability);
    }
    for (const capability of OPTIONAL_CAPABILITIES.filter((c) => !fake.unknownCapabilities.includes(c))) {
      expect(capabilities).toContain(capability);
    }
    for (const capability of fake.unknownCapabilities) {
      expect(capabilities).not.toContain(capability);
    }
  });

  it("asks for the optional capabilities again on the next connection, so an upgraded daemon is used in full", async () => {
    const fake = new FakeDaemon();
    fake.unknownCapabilities = ["host"];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    fake.unknownCapabilities = [];
    const generation = connection.getSnapshot().generation;
    connection.reconnect();
    await until(() => connection.getSnapshot().generation > generation);
    expect(connection.getSnapshot().capabilities).toContain("host");
  });

  it("is still incompatible when a required capability is refused", async () => {
    const fake = new FakeDaemon();
    fake.unknownCapabilities = ["queue", "tasks"];
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "incompatible");
    expect(fake.openRequests).toHaveLength(2);
    expect(fake.channels).toHaveLength(0);
  });

  it("does not retry without optional capabilities when none were requested", async () => {
    const fake = new FakeDaemon();
    fake.unknownCapabilities = ["tasks"];
    const connection = new ConnectionManager({ connector: fake, backoffMs: [5], capabilities: ["health", "tasks"] });
    disposables.push(() => connection.stop());
    connection.start();
    await until(() => status(connection) === "incompatible");
    expect(fake.openRequests).toHaveLength(1);
  });

  it("does not repeat the handshake without optional capabilities for other failures", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("version", "nope", -32003);
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "incompatible");
    expect(fake.openRequests).toHaveLength(1);
  });

  it("reconnects after a drop and resumes after the last applied sequence", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null), mkEvent(2, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 2);
    const generation = connection.getSnapshot().generation;
    fake.drop();
    await until(() => connection.getSnapshot().generation > generation);
    expect(status(connection)).toBe("connected");
    expect(connection.getSnapshot().resumedFrom).toBe(2);
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({ after_sequence: 2, epoch: "epoch-1" });
    fake.emit(mkEvent(3, "t", null));
    await until(() => connection.getSnapshot().lastSequence === 3);
  });

  it("keeps the saved cursor on a manual reconnect and drops it only for a fresh one", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null), mkEvent(2, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 2);

    let generation = connection.getSnapshot().generation;
    connection.reconnect();
    await until(() => connection.getSnapshot().generation > generation && status(connection) === "connected");
    expect(connection.getSnapshot().resumedFrom).toBe(2);
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({ after_sequence: 2, epoch: "epoch-1" });

    generation = connection.getSnapshot().generation;
    connection.reconnect({ fresh: true });
    await until(() => connection.getSnapshot().generation > generation && status(connection) === "connected");
    expect(connection.getSnapshot().resumedFrom).toBeNull();
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({});
  });

  it("backs off, then stops auto-retry after repeated failures and offers a manual reconnect", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    const { connection } = setup(fake, { maxAutoAttempts: 2 });
    connection.start();
    await until(() => status(connection) === "disconnected");
    expect(connection.getSnapshot().failedAttempts).toBeGreaterThan(2);
    fake.openError = null;
    connection.reconnect();
    await until(() => status(connection) === "connected");
  });

  it("restarts from a fresh baseline on replay-gap and marks history incomplete", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 1);
    fake.failNext("events.subscribe", { code: -32017, message: "gap" });
    fake.drop();
    await until(() => connection.getSnapshot().history.incomplete);
    await until(() => status(connection) === "connected");
    expect(connection.getSnapshot().history.reason).toBe("replay-gap");
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({});
  });

  it("resumes with the journal epoch and the cursor", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 1);
    expect(connection.getSnapshot().journalEpoch).toBe("epoch-1");
    fake.drop();
    await until(() => fake.callsTo("events.subscribe").length === 2);
    await until(() => status(connection) === "connected");
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({ after_sequence: 1, epoch: "epoch-1" });
    expect(connection.getSnapshot().history.incomplete).toBe(false);
  });

  it("restarts from a fresh baseline on epoch-mismatch instead of resuming silently", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 1);
    // The daemon restarts on a replaced store: new epoch, same-looking cursor.
    fake.journalEpoch = "epoch-2";
    fake.drop();
    await until(() => connection.getSnapshot().history.reason === "epoch-mismatch");
    await until(() => status(connection) === "connected");
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({});
    expect(connection.getSnapshot().journalEpoch).toBe("epoch-2");
    expect(connection.getSnapshot().history.incomplete).toBe(true);
  });

  it("treats a stream-level epoch-mismatch like a replay gap", async () => {
    const fake = new FakeDaemon();
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    fake.pushStreamError(-32018, "epoch");
    await until(() => connection.getSnapshot().history.reason === "epoch-mismatch");
    await until(() => status(connection) === "connected");
    expect(connection.getSnapshot().lastSequence).toBe(0);
  });

  it("works against a daemon that does not advertise an epoch", async () => {
    const fake = new FakeDaemon();
    fake.journalEpoch = null;
    fake.events = [mkEvent(1, "t", null)];
    const { connection } = setup(fake);
    connection.start();
    await until(() => connection.getSnapshot().lastSequence === 1);
    expect(connection.getSnapshot().journalEpoch).toBeNull();
    fake.drop();
    await until(() => fake.callsTo("events.subscribe").length === 2);
    expect(fake.callsTo("events.subscribe").at(-1)!.params).toEqual({ after_sequence: 1 });
  });

  it("marks history incomplete on a slow-consumer stream error and reconnects", async () => {
    const fake = new FakeDaemon();
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    fake.pushStreamError(-32015, "slow");
    await until(() => connection.getSnapshot().history.incomplete);
    expect(connection.getSnapshot().history.reason).toBe("slow-consumer");
    await until(() => status(connection) === "connected");
    // Only a fresh manual baseline clears the mark.
    expect(connection.getSnapshot().history.incomplete).toBe(true);
    connection.reconnect({ fresh: true });
    await until(() => status(connection) === "connected" && !connection.getSnapshot().history.incomplete);
    expect(connection.getSnapshot().lastSequence).toBe(0);
  });

  it("api() throws while not connected", () => {
    const { connection } = setup(new FakeDaemon());
    expect(() => connection.api()).toThrowError(/not connected/);
  });

  it("stop() returns to idle and drops the connection", async () => {
    const fake = new FakeDaemon();
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    connection.stop();
    expect(status(connection)).toBe("idle");
    expect(fake.live).toHaveLength(0);
  });

  it("closes a separate connection that opens across a stop and restart, without running its call", async () => {
    const fake = new FakeDaemon();
    const { connection } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const release = fake.holdNextOpen();
    const call = vi.fn(async () => "ran");
    const pending = connection.onSeparateConnection(call);
    connection.stop();
    connection.start();
    await until(() => status(connection) === "connected");
    release();
    await expect(pending).rejects.toMatchObject({ kind: "disconnected" });
    expect(call).not.toHaveBeenCalled();
    expect(fake.live).toHaveLength(1);
  });
});

describe("AppData", () => {
  it("loads snapshots on connect and refreshes after a live event", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: "/repo" }];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => data.getSnapshot().tasks.status === "ready");
    expect(data.getSnapshot().projects.data).toEqual([{ id: "/repo" }]);
    fake.tasks.push(mkTask("task-9", "/repo"));
    fake.emit(mkEvent(1, "task-9", null, "TaskAdmitted"));
    await until(() => data.getSnapshot().tasks.data?.length === 1);
  });

  it("coalesces a burst of events into few refreshes", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => data.getSnapshot().tasks.status === "ready");
    const before = fake.callsTo("tasks.list").length;
    for (let i = 1; i <= 20; i++) fake.emit(mkEvent(i, "t", null));
    await until(() => connection.getSnapshot().lastSequence === 20);
    await new Promise((r) => setTimeout(r, 80));
    expect(fake.callsTo("tasks.list").length - before).toBeLessThanOrEqual(3);
  });

  it("keeps previous data and records an error when a refresh fails", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: "/repo" }];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => data.getSnapshot().projects.status === "ready");
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    await data.refreshAll();
    const projects = data.getSnapshot().projects;
    expect(projects.status).toBe("error");
    expect(projects.data).toEqual([{ id: "/repo" }]);
    expect(projects.error?.kind).toBe("internal");
  });

  it("submits, and reuses the same idempotency key only after an indeterminate failure", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: "/repo" }];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const keys = () => fake.callsTo("tasks.submit").map((c) => (c.params as { idempotency_key: string }).idempotency_key);

    fake.failNext("tasks.submit", "hang");
    const first = await data.submitTask(submission);
    expect(first.ok).toBe(false);
    expect(!first.ok && first.error.kind).toBe("timeout");
    const second = await data.submitTask(submission);
    expect(second.ok).toBe(true);
    expect(keys()[0]).toBe(keys()[1]);

    await data.submitTask(submission);
    expect(keys()[2]).not.toBe(keys()[1]);
  });

  it("retries a pending catalog with the same key but does not retry a record conflict", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    fake.failNext("tasks.submit", { code: -32031, message: "the task agent's model list is still loading" });
    const result = await data.submitTask(submission);
    expect(result.ok && result.value.contract.objective).toBe("do it");
    const [first, second] = fake.callsTo("tasks.submit");
    expect(second?.params).toEqual(first?.params);

    fake.failNext("tasks.submit", { code: -32011, message: "operation conflicts with current state" });
    const conflict = await data.submitTask(submission);
    expect(!conflict.ok && conflict.error.kind).toBe("conflict");
    expect(fake.callsTo("tasks.submit")).toHaveLength(3);
  });

  it("mints a new key after a definitive failure or when the form changes", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const keys = () => fake.callsTo("tasks.submit").map((c) => (c.params as { idempotency_key: string }).idempotency_key);

    fake.failNext("tasks.submit", { code: -32602, message: "invalid" });
    expect((await data.submitTask(submission)).ok).toBe(false);
    await data.submitTask(submission);
    expect(keys()[0]).not.toBe(keys()[1]);

    fake.failNext("tasks.submit", "hang");
    await data.submitTask({ ...submission, objective: "one" });
    await data.submitTask({ ...submission, objective: "two" });
    expect(keys()[2]).not.toBe(keys()[3]);
  });

  it("scopes the submit idempotency key per project", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const keys = () => fake.callsTo("tasks.submit").map((c) => (c.params as { idempotency_key: string }).idempotency_key);

    fake.failNext("tasks.submit", "hang");
    expect((await data.submitTask({ ...submission, project_id: "/a" })).ok).toBe(false);
    expect(data.tracker.pending("submit:/a")).toBe(true);
    expect((await data.submitTask({ ...submission, project_id: "/b" })).ok).toBe(true);
    expect(data.tracker.pending("submit:/a")).toBe(true);
    expect((await data.submitTask({ ...submission, project_id: "/a" })).ok).toBe(true);
    expect(keys()[2]).toBe(keys()[0]);
    expect(keys()[1]).not.toBe(keys()[0]);
  });

  it("sends the local execution target on every submit from the app", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    expect((await data.submitTask(submission)).ok).toBe(true);
    expect(fake.callsTo("tasks.submit")[0]?.params).toMatchObject({ contract: { execution_target: "local" } });
  });

  it("reports a failed mutation while disconnected without throwing", async () => {
    const { data } = setup(new FakeDaemon());
    const result = await data.submitTask(submission);
    expect(result.ok).toBe(false);
    expect(!result.ok && result.error.kind).toBe("disconnected");
  });

  it("waits past the default request timeout for force stop on a separate connection", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo")];
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "cloud_cancelled" },
      audit_recorded: true,
    }));
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    fake.delayNext("tasks.force_stop", 150);
    const result = await data.forceStopTask("task-1");
    expect(result.ok && result.value.outcome).toEqual({ proof: "cloud_cancelled" });
    expect(fake.callsTo("tasks.force_stop")[0]!.params).toMatchObject({ task_id: "task-1" });
    expect((fake.callsTo("tasks.force_stop")[0]!.params as { idempotency_key?: string }).idempotency_key).toEqual(
      expect.any(String),
    );
  });

  it.each(["message", "steer", "next run"] as const)("retires a force stop key on %s", async (change) => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo", { state: "Running" })];
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "unconfirmed", reason: "local_stop_unverified" },
      audit_recorded: false,
    }));
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => data.getSnapshot().tasks.status === "ready");
    const first = await data.forceStopTask("task-1");
    if (!first.ok || !first.value.auditRetry) throw new Error("Missing audit retry key");

    if (change === "message") {
      fake.tasks[0].state = "Cancelled";
      expect((await data.messageTask("task-1", "Run again")).ok).toBe(true);
    } else if (change === "steer") {
      expect((await data.steerTask("task-1", "Run again")).ok).toBe(true);
    } else {
      fake.tasks[0] = {
        ...fake.tasks[0],
        attempts: [{ id: "new-attempt", task_id: "task-1", attempt_number: 2, state: "Running" }],
      };
      await data.refreshAll();
      await until(() => data.getSnapshot().tasks.data?.[0]?.attempts.at(-1)?.id === "new-attempt");
    }

    expect((await data.forceStopTask("task-1", first.value.auditRetry)).ok).toBe(false);
    expect(fake.callsTo("tasks.force_stop")).toHaveLength(1);
    expect((await data.forceStopTask("task-1")).ok).toBe(true);
    expect(fake.callsTo("tasks.force_stop")[1]!.params).not.toEqual(fake.callsTo("tasks.force_stop")[0]!.params);
  });

  it("does not send an audit retry to a different journal", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo")];
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "cloud_cancelled" },
      audit_recorded: false,
    }));
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const first = await data.forceStopTask("task-1");
    if (!first.ok || !first.value.auditRetry) throw new Error("Missing audit retry key");

    fake.journalEpoch = "epoch-2";
    expect((await data.forceStopTask("task-1", first.value.auditRetry)).ok).toBe(false);
    expect(fake.callsTo("tasks.force_stop")).toHaveLength(1);
  });

  it("refuses a force stop outcome the app does not know", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo")];
    fake.stub("tasks.force_stop", () => ({ task: fake.tasks[0], outcome: { proof: "vibes" } }));
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const result = await data.forceStopTask("task-1");
    expect(!result.ok && result.error.kind).toBe("protocol");
  });

  it("cancels a task with an idempotency key and refreshes", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo")];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const result = await data.cancelTask("task-1");
    expect(result.ok && result.value.state).toBe("Cancelled");
    expect(fake.callsTo("tasks.cancel")[0]!.params).toMatchObject({ task_id: "task-1" });
    expect((fake.callsTo("tasks.cancel")[0]!.params as { idempotency_key?: string }).idempotency_key).toEqual(
      expect.any(String),
    );
    await until(() => data.getSnapshot().tasks.data?.[0]?.state === "Cancelled");
  });

  it("archives finished tasks with one call, returns the newly archived ids and refreshes", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("task-1", "/repo", { state: "Succeeded" }), mkTask("task-2", "/repo", { state: "Failed" })];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const result = await data.archiveTasks(["task-1", "task-2"]);
    expect(result).toEqual({ ok: true, value: ["task-1", "task-2"] });
    expect(fake.callsTo("tasks.archive")).toHaveLength(1);
    expect(fake.callsTo("tasks.archive")[0]!.params).toMatchObject({ task_ids: ["task-1", "task-2"] });
    await until(() => data.getSnapshot().tasks.data?.length === 0);
  });

  describe("timelines", () => {
    function seeded() {
      const fake = new FakeDaemon();
      fake.pageSize = 2;
      fake.tasks = [mkTask("t1", "/repo", { sessions: [mkSession("s1")] })];
      fake.events = [1, 2, 3, 4, 5].map((n) => mkEvent(n, "t1", "s1"));
      return fake;
    }

    it("pages with a cursor and never duplicates a sequence", async () => {
      const fake = seeded();
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      const key = timelineKey("t1", "s1");
      await data.loadTimeline("t1", "s1", "reset");
      let timeline = data.getSnapshot().timelines[key]!;
      expect(timeline.events.map((e) => e.sequence)).toEqual([1, 2]);
      expect(timeline.more).toBe(true);
      await data.loadTimeline("t1", "s1", "more");
      await data.loadTimeline("t1", "s1", "more");
      timeline = data.getSnapshot().timelines[key]!;
      expect(timeline.events.map((e) => e.sequence)).toEqual([1, 2, 3, 4, 5]);
      expect(timeline.more).toBe(false);
      expect(fake.callsTo("sessions.events").map((c) => (c.params as { after_sequence?: number }).after_sequence)).toEqual(
        [undefined, 2, 4],
      );
    });

    it("reloads a loaded timeline from the start after a reconnect, not from a saved cursor", async () => {
      const fake = seeded();
      fake.pageSize = 256;
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      await data.loadTimeline("t1", "s1", "reset");
      const generation = connection.getSnapshot().generation;
      fake.events = [mkEvent(1, "t1", "s1"), mkEvent(2, "t1", "s1")]; // store reset: journal replaced
      fake.drop();
      await until(() => connection.getSnapshot().generation > generation);
      await until(() => data.getSnapshot().timelines[timelineKey("t1", "s1")]?.events.length === 2);
      expect(fake.callsTo("sessions.events").at(-1)!.params).not.toHaveProperty("after_sequence");
    });

    it("appends a live event for a fully loaded timeline", async () => {
      const fake = seeded();
      fake.pageSize = 256;
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      await data.loadTimeline("t1", "s1", "reset");
      fake.emit(mkEvent(6, "t1", "s1"));
      await until(() => data.getSnapshot().timelines[timelineKey("t1", "s1")]!.events.length === 6);
    });

    it("drops sequences the daemon returns again in an overlapping page", async () => {
      const fake = seeded();
      fake.ignoreAfterSequence = true;
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      await data.loadTimeline("t1", "s1", "reset");
      await data.loadTimeline("t1", "s1", "more");
      const timeline = data.getSnapshot().timelines[timelineKey("t1", "s1")]!;
      expect(timeline.events.map((e) => e.sequence)).toEqual([1, 2]);
    });

    it("discards the result of a superseded load", async () => {
      const fake = seeded();
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      await data.loadTimeline("t1", "s1", "reset");

      fake.delayNext("sessions.events", 60);
      const slow = data.loadTimeline("t1", "s1", "more");
      fake.events = [mkEvent(7, "t1", "s1"), mkEvent(8, "t1", "s1")];
      await data.loadTimeline("t1", "s1", "reset");
      await slow;
      const timeline = data.getSnapshot().timelines[timelineKey("t1", "s1")]!;
      expect(timeline.events.map((e) => e.sequence)).toEqual([7, 8]);
    });

    it("records a load error without losing already loaded events", async () => {
      const fake = seeded();
      const { connection, data } = setup(fake);
      connection.start();
      await until(() => status(connection) === "connected");
      await data.loadTimeline("t1", "s1", "reset");
      fake.failNext("sessions.events", { code: -32603, message: "boom" });
      await data.loadTimeline("t1", "s1", "more");
      const timeline = data.getSnapshot().timelines[timelineKey("t1", "s1")]!;
      expect(timeline.events).toHaveLength(2);
      expect(timeline.error?.kind).toBe("internal");
    });
  });
});

describe("AppData proposals", () => {
  const pendingWire = (id: string) => ({
    id,
    turn_id: "turn-1",
    index: 0,
    kind: "task.propose",
    params: { kind: "task.propose", project: "p-1", objective: "Add unit tests", agent: "codex" },
    digest: "d".repeat(64),
    depends_on: null,
    state: "pending",
    result_ref: null,
    error_code: null,
    denial: null,
    target: { project_name: "alpha" },
    created_at: "2026-11-10T21:00:00Z",
    updated_at: "2026-11-10T21:00:00Z",
    scope: { kind: "global" },
  });
  const stubPending = (fake: FakeDaemon, ids: string[] = ["proposal-1"]) =>
    fake.stub("actions.pending", () => ({ proposals: ids.map(pendingWire), more: false }));
  const every = (data: AppData) =>
    (["projects", "tasks", "sessions", "approvals", "proposals"] as const).every((key) => data.getSnapshot()[key].status === "ready");
  const setHidden = (hidden: boolean) => {
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    document.dispatchEvent(new Event("visibilitychange"));
  };
  const idleFor = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  afterEach(() => {
    Reflect.deleteProperty(document, "hidden");
    vi.useRealTimers();
  });

  it("proposals_slice_loads_the_pending_list_on_connect", async () => {
    const fake = new FakeDaemon();
    stubPending(fake, ["proposal-1", "proposal-2"]);
    const { connection, data } = setup(fake);
    expect(data.getSnapshot().proposals).toEqual({ status: "idle", data: null, error: null, more: false });
    connection.start();
    await until(() => data.getSnapshot().proposals.status === "ready");
    expect(data.getSnapshot().proposals.data?.map((item) => [item.id, item.scope])).toEqual([
      ["proposal-1", { kind: "global" }],
      ["proposal-2", { kind: "global" }],
    ]);
  });

  it("proposals_slice_is_an_empty_loaded_list_for_a_daemon_without_actions_pending", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => data.getSnapshot().proposals.status === "ready");
    expect(data.getSnapshot().proposals).toEqual({ status: "ready", data: [], error: null, more: false });
    expect(data.getSnapshot().approvals.status).toBe("ready");
  });

  it("refresh_all_loads_the_proposals_again_with_the_other_lists", async () => {
    const fake = new FakeDaemon();
    stubPending(fake);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    const before = fake.callsTo("actions.pending").length;
    await data.refreshAll();
    expect(fake.callsTo("actions.pending").length).toBeGreaterThan(before);
  });

  it("refresh_proposals_sends_nothing_while_disconnected", async () => {
    const fake = new FakeDaemon();
    const { data } = setup(fake);
    await data.refreshProposals();
    expect(fake.callsTo("actions.pending")).toHaveLength(0);
    expect(data.getSnapshot().proposals.status).toBe("idle");
  });

  it("reconciles Repositories when another client decides a registration, even after a failed list read", async () => {
    const fake = new FakeDaemon();
    const row = { id: "/work/range-counter", code: "p-12345678" };
    const card = { ...pendingWire("add"), kind: "project.register", params: { path: row.id } };
    fake.stub("actions.pending", { proposals: [card], more: false });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    expect(data.getSnapshot().projects.data).not.toContainEqual(row);

    stubPending(fake, []);
    fake.projects = [...fake.projects, row];
    fake.failNext("projects.list", { code: -32603, message: "store busy" });
    await data.refreshProposals();
    expect(data.getSnapshot().proposals.data).toEqual([]);
    expect(data.getSnapshot().projects.status).toBe("error");
    await data.refreshProposals();
    expect(data.getSnapshot().projects.data).toContainEqual(row);
    expect(data.getSnapshot().projects.status).toBe("ready");
  });

  it("sees registration and removal completed between polls without ever seeing the pending card", async () => {
    const fake = new FakeDaemon();
    stubPending(fake, []);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    const row = { id: "/work/range-counter", code: "p-12345678" };
    fake.projects = [row];
    await data.refreshProposals();
    expect(data.getSnapshot().projects.data).toEqual([row]);
    fake.projects = [];
    await data.refreshProposals();
    expect(data.getSnapshot().projects.data).toEqual([]);
  });

  it("does not confirm a registration from the previous daemon while reconnecting", async () => {
    const fake = new FakeDaemon();
    const row = { id: "/work/range-counter", code: "p-12345678" };
    fake.projects = [row];
    stubPending(fake, []);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    expect(data.getSnapshot().projects.data).toEqual([row]);

    fake.projects = [];
    const connected = new Promise<void>((resolve) => connection.onConnected(resolve));
    connection.reconnect({ fresh: true });
    await connected;
    expect(data.getSnapshot().projects.data).not.toEqual([row]);
    await until(() => every(data));
    expect(data.getSnapshot().projects.data).toEqual([]);
  });

  it("keeps a confirmed registration during a background read and ignores an older response after removal", async () => {
    const fake = new FakeDaemon();
    const row = { id: "/work/range-counter", code: "p-12345678" };
    fake.projects = [row];
    stubPending(fake, []);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    let answer!: (rows: typeof fake.projects) => void;
    const held = new Promise<typeof fake.projects>((resolve) => { answer = resolve; });
    const api = connection.api();
    vi.spyOn(connection, "api").mockReturnValue(api);
    const read = vi.spyOn(api, "projectsList").mockReturnValueOnce(held).mockResolvedValueOnce([]);
    const older = data.refreshAll();
    expect(data.getSnapshot().projects.status).toBe("ready");
    await data.refreshProposals();
    expect(read).toHaveBeenCalledTimes(2);
    answer([row]);
    await older;
    expect(data.getSnapshot().projects).toMatchObject({ status: "ready", data: [] });
  });

  it("a_failed_proposals_read_keeps_the_previous_list_and_records_the_error", async () => {
    const fake = new FakeDaemon();
    stubPending(fake);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    fake.failNext("actions.pending", { code: -32603, message: "store busy" });
    await data.refreshProposals();
    const slice = data.getSnapshot().proposals;
    expect(slice.status).toBe("error");
    expect(slice.error?.kind).toBe("internal");
    expect(slice.data?.map((item) => item.id)).toEqual(["proposal-1"]);
  });

  it("the_proposals_slice_carries_more_from_the_daemon_and_keeps_it_through_a_failed_read", async () => {
    const fake = new FakeDaemon();
    fake.stub("actions.pending", () => ({ proposals: [pendingWire("proposal-1")], more: true }));
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => every(data));
    expect(data.getSnapshot().proposals.more).toBe(true);
    fake.failNext("actions.pending", { code: -32603, message: "store busy" });
    await data.refreshProposals();
    expect(data.getSnapshot().proposals).toMatchObject({ status: "error", more: true });
    fake.stub("actions.pending", () => ({ proposals: [pendingWire("proposal-1")], more: false }));
    await data.refreshProposals();
    expect(data.getSnapshot().proposals).toMatchObject({ status: "ready", more: false });
  });

  /** An AppData whose `actions.pending` answers only when the test says so: no timers, so the order of replies is exact. */
  function withHeldReads() {
    const reads: Array<{ answer: (result: unknown) => void; fail: (error: unknown) => void }> = [];
    const connection = {
      getSnapshot: () => ({ status: "connected" }),
      onConnected: () => () => undefined,
      onEvent: () => () => undefined,
      api: () => ({
        actionsPending: () => new Promise((answer, fail) => reads.push({ answer, fail })),
      }),
    } as unknown as ConnectionManager;
    const data = new AppData(connection, { coalesceMs: 10 });
    disposables.push(() => data.dispose());
    const ids = () => data.getSnapshot().proposals.data?.map((item) => item.id);
    return { data, reads, ids };
  }

  it("an_older_proposals_read_that_finishes_late_does_not_overwrite_a_newer_one", async () => {
    const { data, reads, ids } = withHeldReads();
    // The first read starts before a decision; the second is the read made after it.
    const older = data.refreshProposals();
    const newer = data.refreshProposals();
    expect(reads).toHaveLength(2);

    reads[1]!.answer({ proposals: [pendingWire("proposal-2")], more: false });
    await newer;
    expect(ids()).toEqual(["proposal-2"]);

    // The old list, which still holds the decided card, arrives after the newer one.
    reads[0]!.answer({ proposals: [pendingWire("proposal-1"), pendingWire("proposal-2")], more: true });
    await older;
    expect(ids()).toEqual(["proposal-2"]);
    expect(data.getSnapshot().proposals).toMatchObject({ status: "ready", more: false });
  });

  it("an_older_proposals_read_that_fails_late_does_not_replace_a_newer_answer_with_an_error", async () => {
    const { data, reads, ids } = withHeldReads();
    const older = data.refreshProposals();
    const newer = data.refreshProposals();

    reads[1]!.answer({ proposals: [pendingWire("proposal-2")], more: false });
    await newer;
    reads[0]!.fail(new DaemonError("internal", "store busy", -32603));
    await older;
    expect(data.getSnapshot().proposals).toMatchObject({ status: "ready", error: null });
    expect(ids()).toEqual(["proposal-2"]);
  });

  it("proposals_are_read_every_30_seconds_while_the_window_is_visible_and_not_while_it_is_hidden", async () => {
    // Only the intervals are faked: the connection and `until` keep their real timers.
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const fake = new FakeDaemon();
    stubPending(fake);
    const { connection, data } = setup(fake);
    setHidden(false);
    connection.start();
    await until(() => every(data));
    await idleFor(30);
    const reads = () => fake.callsTo("actions.pending").length;
    const first = reads();

    vi.advanceTimersByTime(PROPOSALS_REFRESH_MS - 1);
    await idleFor(30);
    expect(reads()).toBe(first);
    vi.advanceTimersByTime(1);
    await until(() => reads() === first + 1);

    setHidden(true);
    vi.advanceTimersByTime(3 * PROPOSALS_REFRESH_MS);
    await idleFor(30);
    expect(reads()).toBe(first + 1);

    setHidden(false);
    vi.advanceTimersByTime(PROPOSALS_REFRESH_MS);
    await until(() => reads() === first + 2);
  });

  it("each_app_data_starts_one_proposals_interval_and_dispose_clears_it", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const fake = new FakeDaemon();
    stubPending(fake);
    const connection = new ConnectionManager({ connector: fake, backoffMs: [5], requestTimeoutMs: 100 });
    expect(vi.getTimerCount()).toBe(0);
    const first = new AppData(connection, { coalesceMs: 10 });
    expect(vi.getTimerCount()).toBe(1);
    const second = new AppData(connection, { coalesceMs: 10 });
    expect(vi.getTimerCount()).toBe(2);
    try {
      setHidden(false);
      connection.start();
      await until(() => every(second));
      await idleFor(30);
      first.dispose();
      expect(vi.getTimerCount()).toBe(1);
      const reads = fake.callsTo("actions.pending").length;
      second.dispose();
      second.dispose();
      expect(vi.getTimerCount()).toBe(0);
      vi.advanceTimersByTime(5 * PROPOSALS_REFRESH_MS);
      await idleFor(30);
      expect(fake.callsTo("actions.pending")).toHaveLength(reads);
    } finally {
      connection.stop();
      first.dispose();
      second.dispose();
    }
  });
});

describe("AppData holds", () => {
  const holdWire = (id: string, subjectId: string) => ({ id, subject_kind: "approval", subject_id: subjectId, until_date: "2026-12-01", state: "active" });
  const heldTasks = (data: AppData) => data.getSnapshot().holds.data?.map((hold) => hold.subjectId);
  const idleFor = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  afterEach(() => {
    Reflect.deleteProperty(document, "hidden");
    vi.useRealTimers();
  });

  it("an_older_daemon_without_holds_reads_as_nothing_held", async () => {
    const fake = new FakeDaemon();
    const { connection, data } = setup(fake);
    expect(data.getSnapshot().holds).toEqual({ status: "idle", data: null, error: null });
    connection.start();
    await until(() => data.getSnapshot().holds.status === "ready");
    expect(data.getSnapshot().holds).toEqual({ status: "ready", data: [], error: null });
  });

  it("the_holds_slice_refreshes_on_the_visible_window_timer_and_leaks_no_timer", async () => {
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const fake = new FakeDaemon();
    fake.stub("holds.list", () => ({ holds: [holdWire("h1", "t1")] }));
    const connection = new ConnectionManager({ connector: fake, backoffMs: [5], requestTimeoutMs: 100 });
    const data = new AppData(connection, { coalesceMs: 10 });
    // One timer serves both the proposals and the holds read.
    expect(vi.getTimerCount()).toBe(1);
    Object.defineProperty(document, "hidden", { configurable: true, get: () => false });
    try {
      connection.start();
      await until(() => heldTasks(data) !== undefined);
      expect(heldTasks(data)).toEqual(["t1"]);
      await idleFor(30);
      const reads = () => fake.callsTo("holds.list").length;
      const first = reads();
      vi.advanceTimersByTime(PROPOSALS_REFRESH_MS);
      await until(() => reads() === first + 1);

      Object.defineProperty(document, "hidden", { configurable: true, get: () => true });
      vi.advanceTimersByTime(3 * PROPOSALS_REFRESH_MS);
      await idleFor(30);
      expect(reads()).toBe(first + 1);
    } finally {
      connection.stop();
      data.dispose();
    }
    expect(vi.getTimerCount()).toBe(0);
  });

  it("an_older_holds_read_that_finishes_late_does_not_overwrite_a_newer_one", async () => {
    const reads: Array<(result: unknown) => void> = [];
    const connection = {
      getSnapshot: () => ({ status: "connected" }),
      onConnected: () => () => undefined,
      onEvent: () => () => undefined,
      api: () => ({ holdsList: () => new Promise((answer) => reads.push(answer)) }),
    } as unknown as ConnectionManager;
    const data = new AppData(connection, { coalesceMs: 10 });
    disposables.push(() => data.dispose());
    const older = data.refreshHolds();
    const newer = data.refreshHolds();
    expect(reads).toHaveLength(2);

    reads[1]!({ holds: [holdWire("h2", "t2")] });
    await newer;
    expect(heldTasks(data)).toEqual(["t2"]);
    // The old list, read before the release, arrives after the newer one.
    reads[0]!({ holds: [holdWire("h1", "t1"), holdWire("h2", "t2")] });
    await older;
    expect(heldTasks(data)).toEqual(["t2"]);
  });
});

describe("AppData output tail", () => {
  it("applies the newest started read even when an older read answers last", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t1", "/repo", { sessions: [mkSession("s1")] })];
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const oldLine: OutputLine = { sequence: 1, stream: "stdout", text: "old", line_truncated: false };
    const newLine: OutputLine = { sequence: 2, stream: "stdout", text: "new", line_truncated: false };
    fake.outputs.set("s1", { lines: [oldLine] });
    fake.delayNext("sessions.output_tail", 50);
    const older = data.loadOutputTail("t1", "s1", "reset");
    await until(() => fake.callsTo("sessions.output_tail").length === 1);
    fake.outputs.set("s1", { lines: [oldLine, newLine] });
    await data.loadOutputTail("t1", "s1", "reset");
    await older;
    expect(data.getSnapshot().outputTails[timelineKey("t1", "s1")]!.lines.map((line) => line.text)).toEqual(["old", "new"]);
  });
});

describe("AppData cloud run actions (DPES-881)", () => {
  const RUN = "run_0123456789abcdef0123456789abcdef";
  const cloudSubmission = { task_id: "task-1" };

  it("submits the task and returns the daemon's receipt, naming no request id", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "x", status: "queued" });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    const result = await data.submitCloudRun(cloudSubmission);

    expect(result).toEqual({ ok: true, value: { run_id: RUN, request_uuid: "x", status: "queued" } });
    expect(fake.callsTo("cloud.submit").map(({ params }) => params)).toEqual([{ task_id: "task-1" }]);
  });

  it("sends a retry of the same task with no request id, so the daemon replays the id its task holds", async () => {
    const fake = new FakeDaemon();
    fake.failNext("cloud.submit", { code: -32603, message: "internal error" });
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "x", status: "queued" });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    const first = await data.submitCloudRun(cloudSubmission);
    expect(!first.ok && first.error.kind).toBe("internal");
    expect((await data.submitCloudRun(cloudSubmission)).ok).toBe(true);

    expect(fake.callsTo("cloud.submit").map(({ params }) => params)).toEqual([
      { task_id: "task-1" },
      { task_id: "task-1" },
    ]);
  });

  it("reports a capacity refusal as capacity-exhausted, which is not an indeterminate outcome", async () => {
    const fake = new FakeDaemon();
    fake.failNext("cloud.submit", { code: -32029, message: "cloud capacity is exhausted; retry later" });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    const result = await data.submitCloudRun(cloudSubmission);
    expect(!result.ok && result.error.kind).toBe("capacity-exhausted");
    expect(!result.ok && result.error.indeterminate).toBe(false);
  });

  it("sends the submit on a connection of its own and closes it, leaving the main connection up", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "x", status: "queued" });
    fake.delayNext("cloud.submit", 200);
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const main = fake.channels[0];
    const { generation } = connection.getSnapshot();

    const submitted = data.submitCloudRun(cloudSubmission);
    await until(() => fake.live.length === 2);
    await expect(connection.api().health()).resolves.toBeDefined();
    expect((await submitted).ok).toBe(true);

    expect(fake.live).toEqual([main]);
    expect(main!.subscriptionId).not.toBeNull();
    expect(connection.getSnapshot()).toMatchObject({ status: "connected", generation });
  });

  it("reports a submit while disconnected as disconnected, opening no connection", async () => {
    const fake = new FakeDaemon();
    const { data } = setup(fake);
    const result = await data.submitCloudRun(cloudSubmission);
    expect(!result.ok && result.error.kind).toBe("disconnected");
    expect(fake.channels).toEqual([]);
  });

  it("reads status and logs, cancels by id, and refuses a fixture id before any call", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
    fake.stub("cloud.logs", { attempt: 1, entries: [], gaps: [], next_cursor: null, caught_up: true, watermark: 0 });
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancel_requested", failure: null });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    await expect(data.cloudRunStatus(RUN)).resolves.toMatchObject({ ok: true, value: { state: "running" } });
    await expect(data.cloudRunLogs(RUN, "c1")).resolves.toMatchObject({ ok: true, value: { caught_up: true } });
    await expect(data.cancelCloudRun(RUN)).resolves.toMatchObject({ ok: true, value: { state: "cancel_requested" } });
    await expect(data.cancelCloudRun("fixture:run")).resolves.toMatchObject({
      ok: false,
      error: { kind: "invalid-params" },
    });

    expect(fake.callsTo("cloud.logs")).toEqual([{ method: "cloud.logs", params: { run_id: RUN, cursor: "c1" } }]);
    expect(fake.callsTo("cloud.cancel")).toEqual([{ method: "cloud.cancel", params: { run_id: RUN } }]);
  });

  it("passes a typed refusal through as invalid-params, its code as the message, and forwards the log page limit", async () => {
    const fake = new FakeDaemon();
    fake.failNext("cloud.status", { code: -32602, message: "cloud_not_configured" });
    fake.stub("cloud.logs", { attempt: 1, entries: [], gaps: [], next_cursor: null, caught_up: true, watermark: 0 });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");

    await expect(data.cloudRunStatus(RUN)).resolves.toMatchObject({
      ok: false,
      error: { kind: "invalid-params", message: "cloud_not_configured" },
    });
    await data.cloudRunLogs(RUN, undefined, 100);
    expect(fake.callsTo("cloud.logs")).toEqual([{ method: "cloud.logs", params: { run_id: RUN, limit: 100 } }]);
  });

  it("reports a cloud action while disconnected as disconnected, without throwing", async () => {
    const { data } = setup(new FakeDaemon());
    const result = await data.cloudRunStatus(RUN);
    expect(!result.ok && result.error.kind).toBe("disconnected");
  });

  it("reads status and log and cancels each on a connection of its own", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
    fake.stub("cloud.logs", { attempt: 1, entries: [], gaps: [], next_cursor: null, caught_up: true, watermark: 0 });
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancel_requested", failure: null });
    const { connection, data } = setup(fake);
    connection.start();
    await until(() => status(connection) === "connected");
    const opened = fake.openRequests.length;

    await data.cloudRunStatus(RUN);
    await data.cloudRunLogs(RUN);
    await data.cancelCloudRun(RUN);

    expect(fake.openRequests.length - opened).toBe(3);
    expect(fake.live).toHaveLength(1);
  });
});

describe("AppData watch lifecycle", () => {
  it("keeps reloading a task until every watch of it is released", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t1", "/repo")];
    const { connection, data } = setup(fake);
    connection.start();
    await settled(data);
    await data.watchTask("t1");
    await data.watchTask("t1");
    data.unwatchTask("t1");
    const before = fake.callsTo("tasks.get").length;
    await data.refreshAll();
    expect(fake.callsTo("tasks.get")).toHaveLength(before + 1);
    data.unwatchTask("t1");
    await data.refreshAll();
    expect(fake.callsTo("tasks.get")).toHaveLength(before + 1);
  });

  it("stops reloading a task once its last watch is released", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t1", "/repo")];
    const { connection, data } = setup(fake);
    connection.start();
    await settled(data);
    await data.watchTask("t1");
    data.unwatchTask("t1");
    const before = fake.callsTo("tasks.get").length;
    await data.refreshAll();
    expect(fake.callsTo("tasks.get")).toHaveLength(before);
  });

  it("stops reloading a session once its watch is released", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t1", "/repo", { sessions: [mkSession("s1")] })];
    const { connection, data } = setup(fake);
    connection.start();
    await settled(data);
    await data.watchSession("t1", "s1");
    data.unwatchSession("t1", "s1");
    const before = fake.callsTo("sessions.get").length;
    await data.refreshAll();
    expect(fake.callsTo("sessions.get")).toHaveLength(before);
  });
});

async function settled(data: AppData): Promise<void> {
  await until(() => {
    const { projects, tasks, sessions, approvals, proposals, holds, questions } = data.getSnapshot();
    return [projects, tasks, sessions, approvals, proposals, holds, questions].every(
      (slice) => slice.status === "ready" || slice.status === "error",
    );
  });
}
