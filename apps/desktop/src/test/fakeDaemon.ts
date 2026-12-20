/**
 * In-memory stand-in for the M5-02 daemon, used by unit and component tests.
 * It speaks the same JSON-RPC shapes as the real daemon (verified against the
 * real binary by the e2e suite) so the real client layer runs unchanged.
 */
import { DaemonError } from "../daemon/errors";
import type { DaemonConnector, OpenedChannel, RpcChannel } from "../daemon/session";
import type {
  Approval,
  Capability,
  EffectiveConfigurationWire,
  DaemonEvent,
  OutputLine,
  ProjectRow,
  ReviewAttemptWire,
  ReviewEvidenceWire,
  Session,
  SessionEntry,
  TaskRecord,
  TaskState,
  SkillHistoryWire,
  SkillRootWire,
  SkillSourceWire,
  SkillStageWire,
  SkillWire,
} from "../daemon/types";
import { isAssignmentProfile } from "../daemon/types";
import { fakeSkillHistory, fakeSkillRoots, fakeSkills, fakeSkillStage } from "./fakeSkills";
import { assignmentFixture } from "../review/testing";
import { DEFAULT_QUEUE_SETTINGS, fakeQueueSnapshot, type FakeQueueSettings } from "./queueSnapshot";

export type Failure = { code: number; message: string; data?: unknown } | "hang";

/** States the daemon accepts `tasks.cancel` from; mirrors the daemon, so the fake does not import UI code. */
const CANCELLABLE_STATES: ReadonlySet<TaskState> = new Set(["Created", "Queued", "Running", "Verifying"]);

/** States the daemon accepts `tasks.archive` for (the finished ones); mirrors the daemon, as above. */
const ARCHIVABLE_STATES: ReadonlySet<TaskState> = new Set(["Succeeded", "VerificationFailed", "Failed", "Cancelled"]);

/** Receipts `answerReviewEvidence` reports by default: one per coverage state, so the review route shows all three. */
const SAMPLE_REVIEW_ATTEMPTS: ReviewAttemptWire[] = [
  {
    session_id: "s-reported",
    agent: "codex",
    requested: { model: "gpt-5", effort: "high" },
    reported_model: "gpt-5",
    usage: { input_tokens: 1200, cache_read_tokens: 300, cache_write_tokens: 40, output_tokens: 500, reasoning_tokens: 90 },
    cost: { amount_nanos: 2_500_000_000, currency: "USD" },
    coverage: "reported",
  },
  {
    session_id: "s-partial",
    agent: "claude",
    requested: { model: "opus", effort: null },
    reported_model: null,
    usage: { input_tokens: 800, cache_read_tokens: null, cache_write_tokens: null, output_tokens: 150, reasoning_tokens: null },
    cost: null,
    coverage: "partial",
  },
  {
    session_id: "s-unknown",
    agent: "codex",
    requested: null,
    reported_model: null,
    usage: { input_tokens: null, cache_read_tokens: null, cache_write_tokens: null, output_tokens: null, reasoning_tokens: null },
    cost: null,
    coverage: "unknown",
  },
];

export class FakeChannel implements RpcChannel {
  private messageListeners: Array<(message: unknown) => void> = [];
  private closeListeners: Array<(reason: DaemonError | null) => void> = [];
  closed = false;
  subscriptionId: string | null = null;

  constructor(private readonly daemon: FakeDaemon) {}

  send(message: unknown): void {
    if (this.closed) throw new DaemonError("disconnected", "channel closed");
    queueMicrotask(() => {
      if (!this.closed) this.daemon.handle(this, message as { id: number; method: string; params?: unknown });
    });
  }

  onMessage(listener: (message: unknown) => void): void {
    this.messageListeners.push(listener);
  }

  onClose(listener: (reason: DaemonError | null) => void): void {
    this.closeListeners.push(listener);
  }

  close(): void {
    this.finish(null);
  }

  deliver(message: unknown): void {
    if (this.closed) return;
    for (const listener of this.messageListeners) listener(message);
  }

  finish(reason: DaemonError | null): void {
    if (this.closed) return;
    this.closed = true;
    this.daemon.releaseChannel();
    for (const listener of this.closeListeners) listener(reason);
  }
}

