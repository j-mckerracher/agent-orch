import { afterEach, describe, expect, it, vi } from "vitest";
import { FakeDaemon } from "../../test/fakeDaemon";
import { stubConversation } from "../../test/m724Stubs";
import { ALL_CAPABILITIES, type ConversationWireEntry } from "../../daemon/types";
import { DaemonError } from "../../daemon/errors";
import { IMAGES_REQUIRE_NEWER_DAEMON, attachmentRefusalOf, mapEntries, mapWakeRecord, turnInfo, unverifiedWarning } from "./conversationLive";
import { connect, populate } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

async function live(fake: FakeDaemon) {
  const connected = await connect(fake);
  stops.push(connected.stop);
  return connected.surfaces;
}

const wire = (
  sequence: number,
  turn: string,
  kind: ConversationWireEntry["kind"],
  body = "",
  code: string | null = null,
): ConversationWireEntry => ({
  sequence,
  id: `${turn}:${kind}:${sequence}`,
  turn_id: turn,
  kind,
  author: kind === "user_message" ? "user" : kind === "reply_chunk" || kind === "thinking_chunk" ? "orchestrator" : "system",
  body,
  error_code: code,
  created_at: "2026-11-10T21:00:00Z",
});

describe("mapEntries", () => {
  it("passes each entry's RFC 3339 time through as its at, for the message, activity and reply rows", () => {
    const at = (kind: ConversationWireEntry["kind"], sequence: number) => ({
      ...wire(sequence, "t1", kind, "x"),
      created_at: `2026-11-20T06:4${sequence}:00Z`,
    });
    const entries = mapEntries([at("user_message", 1), at("thinking_chunk", 2), at("reply_chunk", 3), at("turn_completed", 4)]);
    expect(entries.map((entry) => [entry.kind, entry.at])).toEqual([
      ["message", "2026-11-20T06:41:00Z"],
      ["activity", "2026-11-20T06:42:00Z"],
      ["message", "2026-11-20T06:43:00Z"],
    ]);
  });

  it("starts a new reply below a same-turn steer, so output after the steer does not join the reply above it", () => {
    const entries = mapEntries([
      wire(1, "t1", "user_message", "hi"),
      wire(2, "t1", "reply_chunk", "First."),
      wire(3, "t1", "user_message", "change course"),
      wire(4, "t1", "reply_chunk", "Second."),
      wire(5, "t1", "turn_completed"),
    ]);
    expect(entries.map((entry) => [entry.kind, entry.role, entry.text])).toEqual([
      ["message", "user", "hi"],
      ["message", "coordinator", "First."],
      ["message", "user", "change course"],
      ["message", "coordinator", "Second."],
    ]);
    expect(entries[1]!.streaming).toBe(false);
  });

  const pr = (number: number, url = `https://github.com/octo/demo/pull/${number}`) => ({ task_id: `t-${number}`, number, url });

  it("puts the daemon's pull request links on the reply its turn completed", () => {
    const entries = mapEntries([
      wire(1, "t1", "user_message", "hi"),
      wire(2, "t1", "reply_chunk", "Done."),
      { ...wire(3, "t1", "turn_completed"), pull_requests: [pr(12), pr(7)] },
    ]);
    expect(entries).toHaveLength(2);
    expect(entries[1]!.pullRequests).toEqual([
      { taskId: "t-12", number: 12, url: "https://github.com/octo/demo/pull/12" },
      { taskId: "t-7", number: 7, url: "https://github.com/octo/demo/pull/7" },
    ]);
    expect(entries[0]!.pullRequests).toBeUndefined();
  });

  it("puts the links on the status line of a turn with no reply, and none on a turn without them", () => {
    const entries = mapEntries([
      { ...wire(1, "t1", "turn_completed"), pull_requests: [pr(3)] },
      wire(2, "t2", "turn_completed"),
    ]);
    expect(entries[0]).toMatchObject({ kind: "status", pullRequests: [{ number: 3 }] });
    expect(entries[1]!.pullRequests).toBeUndefined();
  });

  it("drops any link that is not exactly the daemon's GitHub pull request form", () => {
    const entries = mapEntries([
      wire(1, "t1", "reply_chunk", "Done."),
      {
        ...wire(2, "t1", "turn_completed"),
        pull_requests: [
          pr(1, "http://github.com/octo/demo/pull/1"),
          pr(2, "https://github.com.evil.example/octo/demo/pull/2"),
          pr(3, "https://github.com/octo/demo/pull/4"),
          pr(5, "https://github.com/octo/demo/pull/5/files"),
          pr(6, "javascript:alert(6)"),
          pr(7, "https://github.com/oc to/demo/pull/7"),
          pr(8),
        ],
      },
    ]);
    expect(entries[0]!.pullRequests).toEqual([{ taskId: "t-8", number: 8, url: "https://github.com/octo/demo/pull/8" }]);
  });

  it("coalesces reply chunks into one reply that stops streaming at the turn end", () => {
    const entries = mapEntries([
      wire(1, "t1", "user_message", "hi"),
      wire(2, "t1", "reply_chunk", "Hel"),
      wire(3, "t1", "reply_chunk", "lo"),
    ]);
    expect(entries.map((e) => [e.kind, e.role, e.text, e.streaming])).toEqual([
      ["message", "user", "hi", undefined],
      ["message", "coordinator", "Hello", true],
    ]);
    const done = mapEntries([
      wire(1, "t1", "user_message", "hi"),
      wire(2, "t1", "reply_chunk", "Hello"),
      wire(3, "t1", "turn_completed"),
    ]);
    expect(done).toHaveLength(2);
    expect(done[1]).toMatchObject({ text: "Hello", streaming: false });
  });

  it("joins a turn's thinking chunks into one activity entry before its reply and ends it when the reply starts", () => {
    const thinking = [
      wire(1, "t1", "user_message", "hi"),
      wire(2, "t1", "thinking_chunk", "Let me "),
      wire(3, "t1", "thinking_chunk", "think."),
    ];
    const open = mapEntries(thinking);
    expect(open.map((e) => [e.kind, e.role, e.streaming, e.sequence])).toEqual([
      ["message", "user", undefined, 1],
      ["activity", "coordinator", true, 3],
    ]);
    expect(open[1]!.items).toEqual([{ kind: "thinking", key: "t2", text: "Let me think." }]);
    const replied = mapEntries([...thinking, wire(4, "t1", "reply_chunk", "Hello")]);
    expect(replied.map((e) => [e.kind, e.streaming])).toEqual([
      ["message", undefined],
      ["activity", false],
      ["message", true],
    ]);
    expect(replied[1]!.items).toEqual([{ kind: "thinking", key: "t2", text: "Let me think." }]);
    expect(replied[2]!.text).toBe("Hello");
  });

  it("keeps activity apart per turn and ends it with the turn when there is no reply", () => {
    const entries = mapEntries([
      wire(1, "t1", "user_message", "a"),
      wire(2, "t1", "thinking_chunk", "one"),
      wire(3, "t1", "turn_cancelled"),
      wire(4, "t2", "user_message", "b"),
      wire(5, "t2", "thinking_chunk", "two"),
    ]);
    expect(entries.map((e) => [e.kind, e.items?.[0]?.kind === "thinking" ? e.items[0].text : e.text, e.streaming])).toEqual([
      ["message", "a", undefined],
      ["activity", "one", false],
      ["status", "This turn was canceled.", undefined],
      ["message", "b", undefined],
      ["activity", "two", true],
    ]);
  });

  describe("tool rows", () => {
    const tool = (sequence: number, turn: string, kind: "tool_started" | "tool_finished", body: object | string) =>
      wire(sequence, turn, kind, typeof body === "string" ? body : JSON.stringify(body));

    it("orders thinking, tools and reply text by sequence and joins a tool's start and finish by id", () => {
      const entries = mapEntries([
        wire(1, "t1", "user_message", "go"),
        wire(2, "t1", "thinking_chunk", "plan "),
        wire(3, "t1", "thinking_chunk", "it"),
        tool(4, "t1", "tool_started", { id: "a", name: "Read", summary: "src/x.ts" }),
        tool(5, "t1", "tool_started", { id: "b", name: "Grep", summary: "needle" }),
        tool(6, "t1", "tool_finished", { id: "b", ok: false, summary: "no match" }),
        tool(7, "t1", "tool_finished", { id: "a", ok: true, summary: "40 lines" }),
        wire(8, "t1", "thinking_chunk", "now reply"),
        wire(9, "t1", "reply_chunk", "Part one. "),
        tool(10, "t1", "tool_started", { id: "c", name: "Edit", summary: "y.ts" }),
        wire(11, "t1", "reply_chunk", "Part two."),
        wire(12, "t1", "turn_completed"),
      ]);
      expect(entries.map((e) => [e.kind, e.id, e.streaming])).toEqual([
        ["message", "t1:user_message:1", undefined],
        ["activity", "t1:activity:2", false],
        ["message", "t1:reply", false],
        ["activity", "t1:activity:10", false],
        ["message", "t1:reply:11", false],
      ]);
      expect(entries[1]!.items).toEqual([
        { kind: "thinking", key: "t2", text: "plan it" },
        { kind: "tool", key: "u4", id: "a", name: "Read", summary: "src/x.ts", state: "ok", result: "40 lines" },
        { kind: "tool", key: "u5", id: "b", name: "Grep", summary: "needle", state: "failed", result: "no match" },
        { kind: "thinking", key: "t8", text: "now reply" },
      ]);
      expect(entries[2]!.text).toBe("Part one. ");
      expect(entries[4]!.text).toBe("Part two.");
    });

    it("leaves a tool with no finish running, so the view can show it stopped once the turn is over", () => {
      const entries = mapEntries([
        wire(1, "t1", "user_message", "go"),
        tool(2, "t1", "tool_started", { id: "a", name: "Bash", summary: "make" }),
        wire(3, "t1", "turn_cancelled"),
      ]);
      expect(entries[1]).toMatchObject({ kind: "activity", streaming: false });
      expect(entries[1]!.items).toMatchObject([{ kind: "tool", state: "running" }]);
    });

    it("shows the cap marker as an item and ignores rows it cannot read", () => {
      const entries = mapEntries([
        wire(1, "t1", "user_message", "go"),
        tool(2, "t1", "tool_started", { truncated: true }),
        tool(3, "t1", "tool_started", "not json"),
        tool(4, "t1", "tool_started", { name: "no id" }),
        tool(5, "t1", "tool_finished", { id: "never-started", ok: true, summary: "" }),
        { ...wire(6, "t1", "thinking_chunk", "x"), kind: "future_kind" } as unknown as ConversationWireEntry,
      ]);
      expect(entries).toHaveLength(2);
      expect(entries[1]!.items).toEqual([{ kind: "cap", key: "c2" }]);
    });
  });

  it("turns a runtime_unavailable failure into a system status, never reply text", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "runtime_unavailable")]);
    expect(entries[1]).toMatchObject({ kind: "status", role: "system", errorCode: "runtime_unavailable" });
    expect(entries[1]!.text).toMatch(/Orchestrator runtime unavailable/);
    expect(entries.some((e) => e.role === "coordinator")).toBe(false);
  });

  it("names the agent, its version and the pin that accepts it when a version is refused (DPES-1106)", () => {
    const refused = { ...wire(2, "t1", "turn_failed", "", "version_mismatch"), runtime: { name: "codex", version: "0.169.0" } };
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), refused]);
    expect(entries[1]).toMatchObject({ kind: "status", errorCode: "version_mismatch" });
    expect(entries[1]!.text).toBe(
      "Codex 0.169.0 is not a supported version yet. Set AGENT_ORCH_CONVERSATION_PINS=codex@0.169.0 and restart the daemon to try it. No reply was produced.",
    );
  });

  it("uses the agent's display name for a refused Claude Code version", () => {
    const refused = { ...wire(2, "t1", "turn_failed", "", "version_mismatch"), runtime: { name: "claude-code", version: "2.2.0" } };
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), refused]);
    expect(entries[1]!.text).toMatch(/^Claude Code 2\.2\.0 is not a supported version yet\. Set AGENT_ORCH_CONVERSATION_PINS=claude-code@2\.2\.0 /);
  });

  it("keeps the generic unsupported-version text when the daemon names no runtime", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "version_mismatch")]);
    expect(entries[1]!.text).toBe("The orchestrator runtime has an unsupported version. No reply was produced.");
  });

  it("says the agent changed before the send when the selection moved mid-turn", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "runtime_changed")]);
    expect(entries[1]!.text).toMatch(/agent changed before this message was sent/);
  });

  it("names the M7-25 runtime failures instead of showing a generic message", () => {
    for (const [code, pattern] of [
      ["runtime_timeout", /too long/],
      ["runtime_busy", /already answering/],
      ["selection_unknown_model", /does not offer that model/],
      ["selection_agent_unsupported", /cannot answer a message/],
    ] as const) {
      const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", code)]);
      expect(entries[1]).toMatchObject({ kind: "status", role: "system", errorCode: code });
      expect(entries[1]!.text).toMatch(pattern);
    }
  });

  it("says the agent's usage or spending limit refused the turn, and offers the way out", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "runtime_provider_limit")]);
    expect(entries[1]).toMatchObject({ kind: "status", role: "system", errorCode: "runtime_provider_limit" });
    expect(entries[1]!.text).toBe(
      "The orchestrator's agent refused the turn: its usage or spending limit is reached. Raise the limit or choose another agent in Settings. No reply was produced.",
    );
  });

  it("explains a provider certificate failure and how to recover", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "runtime_provider_certificate")]);
    expect(entries[1]!.text).toBe(
      "The orchestrator could not verify the model provider's TLS certificate. Check the certificate trust settings for MCAO or choose another model.",
    );
  });

  it("says the agent took no images, and offers the way out", () => {
    const entries = mapEntries([wire(1, "t1", "user_message", "hi"), wire(2, "t1", "turn_failed", "", "images_unsupported")]);
    expect(entries[1]).toMatchObject({ kind: "status", role: "system", errorCode: "images_unsupported" });
    expect(entries[1]!.text).toBe(
      "This agent cannot take the message's images. Send the message without them, or choose another agent. No reply was produced.",
    );
  });

  it("marks a completed turn without a reply and a canceled turn as statuses", () => {
    const entries = mapEntries([wire(1, "t1", "turn_completed"), wire(2, "t2", "turn_cancelled")]);
    expect(entries.map((e) => e.kind)).toEqual(["status", "status"]);
    expect(entries[0]!.text).toMatch(/without a reply/);
    expect(entries[1]!.text).toMatch(/canceled/);
  });

  it("keeps a partial reply and adds the failure status when a turn fails mid-reply", () => {
    const entries = mapEntries([wire(1, "t1", "reply_chunk", "part"), wire(2, "t1", "turn_failed", "", "interrupted_by_restart")]);
    expect(entries[0]).toMatchObject({ text: "part", streaming: false });
    expect(entries[1]!.text).toMatch(/restarted/);
  });

  it("names an unknown failure code without inventing a reply", () => {
    const entries = mapEntries([wire(1, "t1", "turn_failed", "", "brand_new")]);
    expect(entries[0]!.text).toContain("brand_new");
  });
});

