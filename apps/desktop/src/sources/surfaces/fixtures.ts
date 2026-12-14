/**
 * Fixture adapters for D9-D16 (M7-03). They read only the JSON under
 * `fixtures/ui/` and never send daemon requests. Every result carries
 * fixture provenance so screens label it PLACEHOLDER DATA. Illustrative
 * numbers from the wireframes live in that JSON and nowhere else.
 *
 * D15 search has no fixture of its own: `createFixtureSurfaces` builds it
 * over the fixture D9 and D16 sources (`surfaces/search.ts`).
 */
import { DaemonError } from "../../daemon/errors";
import activityFixture from "../../fixtures/ui/activity.json";
import conversationFixture from "../../fixtures/ui/conversation.json";
import decisionFixture from "../../fixtures/ui/decision-queue.json";
import modelFixture from "../../fixtures/ui/model-catalog.json";
import settingsFixture from "../../fixtures/ui/settings.json";
import metricsFixture from "../../fixtures/ui/system-metrics.json";
import usageFixture from "../../fixtures/ui/usage.json";
import localToolsFixture from "../../fixtures/ui/local-tools.json";
import workstreamFixture from "../../fixtures/ui/workstreams.json";
import type { LocalToolsProviderWire, LocalToolsSnapshotWire } from "../../daemon/usageWire";
import { countStates, measured, notOk, observation, okResult, unsupportedValue } from "./result";
import { wallClockMs, zoneDayStart } from "./localDay";
import { mapLocalTools, parseLocalTools } from "./localToolsLive";
import { createSearchSource } from "./search";
import { createFixtureGrants } from "./grants";
import { createFixtureCliPermissions } from "./cliPermissions";
import { createFixtureMcpServers } from "./mcpServers";
import { createFixtureMemory } from "./memory";
import { createFixtureKnowledge } from "./knowledge";
import { createFixtureStorage, DEFAULT_RETENTION } from "./storage";
import { createFixtureSkills } from "./skills";
import { createFixtureWorkflows } from "./workflows";
import { createFixturePulls } from "./pulls";
import { createFixtureHolds } from "./holds";
import { createFixtureQuestions } from "./questions";
import type {
  ActionProposal,
  ActivitySnapshot,
  ActivitySource,
  ConversationEntry,
  ClearReceipt,
  ConversationSource,
  CoordinatorState,
  ConversationTarget,
  DecisionQueue,
  DecisionQueueSource,
  LocalToolsSnapshot,
  LocalToolsSource,
  ModelCatalog,
  ModelCatalogSource,
  Decision,
  Provenance,
  ProposalItem,
  ResolveReceipt,
  SendReceipt,
  Brief,
  MonitoringMode,
  MonitoringSource,
  MonitoringState,
  ProjectDefaults,
  ProjectDefaultsSource,
  SettingsSource,
  WakeRecord,
  SettingsSnapshot,
  SurfaceId,
  SurfaceReceipt,
  SurfaceResult,
  SurfaceSources,
  SystemMetrics,
  SystemMetricsSource,
  UsageSource,
  UsageSummary,
  Workstream,
  WorkstreamSource,
  WorkstreamTask,
  WorkClassesReceipt,
  WorkClassesSnapshot,
} from "./types";

export type SurfaceFixtureScenario = "success" | "empty" | "loading" | "unavailable" | "unsupported" | "unknown";

/** Every state of the other-AI-tools fixture. `ok_unpriced` is what opting in shows in fixture mode. */
export const LOCAL_TOOLS_FIXTURE_STATES = [
  "off",
  "not_started",
  "ok",
  "ok_unpriced",
  "no_calls",
  "stale",
  "not_installed",
  "node_missing",
  "node_too_old",
  "unsupported_version",
  "integrity_mismatch",
  "timeout",
  "failed",
  "bad_output",
  "output_too_large",
  "wrong_day",
  "not_bundled",
] as const;
export type LocalToolsFixtureState = (typeof LOCAL_TOOLS_FIXTURE_STATES)[number];

export interface SurfaceFixtureOptions {
  scenario?: SurfaceFixtureScenario;
  /** Clock in epoch milliseconds; fixture observation ages are subtracted from it. */
  now?: () => number;
  /** Other AI tools' state at start. Defaults to opted out. The opt-in control changes it in memory. */
  localTools?: LocalToolsFixtureState;
  /** Whether the settings fixture shows the machine load gate open (the default) or closed. */
  settingsGate?: "open" | "closed";
}

