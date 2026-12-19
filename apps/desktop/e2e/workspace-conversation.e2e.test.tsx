// @vitest-environment jsdom
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { DaemonApi } from "../src/daemon/api";
import { DaemonSession } from "../src/daemon/session";
import { M5_03_CAPABILITIES } from "../src/daemon/types";
import { createServices } from "../src/ui/createServices";
import { ProjectList } from "../src/ui/ProjectList";
import { ServicesProvider } from "../src/ui/services";
import { ReviewDecisionsView } from "../src/ui/views/review/ReviewDecisionsView";
import { WorkspaceView } from "../src/ui/views/workspace/WorkspaceView";
import { CHOICE_PREFERENCE_KEY } from "../src/ui/views/workspace/modelChoice";
import { NodeConnector, fakeAgentBinary, fakeAgentEnv, fakeOmpProgram, git, initRepo, noAgentsEnv, startDaemon, workRoot } from "./harness";

const CODEX_MODE_KEY = "agent-orch.chat.mode.codex";

// A saved model choice (DPES-1105) lives in browser storage, which outlives a test.
afterEach(() => {
  cleanup();
  window.localStorage.removeItem(CHOICE_PREFERENCE_KEY);
});

async function until<T>(read: () => T | undefined | false | Promise<T | undefined | false>, label: string, ms = 15000): Promise<T> {
  const deadline = Date.now() + ms;
  for (;;) {
    const v = await read();
    if (v) return v as T;
    if (Date.now() > deadline) throw new Error(`timeout ${label}`);
    await new Promise((r) => setTimeout(r, 50));
  }
}

/** Whether a process whose command line holds `needle` runs. `pgrep` exits 1 when none does. */
function agentRunning(needle: string): boolean {
  try {
    execFileSync("pgrep", ["-f", needle]);
    return true;
  } catch {
    return false;
  }
}

/** The test client's reconnect policy. A restart can outlast a short schedule, after which the client stops trying. */
type Reconnect = { backoffMs: number[]; maxAutoAttempts?: number };

async function prepare(env: Record<string, string> = noAgentsEnv(), reconnect: Reconnect = { backoffMs: [50] }) {
  const daemon = await startDaemon(env);
  const connector = new NodeConnector(daemon.dataDir);
  const direct = async <T,>(fn: (api: DaemonApi, session: DaemonSession) => Promise<T>): Promise<T> => {
    const s = new DaemonSession(await connector.open(M5_03_CAPABILITIES));
    try {
      return await fn(new DaemonApi(s), s);
    } finally {
      s.close();
    }
  };
  const services = createServices({ connector, connection: { ...reconnect, requestTimeoutMs: 8000 } });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  const stop = async () => {
    cleanup();
    services.data.dispose();
    services.connection.stop();
    await daemon.stop();
  };
  return { daemon, services, direct, stop };
}

// With no installed agent the daemon's runtime fails closed with `runtime_unavailable`. These
// tests prove the UI reports exactly that and never produces a reply of its own. The tests after
// them use the deterministic fake agent (`examples/fake_agent`) as the only installed agent.
/** An activity entry's text is its thinking; every other entry has its own text. */
const shownText = (entry: { kind: string; text: string; items?: readonly { kind: string; text?: string }[] }) =>
  entry.kind === "activity" ? (entry.items ?? []).map((item) => item.text ?? "").join("") : entry.text;

