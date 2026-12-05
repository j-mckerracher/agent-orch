import { describe, expect, it } from "vitest";
import { DaemonApi, isFixtureId } from "./api";
import { DaemonError, isMissingFeature } from "./errors";
import { IdempotencyTracker } from "./idempotency";
import { DaemonSession } from "./session";
import { M5_03_CAPABILITIES, type DaemonEvent } from "./types";
import { FakeDaemon, mkEvent, mkTask, until } from "../test/fakeDaemon";

async function open(fake: FakeDaemon, requestTimeoutMs = 1000) {
  return new DaemonSession(await fake.open(M5_03_CAPABILITIES), { requestTimeoutMs });
}

describe("DaemonSession", () => {
  it("correlates concurrent requests by id", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: "/p" }];
    const session = await open(fake);
    const [projects, tasks] = await Promise.all([session.request("projects.list"), session.request("tasks.list")]);
    expect(projects).toEqual([{ id: "/p" }]);
    expect(tasks).toEqual([]);
  });

  it("maps an RPC error code to a typed error", async () => {
    const session = await open(new FakeDaemon());
    await expect(session.request("tasks.get", { task_id: "nope" })).rejects.toMatchObject({
      kind: "not-found",
      code: -32010,
    });
  });

  it("rejects locally, without sending, a method whose capability was not negotiated", async () => {
    const fake = new FakeDaemon();
    const session = new DaemonSession(await fake.open(["health"]));
    await expect(session.request("tasks.list")).rejects.toMatchObject({ kind: "capability-not-negotiated" });
    expect(fake.callsTo("tasks.list")).toHaveLength(0);
  });

  it("times out an unanswered request", async () => {
    const fake = new FakeDaemon();
    fake.failNext("tasks.list", "hang");
    const session = await open(fake, 20);
    await expect(session.request("tasks.list")).rejects.toMatchObject({ kind: "timeout" });
  });

  it("fails pending requests and later requests when the channel closes", async () => {
    const fake = new FakeDaemon();
    fake.failNext("tasks.list", "hang");
    const session = await open(fake);
    const pending = session.request("tasks.list");
    fake.drop();
    await expect(pending).rejects.toMatchObject({ kind: "disconnected" });
    await expect(session.request("projects.list")).rejects.toMatchObject({ kind: "disconnected" });
    expect(session.closed).toBe(true);
  });

  it("delivers replayed then live events in order and applies a duplicate once", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", "s"), mkEvent(2, "t", "s")];
    const session = await open(fake);
    const seen: number[] = [];
    const errors: DaemonError[] = [];
    await session.subscribe(0, { event: (e) => seen.push(e.sequence), error: (e) => errors.push(e) });
    await until(() => seen.length === 2);
    fake.emit(mkEvent(3, "t", "s"));
    const channel = fake.live[0]!;
    channel.deliver({
      jsonrpc: "2.0",
      method: "events.event",
      params: { subscription_id: channel.subscriptionId, event: mkEvent(3, "t", "s") },
    });
    await until(() => seen.length === 3);
    fake.emit(mkEvent(4, "t", "s"));
    await until(() => seen.length === 4);
    expect(seen).toEqual([1, 2, 3, 4]);
    expect(errors).toEqual([]);
  });

  it("resumes after the given cursor", async () => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", "s"), mkEvent(2, "t", "s"), mkEvent(3, "t", "s")];
    const session = await open(fake);
    const seen: number[] = [];
    await session.subscribe(2, { event: (e) => seen.push(e.sequence), error: () => undefined });
    await until(() => seen.length === 1);
    expect(seen).toEqual([3]);
    expect(fake.callsTo("events.subscribe")[0]!.params).toEqual({ after_sequence: 2 });
  });

  it("ends the stream with replay-gap when a sequence is skipped", async () => {
    const fake = new FakeDaemon();
    const session = await open(fake);
    const errors: DaemonError[] = [];
    await session.subscribe(0, { event: () => undefined, error: (e) => errors.push(e) });
    fake.emit(mkEvent(1, "t", "s"));
    fake.emit(mkEvent(3, "t", "s"));
    expect(errors.map((e) => e.kind)).toEqual(["replay-gap"]);
  });

  it("surfaces events.error as a typed stream failure", async () => {
    const fake = new FakeDaemon();
    const session = await open(fake);
    const errors: DaemonError[] = [];
    await session.subscribe(0, { event: () => undefined, error: (e) => errors.push(e) });
    fake.pushStreamError(-32015, "slow consumer");
    expect(errors.map((e) => e.kind)).toEqual(["slow-consumer"]);
  });

  it("refuses a second subscription on one connection", async () => {
    const session = await open(new FakeDaemon());
    await session.subscribe(0, { event: () => undefined, error: () => undefined });
    await expect(session.subscribe(0, { event: () => undefined, error: () => undefined })).rejects.toMatchObject({
      kind: "conflict",
    });
  });

  it("treats a malformed frame as a protocol failure and closes", async () => {
    const fake = new FakeDaemon();
    const session = await open(fake);
    const closes: Array<DaemonError | null> = [];
    session.onClose((reason) => closes.push(reason));
    fake.live[0]!.deliver("not an object");
    expect(closes[0]).toMatchObject({ kind: "protocol" });
    expect(session.closed).toBe(true);
  });

  it("ignores notifications for an unknown subscription id", async () => {
    const fake = new FakeDaemon();
    const session = await open(fake);
    const seen: DaemonEvent[] = [];
    await session.subscribe(0, { event: (e) => seen.push(e), error: () => undefined });
    fake.live[0]!.deliver({
      jsonrpc: "2.0",
      method: "events.event",
      params: { subscription_id: "other", event: mkEvent(1, "t", "s") },
    });
    expect(seen).toEqual([]);
  });

  it("a_welcome_with_approver_true_makes_the_session_an_approver", async () => {
    const fake = new FakeDaemon();
    fake.approver = true;
    expect((await open(fake)).isApprover).toBe(true);
  });

  it("a_welcome_without_approver_is_not_an_approver", async () => {
    const fake = new FakeDaemon();
    fake.approver = null;
    expect((await open(fake)).isApprover).toBe(false);
  });
});