type ProviderSet = "priced" | "one_unpriced" | "no_calls" | "not_run";

interface LocalToolsFixtureFile {
  timezone: string;
  pinned_version: string;
  providerSets: Record<ProviderSet, LocalToolsProviderWire[]>;
  states: Record<
    LocalToolsFixtureState,
    {
      enabled: boolean;
      reader: Omit<LocalToolsSnapshotWire["reader"], "pinned_version">;
      stale: boolean;
      /** Age of the figures; null when there are none. */
      observed_age_ms: number | null;
      providers: ProviderSet;
    }
  >;
}

interface Envelope<D> {
  fixture: string;
  scenarios: {
    success: { ageMs: number; data: D };
    unavailable: { reason: string };
    unsupported: { reason: string };
    unknown: { reason: string };
  };
}

type Ctx = { scenario: SurfaceFixtureScenario; now: () => number };

const provenance = (id: SurfaceId, envelope: { fixture: string }): Provenance => ({
  kind: "fixture",
  id,
  fixture: envelope.fixture,
});

/** Fixture JSON stores `ageMs`; stamp each ok `Measured` with `observedAt` from the clock. */
function stamp<T>(value: T, nowMs: number): T {
  if (Array.isArray(value)) return value.map((item) => stamp(item, nowMs)) as unknown as T;
  if (value && typeof value === "object") {
    const record = value as Record<string, unknown>;
    const out: Record<string, unknown> = {};
    for (const [key, item] of Object.entries(record)) out[key] = stamp(item, nowMs);
    if (record.status === "ok" && typeof record.ageMs === "number") {
      out.observedAt = new Date(nowMs - record.ageMs).toISOString();
    }
    return out as T;
  }
  return value;
}

function resolve<D, T>(
  id: SurfaceId,
  envelope: Envelope<D>,
  ctx: Ctx,
  build: (data: D, nowMs: number) => T | null,
  empty: (data: D, nowMs: number) => T | null,
): Promise<SurfaceResult<T>> {
  const prov = provenance(id, envelope);
  if (ctx.scenario === "loading") return new Promise(() => undefined);
  if (ctx.scenario === "unavailable" || ctx.scenario === "unsupported" || ctx.scenario === "unknown") {
    return Promise.resolve(notOk(prov, ctx.scenario, envelope.scenarios[ctx.scenario].reason, observation(ctx.now())));
  }
  const nowMs = ctx.now();
  const { ageMs, data } = envelope.scenarios.success;
  const obs = observation(nowMs, ageMs);
  const value = ctx.scenario === "empty" ? empty(data, nowMs) : build(data, nowMs);
  return Promise.resolve(
    value === null ? notOk(prov, "unknown", "Fixture scenario: nothing has been observed yet.", observation(nowMs)) : okResult(prov, value, obs),
  );
}

function receipt(id: SurfaceId, envelope: { fixture: string }, ctx: Ctx, counter: { n: number }, what: string): SurfaceReceipt {
  counter.n += 1;
  return {
    simulated: true,
    provenance: provenance(id, envelope),
    notice: `Simulated ${what}: placeholder data, nothing was changed.`,
    at: new Date(ctx.now()).toISOString(),
    id: `fixture:receipt-${counter.n}`,
  };
}

/** What the placeholder workstream data does not carry: placeholder workstreams are all top level. */
type FixtureOnly = "counts" | "parentId" | "activeChildren" | "capHits" | "coordination";

function workstreamSource(ctx: Ctx): WorkstreamSource {
  const envelope = workstreamFixture as unknown as Envelope<{ workstreams: Array<Omit<Workstream, FixtureOnly>> }>;
  return {
    provenance: provenance("D9", envelope),
    workstreams: () =>
      resolve<{ workstreams: Array<Omit<Workstream, FixtureOnly>> }, Workstream[]>(
        "D9",
        envelope,
        ctx,
        (data, nowMs) => {
          const observed = observation(nowMs, envelope.scenarios.success.ageMs);
          return stamp(data.workstreams, nowMs).map((item) => ({
            ...item,
            counts: measured(countStates((item.tasks as WorkstreamTask[]).map((task) => task.state)), observed),
            parentId: null,
            activeChildren: 0,
            capHits: unsupportedValue("Placeholder data records no cap hits."),
            coordination: null,
          }));
        },
        () => [],
      ),
    // Real mutations never run against placeholder data.
    create: () => notMutable(),
    update: () => notMutable(),
    prioritize: () => notMutable(),
    addObjective: () => notMutable(),
    reviseObjective: () => notMutable(),
    setGate: () => notMutable(),
    linkTask: () => notMutable(),
    unlinkTask: () => notMutable(),
    addRepository: () => notMutable(),
    removeRepository: () => notMutable(),
    addTask: () => notMutable(),
    splitTask: () => notMutable(),
    combineTasks: () => notMutable(),
    removeTask: () => notMutable(),
    reassignTask: () => notMutable(),
    setTaskPolicy: () => notMutable(),
  };
}