/**
 * A daemon-shaped paged log. `turns` turns of two entries each; `gap` is how many sequence numbers
 * other conversations use between two of this conversation's entries (sequences are store-wide).
 * The last turn is left `running` when `lastRunning` is set.
 */
function stubPagedLog(fake: FakeDaemon, turns: number, options: { gap?: number; lastRunning?: boolean } = {}) {
  const gap = options.gap ?? 1;
  const log: ConversationWireEntry[] = [];
  for (let n = 1; n <= turns; n++) {
    const running = options.lastRunning === true && n === turns;
    log.push(wire(log.length * gap + 1, `t${n}`, "user_message", `m${n}`));
    if (!running) log.push(wire(log.length * gap + 1, `t${n}`, "reply_chunk", `r${n}`));
    if (!running) log.push(wire(log.length * gap + 1, `t${n}`, "turn_completed"));
  }
  const latest = log.at(-1)!.sequence;
  const turnFor = (id: string, state: "running" | "completed") => ({
    id,
    state,
    error_code: null,
    runtime: { name: "stub", version: "1" },
    reply_bytes: 0,
    created_at: "2026-11-10T21:00:00Z",
    updated_at: "2026-11-10T21:00:00Z",
  });
  const lastTurn = turnFor(`t${turns}`, options.lastRunning ? "running" : "completed");
  fake.stub("conversations.get", (params: Record<string, unknown>) => {
    const after = typeof params.after_sequence === "number" ? params.after_sequence : 0;
    const size = typeof params.limit === "number" ? params.limit : 100;
    const rest = log.filter((entry) => entry.sequence > after);
    const entries = rest.slice(0, size);
    return {
      authority: "none",
      target: { kind: "global" },
      entries,
      more: rest.length > size,
      next_after_sequence: entries.at(-1)?.sequence ?? after,
      latest_sequence: latest,
      turn: lastTurn,
      epoch: "epoch-1",
    };
  });
  return { log, afters: () => fake.callsTo("conversations.get").map((c) => (c.params as Record<string, unknown>).after_sequence) };
}

