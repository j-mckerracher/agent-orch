import type {
  ActionProposalWire,
  ActionsResolveWire,
  AgentCatalogEntry,
  ConversationCoordinatorWire,
  ConversationWireEntry,
  ConversationWireTarget,
  ConversationWireTurn,
  LiveActivityWire,
  ModeGroupWire,
  ModeOptionWire,
} from "../daemon/types";
import { StubRpcError, type FakeDaemon } from "./fakeDaemon";

/** Test doubles for the M7-24 daemon methods. The shared `testkit.ts` is left alone on purpose. */

type Outcome = "runtime_unavailable" | "running" | "completed";

const at = "2026-11-10T21:00:00Z";
const GLOBAL: ConversationWireTarget = { kind: "global" };
const PROPOSAL_NOT_FOUND = -32021;
const PROPOSAL_NOT_PENDING = -32022;
const PROPOSAL_INVALID = -32023;
const INVALID_PARAMS = -32602;

export interface ConversationStub {
  entries: ConversationWireEntry[];
  turn: ConversationWireTurn | null;
  outcome: Outcome;
  /** Set by a test to send `proposals` on `conversations.get`; left out by default, like an older daemon. */
  proposals?: ActionProposalWire[];
  /** Set by a test to send a project coordinator's state on `conversations.get` (DPES-1108); left out by default. */
  coordinator?: ConversationCoordinatorWire;
  /** Set by a test to send `clear_generation` on `conversations.get`; left out by default, like the older stubs. */
  clearGeneration?: number;
  /** Set by a test to send the retention notice on `conversations.get` (DPES-1220); left out by default. */
  retentionNotice?: { pruned_count: number; retention_days: number | null } | null;
  /** Set by a test to send `activity` on `conversations.get` while the turn runs; left out by default, like an older daemon. */
  activity?: LiveActivityWire;
  queued?: Array<{ id: string; text: string; created_at: string }>;
  finishRunning(code?: string | null, reply?: string): void;
  /** Records one thinking chunk on the running turn. */
  think(body: string): void;
  /** Records a tool start and a tool finish on the running turn, as the daemon stores them. */
  toolStart(id: string, name: string, summary?: string): void;
  toolFinish(id: string, ok: boolean, summary?: string): void;
  /** Records a chunk of the reply on the running turn without ending it. */
  reply(body: string): void;
}