function notMutable(): Promise<never> {
  return Promise.reject(new DaemonError("method-unavailable", "Fixture workstreams cannot be changed; nothing was sent to the daemon."));
}

/** One deterministic notice and the automatic reply it led to, in the Global fixture transcript (DPES-1105). */
const FIXTURE_WAKE_TURN = "fixture:wake-turn-1";
const FIXTURE_WAKE_ENTRIES: ConversationEntry[] = [
  {
    id: "fixture:wake-msg-1",
    kind: "message",
    role: "user",
    text: "Task fixture:t-12ab (Fix the login bug) failed.",
    at: "2026-01-01T10:00:00Z",
    turnId: FIXTURE_WAKE_TURN,
    origin: "wake",
    sequence: 3,
  },
  {
    id: `${FIXTURE_WAKE_TURN}:reply`,
    kind: "message",
    role: "coordinator",
    text: "The login task failed on a missing test fixture. Retrying it after the fixture is restored should work.",
    at: "2026-01-01T10:00:05Z",
    turnId: FIXTURE_WAKE_TURN,
    sequence: 4,
  },
];
const FIXTURE_WAKE_RECORDS: WakeRecord[] = [
  {
    id: "fixture:wake-1",
    event: "task_failed",
    subject: "fixture:t-12ab",
    notice: "Task fixture:t-12ab (Fix the login bug) failed.",
    state: "handled",
    outcome: "replied",
    skipReason: null,
    turnId: FIXTURE_WAKE_TURN,
    anchorSequence: 2,
    notify: true,
    seen: false,
    createdAt: "2026-01-01T10:00:00Z",
  },
];

type ConversationData = {
  global: ConversationEntry[];
  workstream: ConversationEntry[];
  proposals: ActionProposal[];
  /** Every fixture workstream shows this state (DPES-1108). */
  coordinator?: CoordinatorState;
};

type TaskCardFields = Pick<ActionProposal, "kind" | "params" | "target"> & Partial<Pick<ActionProposal, "state" | "errorCode" | "denial" | "why">>;

/** A Global card on the fixture reply's turn, after the two workstream cards. */
function taskCard(index: number, fields: TaskCardFields): ActionProposal {
  return {
    id: `fixture:proposal-${index + 1}`,
    turnId: "fixture:turn-1",
    index,
    digest: String(index + 1).repeat(64),
    dependsOn: null,
    state: "pending",
    resultRef: null,
    errorCode: null,
    denial: null,
    updatedAt: "2026-01-01T09:00:05Z",
    ...fields,
  };
}

/** One card per task kind, and one the app denied (DPES-1105). Their ids and titles match the fixture tasks. */
const TASK_CARDS: ActionProposal[] = [
  taskCard(2, {
    kind: "task.propose",
    params: {
      project: "p-3fa9c1d2",
      objective: "Add unit tests for the retry module.\nRun them locally and report what failed.",
      agent: "codex",
      task_kind: "Implement",
      delivery: "LocalReview",
    },
    target: { projectName: "alpha" },
  }),
  taskCard(3, {
    kind: "task.cancel",
    params: { task_id: "fixture:task-auth-2" },
    target: { taskTitle: "Add refresh-token expiry", taskState: "Running" },
  }),
  taskCard(4, {
    kind: "task.retry",
    params: { task_id: "fixture:task-docs-1" },
    target: { taskTitle: "Rewrite the install guide", taskState: "Failed" },
  }),
  taskCard(5, {
    kind: "workstream.link_task",
    params: { workstream_id: "fixture:ws-docs", task_id: "fixture:task-auth-3" },
    target: { taskTitle: "Document the session model", taskState: "Queued" },
  }),
  taskCard(6, {
    kind: "task.propose",
    params: {
      project: "p-3fa9c1d2",
      objective: "Fix the flaky login test and open a pull request.",
      agent: "claude-code",
      task_kind: "Implement",
      delivery: "PullRequest",
    },
    target: { projectName: "alpha" },
    state: "failed",
    errorCode: "action_denied",
    denial: "delivery_not_authorized",
  }),
  taskCard(7, {
    kind: "task.revise",
    params: { task_id: "fixture:task-auth-2", added_intent: "Also cover the refresh token that expires during a request." },
    why: "Sign-in fails when a refresh token expires mid-request, so the retry has to cover that case.",
    target: { taskTitle: "Add refresh-token expiry", taskState: "Running" },
  }),
  taskCard(8, {
    kind: "decision.hold",
    params: { task_id: "fixture:task-auth-1", until: "2026-01-09" },
    target: { taskTitle: "Fix the login bug", taskState: "Running" },
  }),
  taskCard(9, {
    kind: "project.remove",
    params: { project: "p-3fa9c1d2" },
    target: { projectName: "alpha", taskCount: 4, runningTasks: 0 },
  }),
];

