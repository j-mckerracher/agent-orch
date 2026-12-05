import { afterEach, describe, expect, it } from "vitest";
import { DaemonError } from "../../daemon/errors";
import type { ActionProposalWire } from "../../daemon/types";
import { FakeDaemon, mkApproval, mkTask } from "../../test/fakeDaemon";
import { stubConversation } from "../../test/m724Stubs";
import { MAX_LIVE_CONVERSATION_PAGES } from "./conversationLive";
import { ALPHA, BETA, WORKSTREAM_STATE, connect, populate } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

async function live(fake: FakeDaemon, start = true) {
  const connected = await connect(fake, start);
  stops.push(connected.stop);
  return connected.surfaces;
}

const asKind = (kind: string) => expect.objectContaining({ kind });

describe("derived D9 workstreams", () => {
  it("maps daemon workstreams, objectives, gates and links, joined with task records", async () => {
    const fake = populate(new FakeDaemon());
    const s = await live(fake);
    const result = await s.workstreams.workstreams();
    expect(result).toMatchObject({
      status: "ok",
      provenance: { kind: "daemon", id: "D9", methods: ["workstreams.list", "workstreams.get", "tasks.list"] },
      ageMs: 0,
    });
    if (result.status !== "ok") return;
    expect(result.data.map((w) => [w.id, w.title, w.state, w.revision])).toEqual([
      ["ws-1", "Session hardening", "active", 2],
      ["ws-2", "Docs refresh", "suspended", 1],
    ]);
    const first = result.data[0]!;
    expect(first.summary).toBe("Make sessions durable");
    expect(first.projectIds).toEqual([ALPHA, BETA]);
    expect(first.tasks.map((t) => [t.id, t.projectId, t.objectiveId, t.state])).toEqual([
      ["t-run", ALPHA, "obj-1", "Running"],
      ["t-wait", ALPHA, "obj-1", "Queued"],
      ["t-done", BETA, null, "Succeeded"],
    ]);
    expect(first.tasks[1]).toMatchObject({ objective: "Document the session model", dependencies: ["t-run"] });
    expect(first.counts).toMatchObject({ status: "ok", value: { Running: 1, Queued: 1, Succeeded: 1, Failed: 0 } });
    expect(first.objectives).toMatchObject({
      status: "ok",
      value: [
        {
          id: "obj-1",
          title: "Durable sessions",
          description: "Sessions survive restarts",
          revision: 3,
          gates: [
            { id: "gate-1", label: "Restart test passes", state: "verified", evidenceTaskId: "t-done" },
            { id: "gate-2", label: "Docs updated", state: "pending", evidenceTaskId: null },
          ],
        },
      ],
    });
    // The empty workstream is a real, known-empty answer, not an unsupported one.
    expect(result.data[1]).toMatchObject({ tasks: [], projectIds: [], objectives: { status: "ok", value: [] } });
    expect(result.data[1]!.counts).toMatchObject({ status: "ok", value: { Running: 0 } });
  });

  it("keeps the daemon's task state and marks a linked task that tasks.list no longer returns", async () => {
    const fake = populate(new FakeDaemon());
    fake.tasks = fake.tasks.filter((task) => task.contract.id !== "t-wait");
    WORKSTREAM_STATE.get(fake)!.links.push({ task_id: "t-ghost", workstream_id: "ws-2", objective_id: null });
    const s = await live(fake);
    const result = await s.workstreams.workstreams();
    const ws1 = result.status === "ok" ? result.data[0]! : null;
    expect(ws1?.tasks.map((t) => [t.id, t.objective, t.agent, t.state])).toEqual([
      ["t-run", "objective of t-run", "fake-agent", "Running"],
      ["t-wait", "", "unknown", "Created"],
      ["t-done", "objective of t-done", "fake-agent", "Succeeded"],
    ]);
    const ws2 = result.status === "ok" ? result.data[1]! : null;
    expect(ws2?.tasks).toEqual([
      { id: "t-ghost", projectId: "", objectiveId: null, objective: "", state: "Created", agent: "unknown", dependencies: [] },
    ]);
  });

  it("reports a failed read as unavailable with daemon provenance, never as fixture data", async () => {
    const fake = populate(new FakeDaemon());
    // Every detail read fails: nothing is known, so the read fails instead of listing unknown rows.
    fake.failNext("workstreams.get", { code: -32603, message: "boom" }, 2);
    const result = await (await live(fake)).workstreams.workstreams();
    expect(result).toMatchObject({ status: "unavailable", provenance: { kind: "daemon", id: "D9" } });
    expect(result).not.toHaveProperty("data");
  });

  it("keeps the readable workstreams when one detail read fails, and marks that row unknown", async () => {
    const fake = populate(new FakeDaemon());
    fake.failNext("workstreams.get", { code: -32603, message: "boom" });
    const result = await (await live(fake)).workstreams.workstreams();
    if (result.status !== "ok") throw new Error(`expected ok, got ${result.status}`);
    expect(result.data.map((item) => item.unreadReason !== undefined)).toEqual([true, false]);
    expect(result.data[0]!.objectives.status).toBe("unknown");
  });
});