/** A daemon-shaped live conversation: send records a turn, get pages the log, cancel ends a running turn. */
export function stubConversation(fake: FakeDaemon, outcome: Outcome = "runtime_unavailable"): ConversationStub {
  let seq = 0;
  let turns = 0;
  const state: ConversationStub = {
    entries: [],
    turn: null,
    outcome,
    think(body) {
      if (this.turn) this.entries.push(entry(this.turn.id, "thinking_chunk", "orchestrator", body, null, `think:${seq}`));
    },
    toolStart(id, name, summary = "") {
      if (this.turn) this.entries.push(entry(this.turn.id, "tool_started", "orchestrator", JSON.stringify({ id, name, summary }), null, `tool:${seq}`));
    },
    toolFinish(id, ok, summary = "") {
      if (this.turn) this.entries.push(entry(this.turn.id, "tool_finished", "orchestrator", JSON.stringify({ id, ok, summary }), null, `tool:${seq}`));
    },
    reply(body) {
      if (this.turn) this.entries.push(entry(this.turn.id, "reply_chunk", "orchestrator", body, null, `chunk:${seq}`));
    },
    finishRunning(code = null, reply) {
      if (!this.turn || this.turn.state !== "running") return;
      const id = this.turn.id;
      if (reply !== undefined) this.entries.push(entry(id, "reply_chunk", "orchestrator", reply, null, `chunk:${seq}`));
      this.entries.push(
        code === null
          ? entry(id, "turn_completed", "system", "", null, "end")
          : entry(id, "turn_failed", "system", "", code, "end"),
      );
      this.turn = { ...this.turn, state: code === null ? "completed" : "failed", error_code: code };
    },
  };
  const entry = (
    turnId: string,
    kind: ConversationWireEntry["kind"],
    author: ConversationWireEntry["author"],
    body: string,
    errorCode: string | null,
    suffix: string,
  ): ConversationWireEntry => ({
    sequence: ++seq,
    id: `${turnId}:${suffix}`,
    turn_id: turnId,
    kind,
    author,
    body,
    error_code: errorCode,
    created_at: at,
  });
  // The pictures a message carried, by attachment id: `conversations.attachment` answers from them.
  const images = new Map<string, { id: string; mime_type: string; byte_size: number; data: string }>();
  // The message entry, with each picture described as the daemon does: metadata on the entry, bytes by `conversations.attachment`.
  const sentEntry = (turnId: string, params: Record<string, unknown>): ConversationWireEntry => {
    const sent = entry(turnId, "user_message", "user", String(params.text), null, "user");
    const carried = (params.images ?? []) as Array<{ mime_type: string; data: string }>;
    if (carried.length === 0) return sent;
    return {
      ...sent,
      attachments: carried.map((image, ordinal) => {
        const attachment = { id: `${turnId}:attachment:${ordinal}`, mime_type: image.mime_type, byte_size: atob(image.data).length };
        images.set(attachment.id, { ...attachment, data: image.data });
        return attachment;
      }),
    };
  };
  const base = (id: string, status: ConversationWireTurn["state"], code: string | null): ConversationWireTurn => ({
    id,
    state: status,
    error_code: code,
    runtime: { name: "unavailable", version: "none" },
    reply_bytes: 0,
    created_at: at,
    updated_at: at,
  });

  fake.stub("conversations.send", (params: Record<string, unknown>) => {
    const delivery = typeof params.delivery === "string" ? params.delivery : "send";
    if (state.turn?.state === "running") {
      if (delivery === "queue") {
        const queuedMessage = { id: `q-${++seq}`, text: String(params.text), created_at: at };
        state.queued = [...(state.queued ?? []), queuedMessage];
        return {
          authority: "none",
          target: conversationTarget(params),
          queued: true,
          queued_message: queuedMessage,
          turn: state.turn,
          epoch: "epoch-1",
        };
      }
      if (delivery === "steer") {
        const id = `turn-${++turns}`;
        const sent = entry(id, "user_message", "user", String(params.text), null, "user");
        state.entries.push(sent);
        state.turn = base(id, "running", null);
        return { authority: "none", target: conversationTarget(params), steered: true, entry: sent, turn: state.turn, epoch: "epoch-1" };
      }
    }
    const id = `turn-${++turns}`;
    const sent = sentEntry(id, params);
    state.entries.push(sent);
    state.turn = base(id, "running", null);
    if (state.outcome === "runtime_unavailable") state.finishRunning("runtime_unavailable");
    else if (state.outcome === "completed") {
      state.entries.push(entry(id, "reply_chunk", "orchestrator", "Hello from the runtime.", null, "chunk:0"));
      state.finishRunning(null);
    }
    return { authority: "none", target: conversationTarget(params), entry: sent, turn: state.turn, epoch: "epoch-1" };
  });
  fake.stub("conversations.get", (params: Record<string, unknown>) => {
    const after = typeof params.after_sequence === "number" ? params.after_sequence : 0;
    const entries = state.entries.filter((item) => item.sequence > after);
    return {
      authority: "none",
      target: conversationTarget(params),
      entries,
      more: false,
      next_after_sequence: seq,
      latest_sequence: seq,
      turn: state.turn,
      ...(state.clearGeneration === undefined ? {} : { clear_generation: state.clearGeneration }),
      ...(state.activity && state.turn?.state === "running" ? { activity: state.activity } : {}),
      epoch: "epoch-1",
      ...(state.proposals ? { proposals: state.proposals } : {}),
      ...(state.coordinator ? { coordinator: state.coordinator } : {}),
      ...(state.queued && state.queued.length > 0 ? { queued: state.queued } : {}),
      ...(state.retentionNotice ? { retention_notice: state.retentionNotice } : {}),
    };
  });
  fake.stub("conversations.cancel",(params: Record<string, unknown>) => {
    const running = state.turn?.state === "running";
    if (state.turn && running) {
      state.entries.push(entry(state.turn.id, "turn_cancelled", "system", "", null, "end"));
      state.turn = { ...state.turn, state: "cancelled" };
    }
    return {
      authority: "none",
      target: conversationTarget(params),
      turn: state.turn,
      cancel_applied: running,
      epoch: "epoch-1",
    };
  });
  fake.stub("conversations.interrupt", (params: Record<string, unknown>) => {
    const running = state.turn?.state === "running";
    if (state.turn && running) {
      state.entries.push(entry(state.turn.id, "turn_cancelled", "system", "interrupted", null, "end"));
      state.turn = { ...state.turn, state: "cancelled" };
    }
    return {
      authority: "none",
      target: conversationTarget(params),
      turn: state.turn ?? base(String(params.turn_id), "cancelled", null),
      interrupt_applied: running,
      epoch: "epoch-1",
    };
  });
  fake.stub("conversations.steer", (params: Record<string, unknown>) => {
    const id = `turn-${++turns}`;
    const sent = entry(id, "user_message", "user", String(params.text), null, "user");
    state.entries.push(sent);
    state.turn = base(id, "running", null);
    return {
      authority: "none",
      target: conversationTarget(params),
      steered: true,
      entry: sent,
      turn: state.turn,
      epoch: "epoch-1",
    };
  });
  fake.stub("conversations.attachment", (params: Record<string, unknown>) => {
    const image = images.get(String(params.attachment_id));
    if (!image) throw new StubRpcError(-32010, "resource was not found");
    return image;
  });
  return state;
}