/** The Global conversation's cards. The JSON holds the workstream cards, written before a card had `denial` or `target`. */
function conversationProposals(data: ConversationData): ActionProposal[] {
  return [...data.proposals.map((proposal) => ({ ...proposal, denial: proposal.denial ?? null, target: proposal.target ?? null })), ...TASK_CARDS];
}

/** A 1x1 PNG: the placeholder a fixture answers `attachment` with, since fixture messages carry no pictures. */
const FIXTURE_PICTURE_BASE64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";

function conversationSource(ctx: Ctx): ConversationSource {
  const envelope = conversationFixture as unknown as Envelope<ConversationData>;
  const counter = { n: 0 };
  // Simulated clears (DPES-1105) empty a fixture transcript for the rest of the session only.
  const cleared = new Set<string>();
  const keyOf = (target: ConversationTarget) => JSON.stringify(target);
  // Proposals are Global only. Fixture transcript sequences are positions; the Global fixture ends with one automatic update.
  const transcriptOf = (
    target: ConversationTarget,
    entries: ConversationEntry[],
    proposals: ActionProposal[] = [],
    coordinator?: CoordinatorState,
  ) => ({
    target,
    entries: cleared.has(keyOf(target))
      ? []
      : target.kind === "global"
        ? [...entries.map((entry, index) => ({ ...entry, sequence: index + 1 })), ...FIXTURE_WAKE_ENTRIES]
        : entries,
    truncated: false,
    proposals: target.kind === "global" && !cleared.has(keyOf(target)) ? proposals : [],
    proposalsMore: false,
    wake: target.kind === "global" && !cleared.has(keyOf(target)) ? FIXTURE_WAKE_RECORDS : [],
    wakeMore: false,
    ...(target.kind === "workstream" && coordinator ? { coordinator } : {}),
  });
  return {
    provenance: provenance("D10", envelope),
    transcript: (target: ConversationTarget) =>
      resolve<
        ConversationData,
        {
          target: ConversationTarget;
          entries: ConversationEntry[];
          truncated: boolean;
          proposals: ActionProposal[];
          proposalsMore: boolean;
          wake: WakeRecord[];
          wakeMore: boolean;
          coordinator?: CoordinatorState;
        }
      >(
        "D10",
        envelope,
        ctx,
        (data) =>
          transcriptOf(target, data[target.kind === "global" ? "global" : "workstream"], conversationProposals(data), data.coordinator),
        () => transcriptOf(target, []),
      ),
    // DPES-1105. Fixture cards stay pending: nothing is sent and the daemon is never asked.
    resolve: (_proposalId: string, decision: Decision, _digest: string): Promise<ResolveReceipt> =>
      Promise.resolve({
        simulated: true,
        provenance: provenance("D10", envelope),
        notice: decision === "approve" ? "Fixture data: nothing was created." : "Fixture data: nothing was changed.",
        proposal: null,
      }),
    send: (target: ConversationTarget, text: string): Promise<SendReceipt> => {
      const where = { global: "the coordinator", workstream: "a workstream" }[target.kind];
      const base = receipt("D10", envelope, ctx, counter, `message to ${where}`);
      return Promise.resolve({
        simulated: true,
        provenance: base.provenance,
        notice: `${base.notice} (${text.length} characters)`,
        at: base.at,
        entryId: `fixture:sent-${counter.n}`,
      });
    },
    attachment: (): Promise<string> => Promise.resolve(FIXTURE_PICTURE_BASE64),
    clear: (target: ConversationTarget): Promise<ClearReceipt> => {
      const base = receipt("D10", envelope, ctx, counter, "history clear");
      cleared.add(keyOf(target));
      return Promise.resolve({ simulated: true, provenance: base.provenance, cleared: true, notice: base.notice });
    },
  };
}