export const mkSession = (id: string, overrides: Partial<Session> = {}): Session => ({
  id,
  attempt_id: `attempt-${id}`,
  adapter: "fake-adapter",
  state: "Running",
  ...overrides,
});

export const mkTask = (
  id: string,
  projectId: string,
  overrides: Omit<Partial<TaskRecord>, "contract"> & { contract?: Partial<TaskRecord["contract"]> } = {},
): TaskRecord => {
  const { contract, ...rest } = overrides;
  return {
    contract: {
      id,
      project_id: projectId,
      parent_id: null,
      objective: `objective of ${id}`,
      kind: "Implement",
      agent: "fake-agent",
      dependencies: [],
      verification: "None",
      delivery: "LocalReview",
      autonomy: "ApprovalRequired",
      max_retries: 1,
      max_repairs: 1,
      ...contract,
    },
    state: "Queued",
    attempts: [],
    sessions: [],
    events: ["TaskAdmitted"],
    version: 1,
    ...rest,
  };
};

export const mkEvent = (sequence: number, taskId: string, sessionId: string | null, kind = "SessionOutput"): DaemonEvent => ({
  sequence,
  task_id: taskId,
  session_id: sessionId,
  kind,
  payload: { n: sequence },
  created_at: `2026-01-01T00:00:${String(sequence).padStart(2, "0")}Z`,
});

export const mkApproval = (id: string, taskId: string, state: "requested" | "rejected" | "approved" = "requested"): Approval => ({
  id,
  action: {
    kind: { type: "delivery", kind: "LocalReviewMerge" },
    parameter_digest: new Array<number>(32).fill(7),
    candidate_commit: "abc123",
    task_id: taskId,
  },
  state: state === "approved" ? { state, by: { kind: "user", id: "u1" } } : { state },
});

export class FakeDaemon implements DaemonConnector {
  projects: ProjectRow[] = [];
  tasks: TaskRecord[] = [];
  /** What `sessions.list` reports as a session's `effective_configuration`, by session id; a session with none reports none, like an older daemon. */
  configurations: Record<string, EffectiveConfigurationWire> = {};
  /** Ids archived by `tasks.archive`: `tasks.list` and workstream links leave them out; `tasks.get` still returns them. */
  archived = new Set<string>();
  /** Ids with committed work that was not delivered: `tasks.archive` refuses them with Conflict until discarded. */
  undelivered = new Set<string>();
  /** Ids `tasks.discard` recorded. */
  discarded = new Set<string>();
  /** Messages `tasks.message` / `tasks.steer` recorded, in arrival order. */
  messages: { task_id: string; text: string; delivery?: string }[] = [];
  /** Task ids interrupted by `tasks.interrupt`, in arrival order. */
  interruptedTasks: string[] = [];
  events: DaemonEvent[] = [];
  approvals: Approval[] = [];
  /** Scheduler limits and restart gate reported by `queue.snapshot`. */
  queue: FakeQueueSettings = { ...DEFAULT_QUEUE_SETTINGS };
  pageSize = 256;
  /** Retained worker output by session id for `sessions.output_tail`; a missing entry is `available: false`. */
  outputs = new Map<string, { lines: OutputLine[]; ended?: boolean; lastSequence?: number }>();
  /** Makes `sessions.events` ignore `after_sequence`, as an overlapping page would. */
  ignoreAfterSequence = false;
  capabilitiesOverride: Capability[] | null = null;
  /** Capability names an older daemon does not know: a handshake naming one is rejected, as `auth.rs` does. */
  unknownCapabilities: Capability[] = [];
  openRequests: Capability[][] = [];
  /** When set, `open()` rejects with an io-style refusal once this many channels are live. */
  maxLiveChannels?: number;
  /** When set, decrementing `liveChannels` on `channel.close()` is deferred by this many ms (0 releases on the microtask queue). */
  closeDelayMs?: number;
  /** Live channels opened but not yet released; mirrors the daemon's connection cap. */
  private liveChannels = 0;
  /** Count of `open()` refusals due to the live-channel cap, exposed for assertions. */
  capRefusals = 0;
  /** Journal identity advertised in the Welcome; null omits it, as an older daemon would. */
  journalEpoch: string | null = "epoch-1";
  /** Approver flag advertised in the Welcome; null omits it, as an older daemon would. */
  approver: boolean | null = true;
  openFailures: DaemonError[] = [];
  openError: DaemonError | null = null;
  calls: Array<{ method: string; params: unknown }> = [];
  /** The skill inventory `skills.list` reports. Install and uninstall change it as the daemon does. */
  skillRoots: SkillRootWire[] = fakeSkillRoots();
  skillEntries: SkillWire[] = fakeSkills();
  skillHistory: SkillHistoryWire[] = fakeSkillHistory();
  /** Fields merged into the next `skills.stage` result, such as `conflicts` or `warnings`. */
  skillStageDefaults: Partial<SkillStageWire> = {};
  channels: FakeChannel[] = [];
  private stubs = new Map<string, (params: Record<string, unknown>) => unknown>();
  private failures = new Map<string, Failure[]>();
  private delays = new Map<string, number[]>();
  private openHolds: Array<{ released: boolean }> = [];
  private submitted = new Map<string, TaskRecord>();
  private nextSub = 1;
  private nextTask = 1;
  private skillStages = new Map<string, { stage: SkillStageWire; roots: SkillRootWire[]; source: SkillSourceWire }>();
  private nextSkillStage = 1;