describe("Workspace conversation and model selector over the real daemon", () => {
  it("sends to Global, records it, and shows the runtime-unavailable state with no reply", async () => {
    const t = await prepare();
    try {
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      const heading = await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      expect(heading.parentElement?.textContent).not.toContain("PLACEHOLDER");
      // The target picker is the title; the "⋯" menu holds the conversation actions, and the activity column belongs to the shell, not this view.
      expect(screen.getByRole("button", { name: "Choose conversation target · Global orchestrator" }).closest(".ws-head")).toBe(heading.parentElement);
      expect(screen.getByRole("button", { name: "Conversation actions for Global orchestrator" })).toBeTruthy();
      expect(screen.queryByText(/Workspace activity/)).toBeNull();
      const box = screen.getByRole("textbox", { name: "Message Global orchestrator" });
      await userEvent.type(box, "hello real daemon");
      const sendButton = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());

      expect((await screen.findAllByText(/Orchestrator runtime unavailable/, undefined, { timeout: 15000 })).length).toBeGreaterThan(0);
      expect(await screen.findByText("hello real daemon")).toBeTruthy();
      expect(screen.queryByText(/SIMULATED/)).toBeNull();

      const page = await t.direct((api) => api.conversationsGet({ kind: "global" }));
      expect(page.entries.map((e) => e.kind)).toEqual(["user_message", "turn_failed"]);
      expect(page.entries[1]).toMatchObject({ error_code: "runtime_unavailable", body: "" });
      expect(page.entries.some((e) => e.kind === "reply_chunk")).toBe(false);
      expect(page.turn).toMatchObject({ state: "failed", error_code: "runtime_unavailable" });
      await waitFor(() => expect((box as HTMLTextAreaElement).value).toBe(""));
    } finally {
      await t.stop();
    }
  }, 60000);

  it("clears the Global history on the real daemon: the confirmation names it, the transcript empties and the daemon keeps nothing", async () => {
    const t = await prepare();
    try {
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      const box = screen.getByRole("textbox", { name: "Message Global orchestrator" });
      await userEvent.type(box, "to be cleared");
      const sendButton = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());
      expect(await screen.findByText("to be cleared", undefined, { timeout: 15000 })).toBeTruthy();
      await waitFor(() => expect((box as HTMLTextAreaElement).value).toBe(""));
      await waitFor(() => expect(screen.queryByText("Sending…")).toBeNull(), { timeout: 5000 });

      await userEvent.click(screen.getByRole("button", { name: "Conversation actions for Global orchestrator" }));
      await userEvent.click(screen.getByRole("menuitem", { name: "Clear history…" }));
      expect(screen.getByRole("dialog", { name: "Clear history for Global orchestrator?" })).toBeTruthy();
      await userEvent.click(screen.getByRole("button", { name: "Clear history permanently" }));

      expect(
        await screen.findByText("History cleared. The deleted messages and replies cannot be recovered.", undefined, { timeout: 15000 }),
      ).toBeTruthy();
      await waitFor(() => expect(screen.queryByText("to be cleared")).toBeNull(), { timeout: 15000 });
      const page = await t.direct((api) => api.conversationsGet({ kind: "global" }));
      expect(page.entries).toEqual([]);
      expect(page.clear_generation).toBe(1);
      expect(page.latest_sequence).toBe(0);
      expect(page.turn).toBeNull();
    } finally {
      await t.stop();
    }
  }, 60000);

  it("keeps the recorded transcript across a daemon restart and sends only real ids", async () => {
    // A restart may take a few seconds on a loaded machine: keep retrying, with the same ids, until it is back.
    const t = await prepare(noAgentsEnv(), { backoffMs: [100, 200, 400, 800, 1600], maxAutoAttempts: 20 });
    try {
      const { surfaces } = t.services;
      const receipt = await surfaces.conversation.send({ kind: "global" }, "persist me");
      expect(receipt).toMatchObject({ simulated: false, turn: { state: "failed", errorCode: "runtime_unavailable" } });
      await t.daemon.restart();
      const result = await until(async () => {
        const r = await surfaces.conversation.transcript({ kind: "global" });
        return r.status === "ok" ? r : undefined;
      }, "transcript after restart");
      expect(result.data.entries.map((e) => [e.kind, e.role])).toEqual([
        ["message", "user"],
        ["status", "system"],
      ]);
      expect(result.data.entries[0]!.text).toBe("persist me");
      expect(result.data.turn).toMatchObject({ state: "failed", errorCode: "runtime_unavailable" });
      await expect(
        surfaces.conversation.send({ kind: "workstream", workstreamId: "fixture:ws-auth" }, "nope"),
      ).rejects.toMatchObject({ kind: "invalid-params" });
    } finally {
      await t.stop();
    }
  }, 60000);

  it("reports an unknown workstream as unavailable, not as an empty conversation", async () => {
    const t = await prepare();
    try {
      const result = await t.services.surfaces.conversation.transcript({ kind: "workstream", workstreamId: "ws-not-there" });
      expect(result.status).toBe("unavailable");
      if (result.status === "unavailable") expect(result.reason).toMatch(/workstream lookup/);
      await expect(
        t.services.surfaces.conversation.send({ kind: "workstream", workstreamId: "ws-not-there" }, "x"),
      ).rejects.toMatchObject({ kind: "not-found" });
    } finally {
      await t.stop();
    }
  }, 60000);

  it("binds the real catalog and checks selections with agents.validate_selection", async () => {
    const t = await prepare({});
    try {
      const catalog = await until(async () => {
        const r = await t.services.surfaces.models.catalog();
        return r.status === "ok" ? r : undefined;
      }, "catalog");
      expect(catalog.provenance).toMatchObject({ kind: "daemon", id: "D14" });
      const ids = catalog.data.providers.map((p) => p.id);
      expect(ids).toEqual(expect.arrayContaining(["codex", "claude-code", "github-copilot"]));
      expect(ids).not.toContain("pi");
      // The catalog is cold at first ("retry shortly") and depends on which agents are installed
      // here, so only the honest-state contract is asserted: every facet is a measured value or a
      // named non-ok status, never an invented list.
      for (const provider of catalog.data.providers) {
        for (const facet of [provider.models, provider.efforts]) {
          if (facet.status === "ok") expect(Array.isArray(facet.value)).toBe(true);
          else expect(facet.reason.length).toBeGreaterThan(0);
        }
      }

      // The daemon rejects an empty selection; the adapter never asks.
      expect((await t.services.surfaces.models.validate!("codex", {})).status).toBe("unknown");
      const verdict = await t.services.surfaces.models.validate!("codex", { model: "definitely-not-a-model" });
      expect(verdict.status).toBe("ok");
      if (verdict.status === "ok") expect(verdict.data.valid).toBe(false);
      const raw = await t.direct((api) => api.agentsCatalog());
      expect(raw.map((r) => r.agent)).toEqual(expect.arrayContaining(["codex", "claude-code", "github-copilot"]));
      expect(raw.map((r) => r.agent)).not.toContain("pi");
    } finally {
      await t.stop();
    }
  }, 60000);
});