function activitySource(ctx: Ctx): ActivitySource {
  const envelope = activityFixture as unknown as Envelope<ActivitySnapshot>;
  const counter = { n: 0 };
  return {
    provenance: provenance("D11", envelope),
    activity: () =>
      resolve<ActivitySnapshot, ActivitySnapshot>(
        "D11",
        envelope,
        ctx,
        (data, nowMs) => stamp(data, nowMs),
        (data, nowMs) => ({ ...stamp(data, nowMs), running: [], queued: [], attention: [] }),
      ),
    simulatePauseDispatch: () => Promise.resolve(receipt("D11", envelope, ctx, counter, "pause of dispatch")),
    simulateStop: (taskId) => Promise.resolve(receipt("D11", envelope, ctx, counter, `stop of ${taskId}`)),
    simulateForceStop: (taskId, proof) =>
      Promise.resolve(receipt("D11", envelope, ctx, counter, `force stop of ${taskId} (${proof})`)),
  };
}

function usageSource(ctx: Ctx): UsageSource {
  const envelope = usageFixture as unknown as Envelope<UsageSummary>;
  return {
    provenance: provenance("D12", envelope),
    usage: () =>
      resolve<UsageSummary, UsageSummary>(
        "D12",
        envelope,
        ctx,
        (data, nowMs) => ({
          ...stamp(data, nowMs),
          // The window is "since local midnight" (operational-design.md section 22), so it follows the clock.
          windowStart: (zoneDayStart(nowMs, data.timezone) ?? new Date(nowMs)).toISOString(),
        }),
        () => null,
      ),
  };
}

/** The local day (or its stand-in) the fixture figures cover, so the window follows the clock like the usage fixture. */
function localDayBounds(nowMs: number, timeZone: string): { start: number; end: number } {
  const start = (zoneDayStart(nowMs, timeZone) ?? new Date(nowMs)).getTime();
  // 36 hours after local midnight is inside the next local day, so that day's midnight is this day's end.
  const end = (zoneDayStart(start + 36 * 3_600_000, timeZone) ?? new Date(start + 86_400_000)).getTime();
  return { start, end };
}

/** One `usage.localTools` result for a fixture state, in the daemon's wire shape. */
function localToolsWire(name: LocalToolsFixtureState, nowMs: number): LocalToolsSnapshotWire {
  const file = localToolsFixture as unknown as LocalToolsFixtureFile;
  const state = file.states[name];
  const { start, end } = localDayBounds(nowMs, file.timezone);
  const utcOffsetSeconds = (wallClockMs(start, file.timezone) - start) / 1000;
  const observed = state.observed_age_ms === null ? null : nowMs - state.observed_age_ms;
  return {
    schema_version: 1,
    enabled: state.enabled,
    window: { start_unix_ms: start, end_unix_ms: end, timezone: file.timezone, utc_offset_seconds: utcOffsetSeconds },
    data_window: observed === null ? null : { start_unix_ms: start, end_unix_ms: end, timezone: file.timezone },
    reader: { ...state.reader, pinned_version: file.pinned_version },
    refreshing: false,
    observed_at_unix_ms: observed,
    stale: state.stale,
    providers: file.providerSets[state.providers],
  };
}

/**
 * Other AI tools' usage. The opt-in choice lives in memory, as the daemon keeps it: opting in shows
 * `ok_unpriced` and opting out hides every figure. Fixture mode never sends a request.
 */
function localToolsSource(ctx: Ctx, initial: LocalToolsFixtureState): LocalToolsSource {
  const provenance: Provenance = { kind: "fixture", id: "D12", fixture: "local-tools" };
  let current = initial;
  const read = (): Promise<SurfaceResult<LocalToolsSnapshot>> => {
    if (ctx.scenario === "loading") return new Promise(() => undefined);
    if (ctx.scenario === "unavailable" || ctx.scenario === "unsupported" || ctx.scenario === "unknown") {
      return Promise.resolve(notOk(provenance, ctx.scenario, `Fixture scenario: other AI tools are ${ctx.scenario}.`, observation(ctx.now())));
    }
    const nowMs = ctx.now();
    const snapshot = mapLocalTools(parseLocalTools(localToolsWire(current, nowMs)));
    return Promise.resolve(okResult(provenance, snapshot, observation(nowMs)));
  };
  return {
    provenance,
    local: read,
    setEnabled: (enabled) => {
      if (!enabled) current = "off";
      else if (current === "off") current = "ok_unpriced";
      return read();
    },
    refresh: read,
  };
}