describe("live transcript of a very long log", () => {
  it("shows the newest entries and the latest turn instead of the oldest 5000 entries", async () => {
    const fake = populate(new FakeDaemon());
    const { afters } = stubPagedLog(fake, 3000, { lastRunning: true });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    const messages = result.data.entries.filter((e) => e.role === "user");
    expect(messages.at(-1)!.text).toBe("m3000");
    expect(result.data.entries.some((e) => e.text === "m1")).toBe(false);
    expect(result.data.entries[0]).toMatchObject({ role: "user" });
    expect(result.data.entries.length).toBeLessThanOrEqual(5000);
    expect(result.data.truncated).toBe(true);
    expect(result.data.turn).toMatchObject({ id: "t3000", state: "running" });
    expect(afters().length).toBeLessThanOrEqual(51);
    expect(afters()[0]).toBeUndefined();
    expect(afters()[1]).toBeGreaterThan(0);
    for (const call of fake.callsTo("conversations.get").slice(1)) {
      expect((call.params as Record<string, unknown>).epoch).toBe("epoch-1");
    }
  });

  it("shows a log that fits the window whole, without truncation", async () => {
    const fake = populate(new FakeDaemon());
    stubPagedLog(fake, 1600);
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status === "ok" && [result.data.truncated, result.data.entries.filter((e) => e.role === "user").length]).toEqual([
      false,
      1600,
    ]);
  });

  it("does not report truncation when other conversations only stretch the sequence span", async () => {
    const fake = populate(new FakeDaemon());
    const { afters } = stubPagedLog(fake, 40, { gap: 200 });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status === "ok" && result.data.truncated).toBe(false);
    expect(result.status === "ok" && result.data.entries.filter((e) => e.role === "user")).toHaveLength(40);
    expect(afters().length).toBeGreaterThan(1);
  });

  it("reports truncation when the window skips real older entries across a stretched span", async () => {
    const fake = populate(new FakeDaemon());
    stubPagedLog(fake, 200, { gap: 200 });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.truncated).toBe(true);
    expect(result.data.entries.some((e) => e.text === "m1")).toBe(false);
    expect(result.data.entries.at(-1)).toMatchObject({ role: "coordinator", text: "r200", streaming: false });
    expect(result.data.entries.filter((e) => e.role === "user").at(-1)!.text).toBe("m200");
  });

  it("keeps the early turns of a sparse log that fits in the first page (DPES-1314)", async () => {
    const fake = populate(new FakeDaemon());
    const log = [
      wire(1, "t1", "user_message", "early"),
      wire(2, "t1", "turn_completed"),
      wire(10_001, "t2", "user_message", "late"),
      wire(10_002, "t2", "turn_completed"),
    ];
    fake.stub("conversations.get", (params: Record<string, unknown>) => {
      const after = typeof params.after_sequence === "number" ? params.after_sequence : 0;
      const size = typeof params.limit === "number" ? params.limit : 100;
      const rest = log.filter((entry) => entry.sequence > after);
      const entries = rest.slice(0, size);
      return {
        authority: "none",
        target: { kind: "global" },
        entries,
        more: rest.length > size,
        next_after_sequence: entries.at(-1)?.sequence ?? after,
        latest_sequence: 10_002,
        turn: null,
        epoch: "epoch-1",
      };
    });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.truncated).toBe(false);
    expect(result.data.entries.filter((e) => e.role === "user").map((e) => e.text)).toEqual(["early", "late"]);
  });
});