describe("Global local work across a repository approval", () => {
  it.each(["registered", "approval and restart"])("produces one verified candidate: %s", async (trial) => {
    const root = realpathSync(mkdtempSync(join(workRoot(), "approval-")));
    const repo = join(root, "range-counter");
    const reply = join(root, "reply");
    const worker = join(root, "worker");
    const check = [process.execPath, "--test", "range.test.cjs"];
    const original = "module.exports = (lo, hi) => Math.max(0, hi - lo);\n";
    const fixed = "module.exports = (lo, hi) => Math.max(0, hi - lo + 1);\n";
    const objective = `Fix the inclusive upper bound in ${repo}. Leave one verified local candidate for review. Do not publish or change the interface.`;
    const global = { kind: "global" } as const;
    const propose = (action: object) => writeFileSync(reply, [
      "I proposed the next step.", "```mcao-actions", JSON.stringify({ mcao_actions: 1, actions: [action] }), "```",
    ].join("\n"));
    const implement = (project: string) => propose({
      kind: "task.propose", project, objective, agent: "default", delivery: "LocalReview", execution_target: "local",
    });
    let t: Awaited<ReturnType<typeof prepare>> | undefined;
    try {
      initRepo(repo);
      writeFileSync(join(repo, "range.cjs"), original);
      writeFileSync(join(repo, "range.test.cjs"), `
const test = require("node:test");
const assert = require("node:assert/strict");
const count = require("./range.cjs");
test("inclusive", () => assert.equal(count(2, 4), 3));
test("reversed", () => assert.equal(count(4, 2), 0));
`);
      git(repo, "add", "range.cjs", "range.test.cjs");
      git(repo, "commit", "-qm", "Add range counter and its tests");
      git(root, "clone", "--bare", "-q", repo, "origin.git");
      git(repo, "remote", "add", "origin", join(root, "origin.git"));
      const baseline = spawnSync(process.execPath, check.slice(1), { cwd: repo, encoding: "utf8" });
      expect(baseline.status).toBe(1);
      expect(baseline.stdout).toContain("inclusive");
      writeFileSync(worker, `#!/bin/sh
export MCAO_EVAL_SCENARIO="$0.toml" MCAO_EVAL_STATE="$0.state"
exec "${fakeAgentBinary()}" "$@"
`, { mode: 0o700 });
      writeFileSync(`${worker}.toml`, `[[attempts]]
steps = [
  { op = "edit", path = "range.cjs", content = ${JSON.stringify(fixed)} },
  { op = "say", text = "Changed the inclusive bound." }
]
`);
      window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify({ agent: "omp", model: "anthropic/claude-sonnet-4-5", effort: "medium" }));
      t = await prepare({
        ...noAgentsEnv(), HOME: root, AGENT_ORCH_OMP_PROGRAM: fakeOmpProgram(root), AGENT_ORCH_CLAUDE_PROGRAM: worker,
        AGENT_ORCH_GH_PROGRAM: join(root, "no-gh"), FAKE_AGENT_OMP_REPLY: reply, AGENT_ORCH_ENV_PASSTHROUGH: "FAKE_AGENT_OMP_REPLY",
      }, { backoffMs: [100], maxAutoAttempts: 200 });
      const { direct, services, daemon } = t;
      // Pin the same machine checks before either registration. The worker never sets or runs them.
      await direct((_, session) => session.request("settings.set", {
        idempotency_key: "local-policy", question_stance: "always_decide",
        policy_defaults: { mode: "local-only", checks: [check] },
        dispatch_defaults: { default_agent: "claude-code", providers: { "claude-code": { model: "sonnet", effort: "high" } } },
      }));
      const projects = () => direct((api) => api.projectsList());
      const page = () => direct((api) => api.conversationsGet(global));
      const pending = () => direct((api) => api.actionsPending());
      const code = `p-${createHash("sha256").update(repo).digest("hex").slice(0, 8)}`;
      if (trial === "registered") {
        await direct((api) => api.projectsRegister(repo));
        await services.data.refreshAll();
        implement(code);
      } else {
        propose({ kind: "project.register", path: repo });
      }
      await until(async () => (await direct((api) => api.agentsCatalog())).some((agent) => agent.agent === "omp" && agent.state === "available"), "OMP ready");
      const chat = <ServicesProvider services={services}><WorkspaceView /></ServicesProvider>;
      const view = render(chat);
      const input = await screen.findByRole("textbox", { name: "Message Global orchestrator" }, { timeout: 15000 });
      fireEvent.change(input, { target: { value: objective } });
      const send = screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect(send.hasAttribute("disabled")).toBe(false), { timeout: 15000 });
      await userEvent.click(send);
      await screen.findByText("I proposed the next step.", undefined, { timeout: 20000 });
      const first = await page();
      expect(first.turn).toMatchObject({ trigger: "user", state: "completed", runtime: { name: "omp" } });
      let registration: string | undefined;
      if (trial !== "registered") {
        const waiting = await pending();
        expect(waiting.proposals).toHaveLength(1);
        const card = waiting.proposals[0]!;
        expect(card).toMatchObject({ kind: "project.register", params: { path: repo }, state: "pending", turn_id: first.turn!.id });
        registration = card.id;
        expect((await projects()).some((p) => p.id === repo)).toBe(false);
        expect(await direct((api) => api.tasksList())).toEqual([]);
        view.rerender(<ServicesProvider services={services}><ReviewDecisionsView /></ServicesProvider>);
        await screen.findByRole("tab", { name: "Needs you 1" }, { timeout: 15000 });
        const approve = await screen.findByRole("button", { name: "Approve: add a repository range-counter" });
        expect(approve.closest("li")?.textContent).toContain(repo);
        await userEvent.click(approve);
        await screen.findByText("Nothing needs you", undefined, { timeout: 15000 });
        expect((await pending()).proposals).toEqual([]);
        const executed = (await page()).proposals?.find((p) => p.id === registration);
        expect(executed).toMatchObject({ approved_by: "user", state: "executed", result_ref: code, target: { registered: true, project_name: "range-counter" } });
        view.rerender(chat);
        await screen.findByText("Added the repository “range-counter”.", undefined, { timeout: 15000 });
        expect(await direct((api) => api.tasksList())).toEqual([]);
        implement(code);
        await until(async () => (await page()).wake_records?.find((r) => r.subject === registration && r.state === "pending"), "durable approval wake");
        view.unmount();
        await daemon.restart();
        await until(() => services.connection.getSnapshot().status === "connected", "desktop reconnect");
        render(chat);
        await screen.findByText("Added the repository “range-counter”.", undefined, { timeout: 15000 });
      } else {
        expect(first.proposals?.some((p) => p.kind === "project.register")).toBe(false);
      }
      expect((await projects()).filter((p) => p.id === repo)).toMatchObject([{ id: repo, code }]);
      cleanup();
      render(<ServicesProvider services={services}><ProjectList /></ServicesProvider>);
      const list = await screen.findByRole("list", { name: "Repositories" }, { timeout: 15000 });
      expect(within(list).getAllByText(repo)).toHaveLength(1);
      // A real wake waits for the daemon's debounce. No second message or decision is sent.
      const task = await until(() => {
        const row = services.data.getSnapshot().tasks.data?.find((r) => r.contract.project_id === repo);
        return row && !["Created", "Queued", "Running", "Verifying"].includes(row.state) && row;
      }, "local worker to finish", 120000);
      expect(task.state, JSON.stringify(task.attempts)).toBe("Succeeded");
      expect(task.contract).toMatchObject({
        project_id: repo, objective, agent: "claude-code", delivery: "LocalReview", execution_target: "local",
        verification: { Commands: { commands: [check] } },
      });
      expect(task.attempts).toHaveLength(1);
      expect(task.sessions).toMatchObject([{ attempt_id: task.attempts[0]!.id, state: "Exited" }]);
      const evidence = await direct((api) => api.reviewEvidence(task.contract.id));
      expect(evidence.candidate.commit).toBeTruthy();
      expect(evidence.snapshot?.files).toEqual(["range.cjs"]);
      expect(evidence.snapshot?.diff).toContain(`+${fixed.trim()}`);
      expect(evidence.verification).toContainEqual(expect.objectContaining({
        commit: evidence.candidate.commit, matches_candidate: true, status: "passed", id: evidence.test_evidence?.run_id,
      }));
      expect(evidence.test_evidence).toMatchObject({ ran: ["Passed"], required: [check] });
      expect(readFileSync(join(repo, "range.cjs"), "utf8")).toBe(original);
      const result = await page();
      const wakes = result.wake_records?.filter((r) => r.event === "action_approved") ?? [];
      expect(wakes).toHaveLength(registration ? 1 : 0);
      if (registration) expect(wakes[0]).toMatchObject({ subject: registration, state: "handled" });
      expect(result.proposals?.filter((p) => p.kind === "task.propose")).toMatchObject([{
        state: "executed", result_ref: task.contract.id, turn_id: registration ? wakes[0]!.turn_id : first.turn!.id,
      }]);
      expect(await direct((api) => api.tasksList())).toHaveLength(1);
    } finally {
      await t?.stop();
      rmSync(root, { recursive: true, force: true, maxRetries: 10 });
    }
  }, 180000);
});

