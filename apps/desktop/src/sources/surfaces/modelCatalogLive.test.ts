import { afterEach, describe, expect, it } from "vitest";
import { FakeDaemon } from "../../test/fakeDaemon";
import { CLAUDE_CATALOG, CODEX_CATALOG, COLD_CATALOG, COPILOT_CATALOG, COPILOT_UNREAD_CATALOG, PI_CATALOG, stubValidate } from "../../test/m724Stubs";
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

function withAgents(fake: FakeDaemon) {
  const caps = (agent: string, installed: boolean) => ({
    agent,
    installed,
    launchable: installed,
    capabilities: installed
      ? {
          streaming: true,
          interactive_input: false,
          structured_output: true,
          cancellation: true,
          session_resumption: false,
          approvals: false,
          model_selection: agent !== "pi",
        }
      : null,
  });
  fake.stub("agents.capabilities", [caps("codex", true), caps("claude-code", true), caps("pi", false)]);
  return fake;
}

describe("live model catalog", () => {
  it("keeps an absent catalog row unknown after a successful catalog read", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", []);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.providers.length).toBeGreaterThan(0);
    for (const provider of result.data.providers) {
      expect(provider.models).toMatchObject({ status: "unknown", reason: expect.stringContaining("no row") });
      expect(provider.efforts).toMatchObject({ status: "unknown" });
    }
  });

  const copilotCapabilities = {
    agent: "github-copilot",
    installed: true,
    launchable: true,
    capabilities: {
      streaming: true,
      interactive_input: false,
      structured_output: true,
      cancellation: true,
      session_resumption: false,
      approvals: false,
      model_selection: true,
    },
  };

  it("labels GitHub Copilot with its display name, lists the models its CLI reports, and keeps levels per model", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("agents.capabilities", [copilotCapabilities]);
    fake.stub("agents.catalog", [COPILOT_CATALOG]);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    const copilot = result.data.providers.find((item) => item.id === "github-copilot");
    expect(copilot?.name).toBe("GitHub Copilot");
    expect(copilot?.modelSelection).toBe("supported");
    expect(copilot?.models.status).toBe("ok");
    if (copilot?.models.status !== "ok") return;
    expect(copilot.models.value.map((item) => [item.id, item.efforts, item.defaultEffort])).toEqual([
      ["gpt-a", ["low", "high"], "high"],
      ["mini", [], null],
    ]);
    expect(copilot.efforts.status).toBe("unsupported");
  });

  it("reads each group's options, drops a malformed group, and reads mode compatibility from the capabilities row", async () => {
    const fake = populate(new FakeDaemon());
    const option = { id: "auto", label: "Auto", description: "Runs most actions.", available: true, unavailable_reason: null, needs_confirmation: false, default: true, allows_actions: true };
    fake.stub("agents.capabilities", [
      {
        agent: "codex",
        installed: true,
        launchable: true,
        capabilities: { streaming: true, interactive_input: false, structured_output: true, cancellation: true, session_resumption: false, approvals: false, model_selection: true },
        mode_compatibility: { plan: { retryable: false, reason: "Not in codex exec." } },
      },
    ]);
    fake.stub("agents.catalog", [
      {
        ...CODEX_CATALOG,
        modes: [
          { id: "permission", label: "Permission", options: [option] },
          { id: "work", label: "Work", options: [{ ...option, id: "plan", label: 3 }] },
        ],
      },
    ]);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    const codex = result.data.providers.find((item) => item.id === "codex");
    expect(codex?.modes.status).toBe("ok");
    if (codex?.modes.status !== "ok") return;
    expect(codex.modes.value).toEqual([
      {
        id: "permission",
        label: "Permission",
        options: [
          { id: "auto", label: "Auto", description: "Runs most actions.", available: true, unavailableReason: null, needsConfirmation: false, isDefault: true, allowsActions: true },
        ],
      },
    ]);
    expect(codex.modeCompatibility).toEqual({ plan: { retryable: false, reason: "Not in codex exec." } });
  });

  it("treats a catalog row without modes as an unsupported mode list, from a daemon that predates chat modes", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", [{ ...CODEX_CATALOG, modes: undefined }]);
    const result = await (await live(fake)).models.catalog();
    if (result.status !== "ok") return;
    expect(result.data.providers.find((item) => item.id === "codex")?.modes.status).toBe("unsupported");
  });

  it("keeps Copilot's models unknown, with the reason as text, when its list could not be read", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("agents.capabilities", [copilotCapabilities]);
    fake.stub("agents.catalog", [COPILOT_UNREAD_CATALOG]);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    const copilot = result.data.providers.find((item) => item.id === "github-copilot");
    expect(copilot?.models).toMatchObject({ status: "unknown", reason: "The Copilot model list could not be read. Retry shortly." });
  });

  it("binds per-model efforts for Codex, adapter-wide efforts for Claude, and Pi as unsupported", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", [CODEX_CATALOG, CLAUDE_CATALOG, PI_CATALOG]);
    const result = await (await live(fake)).models.catalog();
    expect(result).toMatchObject({
      status: "ok",
      provenance: { kind: "daemon", id: "D14", methods: ["agents.capabilities", "agents.catalog", "agents.validate_selection"] },
    });
    if (result.status !== "ok") return;
    const [codex, claude, pi] = result.data.providers;
    expect(codex!.models).toMatchObject({
      status: "ok",
      value: [
        { id: "gpt-a", label: "GPT A", efforts: ["low", "high"], defaultEffort: "low" },
        { id: "gpt-b", label: "GPT B", efforts: ["medium"], defaultEffort: null },
      ],
    });
    expect(codex!.efforts.status).toBe("unsupported");
    expect(claude!.models).toMatchObject({
      status: "ok",
      value: [
        { id: "opus", label: "Opus (alias)", efforts: [] },
        { id: "sonnet", label: "Sonnet (alias)", efforts: [] },
        { id: "haiku", label: "Haiku (alias)", efforts: [] },
      ],
    });
    expect(claude!.modelsNote).toContain("availability depends on your account");
    expect(codex!.modelsNote).toBeUndefined();
    expect(claude!.efforts).toMatchObject({ status: "ok", value: ["low", "medium", "high"] });
    expect(pi!.models.status).toBe("unsupported");
    expect(pi!.efforts.status).toBe("unsupported");
    expect(pi).toMatchObject({ installed: false, launchable: false });
  });

  it("reports a cold catalog as unknown with the retry-shortly hint, not an error", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", [COLD_CATALOG("codex"), COLD_CATALOG("claude-code"), COLD_CATALOG("pi")]);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    for (const provider of result.data.providers) {
      expect(provider.models).toMatchObject({ status: "unknown" });
      expect(provider.models.status === "unknown" && provider.models.reason).toMatch(/retry shortly/);
    }
  });

  it("treats a refused catalog read (Conflict) as unknown, retry shortly", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", [CODEX_CATALOG]);
    fake.failNext("agents.catalog", { code: -32011, message: "catalog is busy" });
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.providers[0]!.models).toMatchObject({ status: "unknown" });
    expect(result.data.providers[0]!.efforts).toMatchObject({ status: "unknown" });
  });

  it("shows an authentication failure as sign-in required (unavailable)", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    const auth = {
      ...CODEX_CATALOG,
      state: "authentication_failed" as const,
      detail: "not logged in",
      models: { state: "authentication_failed" as const, detail: "not logged in", items: [] },
    };
    fake.stub("agents.catalog", [auth]);
    const result = await (await live(fake)).models.catalog();
    if (result.status !== "ok") throw new Error("expected ok");
    const models = result.data.providers[0]!.models;
    expect(models.status === "unavailable" && models.reason).toMatch(/Sign-in required/);
  });

  it("falls back to unsupported models and efforts when the daemon has no catalog method", async () => {
    const result = await (await live(withAgents(populate(new FakeDaemon())))).models.catalog();
    if (result.status !== "ok") throw new Error("expected ok");
    for (const provider of result.data.providers) {
      expect(provider.models.status).toBe("unsupported");
      expect(provider.efforts.status).toBe("unsupported");
    }
  });

  it("does not invent a provider for a catalog row without a capabilities row", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    fake.stub("agents.catalog", [CODEX_CATALOG, { ...CLAUDE_CATALOG, agent: "mystery" }]);
    const result = await (await live(fake)).models.catalog();
    if (result.status !== "ok") throw new Error("expected ok");
    expect(result.data.providers.map((p) => p.id)).not.toContain("mystery");
  });
});