describe("live conversation adapter", () => {
  it("reads every page and reports the latest turn", async () => {
    const fake = populate(new FakeDaemon());
    const pages = [
      { entries: [wire(1, "t1", "user_message", "a")], more: true, next: 1 },
      { entries: [wire(2, "t1", "turn_failed", "", "runtime_unavailable")], more: false, next: 2 },
    ];
    const turn = {
      id: "t1",
      state: "failed",
      error_code: "runtime_unavailable",
      runtime: { name: "unavailable", version: "none" },
      reply_bytes: 0,
      created_at: "2026-11-10T21:00:00Z",
      updated_at: "2026-11-10T21:00:00Z",
    };
    fake.stub("conversations.get", (params: Record<string, unknown>) => {
      const page = pages[params.after_sequence === undefined ? 0 : 1]!;
      return {
        authority: "none",
        target: { kind: "global" },
        entries: page.entries,
        more: page.more,
        next_after_sequence: page.next,
        latest_sequence: 2,
        turn,
        epoch: "e",
      };
    });
    const result = await (await live(fake)).conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.entries.map((e) => e.kind)).toEqual(["message", "status"]);
    expect(result.data.turn).toMatchObject({ state: "failed", errorCode: "runtime_unavailable" });
    expect(result.data.truncated).toBe(false);
    expect(fake.callsTo("conversations.get").map((c) => (c.params as Record<string, unknown>).after_sequence)).toEqual([undefined, 1]);
  });

  describe("live activity", () => {
    const global = { kind: "global" } as const;
    const read = async (surfaces: Awaited<ReturnType<typeof live>>) => {
      const result = await surfaces.conversation.transcript(global);
      if (result.status !== "ok") throw new Error(`transcript ${result.status}`);
      return result.data;
    };
    const afters = (fake: FakeDaemon) => fake.callsTo("conversations.get").map((c) => (c.params as Record<string, unknown>).after_sequence);

    it("continues a running turn from its last cursor, and the appended read equals a full read", async () => {
      const fake = populate(new FakeDaemon());
      const convo = stubConversation(fake, "running");
      const s = await live(fake);
      await s.conversation.send(global, "go");
      convo.think("plan ");
      const first = await read(s);
      expect(afters(fake)).toEqual([undefined]);

      convo.think("more");
      convo.toolStart("a", "Read", "x.ts");
      const second = await read(s);
      expect(afters(fake)).toEqual([undefined, 2]);
      convo.toolFinish("a", true, "ok");
      convo.reply("Hi");
      const third = await read(s);
      expect(afters(fake)).toEqual([undefined, 2, 4]);

      const fresh = await read(await live(fake));
      expect(third.entries).toEqual(fresh.entries);
      expect(third.entries.map((e) => e.kind)).toEqual(["message", "activity", "message"]);
      // A poll that adds one line keeps the identity of the entries it did not touch.
      expect(second.entries[0]).toBe(first.entries[0]);
      expect(third.entries[0]).toBe(second.entries[0]);
    });

    it("reads in full again once the turn has ended", async () => {
      const fake = populate(new FakeDaemon());
      const convo = stubConversation(fake, "running");
      const s = await live(fake);
      await s.conversation.send(global, "go");
      await read(s);
      convo.finishRunning(null, "Done");
      const ended = await read(s);
      expect(ended.entries.at(-1)).toMatchObject({ text: "Done", streaming: false });
      await read(s);
      expect(afters(fake)).toEqual([undefined, 1, undefined]);
    });

    it("starts over when a clear lands between two reads of a running turn", async () => {
      const fake = populate(new FakeDaemon());
      const convo = stubConversation(fake, "running");
      convo.clearGeneration = 1;
      const s = await live(fake);
      await s.conversation.send(global, "go");
      convo.think("one");
      await read(s);
      convo.clearGeneration = 2;
      convo.think("two");
      const data = await read(s);
      expect(afters(fake)).toEqual([undefined, 2, undefined]);
      expect(data.clearGeneration).toBe(2);
      expect(data.entries).toHaveLength(2);
    });

    it("carries the live snapshot with the time this app received it", async () => {
      const fake = populate(new FakeDaemon());
      const convo = stubConversation(fake, "running");
      convo.activity = { phase: "tool", tool: { id: "a", name: "Read", summary: "x.ts" }, phase_ms: 4000, idle_ms: 100 };
      const s = await live(fake);
      await s.conversation.send(global, "go");
      expect((await read(s)).activity).toEqual({
        phase: "tool",
        tool: { id: "a", name: "Read", summary: "x.ts" },
        phaseMs: 4000,
        idleMs: 100,
        receivedAt: expect.any(Number),
      });
      convo.finishRunning(null, "done");
      expect((await read(s)).activity).toBeUndefined();
    });
  });

  it("refuses to send images to a daemon without conversation_images, and sends nothing", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "conversation_images");
    const s = await live(fake);
    const image = { id: "img-1", mimeType: "image/png", data: "YWJj" };

    await expect(s.conversation.send({ kind: "global" }, "look", undefined, undefined, undefined, undefined, [image])).rejects.toMatchObject({
      kind: "capability-unavailable",
      message: IMAGES_REQUIRE_NEWER_DAEMON,
    });
    expect(fake.callsTo("conversations.send")).toHaveLength(0);

    await s.conversation.send({ kind: "global" }, "text only");
    expect(fake.callsTo("conversations.send")).toHaveLength(1);
  });

  it("sends the wire target and a key, and shows the runtime-unavailable outcome as recorded, not replied", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const s = await live(fake);
    const receipt = await s.conversation.send({ kind: "global" }, "hello");
    const [call] = fake.callsTo("conversations.send");
    expect(call!.params).toMatchObject({ target: { kind: "global" }, text: "hello" });
    expect(typeof (call!.params as Record<string, unknown>).idempotency_key).toBe("string");
    expect(receipt.simulated).toBe(false);
    expect(receipt.turn).toMatchObject({ state: "failed", errorCode: "runtime_unavailable" });
    const transcript = await s.conversation.transcript({ kind: "global" });
    expect(transcript.status === "ok" && transcript.data.entries.map((e) => e.kind)).toEqual(["message", "status"]);
  });

  it("reuses the key after an indeterminate failure and uses a new one after a definitive result", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    fake.failNext("conversations.send", "hang");
    const s = await live(fake);
    await expect(s.conversation.send({ kind: "global" }, "same")).rejects.toMatchObject({ kind: "timeout" });
    await s.conversation.send({ kind: "global" }, "same");
    await s.conversation.send({ kind: "global" }, "same");
    const keys = fake.callsTo("conversations.send").map((c) => (c.params as Record<string, string>).idempotency_key);
    expect(keys[1]).toBe(keys[0]);
    expect(keys[2]).not.toBe(keys[1]);
  });

  it("sends the chosen selection with the message, and a retry with another choice is a new message", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    fake.failNext("conversations.send", "hang");
    const s = await live(fake);
    const choice = { agent: "codex", model: "gpt-a", effort: "high" };
    await expect(s.conversation.send({ kind: "global" }, "same", choice)).rejects.toMatchObject({ kind: "timeout" });
    await s.conversation.send({ kind: "global" }, "same");
    const [first, second] = fake.callsTo("conversations.send").map((c) => c.params as Record<string, unknown>);
    expect(first!.selection).toEqual(choice);
    // Without a choice the request has no `selection` key at all, as before the picker sent one.
    expect(second).not.toHaveProperty("selection");
    expect(second!.idempotency_key).not.toBe(first!.idempotency_key);
  });

  it("stores the composer selection on the daemon, with only the fields it is given", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("conversations.set_composer", { ok: true, scope: "conversation:global" });
    const s = await live(fake);
    const choice = { agent: "codex", model: "gpt-a", effort: "high" };
    await s.conversation.setComposer!({ kind: "workstream", workstreamId: "ws-1" }, choice, undefined, { permission: "read-only", work: "standard" });
    await s.conversation.setComposer!({ kind: "global" }, undefined, "auto");
    const [withChoice, permissionOnly] = fake.callsTo("conversations.set_composer").map((c) => c.params);
    expect(withChoice).toEqual({ target: { kind: "workstream", workstream_id: "ws-1" }, selection: choice, mode: { permission: "read-only", work: "standard" } });
    expect(permissionOnly).toEqual({ target: { kind: "global" }, permission: "auto" });
  });

  it("sends the chosen mode with the message, and no permission level alongside it", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const s = await live(fake);
    await s.conversation.send({ kind: "global" }, "hello", undefined, undefined, { permission: "auto", work: "standard" });
    await s.conversation.send({ kind: "global" }, "hello", undefined, undefined, {});
    const [withModes, routed] = fake.callsTo("conversations.send").map((c) => c.params as Record<string, unknown>);
    expect(withModes!.mode).toEqual({ permission: "auto", work: "standard" });
    expect(withModes).not.toHaveProperty("permission");
    expect(routed!.mode).toEqual({});
    expect(routed).not.toHaveProperty("permission");
  });

  describe("send while the agent is starting (DPES-1106)", () => {
    const conflict = { code: -32011, message: "operation conflicts with current state" };
    afterEach(() => vi.useRealTimers());

    it("retries a conflict with the same key until the agent answers, and records the message once", async () => {
      const fake = populate(new FakeDaemon());
      stubConversation(fake);
      fake.failNext("conversations.send", conflict, 2);
      const s = await live(fake);
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
      const sent = s.conversation.send({ kind: "global" }, "hello");
      await vi.runAllTimersAsync();
      const receipt = await sent;
      const keys = fake.callsTo("conversations.send").map((c) => (c.params as Record<string, string>).idempotency_key);
      expect(keys).toHaveLength(3);
      expect(new Set(keys).size).toBe(1);
      expect(receipt.turn).toMatchObject({ state: "failed", errorCode: "runtime_unavailable" });
    });

    it("gives up after the retry budget with agent-starting, and keeps the same key until then", async () => {
      const fake = populate(new FakeDaemon());
      stubConversation(fake);
      fake.failNext("conversations.send", conflict, 6);
      const s = await live(fake);
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
      const sent = expect(s.conversation.send({ kind: "global" }, "hello")).rejects.toMatchObject({
        kind: "agent-starting",
        code: -32011,
      });
      await vi.runAllTimersAsync();
      await sent;
      const keys = fake.callsTo("conversations.send").map((c) => (c.params as Record<string, string>).idempotency_key);
      expect(keys).toHaveLength(6);
      expect(new Set(keys).size).toBe(1);
    });

    it("does not retry a send that fails with another error", async () => {
      const fake = populate(new FakeDaemon());
      stubConversation(fake);
      fake.failNext("conversations.send", { code: -32602, message: "text is empty" });
      const s = await live(fake);
      await expect(s.conversation.send({ kind: "global" }, "hello")).rejects.toMatchObject({ kind: "invalid-params" });
      expect(fake.callsTo("conversations.send")).toHaveLength(1);
    });

    it("does not retry conversation-busy, which means a turn is already running", async () => {
      const fake = populate(new FakeDaemon());
      stubConversation(fake);
      fake.failNext("conversations.send", { code: -32019, message: "a reply is still running" });
      const s = await live(fake);
      await expect(s.conversation.send({ kind: "global" }, "hello")).rejects.toMatchObject({ kind: "conversation-busy" });
      expect(fake.callsTo("conversations.send")).toHaveLength(1);
    });
  });

  it("refuses a fixture workstream id before any request", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const s = await live(fake);
    const target = { kind: "workstream", workstreamId: "fixture:ws-auth" } as const;
    await expect(s.conversation.send(target, "x")).rejects.toMatchObject({ kind: "invalid-params" });
    await expect(s.conversation.cancel!(target, "t1")).rejects.toMatchObject({ kind: "invalid-params" });
    expect((await s.conversation.transcript(target)).status).toBe("unsupported");
    for (const method of ["conversations.send", "conversations.get", "conversations.cancel"]) {
      expect(fake.callsTo(method)).toHaveLength(0);
    }
  });

  it("reports an unknown workstream honestly as unavailable with the lookup reason", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    fake.failNext("conversations.get", { code: -32010, message: "workstream not found" });
    const result = await (await live(fake)).conversation.transcript({ kind: "workstream", workstreamId: "ws-real" });
    expect(result.status).toBe("unavailable");
    if (result.status === "unavailable") expect(result.reason).toMatch(/workstream lookup/);
    expect(JSON.stringify(fake.callsTo("conversations.get")[0]!.params)).toContain('"workstream_id":"ws-real"');
  });

  it("cancels a running turn through conversations.cancel with a key", async () => {
    const fake = populate(new FakeDaemon());
    const convo = stubConversation(fake, "running");
    const s = await live(fake);
    const sent = await s.conversation.send({ kind: "global" }, "slow");
    expect(sent.turn?.state).toBe("running");
    const outcome = await s.conversation.cancel!({ kind: "global" }, sent.turn!.id);
    expect(outcome).toEqual({ applied: true });
    expect(convo.turn?.state).toBe("cancelled");
    expect(fake.callsTo("conversations.cancel")[0]!.params).toMatchObject({
      target: { kind: "global" },
      turn_id: sent.turn!.id,
    });
    const transcript = await s.conversation.transcript({ kind: "global" });
    expect(transcript.status === "ok" && transcript.data.entries.at(-1)).toMatchObject({ kind: "status" });
  });

  it("reads a workstream's transcript from conversations.get on that workstream's target", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    const s = await live(fake);
    const result = await s.conversation.transcript({ kind: "workstream", workstreamId: "ws-1" });
    expect(result.status).toBe("ok");
    expect(fake.callsTo("conversations.get")).toHaveLength(1);
    expect(fake.callsTo("conversations.get")[0]!.params).toMatchObject({ target: { kind: "workstream", workstream_id: "ws-1" } });
  });
});