describe("derived D10 conversation", () => {
  it("shows a workstream message beside the runtime's reply", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake, "completed");
    const s = await live(fake);
    const target = { kind: "workstream", workstreamId: "ws-1" } as const;
    await s.conversation.send(target, "new question");
    const result = await s.conversation.transcript(target);
    expect(result).toMatchObject({
      status: "ok",
      data: {
        truncated: false,
        entries: [
          { kind: "message", role: "user", text: "new question" },
          { kind: "message", role: "coordinator", text: "Hello from the runtime." },
        ],
      },
    });
  });

  it("flags a transcript that hit the paging limit as truncated", async () => {
    const fake = new FakeDaemon();
    fake.stub("conversations.get", {
      authority: "none",
      target: { kind: "global" },
      entries: [],
      more: true,
      next_after_sequence: 0,
      latest_sequence: 0,
      turn: null,
      epoch: "e",
    });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status === "ok" && result.data.truncated).toBe(true);
    expect(fake.callsTo("conversations.get")).toHaveLength(MAX_LIVE_CONVERSATION_PAGES + 1);
  });

  it("answers a global transcript from conversations.get", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result).toMatchObject({ status: "ok", data: { entries: [], turn: null }, provenance: { methods: ["conversations.get", "conversations.send", "conversations.attachment", "conversations.cancel", "conversations.clear", "actions.resolve"] } });
    expect(fake.callsTo("conversations.get")).toHaveLength(1);
  });

  it("says a daemon without conversations.get does not support a global transcript", async () => {
    const result = await (await live(populate(new FakeDaemon()))).conversation.transcript({ kind: "global" });
    expect(result.status).toBe("unsupported");
  });

  it("sends a workstream message and reuses the key after an indeterminate failure", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake, "completed");
    fake.failNext("conversations.send", "hang");
    const s = await live(fake);
    const target = { kind: "workstream", workstreamId: "ws-1" } as const;
    await expect(s.conversation.send(target, "ship it")).rejects.toMatchObject({ kind: "timeout" });
    const receipt = await s.conversation.send(target, "ship it");
    expect(receipt).toMatchObject({ simulated: false, turn: { state: "completed" }, provenance: { kind: "daemon", id: "D10" } });
    const keys = fake.callsTo("conversations.send").map((call) => {
      const params = call.params;
      return typeof params === "object" && params !== null && "idempotency_key" in params ? params.idempotency_key : undefined;
    });
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBe(keys[1]);
  });

  it("sends a global message through conversations.send", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const s = await live(fake);
    const receipt = await s.conversation.send({ kind: "global" }, "hi");
    expect(receipt).toMatchObject({ simulated: false, turn: { state: "failed", errorCode: "runtime_unavailable" } });
    expect(receipt.notice).toBe("Recorded by the daemon.");
    expect(fake.callsTo("conversations.send")).toHaveLength(1);
  });
});

describe("derived D11 activity", () => {
  it("splits running and queued, explains waiting honestly, and lists only requested approvals", async () => {
    const result = await (await live(populate(new FakeDaemon()))).activity.activity();
    expect(result).toMatchObject({ status: "ok", provenance: { methods: ["queue.snapshot", "tasks.list", "approvals.list"] } });
    if (result.status !== "ok") return;
    expect(result.data.running.map((e) => [e.taskId, e.waiting])).toEqual([["t-run", null]]);
    const queued = Object.fromEntries(result.data.queued.map((e) => [e.taskId, e.waiting]));
    expect(queued["t-wait"]).toMatchObject({ reason: "dependency" });
    expect(queued["t-free"]).toMatchObject({ reason: "unknown" });
    expect(result.data.attention).toEqual([
      { approvalId: "a-1", taskId: "t-run", projectId: ALPHA, kind: "LocalReviewMerge", priority: "unknown" },
    ]);
    expect(result.data.slots).toMatchObject({ status: "ok", value: { used: 1, limit: 2 } });
    expect(result.data.upNext).toMatchObject({ status: "ok", value: "t-free" });
    expect(result.data.dispatchPaused.status).toBe("unsupported");
  });

  it("treats a dependency on an unlisted task as unmet", async () => {
    const fake = new FakeDaemon();
    fake.tasks = [mkTask("t1", ALPHA, { state: "Queued", contract: { dependencies: ["ghost"] } })];
    const result = await (await live(fake)).activity.activity();
    expect(result.status === "ok" && result.data.queued[0]!.waiting).toMatchObject({ reason: "dependency" });
  });
});