  /** Answers a method with a fixed result or a computed one; use failNext for error replies. */
  stub(method: string, result: unknown | ((params: Record<string, unknown>) => unknown)): void {
    this.stubs.set(method, typeof result === "function" ? (result as (p: Record<string, unknown>) => unknown) : () => result);
  }

  /**
   * Answers `review.evidence` for the fake's approvals as a current, verified candidate that reports `attempts`
   * (null omits the field, as a daemon without attempts does). A later `stub` for the method replaces it.
   */
  answerReviewEvidence(attempts: ReviewAttemptWire[] | null = SAMPLE_REVIEW_ATTEMPTS): void {
    this.stub("review.evidence", (params: Record<string, unknown>) => {
      const approval = this.approvals.find((a) => a.id === params.approval_id);
      if (!approval) throw new StubRpcError(-32010, "approval not found");
      const taskId = approval.action.task_id;
      const commit = approval.action.candidate_commit;
      const wire: ReviewEvidenceWire = {
        task_id: taskId,
        project_id: "/repo",
        state: "current",
        reasons: [],
        review_state: "awaiting_decision",
        decision_ready: true,
        approval: { id: approval.id, state: "requested", kind: "delivery", task_id: taskId, candidate_commit: commit },
        action: {
          action: "local_review",
          destination: { project_id: "/repo" },
          base_sha: "base-sha",
          target_ref: `refs/heads/review/${taskId}`,
          candidate_commit: commit,
        },
        digest_relationship: "matches",
        candidate: { commit, source: "verification", workspace_head: commit },
        workspace: { id: "ws-1", branch: `task/${taskId}`, base_commit: "base-sha" },
        verification: [
          {
            id: "run-1",
            status: "passed",
            commit,
            started_at_ms: 1,
            finished_at_ms: 2,
            matches_candidate: true,
            details: { checks: [{ name: "cargo test", status: "passed" }] },
            details_truncated: false,
          },
        ],
        artifacts: [],
        snapshot: null,
        change_request: null,
      };
      return attempts === null ? wire : { ...wire, attempts };
    });
  }

  failNext(method: string, failure: Failure, times = 1): void {
    const list = this.failures.get(method) ?? [];
    for (let i = 0; i < times; i++) list.push(failure);
    this.failures.set(method, list);
  }

  /** Replies to the next calls of a method are computed immediately but delivered after `ms`. */
  delayNext(method: string, ms: number, times = 1): void {
    const list = this.delays.get(method) ?? [];
    for (let i = 0; i < times; i++) list.push(ms);
    this.delays.set(method, list);
  }

  /** Holds the next `open` until the returned function is called, so a test can change the connection while it waits. */
  holdNextOpen(): () => void {
    const hold = { released: false };
    this.openHolds.push(hold);
    return () => {
      hold.released = true;
    };
  }

  callsTo(method: string): Array<{ method: string; params: unknown }> {
    return this.calls.filter((call) => call.method === method);
  }