/** The result a daemon gives an executed proposal; the prefix follows the kind (`objective-` for objectives). */
const resultRefOf = (proposal: ActionProposalWire): string =>
  `${proposal.kind.startsWith("objective") ? "objective" : "workstream"}-${proposal.id}`;

/** Fails every pending proposal that depends on `parentId`, and the ones that depend on those, as the daemon does. */
function failDependents(list: ActionProposalWire[], parentId: string): ActionProposalWire[] {
  const dependents = list.filter((item) => item.depends_on === parentId && item.state === "pending");
  return dependents.reduce(
    (acc, dependent) =>
      failDependents(
        acc.map((item): ActionProposalWire => (item.id === dependent.id ? { ...item, state: "failed", error_code: "dependency_not_executed", updated_at: at } : item)),
        dependent.id,
      ),
    list,
  );
}

/**
 * Answers `actions.resolve` for the cases tests need, against `state.proposals`. The decision must carry the proposal's
 * digest. Approve executes the proposal and sets its `result_ref`. Reject ends it and fails its pending dependents. A dependent needs an executed parent first, and only
 * a pending proposal can be decided.
 */
export function stubActionsResolve(fake: FakeDaemon, state: ConversationStub): void {
  fake.stub("actions.resolve", (params: Record<string, unknown>): ActionsResolveWire => {
    const proposals = state.proposals ?? [];
    const target = proposals.find((item) => item.id === params.proposal_id);
    if (!target) throw new StubRpcError(PROPOSAL_NOT_FOUND, "action proposal was not found");
    // A missing digest is refused as invalid params; a stale one is a proposal the daemon cannot approve (-32023).
    if (params.digest === undefined) throw new StubRpcError(INVALID_PARAMS, "digest is required");
    if (params.digest !== target.digest) throw new StubRpcError(PROPOSAL_INVALID, "digest does not match the proposal");
    if (target.state !== "pending") throw new StubRpcError(PROPOSAL_NOT_PENDING, "action proposal is no longer pending");
    if (params.decision === "approve") {
      const parent = proposals.find((item) => item.id === target.depends_on);
      if (target.depends_on !== null && parent?.state !== "executed") {
        throw new StubRpcError(PROPOSAL_INVALID, "action proposal cannot be approved now");
      }
      const executed: ActionProposalWire = { ...target, state: "executed", result_ref: resultRefOf(target), updated_at: at };
      state.proposals = proposals.map((item) => (item.id === target.id ? executed : item));
      return { proposal: executed };
    }
    const rejected: ActionProposalWire = { ...target, state: "rejected", updated_at: at };
    state.proposals = failDependents(
      proposals.map((item) => (item.id === target.id ? rejected : item)),
      target.id,
    );
    return { proposal: rejected };
  });
}