describe("live selection check", () => {
  it("asks agents.validate_selection with the agent, model and effort", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    stubValidate(fake, [CODEX_CATALOG]);
    const s = await live(fake);
    const ok = await s.models.validate!("codex", { model: "gpt-a", effort: "high" });
    expect(ok).toMatchObject({ status: "ok", data: { valid: true } });
    expect(fake.callsTo("agents.validate_selection")[0]!.params).toEqual({ agent: "codex", model: "gpt-a", effort: "high" });
  });

  it("returns the daemon's reason for an invalid choice", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    stubValidate(fake, [CODEX_CATALOG]);
    const bad = await (await live(fake)).models.validate!("codex", { model: "gpt-b", effort: "high" });
    expect(bad).toMatchObject({ status: "ok", data: { valid: false, reason: "effort_unsupported" } });
  });

  it("does not call the daemon with neither a model nor an effort", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    stubValidate(fake, [CODEX_CATALOG]);
    const result = await (await live(fake)).models.validate!("codex", {});
    expect(result.status).toBe("unknown");
    expect(fake.callsTo("agents.validate_selection")).toHaveLength(0);
  });

  it("never sends a fixture agent id", async () => {
    const fake = withAgents(populate(new FakeDaemon()));
    stubValidate(fake, [CODEX_CATALOG]);
    const result = await (await live(fake)).models.validate!("fixture:codex", { model: "x" });
    expect(result.status).not.toBe("ok");
    expect(fake.callsTo("agents.validate_selection")).toHaveLength(0);
  });
});