  private recountSkillRoots(): void {
    for (const root of this.skillRoots) {
      const mine = this.skillEntries.filter((skill) => skill.root_id === root.id);
      root.skill_count = mine.length;
      root.error_count = mine.filter((skill) => skill.errors.length > 0).length;
    }
  }

  async open(requested: readonly Capability[]): Promise<OpenedChannel> {
    this.openRequests.push([...requested]);
    const hold = this.openHolds.shift();
    if (hold) await until(() => hold.released);
    const failure = this.openFailures.shift() ?? this.openError;
    if (failure) throw failure;
    if (requested.some((capability) => this.unknownCapabilities.includes(capability))) {
      throw new DaemonError("capability-unavailable", "the daemon does not offer a requested capability", -32002);
    }
    if (this.maxLiveChannels !== undefined && this.liveChannels >= this.maxLiveChannels) {
      this.capRefusals += 1;
      throw new DaemonError("disconnected", "too many open daemon connections");
    }
    this.liveChannels += 1;
    const channel = new FakeChannel(this);
    this.channels.push(channel);
    // Yield a macrotask so a genuine delayed close cannot release before subsequent opens.
    if (this.closeDelayMs !== undefined) await new Promise((r) => setTimeout(r, 0));
    return {
      channel,
      welcome: {
        version: 1,
        capabilities: this.capabilitiesOverride ?? [...requested],
        ...(this.journalEpoch === null ? {} : { journal_epoch: this.journalEpoch }),
        ...(this.approver === null ? {} : { approver: this.approver }),
      },
    };
  }

  /** Appends a journal event and pushes it to every subscribed connection. */
  emit(event: DaemonEvent): void {
    this.events.push(event);
    for (const channel of this.channels) {
      if (channel.subscriptionId) {
        channel.deliver({
          jsonrpc: "2.0",
          method: "events.event",
          params: { subscription_id: channel.subscriptionId, event },
        });
      }
    }
  }

  pushStreamError(code: number, message: string): void {
    for (const channel of this.channels) {
      if (channel.subscriptionId) {
        channel.deliver({
          jsonrpc: "2.0",
          method: "events.error",
          params: { subscription_id: channel.subscriptionId, error: { code, message } },
        });
      }
    }
  }

  /** Drops every live connection as a crash or restart would. */
  drop(): void {
    for (const channel of this.channels) channel.finish(new DaemonError("disconnected", "connection lost"));
  }

  /** Releases one live channel slot when a channel closes (no per-channel state needed). */
  releaseChannel(): void {
    const release = () => {
      this.liveChannels = Math.max(0, this.liveChannels - 1);
    };
    // closeDelayMs: 0 releases on the microtask queue so the slot frees before the next
    // sequential probe opens (matches the fire-and-forget close path in tauriConnector).
    // Any positive delay is a genuine macrotask delay via setTimeout.
    if (this.closeDelayMs === 0) {
      queueMicrotask(release);
    } else if (this.closeDelayMs !== undefined) {
      setTimeout(release, this.closeDelayMs);
    } else {
      release();
    }
  }

  get live(): FakeChannel[] {
    return this.channels.filter((channel) => !channel.closed);
  }