describe("DaemonApi placeholder-id guard", () => {
  it("refuses fixture ids on every id-taking method without sending a request", async () => {
    const fake = new FakeDaemon();
    const api = new DaemonApi(await open(fake));
    const calls = [
      () => api.tasksGet("fixture:task-queued"),
      () => api.tasksCancel("fixture:task-queued", "key"),
      () => api.sessionsList("fixture:task-queued"),
      () => api.sessionsGet("t", "fixture:session-1"),
      () => api.sessionsEvents("fixture:task-queued", "s"),
    ];
    for (const call of calls) await expect(call()).rejects.toMatchObject({ kind: "invalid-params" });
    await expect(
      api.tasksSubmit("k", {
        project_id: "/p",
        objective: "o",
        kind: "Implement",
        profile: "standard",
        agent: "a",
        dependencies: ["fixture:task-queued"],
        verification: "None",
        delivery: "LocalReview",
        autonomy: "ApprovalRequired",
        max_retries: 1,
        max_repairs: 1,
      }),
    ).rejects.toMatchObject({ kind: "invalid-params" });
    expect(fake.calls.filter((c) => c.method !== "events.subscribe")).toEqual([]);
    expect(isFixtureId("fixture:x")).toBe(true);
    expect(isFixtureId("FIXTURE:x")).toBe(true);
    expect(isFixtureId("  Fixture:x")).toBe(true);
    expect(isFixtureId("fixture-project")).toBe(true);
    expect(isFixtureId("task-1")).toBe(false);
  });

  it("refuses fixture ids on the M7-24 conversation and selection methods and sends real ones", async () => {
    const fake = new FakeDaemon();
    const api = new DaemonApi(await open(fake));
    const bad = { kind: "workstream", workstream_id: "fixture:ws-auth" } as const;
    for (const call of [
      () => api.conversationsSend(bad, "hi", "k"),
      () => api.conversationsGet(bad),
      () => api.conversationsCancel(bad, "t", "k"),
      () => api.conversationsCancel({ kind: "global" }, "fixture:turn", "k"),
      () => api.agentsValidateSelection("fixture:codex", { model: "m" }),
    ]) {
      await expect(call()).rejects.toMatchObject({ kind: "invalid-params" });
    }
    expect(fake.calls.filter((c) => c.method !== "events.subscribe")).toEqual([]);

    fake.stub("conversations.get", { entries: [] });
    fake.stub("agents.catalog", []);
    await api.conversationsGet({ kind: "workstream", workstream_id: "ws-1" }, 3, "e1");
    expect(fake.callsTo("conversations.get")[0]!.params).toEqual({
      target: { kind: "workstream", workstream_id: "ws-1" },
      after_sequence: 3,
      epoch: "e1",
    });
    await api.agentsCatalog();
    expect(fake.callsTo("agents.catalog")).toHaveLength(1);
  });
});