function metricsSource(ctx: Ctx): SystemMetricsSource {
  const envelope = metricsFixture as unknown as Envelope<SystemMetrics>;
  return {
    provenance: provenance("D13", envelope),
    metrics: () =>
      resolve<SystemMetrics, SystemMetrics>("D13", envelope, ctx, (data, nowMs) => stamp(data, nowMs), () => null),
  };
}

function modelSource(ctx: Ctx): ModelCatalogSource {
  const envelope = modelFixture as unknown as Envelope<ModelCatalog>;
  return {
    provenance: provenance("D14", envelope),
    catalog: () =>
      resolve<ModelCatalog, ModelCatalog>(
        "D14",
        envelope,
        ctx,
        (data, nowMs) => stamp(data, nowMs),
        () => ({ providers: [] }),
      ),
    // DPES-1105: fixture mode never runs the billable Copilot check. Say so instead of inventing a state.
    checkCopilotSignIn: () =>
      Promise.resolve(
        notOk(provenance("D14", envelope), "unavailable", "Fixture mode runs no Copilot sign-in check, so no call is spent.", observation(Date.now())),
      ),
    copilotSignInStatus: () =>
      Promise.resolve(
        notOk(provenance("D14", envelope), "unavailable", "Fixture mode has no Copilot sign-in record.", observation(Date.now())),
      ),
  };
}

/** The Global conversation's pending cards, as the queue lists them. The fixture has no workstream conversations. */
function pendingProposals(): ProposalItem[] {
  const { data } = (conversationFixture as unknown as Envelope<ConversationData>).scenarios.success;
  return conversationProposals(data)
    .filter((proposal) => proposal.state === "pending")
    .map((proposal): ProposalItem => ({ proposal, scope: { kind: "global" } }));
}

function decisionSource(ctx: Ctx): DecisionQueueSource {
  const envelope = decisionFixture as unknown as Envelope<Omit<DecisionQueue, "proposals">>;
  const counter = { n: 0 };
  return {
    provenance: provenance("D16", envelope),
    queue: () =>
      resolve<Omit<DecisionQueue, "proposals">, DecisionQueue>(
        "D16",
        envelope,
        ctx,
        (data) => ({ ...data, proposals: pendingProposals() }),
        (data) => ({ ...data, items: [], proposals: [] }),
      ),
    simulatePostpone: (id) => Promise.resolve(receipt("D16", envelope, ctx, counter, `postpone of ${id}`)),
    simulateDismiss: (id) => Promise.resolve(receipt("D16", envelope, ctx, counter, `dismissal of ${id}`)),
  };
}

/**
 * DPES-1105. Fixture mode shows the open gate, or the closed-gate example when asked, and saves nothing.
 * It never reaches a daemon, so a typed limit changes only what the page holds.
 */