function conversationTarget(params: Record<string, unknown>): ConversationWireTarget {
  const target = params.target;
  if (typeof target !== "object" || target === null) return GLOBAL;
  const candidate = target as Partial<ConversationWireTarget>;
  if (candidate.kind === "global") return GLOBAL;
  if (candidate.kind === "project" && typeof candidate.project_id === "string") {
    return { kind: "project", project_id: candidate.project_id };
  }
  if (candidate.kind === "workstream" && typeof candidate.workstream_id === "string") {
    return { kind: "workstream", workstream_id: candidate.workstream_id };
  }
  return GLOBAL;
}

/** One wire option of `agents.catalog` modes (DPES-1105). Unlisted fields take the common defaults. */
const option = (id: string, label: string, overrides: Partial<ModeOptionWire> = {}): ModeOptionWire => ({
  id,
  label,
  description: `${label} mode.`,
  available: true,
  unavailable_reason: null,
  needs_confirmation: false,
  default: false,
  allows_actions: true,
  ...overrides,
});

const CODEX_MODES: ModeGroupWire[] = [
  {
    id: "permission",
    label: "Permission",
    options: [
      option("read-only", "Read only"),
      option("auto", "Auto", { default: true }),
      option("full-access", "Full access", { needs_confirmation: true, allows_actions: true }),
    ],
  },
  {
    id: "work",
    label: "Work",
    options: [
      option("standard", "Standard", { default: true }),
      option("plan", "Plan", { available: false, unavailable_reason: "Not available through codex exec." }),
      option("goal", "Goal", { available: false, unavailable_reason: "Not available through codex exec." }),
    ],
  },
];

export const CODEX_CATALOG: AgentCatalogEntry = {
  agent: "codex",
  provider: "openai",
  state: "available",
  detail: "",
  models: {
    state: "available",
    detail: "",
    items: [
      { id: "gpt-a", display_name: "GPT A", efforts: ["low", "high"], default_effort: "low" },
      { id: "gpt-b", display_name: "GPT B", efforts: ["medium"], default_effort: null },
    ],
  },
  efforts: { state: "unsupported", detail: "efforts are per model", items: [] },
  modes: CODEX_MODES,
};

export const CLAUDE_CATALOG: AgentCatalogEntry = {
  agent: "claude-code",
  provider: "anthropic",
  state: "available",
  detail: "",
  models: {
    state: "available",
    detail:
      "Aliases documented by Claude Code. The CLI cannot list the models your account can use, so availability depends on your account.",
    items: [
      { id: "opus", display_name: "Opus (alias)", efforts: [], default_effort: null },
      { id: "sonnet", display_name: "Sonnet (alias)", efforts: [], default_effort: null },
      { id: "haiku", display_name: "Haiku (alias)", efforts: [], default_effort: null },
    ],
  },
  efforts: { state: "available", detail: "", items: ["low", "medium", "high"] },
  modes: [
    {
      id: "permission",
      label: "Permission",
      options: [
        option("manual", "Manual"),
        option("acceptEdits", "Accept edits"),
        option("plan", "Plan"),
        option("auto", "Auto", { default: true }),
        option("dontAsk", "Don't ask"),
        option("bypassPermissions", "Bypass permissions", { needs_confirmation: true, allows_actions: true }),
      ],
    },
    {
      id: "work",
      label: "Work",
      options: [
        option("standard", "Standard", { default: true }),
        option("goal", "Goal", { available: false, unavailable_reason: "Goal mode isn't supported for chat yet." }),
      ],
    },
  ],
};

const OMP_MODES: ModeGroupWire[] = [
  {
    id: "permission",
    label: "Permission",
    options: [
      option("restricted", "Restricted"),
      option("extended", "Extended"),
      option("auto", "Auto", { default: true }),
      option("full", "Full", { needs_confirmation: true, allows_actions: true }),
    ],
  },
  {
    id: "work",
    label: "Work",
    options: [option("default", "Default", { default: true }), option("plan", "Plan")],
  },
];

/** OMP once its catalog reads: `provider/model` ids, with efforts set per model, so each model lists its own (DPES-1234). */
export const OMP_CATALOG: AgentCatalogEntry = {
  agent: "omp",
  provider: null,
  state: "available",
  detail: "",
  models: {
    state: "available",
    detail: "",
    items: [
      { id: "anthropic/claude-sonnet", display_name: "Claude Sonnet", efforts: ["low", "high"], default_effort: "low" },
      { id: "openai/gpt-x", display_name: "GPT X", efforts: ["medium"], default_effort: null },
    ],
  },
  efforts: { state: "unsupported", detail: "efforts are per model", items: [] },
  modes: OMP_MODES,
};