describe("derived D14 models", () => {
  it("maps agents.capabilities and never claims a model list", async () => {
    const result = await (await live(populate(new FakeDaemon()))).models.catalog();
    expect(result.status === "ok" && result.data.providers).toMatchObject([
      { id: "codex", installed: true, launchable: true, modelSelection: "supported", models: { status: "unsupported" }, efforts: { status: "unsupported" } },
      { id: "pi", installed: false, modelSelection: "unknown", models: { status: "unsupported" } },
    ]);
  });
});

describe("derived D16 decisions", () => {
  it("joins approvals to projects and offers no extra actions", async () => {
    const result = await (await live(populate(new FakeDaemon()))).decisions.queue();
    expect(result.status === "ok" && result.data.items).toMatchObject([
      { id: "a-1", projectId: ALPHA, state: "requested", priority: "unknown", latestResponseAt: null },
      { id: "a-2", projectId: BETA, state: "approved" },
    ]);
    if (result.status !== "ok") return;
    for (const action of Object.values(result.data.actions)) expect(action.available).toBe(false);
  });

  it("keeps an approval whose task is unknown with a null project", async () => {
    const fake = new FakeDaemon();
    fake.approvals = [mkApproval("a-x", "ghost-task")];
    const result = await (await live(fake)).decisions.queue();
    expect(result.status === "ok" && result.data.items[0]!.projectId).toBeNull();
  });

  const pendingWire = (id: string, over: Partial<ActionProposalWire> = {}): ActionProposalWire => ({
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
    ...over,
  });

  it("queue_lists_each_pending_proposal_with_the_conversation_that_holds_its_card", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("actions.pending", {
      proposals: [
        { ...pendingWire("proposal-1"), scope: { kind: "global" } },
        {
          ...pendingWire("proposal-2", {
            kind: "task.cancel",
            params: { kind: "task.cancel", task_id: "t-run" },
            target: { task_title: "objective of t-run", task_state: "Running" },
          }),
          scope: { kind: "workstream", workstream_id: "ws-1" },
        },
      ],
      more: false,
    });
    const result = await (await live(fake)).decisions.queue();
    expect(result).toMatchObject({
      status: "ok",
      provenance: { kind: "daemon", id: "D16", methods: ["approvals.list", "tasks.list", "actions.pending"] },
    });
    if (result.status !== "ok") return;
    expect(result.data.proposals.map((item) => [item.proposal.id, item.proposal.kind, item.scope])).toEqual([
      ["proposal-1", "task.propose", { kind: "global" }],
      ["proposal-2", "task.cancel", { kind: "workstream", workstreamId: "ws-1" }],
    ]);
    // The wire's `kind` inside `params` is dropped, as for every card, and the display facts come through.
    expect(result.data.proposals[0]!.proposal.params).not.toHaveProperty("kind");
    expect(result.data.proposals[1]!.proposal.target).toEqual({ projectName: undefined, taskTitle: "objective of t-run", taskState: "Running" });
    expect(fake.callsTo("actions.pending")).toHaveLength(1);
  });

  it("queue_names_a_coordinator_card_by_its_workstream_conversation_and_reads_its_display_facts", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("actions.pending", {
      proposals: [
        {
          ...pendingWire("proposal-3", {
            kind: "coordinator.report",
            params: { kind: "coordinator.report", verb: "answer", note: "Done.", request: "r-0123456789abcdef" },
            target: { request_work: "Write the page.", request_answered: false },
          }),
          scope: { kind: "workstream", workstream_id: "ws-1" },
        },
      ],
      more: false,
    });
    const result = await (await live(fake)).decisions.queue();
    if (result.status !== "ok") throw new Error("queue not ok");
    expect(result.data.proposals[0]!.scope).toEqual({ kind: "workstream", workstreamId: "ws-1" });
    expect(result.data.proposals[0]!.proposal.target).toMatchObject({ requestWork: "Write the page.", requestAnswered: false });
  });

  it("reads a workstream coordinator's state from the workstream conversation", async () => {
    const fake = populate(new FakeDaemon());
    const conversation = stubConversation(fake);
    conversation.coordinator = {
      scope_sentence: "Owns docs.",
      open_tasks: 2,
      open_requests: 1,
      routed_requests: [{ id: "r-0123456789abcdef", work: "Write the page.", answered: false, created_at: "2026-11-16T21:04:11Z" }],
      reports: [
        { id: "rep-1", author: "daemon", verb: "task_done", request_id: null, task_id: "t-run", key: null, note: null, created_at: "2026-11-16T21:04:11Z" },
      ],
    };
    const result = await (await live(fake)).conversation.transcript({ kind: "workstream", workstreamId: "ws-1" });
    if (result.status !== "ok") throw new Error("transcript not ok");
    expect(result.data.coordinator).toEqual({
      scopeSentence: "Owns docs.",
      openTasks: 2,
      openRequests: 1,
      routedRequests: [{ id: "r-0123456789abcdef", work: "Write the page.", answered: false, createdAt: "2026-11-16T21:04:11Z" }],
      reports: [
        { id: "rep-1", author: "daemon", verb: "task_done", requestId: null, taskId: "t-run", key: null, note: null, createdAt: "2026-11-16T21:04:11Z" },
      ],
    });
  });

  it("queue_has_no_proposals_and_no_failure_when_the_daemon_has_no_actions_pending", async () => {
    const result = await (await live(populate(new FakeDaemon()))).decisions.queue();
    expect(result.status).toBe("ok");
    expect(result.status === "ok" && result.data.proposals).toEqual([]);
  });

  it("queue_is_unavailable_not_empty_when_actions_pending_fails_for_another_reason", async () => {
    const fake = populate(new FakeDaemon());
    fake.failNext("actions.pending", { code: -32603, message: "store busy" }, 10);
    const result = await (await live(fake)).decisions.queue();
    expect(result.status).toBe("unavailable");
    expect("data" in result).toBe(false);
  });
});