describe("DaemonApi conversation images", () => {
  it("sends images with a message only when there are some, and reads one attachment by id", async () => {
    const fake = new FakeDaemon();
    const api = new DaemonApi(await open(fake));
    fake.stub("conversations.send", {});
    fake.stub("conversations.attachment", { id: "att-1", mime_type: "image/png", byte_size: 3, data: "AAAA" });
    const image = { mime_type: "image/png", data: "AAAA" };
    await api.conversationsSend({ kind: "global" }, "look", "k1", undefined, undefined, undefined, undefined, [image]);
    await api.conversationsSend({ kind: "global" }, "plain", "k2", undefined, undefined, undefined, undefined, []);
    const [withImage, withoutImages] = fake.callsTo("conversations.send").map((c) => c.params as Record<string, unknown>);
    expect(withImage).toMatchObject({ text: "look", idempotency_key: "k1", images: [image] });
    expect(withoutImages).not.toHaveProperty("images");
    await expect(api.conversationsAttachment("att-1")).resolves.toMatchObject({ id: "att-1", mime_type: "image/png", data: "AAAA" });
    expect(fake.callsTo("conversations.attachment")[0]!.params).toEqual({ attachment_id: "att-1" });
  });
});

describe("DaemonApi actionsPending", () => {
  const listed = {
    proposals: [
      {
        id: "proposal-1",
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
      },
    ],
    more: false,
  };

  it("actions_pending_sends_an_empty_request_and_returns_what_the_daemon_listed", async () => {
    const fake = new FakeDaemon();
    fake.stub("actions.pending", listed);
    await expect(new DaemonApi(await open(fake)).actionsPending()).resolves.toEqual(listed);
    expect(fake.callsTo("actions.pending")).toEqual([{ method: "actions.pending", params: {} }]);
  });

  it("actions_pending_reads_a_daemon_without_the_method_as_nothing_pending", async () => {
    const api = new DaemonApi(await open(new FakeDaemon()));
    await expect(api.actionsPending()).resolves.toEqual({ proposals: [], more: false });
  });

  it("actions_pending_reads_a_session_without_orchestrator_actions_as_nothing_pending", async () => {
    const fake = new FakeDaemon();
    const api = new DaemonApi(new DaemonSession(await fake.open(["health"])));
    await expect(api.actionsPending()).resolves.toEqual({ proposals: [], more: false });
  });

  it("actions_pending_still_rejects_a_failure_that_is_not_a_missing_feature", async () => {
    const fake = new FakeDaemon();
    fake.failNext("actions.pending", { code: -32603, message: "store busy" });
    await expect(new DaemonApi(await open(fake)).actionsPending()).rejects.toMatchObject({ kind: "internal" });
  });

  const settings = {
    load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
    gate: {
      state: "closed",
      hold: { meter: "cpu", mean_percent: 91, limit_percent: 80, reopen_percent: 70 },
      meters: [
        { meter: "cpu", state: "mean", mean_percent: 91 },
        { meter: "memory", state: "mean", mean_percent: 62 },
        { meter: "disk", state: "unknown", reason: "warming_up" },
      ],
    },
  };

  it("settings_get_sends_an_empty_request_and_returns_the_limits_and_the_gate_state", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", settings);
    await expect(new DaemonApi(await open(fake)).settingsGet()).resolves.toEqual(settings);
    expect(fake.callsTo("settings.get")).toEqual([{ method: "settings.get", params: {} }]);
  });

  it("settings_get_on_a_session_without_the_settings_capability_is_a_missing_feature_and_sends_nothing", async () => {
    const fake = new FakeDaemon();
    const api = new DaemonApi(new DaemonSession(await fake.open(["health"])));
    const failure = await api.settingsGet().then(
      () => null,
      (error: unknown) => error,
    );
    expect(failure).toBeInstanceOf(DaemonError);
    expect(isMissingFeature(failure as DaemonError)).toBe(true);
    expect(fake.callsTo("settings.get")).toEqual([]);
  });

  it("settings_set_sends_the_request_key_and_only_the_limits_it_was_given", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.set", settings);
    await expect(new DaemonApi(await open(fake)).settingsSet({ cpu_percent: 85, disk_percent: 100 }, "key-1")).resolves.toEqual(settings);
    expect(fake.callsTo("settings.set")).toEqual([
      { method: "settings.set", params: { idempotency_key: "key-1", load: { cpu_percent: 85, disk_percent: 100 } } },
    ]);
  });
});