describe("unverified-version warning (DPES-1106)", () => {
  const turn = (verified: boolean | undefined, name = "codex", version = "0.169.0") =>
    turnInfo({
      id: "t1",
      state: "completed",
      error_code: null,
      runtime: { name, version },
      ...(verified === undefined ? {} : { verified }),
      reply_bytes: 0,
      created_at: "2026-11-10T21:00:00Z",
      updated_at: "2026-11-10T21:00:00Z",
    });

  it("says a version has not been verified, in plain words, and names the agent and version", () => {
    const warned = new Set<string>();
    expect(unverifiedWarning(turn(false), warned)).toBe(
      "Codex 0.169.0 has not been verified with MCAO. Replies may fail.",
    );
  });

  it("shows the warning once per agent and version for the session, not on every message", () => {
    const warned = new Set<string>();
    expect(unverifiedWarning(turn(false), warned)).toBeDefined();
    expect(unverifiedWarning(turn(false), warned)).toBeUndefined();
    expect(unverifiedWarning(turn(false, "codex", "0.170.0"), warned)).toBeDefined();
    expect(unverifiedWarning(turn(false, "claude-code", "2.2.0"), warned)).toMatch(/^Claude Code 2\.2\.0 /);
  });

  it("is never shown for a verified turn, or for a daemon that does not say", () => {
    const warned = new Set<string>();
    expect(unverifiedWarning(turn(true), warned)).toBeUndefined();
    expect(unverifiedWarning(turn(undefined), warned)).toBeUndefined();
    expect(warned.size).toBe(0);
  });

  it("is never shown when no runtime was selected (unavailable)", () => {
    const warned = new Set<string>();
    expect(unverifiedWarning(turn(false, "unavailable", "none"), warned)).toBeUndefined();
    expect(warned.size).toBe(0);
  });

  it("is sent with the notice of a send, without blocking it, and only the first send of a version carries it", async () => {
    const fake = populate(new FakeDaemon());
    let seq = 0;
    fake.stub("conversations.send", (params: Record<string, unknown>) => {
      seq += 1;
      const entry = {
        sequence: seq,
        id: `e${seq}`,
        turn_id: `turn-${seq}`,
        kind: "user_message",
        author: "user",
        body: String(params.text),
        error_code: null,
        created_at: "2026-11-10T21:00:00Z",
      };
      return {
        authority: "none",
        target: params.target,
        entry,
        turn: {
          id: `turn-${seq}`,
          state: "running",
          error_code: null,
          runtime: { name: "codex", version: "0.169.0" },
          verified: false,
          reply_bytes: 0,
          created_at: "2026-11-10T21:00:00Z",
          updated_at: "2026-11-10T21:00:00Z",
        },
        epoch: "epoch-1",
      };
    });
    const s = await live(fake);
    const first = await s.conversation.send({ kind: "global" }, "one");
    const second = await s.conversation.send({ kind: "global" }, "two");
    expect(first.simulated).toBe(false);
    expect(first.notice).toMatch(/Recorded by the daemon\. .*Codex 0\.169\.0 has not been verified with MCAO\. Replies may fail\./);
    expect(first.warning).toBe("Codex 0.169.0 has not been verified with MCAO. Replies may fail.");
    expect(second.notice).not.toMatch(/has not been verified/);
    expect(second.warning).toBeUndefined();
  });
});