describe("fixture ids cannot reach a real mutation", () => {
  it("refuses a fixture: workstream id before any request, connected or not", async () => {
    for (const start of [true, false]) {
      const fake = populate(new FakeDaemon());
      const s = await live(fake, start);
      await expect(s.conversation.send({ kind: "workstream", workstreamId: "fixture:ws-1" }, "x")).rejects.toMatchObject({
        kind: "invalid-params",
      });
      expect(fake.callsTo("conversations.send")).toHaveLength(0);
    }
  });

  it("answers a fixture: workstream transcript as unsupported without calling conversations.get", async () => {
    const fake = populate(new FakeDaemon());
    const result = await (await live(fake)).conversation.transcript({ kind: "workstream", workstreamId: "fixture:ws-1" });
    expect(result.status).toBe("unsupported");
    expect(fake.callsTo("conversations.get")).toHaveLength(0);
  });

  it("rejects every simulated action on derived adapters and sends nothing", async () => {
    const fake = populate(new FakeDaemon());
    const s = await live(fake);
    const before = fake.calls.length;
    const attempts = [
      s.activity.simulatePauseDispatch(),
      s.activity.simulateStop("fixture:task-auth-2"),
      s.decisions.simulatePostpone("fixture:approval-1"),
      s.decisions.simulateDismiss("fixture:approval-1"),
    ];
    for (const attempt of attempts) {
      await expect(attempt).rejects.toBeInstanceOf(DaemonError);
      await expect(attempt).rejects.toMatchObject({ kind: "method-unavailable" });
    }
    expect(fake.calls.length).toBe(before);
  });
});

describe("a failed live call never falls back to fixtures", () => {
  it("returns non-ok daemon results with no data when the daemon errors", async () => {
    const fake = populate(new FakeDaemon());
    for (const method of ["workstreams.list", "tasks.list", "approvals.list", "queue.snapshot", "agents.capabilities", "conversations.get"]) {
      fake.failNext(method, { code: -32603, message: "boom" }, 10);
    }
    const s = await live(fake);
    const results = [
      await s.workstreams.workstreams(),
      await s.conversation.transcript({ kind: "workstream", workstreamId: "ws-1" }),
      await s.activity.activity(),
      await s.models.catalog(),
      await s.search.search("task"),
      await s.decisions.queue(),
    ];
    for (const result of results) {
      expect(result.status).toBe("unavailable");
      expect(result.provenance.kind).toBe("daemon");
      expect(result).not.toHaveProperty("data");
      expect(JSON.stringify(result)).not.toMatch(/fixture/i);
    }
  });

  it("says unavailable when disconnected", async () => {
    const s = await live(populate(new FakeDaemon()), false);
    const result = await s.workstreams.workstreams();
    expect(result).toMatchObject({ status: "unavailable", provenance: { kind: "daemon", id: "D9" } });
  });

  it("recovers to real data after a failure, still without fixtures", async () => {
    const fake = populate(new FakeDaemon());
    fake.failNext("tasks.list", { code: -32603, message: "boom" });
    const s = await live(fake);
    expect((await s.workstreams.workstreams()).status).toBe("unavailable");
    const second = await s.workstreams.workstreams();
    expect(second.status).toBe("ok");
    expect(JSON.stringify(second)).not.toMatch(/fixture/i);
  });

  it("maps a missing method to unsupported, not to fixtures or empty", async () => {
    const fake = new FakeDaemon();
    const result = await (await live(fake)).models.catalog();
    expect(result).toMatchObject({ status: "unsupported", provenance: asKind("daemon") });
  });
});