  handle(channel: FakeChannel, message: { id: number; method: string; params?: unknown }): void {
    this.calls.push({ method: message.method, params: message.params });
    const failure = this.failures.get(message.method)?.shift();
    if (failure === "hang") return;
    const delay = this.delays.get(message.method)?.shift() ?? 0;
    const send = (frame: unknown) => {
      if (delay > 0) setTimeout(() => channel.deliver(frame), delay);
      else channel.deliver(frame);
    };
    const reply = (result: unknown) => send({ jsonrpc: "2.0", id: message.id, result });
    if (failure) {
      send({ jsonrpc: "2.0", id: message.id, error: failure });
      return;
    }
    const params = (message.params ?? {}) as Record<string, unknown>;
    const fail = (code: number, text: string) =>
      send({ jsonrpc: "2.0", id: message.id, error: { code, message: text } });
    switch (message.method) {
      case "health":
        return reply({ package_version: "0.0.0-fake", uptime_seconds: 1, data_directory: "/fake" });
      case "projects.list":
        return reply(this.projects);
      case "projects.register": {
        const path = String(params.path);
        if (!path.startsWith("/")) return fail(-32602, "path must be absolute");
        const row = { id: path };
        if (!this.projects.some((p) => p.id === path)) this.projects.push({ ...row });
        return reply(row);
      }
      case "projects.remove": {
        if (!this.approver) return fail(-32012, "approver secret required");
        const id = String(params.project_id);
        const idx = this.projects.findIndex((p) => p.id === id);
        if (idx === -1) return fail(-32010, "project not found");
        this.projects.splice(idx, 1);
        return reply({ id, removed: true });
      }
      case "grants.delete": {
        const stub = this.stubs.get("grants.delete");
        if (stub) {
          try {
            return reply(stub(params));
          } catch (error) {
            if (error instanceof StubRpcError) return fail(error.code, error.message);
            throw error;
          }
        }
        if (!this.approver) return fail(-32012, "approver secret required");
        return reply({ deleted: true, stopped: 0 });
      }
      case "tasks.list":
        return reply(this.tasks.filter((t) => !this.archived.has(t.contract.id)));
      case "tasks.get": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        return task ? reply(task) : fail(-32010, "task not found");
      }
      case "tasks.submit": {
        const key = String(params.idempotency_key);
        const existing = this.submitted.get(key);
        if (existing) return reply(existing);
        const { profile, ...fields } = params.contract as Record<string, unknown>;
        if (!isAssignmentProfile(profile)) return fail(-32602, "profile must be docs-only, small, standard or high-risk");
        const task = mkTask(`task-${this.nextTask++}`, String(fields.project_id), {
          contract: fields as Partial<TaskRecord["contract"]>,
          assignment: assignmentFixture(profile),
        });
        this.tasks.push(task);
        this.submitted.set(key, task);
        return reply(task);
      }
      case "tasks.cancel": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        if (!CANCELLABLE_STATES.has(task.state)) return fail(-32011, `task is ${task.state}; it cannot be canceled`);
        task.state = "Cancelled";
        for (const attempt of task.attempts) {
          if (attempt.state === "CandidateReady") attempt.state = "Cancelled";
        }
        task.version += 1;
        return reply(task);
      }
      case "tasks.archive": {
        const ids = params.task_ids as string[];
        const found: TaskRecord[] = [];
        for (const id of ids) {
          const task = this.tasks.find((t) => t.contract.id === id);
          if (!task) return fail(-32010, "task not found");
          found.push(task);
        }
        if (found.some((task) => !ARCHIVABLE_STATES.has(task.state))) return fail(-32011, "task is not finished; it cannot be archived");
        if (found.some((task) => this.undelivered.has(task.contract.id) && !this.discarded.has(task.contract.id))) {
          return fail(-32011, "task has committed work that was not delivered");
        }
        const archived = ids.filter((id) => !this.archived.has(id));
        for (const id of archived) this.archived.add(id);
        return reply({ archived });
      }
      case "tasks.discard": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        if (!ARCHIVABLE_STATES.has(task.state)) return fail(-32011, "task is not finished; it cannot be discarded");
        this.discarded.add(task.contract.id);
        return reply({ task_id: task.contract.id, discarded: true });
      }
      case "tasks.force_start": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        if (task.state !== "Queued") return fail(-32011, `task is ${task.state}; only a queued task can be forced`);
        return reply({ task_id: task.contract.id, forced: true });
      }
      case "tasks.message": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        const delivery = typeof params.delivery === "string" ? params.delivery : undefined;
        if (task.state === "Verifying") {
          return fail(-32011, `task is ${task.state}; it takes a message only while not being verified`);
        }
        if (delivery === "steer") {
          if (task.state !== "Running") {
            return fail(-32011, `task is ${task.state}; only a running task can be steered`);
          }
          this.messages.push({ task_id: task.contract.id, text: String(params.text), delivery });
          return reply({ task_id: task.contract.id, steered: true });
        }
        if (ARCHIVABLE_STATES.has(task.state)) {
          // A finished task is reopened by the message and resumes its earlier session.
          task.state = "Waiting";
          task.version += 1;
        }
        this.messages.push({ task_id: task.contract.id, text: String(params.text), ...(delivery ? { delivery } : {}) });
        return reply({ task_id: task.contract.id, queued: true });
      }
      case "tasks.interrupt": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        if (task.state !== "Running") {
          return fail(-32011, `task is ${task.state}; only a running task can be interrupted`);
        }
        task.state = "Waiting";
        task.version += 1;
        this.interruptedTasks.push(task.contract.id);
        return reply({ task_id: task.contract.id, interrupted: true });
      }
      case "tasks.steer": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        if (!task) return fail(-32010, "task not found");
        if (task.state !== "Running") {
          return fail(-32011, `task is ${task.state}; only a running task can be steered`);
        }
        this.messages.push({ task_id: task.contract.id, text: String(params.text), delivery: "steer" });
        return reply({ task_id: task.contract.id, steered: true });
      }
      case "sessions.list": {
        const entries: SessionEntry[] = this.tasks
          .filter((t) => params.task_id == null || t.contract.id === params.task_id)
          .flatMap((t) =>
            t.sessions.map((session) => {
              const effective_configuration = this.configurations[session.id];
              return { task_id: t.contract.id, session, ...(effective_configuration ? { effective_configuration } : {}) };
            }),
          );
        return reply(entries);
      }
      case "sessions.get": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        const session = task?.sessions.find((s) => s.id === params.session_id);
        return task && session ? reply({ task_id: task.contract.id, session }) : fail(-32010, "session not found");
      }
      case "sessions.events": {
        const after = !this.ignoreAfterSequence && typeof params.after_sequence === "number" ? params.after_sequence : 0;
        const all = this.events.filter(
          (e) => e.task_id === params.task_id && e.session_id === params.session_id && e.sequence > after,
        );
        const page = all.slice(0, this.pageSize);
        return reply({
          task_id: params.task_id,
          session_id: params.session_id,
          events: page,
          more: all.length > page.length,
          next_after_sequence: page.length > 0 ? page[page.length - 1]!.sequence : after,
        });
      }
      case "sessions.output_tail": {
        const task = this.tasks.find((t) => t.contract.id === params.task_id);
        const session = task?.sessions.find((x) => x.id === params.session_id);
        if (!task || !session) return fail(-32010, "session not found");
        const limit = typeof params.limit === "number" ? Math.min(params.limit, 100) : 40;
        const after = typeof params.after_sequence === "number" ? params.after_sequence : 0;
        const output = this.outputs.get(session.id);
        const over = session.state === "Exited" || session.state === "Aborted";
        const base = { task_id: task.contract.id, session_id: session.id, limit };
        if (!output) {
          return reply({ ...base, available: false, ended: over, lines: [], truncated_lines: false, last_sequence: 0 });
        }
        const newer = output.lines.filter((l) => l.sequence > after);
        const lines = newer.slice(Math.max(0, newer.length - limit));
        const last = output.lastSequence ?? output.lines.reduce((max, l) => Math.max(max, l.sequence), 0);
        return reply({
          ...base,
          available: true,
          ended: (output.ended ?? false) || over,
          lines,
          truncated_lines: Math.max(0, last - after) > lines.length,
          last_sequence: last,
        });
      }
      case "sessions.thinking": {
        const stub = this.stubs.get("sessions.thinking");
        return reply(stub ? stub(params) : { chunks: [], next_cursor: 0, truncated: false });
      }
      case "approvals.list":
        return reply(this.approvals);
      case "queue.snapshot": {
        const stub = this.stubs.get("queue.snapshot");
        return reply(stub ? stub(params) : fakeQueueSnapshot(this.tasks, this.queue, this.events.length, this.journalEpoch ?? "epoch-1"));
      }
      case "events.subscribe": {
        if (channel.subscriptionId) return fail(-32011, "already subscribed");
        if (typeof params.epoch === "string" && this.journalEpoch !== null && params.epoch !== this.journalEpoch) {
          return fail(-32018, "journal epoch mismatch");
        }
        const after = typeof params.after_sequence === "number" ? params.after_sequence : 0;
        const id = `sub-${this.nextSub++}`;
        channel.subscriptionId = id;
        reply({
          subscription_id: id,
          after_sequence: after,
          ...(this.journalEpoch === null ? {} : { epoch: this.journalEpoch }),
        });
        for (const event of this.events.filter((e) => e.sequence > after)) {
          channel.deliver({ jsonrpc: "2.0", method: "events.event", params: { subscription_id: id, event } });
        }
        return;
      }
      case "skills.list":
        return reply({ roots: this.skillRoots, skills: this.skillEntries, history: this.skillHistory });
      case "skills.stage": {
        if (!this.approver) return fail(-32012, "approver secret required");
        const stageId = `stage-${this.nextSkillStage++}`;
        const stage = fakeSkillStage(stageId, this.skillStageDefaults);
        const targets = params.targets as string[];
        const roots = this.skillRoots.filter((root) => targets.includes(root.id));
        this.skillStages.set(stageId, { stage, roots, source: params.source as SkillSourceWire });
        return reply(stage);
      }
      case "skills.install": {
        if (!this.approver) return fail(-32012, "approver secret required");
        const staged = this.skillStages.get(String(params.stage_id));
        if (!staged) return fail(-32010, "stage not found");
        const { stage, roots, source } = staged;
        if (stage.conflicts.length > 0 && params.overwrite !== true) {
          return fail(-32011, "a skill with this name already exists");
        }
        const name = stage.name ?? "";
        const origin = source.kind === "folder" ? source.path : source.url;
        const installed = roots.map((root) => {
          const path = `${root.path}/${name}`;
          const record: SkillHistoryWire = {
            event: "install",
            name,
            root_id: root.id,
            path,
            source_kind: source.kind,
            source: origin,
            commit: stage.commit,
            digest: stage.digest,
            replaced: stage.conflicts.length > 0,
            at_ms: Date.now(),
          };
          this.skillEntries = this.skillEntries.filter((skill) => !(skill.root_id === root.id && skill.name === name));
          this.skillEntries.push({
            name,
            description: stage.description,
            root_id: root.id,
            path,
            loaded_by: [],
            shadowed_by: [],
            description_tokens: 4,
            errors: [],
            warnings: [],
            installed: record,
          });
          this.skillHistory.unshift(record);
          return { root_id: root.id, path };
        });
        this.skillStages.delete(stage.stage_id);
        this.recountSkillRoots();
        return reply({ installed });
      }
      case "skills.uninstall": {
        if (!this.approver) return fail(-32012, "approver secret required");
        const root = this.skillRoots.find((candidate) => candidate.id === params.root_id);
        if (!root) return fail(-32010, "root not found");
        if (!root.install_target) return fail(-32012, "this root is not an install target");
        // `name` is the folder the skill lives in, which the SKILL.md's name need not match.
        const skill = this.skillEntries.find(
          (candidate) => candidate.root_id === root.id && candidate.path.endsWith(`/${String(params.name)}`),
        );
        if (!skill) return fail(-32010, "skill not found");
        this.skillEntries = this.skillEntries.filter((candidate) => candidate !== skill);
        this.skillHistory.unshift({
          event: "uninstall",
          name: skill.name,
          root_id: root.id,
          path: skill.path,
          source_kind: "folder",
          source: skill.path,
          commit: null,
          digest: "",
          replaced: false,
          at_ms: Date.now(),
        });
        this.recountSkillRoots();
        return reply({ removed: { root_id: root.id, path: skill.path } });
      }
      case "skills.discard": {
        if (!this.approver) return fail(-32012, "approver secret required");
        if (!this.skillStages.delete(String(params.stage_id))) return fail(-32010, "stage not found");
        return reply({});
      }
      default: {
        const stub = this.stubs.get(message.method);
        if (stub) {
          try {
            return reply(stub(params));
          } catch (error) {
            if (error instanceof StubRpcError) return fail(error.code, error.message);
            throw error;
          }
        }
        return fail(-32601, `method unavailable: ${message.method}`);
      }
    }
  }
}

/** Thrown from a stub to answer with a JSON-RPC error (for example -32011 conflict). */
export class StubRpcError extends Error {
  constructor(
    readonly code: number,
    message: string,
  ) {
    super(message);
  }
}

export async function until(check: () => boolean, label = "condition", ms = 3000): Promise<void> {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${label}`);
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
}