describe("wake mapping", () => {
  it("conversation_live_maps_wake_records_trigger_and_origin_and_unknown_strings_survive", () => {
    const opening = { ...wire(3, "w1", "user_message", "Task t-1 failed."), origin: "wake" };
    const [entry] = mapEntries([opening]);
    expect(entry).toMatchObject({ origin: "wake", sequence: 3, role: "user" });
    expect(mapEntries([wire(1, "t1", "user_message", "hi")])[0]!.origin).toBeUndefined();
    const turn = {
      id: "w1",
      state: "running" as const,
      error_code: null,
      runtime: { name: "codex", version: "1" },
      reply_bytes: 0,
      created_at: "x",
      updated_at: "x",
    };
    expect(turnInfo({ ...turn, trigger: "wake" }).trigger).toBe("wake");
    expect(turnInfo(turn).trigger).toBeUndefined();
    expect(
      mapWakeRecord({
        id: "wake-1",
        event: "brand_new_event",
        subject: "t-1",
        notice: "n",
        state: "waiting_room",
        outcome: null,
        skip_reason: "limit_weekly",
        turn_id: null,
        anchor_sequence: 41,
        notify: true,
        seen: false,
        created_at: "2026-11-16 02:10:03",
      }),
    ).toMatchObject({ event: "brand_new_event", state: "waiting_room", skipReason: "limit_weekly", anchorSequence: 41 });
  });

  it("conversation_live_maps_a_wake_records_task_id_and_reads_a_missing_one_as_null", () => {
    const wire = {
      id: "wake-2",
      event: "task_failed",
      subject: "t-1",
      notice: "n",
      state: "handled",
      outcome: "replied",
      skip_reason: null,
      turn_id: null,
      anchor_sequence: 1,
      notify: true,
      seen: false,
      created_at: "x",
    };
    expect(mapWakeRecord({ ...wire, task_id: "task-1" }).taskId).toBe("task-1");
    expect(mapWakeRecord(wire).taskId).toBeNull();
  });
});