describe("IdempotencyTracker", () => {
  const timeout = new DaemonError("timeout", "t");
  const invalid = new DaemonError("invalid-params", "i", -32602);
  const make = () => {
    let n = 0;
    return new IdempotencyTracker(() => `key-${++n}`);
  };

  it("reuses a key after an indeterminate failure with an unchanged fingerprint", () => {
    const tracker = make();
    expect(tracker.keyFor("submit", "a")).toBe("key-1");
    tracker.settle("submit", timeout);
    expect(tracker.pending("submit")).toBe(true);
    expect(tracker.keyFor("submit", "a")).toBe("key-1");
  });

  it("mints a new key after a definitive failure, a success, or a changed fingerprint", () => {
    const tracker = make();
    tracker.keyFor("submit", "a");
    tracker.settle("submit", invalid);
    expect(tracker.keyFor("submit", "a")).toBe("key-2");
    tracker.settle("submit", null);
    expect(tracker.keyFor("submit", "a")).toBe("key-3");
    tracker.settle("submit", timeout);
    expect(tracker.keyFor("submit", "b")).toBe("key-4");
  });

  it("keeps the key after a committed result, so a repeat replays it instead of applying again", () => {
    const tracker = make();
    tracker.keyFor("submit", "a");
    tracker.settle("submit", new DaemonError("committed-result-too-large", "c", -32030));
    expect(tracker.keyFor("submit", "a")).toBe("key-1");
  });

  it("keeps scopes independent", () => {
    const tracker = make();
    expect(tracker.keyFor("cancel:1", "x")).not.toBe(tracker.keyFor("cancel:2", "x"));
  });
});

describe("DaemonApi task message images", () => {
  it("sends a message's pictures with it only when there are some", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t-w", "p", { state: "Waiting" })];
    const api = new DaemonApi(await open(fake));
    fake.stub("tasks.message", { task_id: "t-w", queued: true });
    const image = { mime_type: "image/png", data: "AAAA" };
    await api.tasksMessage("t-w", "look", "k1", undefined, [image]);
    await api.tasksMessage("t-w", "plain", "k2");
    const [withImage, plain] = fake.callsTo("tasks.message").map((c) => c.params as Record<string, unknown>);
    expect(withImage).toMatchObject({ text: "look", idempotency_key: "k1", images: [image] });
    expect(plain).not.toHaveProperty("images");
  });
});