describe("live OMP sign-in", () => {
  it("runs a login on a connection of its own, so the shared connection is not held while OMP waits", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("agents.login", {
      provider: "anthropic",
      state: "pending",
      verification_url: "https://example.test/device",
      user_code: "ABCD-1234",
      detail: null,
    });
    const s = await live(fake);
    const opened = fake.openRequests.length;
    const response = await s.models.loginProvider!("anthropic");
    expect(response).toMatchObject({ state: "pending", user_code: "ABCD-1234" });
    expect(fake.openRequests).toHaveLength(opened + 1);
    expect(fake.callsTo("agents.login")[0]!.params).toEqual({ provider: "anthropic" });
  });

  it("maps probe_pending from agents.capabilities onto ModelProvider", async () => {
    const fake = populate(new FakeDaemon());
    fake.stub("agents.capabilities", [
      { agent: "omp", installed: false, launchable: false, capabilities: null, probe_pending: true },
    ]);
    fake.stub("agents.catalog", [
      {
        agent: "omp",
        state: "available",
        detail: "Listed by OMP",
        models: { state: "available", items: [{ id: "github-copilot/gemini-4-neon", display_name: "Gemini 4 Neon" }], detail: "" },
        efforts: { state: "available", items: ["medium"], detail: "" },
        modes: [],
      },
    ]);
    const result = await (await live(fake)).models.catalog();
    expect(result.status).toBe("ok");
    if (result.status !== "ok") return;
    expect(result.data.providers[0]).toMatchObject({ id: "omp", launchable: false, probePending: true });
  });
});