describe("message images", () => {
  it("maps the images a user message carries onto its entry, as metadata only", () => {
    const withImages = { ...wire(1, "t1", "user_message", "look"), attachments: [{ id: "att-1", mime_type: "image/png", byte_size: 9 }] };
    const [message, plain] = mapEntries([withImages, wire(2, "t2", "user_message", "plain")]);
    expect(message).toMatchObject({ kind: "message", text: "look", attachments: [{ id: "att-1", mimeType: "image/png", byteSize: 9 }] });
    expect(plain).not.toHaveProperty("attachments");
  });

  it("reads one attachment's base64 bytes through conversations.attachment", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("conversations.attachment", { id: "att-1", mime_type: "image/png", byte_size: 9, data: "AAAA" });
    const s = await live(fake);
    await expect(s.conversation.attachment("att-1")).resolves.toBe("AAAA");
    expect(fake.callsTo("conversations.attachment")[0]!.params).toEqual({ attachment_id: "att-1" });
  });

  it("sends the images with the message, and keys a retry by the images it carries", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake);
    fake.failNext("conversations.send", "hang");
    const s = await live(fake);
    const first = { id: "img-a", mimeType: "image/png", data: "AAAA" };
    await expect(
      s.conversation.send({ kind: "global" }, "same", undefined, undefined, undefined, undefined, [first]),
    ).rejects.toMatchObject({ kind: "timeout" });
    await s.conversation.send({ kind: "global" }, "same", undefined, undefined, undefined, undefined, [first]);
    await s.conversation.send({ kind: "global" }, "same", undefined, undefined, undefined, undefined, [{ ...first, id: "img-b" }]);
    const [timedOut, retried, other] = fake.callsTo("conversations.send").map((c) => c.params as Record<string, unknown>);
    expect(timedOut!.images).toEqual([{ mime_type: "image/png", data: "AAAA" }]);
    // The same images reuse the key of the indeterminate send; other images are another message with a new key.
    expect(retried!.idempotency_key).toBe(timedOut!.idempotency_key);
    expect(other!.idempotency_key).not.toBe(retried!.idempotency_key);
  });

  it("reads a daemon refusal of attachments by its code prefix, and treats any other error as no refusal", () => {
    const refusal = (kind: "invalid-params" | "conflict", message: string) =>
      attachmentRefusalOf(new DaemonError(kind, message));
    expect(refusal("invalid-params", "images_unsupported: Codex cannot take pictures. Remove them or pick another agent.")).toBe(
      "Codex cannot take pictures. Remove them or pick another agent.",
    );
    expect(refusal("invalid-params", "images_not_queueable: Pictures cannot wait for a turn.")).toBe("Pictures cannot wait for a turn.");
    expect(
      refusal("invalid-params", "files_unsupported: claude-code cannot read attached files at the Restricted permission level."),
    ).toBe("claude-code cannot read attached files at the Restricted permission level.");
    expect(refusal("invalid-params", "files_not_queueable: Files cannot wait for a turn.")).toBe("Files cannot wait for a turn.");
    expect(refusal("invalid-params", "bad input: images_unsupported: nested")).toBeNull();
    expect(refusal("invalid-params", "bad input: files_unsupported: nested")).toBeNull();
    expect(refusal("conflict", "files_unsupported: a conflict is not a refusal")).toBeNull();
  });
});