function settingsSource(ctx: Ctx, gate: "open" | "closed"): SettingsSource {
  const envelope = settingsFixture as unknown as Envelope<Record<"open" | "closed", SettingsSnapshot>>;
  // Mutable in-memory pause flag for fixture sessions; nothing reaches a daemon.
  let fixtureWorkPaused = false;
  let fixtureCloudFirst = false;
  const NO_ROLE = { primary: null, backup: null };
  // The Phase 3 groups are the daemon's defaults (10 minutes, 1 minute, 120 minutes, and 15 and 60 minutes for the global checks; 6 and 40 replies, no budget).
  const snapshotOf = (data: Record<"open" | "closed", SettingsSnapshot>): SettingsSnapshot => ({
    ...data[gate],
    supervision: { baseIntervalSecs: 600, minIntervalSecs: 60, attemptWallMinutes: 120, openWorkCheckMinutes: 15, idleCheckMinutes: 60 },
    wakeLimits: { hourlyCap: 20, dailyCap: 160, dailyTokenBudget: null },
    chatPrDelivery: false,
    autonomousActions: true,
    mcpEnabled: false,
    homeDirectory: null,
    dispatchDefaults: { defaultAgent: null, providers: {}, implementationBackup: null, scout: NO_ROLE, subOrchestrator: NO_ROLE },
    cloudDefaults: {
      harness: "deepagents",
      model: null,
      effort: null,
      defaultModel: "gemini-3.8-flash",
      defaultEffort: "medium",
      models: [
        "gemini-3.8-flash",
        "gemini-4-neon",
        "gemini-4-hydrogen",
        "gemini-4-carbon",
        "gemini-4-carbon-cyber-permissive",
        "gemini-4-argon",
        "gemini-3.7-flash",
        "gemini-3.6-flash",
        "gemini-3.5-flash-lite",
        "gemini-3.5-flash",
        "gemini-3.1-flash-lite",
      ],
      efforts: ["low", "medium", "high"],
    },
    orchestratorRules: null,
    retention: DEFAULT_RETENTION,
    questionStance: "always_ask_user",
    // The permission and worker settings are the daemon's defaults: no unattended switches, Auto, and 10 workers each.
    unattendedPrTasks: false,
    unattendedFullPermission: false,
    defaultTaskPermission: "auto",
    workerLimits: { maxConcurrentWorkers: 10, maxWorkersPerProject: 10 },
    autoCreatePullRequests: false,
    workPaused: fixtureWorkPaused,
    cloudFirst: fixtureCloudFirst,
  });
  // DPES-677. Fixture mode has no saved work classes; the page says nothing was saved.
  const workClasses: WorkClassesSnapshot = { state: "off", classes: [], maxClasses: 16 };
  const simulated = () =>
    Promise.resolve({
      simulated: true,
      provenance: provenance("D17", envelope),
      snapshot: snapshotOf(envelope.scenarios.success.data),
    });
  return {
    provenance: provenance("D17", envelope),
    get: () =>
      resolve<Record<"open" | "closed", SettingsSnapshot>, SettingsSnapshot>("D17", envelope, ctx, snapshotOf, snapshotOf),
    set: simulated,
    setGroups: (patch) => {
      if (patch.workPaused !== undefined) fixtureWorkPaused = patch.workPaused;
      if (patch.cloudFirst !== undefined) fixtureCloudFirst = patch.cloudFirst;
      return simulated();
    },
    workClasses: () =>
      resolve<Record<"open" | "closed", SettingsSnapshot>, WorkClassesSnapshot>("D17", envelope, ctx, () => workClasses, () => workClasses),
    setWorkClasses: () => Promise.resolve<WorkClassesReceipt>({ kind: "fixture" }),
  };
}

/** Fixture monitoring: the mode lives in memory for the session, and nothing reaches a daemon. */
function monitoringSource(ctx: Ctx): MonitoringSource {
  const envelope = conversationFixture as unknown as Envelope<ConversationData>;
  const prov = provenance("D10", envelope);
  const state: MonitoringState = { mode: "on", paused: [], unseen: [{ target: { kind: "global" }, count: 1 }] };
  // One window for the session, so an acknowledged fixture brief does not come back as a new one.
  let brief: Brief | null = null;
  return {
    provenance: prov,
    get: () => resolve<ConversationData, MonitoringState>("D10", envelope, ctx, () => ({ ...state }), () => ({ ...state, unseen: [] })),
    set: (mode: MonitoringMode) => {
      state.mode = mode;
      return Promise.resolve({ simulated: true, provenance: prov, state: { ...state } });
    },
    ack: () => {
      state.unseen = [];
      return Promise.resolve();
    },
    brief: () =>
      resolve<ConversationData, Brief | null>("D10", envelope, ctx, (_data, nowMs) => (brief ??= fixtureBrief(nowMs)), () => null),
    // A fixture saves nothing; the panel says so.
    briefAck: () => Promise.resolve({ simulated: true }),
  };
}

/** The one fixture brief: a closed window of the last four hours. */
function fixtureBrief(nowMs: number): Brief {
  const hour = 3600 * 1000;
  return {
    fromMs: nowMs - 4 * hour,
    toMs: nowMs,
    open: false,
    counts: {
      tasksSucceeded: 3,
      tasksFailed: 1,
      tasksStalled: 0,
      tasksRunning: 2,
      proposalsApprovedByUser: 0,
      proposalsApprovedByGrant: 4,
      executedByGrant: 4,
      failedUnderGrant: 0,
      proposalsWaiting: 2,
      deliveriesWaiting: 1,
      decisionsHeld: 0,
      grantUses: 4,
      grantsExpired: 0,
      grantsRevoked: 0,
      quietUpdates: 5,
      repliesPausedByLimit: 0,
    },
    grants: [{ id: "fixture:grant-1", scopeKind: "project", scopeLabel: "p-00000000", usesInWindow: 4, usesUsed: 4, maxUses: 20, status: "active" }],
    waiting: [{ kind: "proposal_waiting", id: "fixture:proposal-1", title: "workstream.update", state: "pending", project: "p-00000000", atMs: nowMs - hour }],
    attention: [{ kind: "task_failed", id: "fixture:task-1", title: "Sample failed task", state: "Failed", project: "p-00000000", atMs: nowMs - 2 * hour }],
  };
}