export const PI_CATALOG: AgentCatalogEntry = {
  agent: "pi",
  provider: null,
  state: "unsupported",
  detail: "pi lists no models",
  models: { state: "unsupported", detail: "pi lists no models", items: [] },
  efforts: { state: "unsupported", detail: "pi lists no efforts", items: [] },
};

/** GitHub Copilot before any sign-in check: the daemon reports it available with the "not confirmed yet" detail. Its CLI lists the models, and levels per model (DPES-1105). */
export const COPILOT_CATALOG: AgentCatalogEntry = {
  agent: "github-copilot",
  provider: "github",
  state: "available",
  detail: "Not confirmed yet: sign-in is checked on your first Copilot use. If you have not signed in, run `copilot login`.",
  models: {
    state: "available",
    detail: "Listed by the Copilot CLI (`copilot --acp`).",
    items: [
      { id: "gpt-a", display_name: "GPT A", efforts: ["low", "high"], default_effort: "high" },
      { id: "mini", display_name: "Mini", efforts: [], default_effort: null },
    ],
  },
  efforts: { state: "unsupported", detail: "effort levels are reported per model", items: [] },
  modes: [
    {
      id: "agent",
      label: "Agent",
      options: [
        option("standard", "Standard", { default: true }),
        option("plan", "Plan"),
        option("autopilot", "Autopilot"),
        option("plan-autopilot", "Plan then autopilot", {
          available: false,
          unavailable_reason: "Plan then autopilot did not finish in a headless turn.",
        }),
      ],
    },
    {
      id: "permission",
      label: "Permission",
      options: [
        option("default", "Default"),
        option("assisted", "Assisted", { default: true }),
        option("allow-all", "Allow all", { needs_confirmation: true, allows_actions: true }),
      ],
    },
  ],
};

/** GitHub Copilot when its model list could not be read: the models are unknown, never empty (DPES-1105). */
export const COPILOT_UNREAD_CATALOG: AgentCatalogEntry = {
  ...COPILOT_CATALOG,
  models: { state: "unknown", detail: "The Copilot model list could not be read. Retry shortly.", items: [] },
};

/** GitHub Copilot when its CLI is not installed: launch is unavailable (DPES-1105). */
export const COPILOT_UNAVAILABLE_CATALOG: AgentCatalogEntry = {
  agent: "github-copilot",
  provider: "github",
  state: "unavailable",
  detail: "the copilot executable was not found",
  models: {
    state: "unavailable",
    detail: "the copilot executable was not found",
    items: [],
  },
  efforts: { state: "unsupported", detail: "This provider exposes no effort setting.", items: [] },
};

export const COLD_CATALOG = (agent: string): AgentCatalogEntry => ({
  agent,
  provider: null,
  state: "unknown",
  detail: "the catalog is still being read; retry shortly",
  models: { state: "unknown", detail: "the catalog is still being read; retry shortly", items: [] },
  efforts: { state: "unknown", detail: "the catalog is still being read; retry shortly", items: [] },
});

/** Answers `agents.validate_selection` against a catalog the way the daemon does for the cases tests need. */
export function stubValidate(fake: FakeDaemon, catalog: readonly AgentCatalogEntry[]): void {
  fake.stub("agents.validate_selection", (params: Record<string, unknown>) => {
    const entry = catalog.find((item) => item.agent === params.agent);
    const model = entry?.models.items.find((item) => item.id === params.model);
    if (!entry) return { valid: false, reason: "agent_unavailable", detail: "no such agent" };
    if (entry.state === "unknown") {
      return { valid: false, reason: "agent_state_unknown", detail: entry.detail };
    }
    if (params.model !== undefined && !model) {
      return { valid: false, reason: "unknown_model", detail: `${String(params.model)} is not offered` };
    }
    if (params.effort !== undefined) {
      const allowed = model && model.efforts.length > 0 ? model.efforts : entry.efforts.items;
      if (!allowed.includes(String(params.effort))) {
        return { valid: false, reason: "effort_unsupported", detail: `${String(params.effort)} is not offered` };
      }
    }
    return { valid: true };
  });
}