describe("abortable and lightweight transcript paging (DPES-1314)", () => {
  it("stops issuing pages when signal aborts between pages (AC2)", async () => {
    const fake = populate(new FakeDaemon());
    const controller = new AbortController();
    fake.stub("conversations.get", (params: unknown) => {
      const after = (params as { after_sequence?: number }).after_sequence ?? 0;
      if (after === 0) {
        controller.abort();
        return {
          authority: "none",
          target: { kind: "global" },
          entries: [wire(1, "t1", "user_message", "first")],
          more: true,
          next_after_sequence: 1,
          latest_sequence: 5_000,
          clear_generation: 0,
          turn: null,
          epoch: "e1",
          proposals: [],
          wake_records: [],
          queued: [],
        };
      }
      return {
        authority: "none",
        target: { kind: "global" },
        entries: [wire(after + 1, "t2", "user_message", "second")],
        more: false,
        next_after_sequence: after + 1,
        latest_sequence: 5_000,
        clear_generation: 0,
        turn: null,
        epoch: "e1",
        proposals: [],
        wake_records: [],
        queued: [],
      };
    });

    const s = await live(fake);
    await expect(s.conversation.transcript({ kind: "global" }, controller.signal)).rejects.toMatchObject({
      name: "AbortError",
    });
    expect(fake.callsTo("conversations.get")).toHaveLength(1);
  });

  it("cold-loads a 5,000-sequence window in at most 6 RPCs with conversation_light_pages and applies final-page metadata (AC5)", async () => {
    const fake = populate(new FakeDaemon());
    const latest = 80_000;
    const finalProposal = {
      id: "prop-1",
      turn_id: "t-80000",
      target: { kind: "global" },
      kind: "create_task",
      title: "Create follow-up task",
      summary: "Summary",
      digest: "d-1",
      state: "pending",
      created_at: "2026-12-07T00:00:00Z",
      resolved_at: null,
      resolved_by: null,
      result_summary: null,
      task_id: null,
      workstream_id: null,
      payload: {},
    };
    const finalWake = {
      id: "wake-1",
      event: "task_failed",
      subject: "t-1",
      notice: "Task t-1 failed.",
      state: "handled",
      outcome: "replied",
      skip_reason: null,
      turn_id: null,
      anchor_sequence: 79_500,
      notify: true,
      seen: false,
      created_at: "2026-12-07T00:00:00Z",
    };

    fake.stub("conversations.get", (raw: unknown) => {
      const params = raw as { after_sequence?: number; limit?: number; metadata_on_last_page?: boolean };
      const after = params.after_sequence ?? 0;
      const limit = params.limit ?? 100;
      const start = after + 1;
      const end = Math.min(after + limit, latest);
      const more = end < latest;
      const entries: ConversationWireEntry[] = [
        wire(start, `t-${start}`, "user_message", `msg-${start}`),
        ...(end > start ? [wire(end, `t-${end}`, "user_message", `msg-${end}`)] : []),
      ];
      return {
        authority: "none",
        target: { kind: "global" },
        entries,
        more,
        next_after_sequence: end,
        latest_sequence: latest,
        clear_generation: 0,
        turn: null,
        epoch: "e1",
        proposals: more ? [] : [finalProposal],
        proposals_more: false,
        wake_records: more ? [] : [finalWake],
        wake_records_more: false,
        queued: more ? [] : [{ id: "q-1", text: "queued msg", created_at: "2026-12-07T00:00:00Z" }],
        ...(more ? {} : { retention_notice: { pruned_count: 10, retention_days: 90 } }),
      };
    });

    const s = await live(fake);
    const result = await s.conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");

    const calls = fake.callsTo("conversations.get").map((c) => c.params as Record<string, unknown>);
    expect(calls.length).toBeLessThanOrEqual(6);
    expect(calls).toHaveLength(6);
    expect(calls[0]).toMatchObject({ limit: 100, metadata_on_last_page: true });
    expect(calls[0]).not.toHaveProperty("after_sequence");
    expect(calls[1]).toMatchObject({ after_sequence: 75_000, limit: 1000, metadata_on_last_page: true });
    for (const call of calls.slice(1)) {
      expect(call).toMatchObject({ limit: 1000, metadata_on_last_page: true });
    }

    if (result.status === "ok") {
      expect(result.data.entries[0]?.sequence).toBe(75_001);
      expect(result.data.entries.at(-1)?.sequence).toBe(80_000);
      expect(result.data.proposals).toHaveLength(1);
      expect(result.data.proposals?.[0]?.id).toBe("prop-1");
      expect(result.data.wake).toHaveLength(1);
      expect(result.data.wake?.[0]?.id).toBe("wake-1");
      expect(result.data.queued).toHaveLength(1);
      expect(result.data.retentionNotice).toEqual({ prunedCount: 10, retentionDays: 90 });
    }
  });

  it("asks again with half the page when the daemon refuses a page as too large (DPES-1314)", async () => {
    const fake = populate(new FakeDaemon());
    stubPagedLog(fake, 3, { lastRunning: true });
    const session = await live(fake);
    // The first read leaves its turn running, so the next read resumes from the cursor with a 1,000-entry page.
    expect((await session.conversation.transcript({ kind: "global" })).status).toBe("ok");
    fake.failNext("conversations.get", { code: -32016, message: "result exceeds size limit" });
    const result = await session.conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    const limits = fake.callsTo("conversations.get").map((c) => (c.params as Record<string, unknown>).limit);
    expect(limits.slice(-2)).toEqual([1000, 500]);
  });

  it("omits limit and metadata_on_last_page when daemon does not advertise conversation_light_pages (AC7)", async () => {
    const fake = populate(new FakeDaemon());
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((cap) => cap !== "conversation_light_pages");
    fake.stub("conversations.get", (raw: unknown) => {
      const after = (raw as { after_sequence?: number }).after_sequence ?? 0;
      if (after === 0) {
        return {
          authority: "none",
          target: { kind: "global" },
          entries: [wire(1, "t1", "user_message", "first")],
          more: true,
          next_after_sequence: 1,
          latest_sequence: 2,
          clear_generation: 0,
          turn: null,
          epoch: "e1",
          proposals: [],
          wake_records: [],
          queued: [],
        };
      }
      return {
        authority: "none",
        target: { kind: "global" },
        entries: [wire(2, "t2", "user_message", "second")],
        more: false,
        next_after_sequence: 2,
        latest_sequence: 2,
        clear_generation: 0,
        turn: null,
        epoch: "e1",
        proposals: [],
        wake_records: [],
        queued: [],
      };
    });

    const s = await live(fake);
    const result = await s.conversation.transcript({ kind: "global" });
    expect(result.status).toBe("ok");
    const calls = fake.callsTo("conversations.get");
    expect(calls).toHaveLength(2);
    for (const call of calls) {
      const params = call.params as Record<string, unknown>;
      expect(params).not.toHaveProperty("limit");
      expect(params).not.toHaveProperty("metadata_on_last_page");
    }
  });
});