/** One fixture project per mode. A fixture id not listed here reads as `local-only`, like a daemon project with no row. */
export const FIXTURE_PROJECT_DEFAULTS: Readonly<Record<string, ProjectDefaults>> = {
  "fixture:project-alpha": {
    mode: "local-only",
    baseBranch: null,
    branchPrefix: null,
    checks: [],
    mergeMethod: "squash",
    agent: null,
    rules: null,
    suggestedChecks: [["cargo", "test"]],
    configured: false,
  },
  "fixture:project-beta": {
    mode: "direct-pr",
    baseBranch: "main",
    branchPrefix: "moa/",
    checks: [["cargo", "test"]],
    mergeMethod: "squash",
    agent: null,
    rules: null,
  },
  "fixture:project-gamma": {
    mode: "no-mistakes",
    baseBranch: "main",
    branchPrefix: "bot/",
    checks: [["cargo", "test"], ["cargo", "clippy"]],
    mergeMethod: "rebase",
    agent: null,
    rules: null,
  },
};

/** Fixture project defaults: never reaches a daemon, so a save changes nothing and says so. */
function projectDefaultsSource(ctx: Ctx): ProjectDefaultsSource {
  const provenance: Provenance = { kind: "fixture", id: "D2", fixture: "project-defaults" };
  const local: ProjectDefaults = { mode: "local-only", baseBranch: null, branchPrefix: null, checks: [], mergeMethod: "squash", agent: null, rules: null };
  return {
    provenance,
    get: (projectId) => {
      if (ctx.scenario === "loading") return new Promise(() => undefined);
      if (ctx.scenario === "unavailable" || ctx.scenario === "unsupported" || ctx.scenario === "unknown") {
        return Promise.resolve(notOk(provenance, ctx.scenario, `Fixture scenario: repository defaults are ${ctx.scenario}.`, observation(ctx.now())));
      }
      return Promise.resolve(okResult(provenance, FIXTURE_PROJECT_DEFAULTS[projectId] ?? local, observation(ctx.now())));
    },
    set: (_projectId, defaults) => Promise.resolve({ simulated: true, provenance, defaults }),
    // Fixture data has no daemon to resolve the layers, so the method reads as unsupported and the form shows nothing.
    effectivePolicy: () =>
      Promise.resolve(notOk(provenance, "unsupported", "Fixture data cannot resolve the layered policy.", observation(ctx.now()))),
  };
}

export function createFixtureSurfaces(options: SurfaceFixtureOptions = {}): SurfaceSources {
  const ctx: Ctx = { scenario: options.scenario ?? "success", now: options.now ?? Date.now };
  const workstreams = workstreamSource(ctx);
  const decisions = decisionSource(ctx);
  return {
    workstreams,
    conversation: conversationSource(ctx),
    activity: activitySource(ctx),
    usage: usageSource(ctx),
    localTools: localToolsSource(ctx, options.localTools ?? "off"),
    metrics: metricsSource(ctx),
    models: modelSource(ctx),
    search: createSearchSource(workstreams, decisions, ctx.now),
    decisions,
    settings: settingsSource(ctx, options.settingsGate ?? "open"),
    monitoring: monitoringSource(ctx),
    holds: createFixtureHolds(ctx.scenario, ctx.now),
    questions: createFixtureQuestions(ctx.scenario, ctx.now),
    pulls: createFixturePulls(ctx.scenario, ctx.now),
    projectDefaults: projectDefaultsSource(ctx),
    grants: createFixtureGrants(ctx.scenario, ctx.now),
    cliPermissions: createFixtureCliPermissions(ctx.scenario, ctx.now),
    mcpServers: createFixtureMcpServers(ctx.scenario, ctx.now),
    memory: createFixtureMemory(ctx.scenario, ctx.now),
    knowledge: createFixtureKnowledge(ctx.scenario, ctx.now),
    storage: createFixtureStorage(ctx.scenario, ctx.now),
    skills: createFixtureSkills(ctx.scenario, ctx.now),
    workflows: createFixtureWorkflows(ctx.scenario, ctx.now),
  };
}