// M7-25: the fake agent is the only installed agent, pinned at its own version.
describe("Workspace conversation with a launchable agent (deterministic fake)", () => {
  /** The first send can race the daemon's cold agent catalog and is then refused as a conflict. */
  async function sendWhenReady(t: Awaited<ReturnType<typeof prepare>>, target: Parameters<typeof t.services.surfaces.conversation.send>[0], text: string) {
    return until(async () => {
      try {
        return await t.services.surfaces.conversation.send(target, text);
      } catch (error) {
        if ((error as { kind?: string }).kind === "conflict") return undefined;
        throw error;
      }
    }, "send accepted");
  }

  async function settled(t: Awaited<ReturnType<typeof prepare>>, target: Parameters<typeof t.services.surfaces.conversation.transcript>[0]) {
    return until(async () => {
      const r = await t.services.surfaces.conversation.transcript(target);
      return r.status === "ok" && r.data.turn && r.data.turn.state !== "running" ? r : undefined;
    }, "turn settled");
  }

  it("shows the agent's reply in the Global UI, with no task, approval or simulated text", async () => {
    const t = await prepare(fakeAgentEnv());
    try {
      const target = { kind: "global" as const };
      const label = "Global orchestrator";
      t.services.drafts.setWorkspaceTarget("global");
      // A cold agent catalog makes the first send a retryable conflict; warm it first.
      await until(async () => (await t.direct((api) => api.agentsCatalog())).some((c) => c.agent === "codex" && c.state === "available"), "catalog warm");
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: `Talking to: ${label}` }, { timeout: 15000 });
      const box = screen.getByRole("textbox", { name: `Message ${label}` });
      await userEvent.type(box, "hello fake agent");
      const sendButton = () => screen.getByRole("button", { name: `Send message to ${label}` });
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());

      expect(await screen.findByText("fake reply to: hello fake agent", undefined, { timeout: 20000 })).toBeTruthy();
      expect(screen.queryByText(/Orchestrator runtime unavailable/)).toBeNull();
      expect(screen.queryByText(/SIMULATED/)).toBeNull();

      const page = await until(async () => {
        const current = await t.direct((api) => api.conversationsGet(target));
        return current.turn?.state === "completed" && current;
      }, "completed conversation turn");
      expect(page.entries.map((e) => e.kind)).toEqual(["user_message", "thinking_chunk", "reply_chunk", "turn_completed"]);
      expect(page.turn).toMatchObject({ state: "completed", runtime: { name: "codex", version: "0.0.0-fake" } });
      expect(await t.direct((api) => api.tasksList())).toEqual([]);
      expect(await t.direct((api) => api.approvalsList())).toEqual([]);
    } finally {
      await t.stop();
    }
  }, 90000);

  it("shows tool calls and the running phase live, hides planted secrets, and stops open tools on cancel", async () => {
    const t = await prepare(fakeAgentEnv());
    try {
      t.services.drafts.setWorkspaceTarget("global");
      await until(async () => (await t.direct((api) => api.agentsCatalog())).some((c) => c.agent === "codex" && c.state === "available"), "catalog warm");
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      await userEvent.type(screen.getByRole("textbox", { name: "Message Global orchestrator" }), "[[fake:tool-hang] read the sources");
      const send = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect((send() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(send());

      expect(await screen.findByText("ls src", undefined, { timeout: 20000 })).toBeTruthy();
      expect(await screen.findByText(/deploy --token \[REDACTED\]/, undefined, { timeout: 20000 })).toBeTruthy();
      expect(await screen.findByText("Running shell", undefined, { timeout: 20000 })).toBeTruthy();
      expect(document.body.textContent).not.toContain("ghp_PLANTED");
      expect(document.body.textContent).not.toContain("hunter2");

      await userEvent.click(screen.getByRole("button", { name: "Cancel reply" }));
      expect(await screen.findByText(/Stopped:/, undefined, { timeout: 20000 })).toBeTruthy();
      expect(document.body.textContent).not.toContain("hunter2");
      // The gate fails on a leftover agent process, and the daemon ends it just after the turn shows canceled.
      await until(() => !agentRunning("fake:tool-hang"), "agent process gone");
    } finally {
      // The agent sleeps until canceled; a failed assertion must not leave it running past the test.
      const cancel = screen.queryByRole("button", { name: "Cancel reply" });
      if (cancel) await userEvent.click(cancel);
      await t.stop();
    }
  }, 90000);

  it("sends the model and effort the picker chose to the agent for that message", async () => {
    const dir = mkdtempSync(join(tmpdir(), "mc-model-choice-"));
    const log = join(dir, "agent.log");
    const t = await prepare({ ...fakeAgentEnv(), FAKE_AGENT_LOG: log, AGENT_ORCH_ENV_PASSTHROUGH: "FAKE_AGENT_LOG" });
    try {
      // A cold agent catalog makes the first send a retryable conflict; warm it first.
      await until(async () => (await t.direct((api) => api.agentsCatalog())).some((c) => c.agent === "codex" && c.state === "available"), "catalog warm");
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      await userEvent.click(screen.getByRole("button", { name: /^Model settings/ }));
      const model = await screen.findByRole("combobox", { name: "Model" });
      // The picker renders before the catalog reaches it; choose once the model is an option.
      await waitFor(() => expect([...(model as HTMLSelectElement).options].map((o) => o.value)).toContain("fake-model"), { timeout: 15000 });
      await userEvent.selectOptions(model, "fake-model");
      const effort = screen.getByRole("combobox", { name: "Effort" });
      await waitFor(() => expect((effort as HTMLSelectElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.selectOptions(effort, "high");
      const box = screen.getByRole("textbox", { name: "Message Global orchestrator" });
      await userEvent.type(box, "pick my model");
      const sendButton = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());

      expect(await screen.findByText("fake reply to: pick my model", undefined, { timeout: 20000 })).toBeTruthy();
      const launched = readFileSync(log, "utf8");
      expect(launched).toContain('"-m", "fake-model"');
      expect(launched).toContain('model_reasoning_effort=\\"high\\"');
    } finally {
      await t.stop();
      rmSync(dir, { recursive: true, force: true });
    }
  }, 90000);

  it("sends the chat's mode to the agent: Auto by default, Read only after the switch", async () => {
    // A mode is chosen for an agent, so the chat starts with Codex chosen.
    window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify({ agent: "codex" }));
    const dir = mkdtempSync(join(tmpdir(), "mc-permission-level-"));
    const log = join(dir, "agent.log");
    const t = await prepare({ ...fakeAgentEnv(), FAKE_AGENT_LOG: log, AGENT_ORCH_ENV_PASSTHROUGH: "FAKE_AGENT_LOG" });
    try {
      // A cold agent catalog makes the first send a retryable conflict; warm it first.
      await until(async () => (await t.direct((api) => api.agentsCatalog())).some((c) => c.agent === "codex" && c.state === "available"), "catalog warm");
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      const modes = await screen.findByRole("button", { name: "Chat mode: Auto · Standard" }, { timeout: 15000 });
      const box = screen.getByRole("textbox", { name: "Message Global orchestrator" });
      const sendButton = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });

      await userEvent.type(box, "at auto");
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());
      expect(await screen.findByText("fake reply to: at auto", undefined, { timeout: 20000 })).toBeTruthy();
      // Codex rejects --sandbox together with --approve-for-me, so Auto passes only the latter.
      expect(readFileSync(log, "utf8")).toContain('"--approve-for-me"');
      expect(readFileSync(log, "utf8")).not.toContain('"--sandbox"');

      await userEvent.click(modes);
      await userEvent.click(within(screen.getByRole("group", { name: "Permission" })).getByRole("radio", { name: /^Read only/ }));
      await userEvent.type(box, "at restricted");
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());
      expect(await screen.findByText("fake reply to: at restricted", undefined, { timeout: 20000 })).toBeTruthy();
      expect(readFileSync(log, "utf8")).toContain('"--sandbox", "read-only"');
    } finally {
      window.localStorage.removeItem(CODEX_MODE_KEY);
      await t.stop();
      rmSync(dir, { recursive: true, force: true });
    }
  }, 90000);

  it("keeps ordered replies across a daemon restart and answers a workstream conversation", async () => {
    const t = await prepare(fakeAgentEnv(), { backoffMs: [100, 200, 400, 800, 1600], maxAutoAttempts: 20 });
    try {
      const { conversation } = t.services.surfaces;
      const global = { kind: "global" } as const;
      await sendWhenReady(t, global, "one");
      await settled(t, global);
      await conversation.send(global, "two");
      const before = await settled(t, global);
      expect(before.data.entries.map((e) => [e.role, shownText(e)])).toEqual([
        ["user", "one"],
        ["coordinator", "fake thinking about: one"],
        ["coordinator", "fake reply to: one"],
        ["user", "two"],
        ["coordinator", "fake thinking about: two"],
        ["coordinator", "fake reply to: two"],
      ]);

      await t.daemon.restart();
      const after = await until(async () => {
        const r = await conversation.transcript(global);
        return r.status === "ok" ? r : undefined;
      }, "transcript after restart");
      expect(after.data.entries.map((e) => [e.role, shownText(e)])).toEqual(before.data.entries.map((e) => [e.role, shownText(e)]));
      expect(after.data.turn).toMatchObject({ state: "completed" });

      const workstream = await t.direct((api) => api.workstreamsCreate("Auth rewrite", "Replace session cookies", "e2e-ws-1"));
      const target = { kind: "workstream", workstreamId: workstream.id } as const;
      await sendWhenReady(t, target, "[fake:echo]");
      const echoed = await settled(t, target);
      const reply = echoed.data.entries.find((e) => e.role === "coordinator")!.text;
      expect(reply).toContain("Scope: one workstream.");
      expect(reply).toContain("Auth rewrite");
      const globalAgain = await settled(t, global);
      expect(globalAgain.data.entries).toHaveLength(6);
    } finally {
      await t.stop();
    }
  }, 120000);

  it("turns an agent failure into a named status, never reply text", async () => {
    const t = await prepare(fakeAgentEnv());
    try {
      const global = { kind: "global" } as const;
      await sendWhenReady(t, global, "[fake:fail]");
      const result = await settled(t, global);
      expect(result.data.turn).toMatchObject({ state: "failed", errorCode: "runtime_failed" });
      expect(result.data.entries.map((e) => e.kind)).toEqual(["message", "status"]);
      expect(result.data.entries.some((e) => e.role === "coordinator")).toBe(false);
    } finally {
      await t.stop();
    }
  }, 90000);

  it("runs an orchestrator action on its own on the real daemon and creates the workstream once", async () => {
    // The fake agent reads its reply from this file: prose, then one trailing action block (DPES-1105).
    const dir = mkdtempSync(join(tmpdir(), "orch-actions-reply-"));
    const repoDir = join(dir, "repo");
    execFileSync("git", ["init", repoDir]);
    const replyFile = join(dir, "reply.txt");
    window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify({ agent: "codex" }));
    const t = await prepare({
      ...fakeAgentEnv(),
      FAKE_AGENT_REPLY: replyFile,
      AGENT_ORCH_ENV_PASSTHROUGH: "FAKE_AGENT_LOG,FAKE_AGENT_REPLY",
    });
    try {
      const registered = await t.direct((api) => api.projectsRegister(repoDir));
      const code = `p-${createHash("sha256").update(registered.id).digest("hex").slice(0, 8)}`;
      const block = {
        mcao_actions: 1,
        actions: [{ kind: "workstream.create", ref: "a", title: "Post-MVP work", summary: "", repositories: [code] }],
      };
      writeFileSync(replyFile, ["Post-MVP work can be its own workstream.", "```mcao-actions", JSON.stringify(block), "```"].join("\n"));
      await until(async () => (await t.direct((api) => api.agentsCatalog())).some((c) => c.agent === "codex" && c.state === "available"), "catalog warm");
      render(
        <ServicesProvider services={t.services}>
          <WorkspaceView />
        </ServicesProvider>,
      );
      await screen.findByRole("heading", { name: "Talking to: Global orchestrator" }, { timeout: 15000 });
      // Action proposals ride on the reply of a mode that allows them. Read only does, as Restricted did (DPES-1105).
      await userEvent.click(await screen.findByRole("button", { name: "Chat mode: Auto · Standard" }, { timeout: 15000 }));
      await userEvent.click(within(screen.getByRole("group", { name: "Permission" })).getByRole("radio", { name: /^Read only/ }));
      // user-event reads "[[" as a literal "[".
      await userEvent.type(screen.getByRole("textbox", { name: "Message Global orchestrator" }), "[[fake:script] plan the post-MVP work");
      const sendButton = () => screen.getByRole("button", { name: "Send message to Global orchestrator" });
      await waitFor(() => expect((sendButton() as HTMLButtonElement).disabled).toBe(false), { timeout: 15000 });
      await userEvent.click(sendButton());

      expect(await screen.findByText("Post-MVP work can be its own workstream.", undefined, { timeout: 20000 })).toBeTruthy();
      await screen.findByRole("article", { name: "Proposed: Create workstream" }, { timeout: 20000 });
      expect(screen.getByRole("log", { name: /Conversation with Global orchestrator/ }).textContent).not.toContain("mcao-actions");

      // DPES-1108 phase 5: with the default settings a workstream.create from the user's turn runs on its own, so
      // the card ends executed with no approve button. The approval path is covered with the switch off in
      // crates/orchestrator-daemon/tests/conversation_runtime.rs.
      await waitFor(
        () => expect(screen.getByRole("article", { name: "Proposed: Create workstream" }).querySelector(".ui-pill")?.textContent).toContain("Done on its own"),
        { timeout: 15000 },
      );
      const done = screen.getByRole("article", { name: "Proposed: Create workstream" });
      expect(within(done).queryByRole("button", { name: /^Approve/ })).toBeNull();
      expect(within(done).getByText("The orchestrator did this on its own. You did not need to approve it.")).toBeTruthy();

      const titled = (await t.direct((api) => api.workstreamsList())).filter((ws) => ws.title === "Post-MVP work");
      expect(titled).toHaveLength(1);
    } finally {
      window.localStorage.removeItem(CODEX_MODE_KEY);
      await t.stop();
      rmSync(dir, { recursive: true, force: true });
    }
  }, 90000);
});
