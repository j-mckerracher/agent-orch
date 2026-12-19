/**
 * Application data over the M5-02 contract.
 *
 * Snapshots are refetched after every (re)connect and, coalesced, after each
 * live event. Failed loads keep the previous data (shown as stale by the UI).
 * Session timelines page with `sessions.events`; after a reconnect they are
 * refetched from sequence 0, because resume across a store reset is not
 * trusted (M5-02 D3).
 */
import type { ConnectionManager } from "./connection";
import type { SessionClaim, SessionSteer } from "./api";
import { DaemonError, asDaemonError, isMissingFeature } from "./errors";
import { mapHold } from "../sources/surfaces/holds";
import { mapQuestion } from "../sources/surfaces/questions";
import type { HoldItem, QuestionItem, SendImage } from "../sources/surfaces/types";
import { IdempotencyTracker } from "./idempotency";
import { Store } from "./store";
import type {
  SkillSummary,
  ActionsPendingWire,
  Approval,
  CloudLogsWire,
  CloudRunViewWire,
  CloudSubmitParams,
  CloudSubmitReceiptWire,
  CloudWorkCalls,
  DaemonEvent,
  OutputLine,
  ProjectRow,
  SessionEntry,
  SessionOutputTail,
  TaskMessageDelivery,
  TaskRecord,
  ForceStopResult,
  TaskSubmission,
  WorkItemWire,
} from "./types";

export interface Loadable<T> {
  status: "idle" | "loading" | "ready" | "error";
  data: T | null;
  error: DaemonError | null;
}

/** `actions.pending` slice: the list as a `Loadable`, plus whether the daemon held more pending than it sent. */
export interface ProposalsSlice extends Loadable<ActionsPendingWire["proposals"]> {
  /** True when the daemon capped the list, so the pending count is a lower bound ("100+"). Kept through a failed read. */
  more: boolean;
}

/** `holds.list`: the holds in force now. Only the decision count reads it, to leave out held decisions. */
export type HoldsSlice = Loadable<HoldItem[]>;
/** `decisions.list`: open questions for the user. Counted in "N need you" alongside approvals and proposals. */
export type QuestionsSlice = Loadable<QuestionItem[]>;

export interface Timeline {
  taskId: string;
  sessionId: string;
  status: "loading" | "ready" | "error";
  events: DaemonEvent[];
  more: boolean;
  /** Cursor for the next page of this session. */
  next: number;
  loadingMore: boolean;
  error: DaemonError | null;
}

export interface AppDataSnapshot {
  projects: Loadable<ProjectRow[]>;
  tasks: Loadable<TaskRecord[]>;
  sessions: Loadable<SessionEntry[]>;
  approvals: Loadable<Approval[]>;
  /**
   * `actions.pending`: the proposed actions waiting for a decision (DPES-1105). A daemon without the method
   * gives an empty loaded list, never an error, so the nav count falls back to the approvals alone.
   */
  proposals: ProposalsSlice;
  /** `holds.list` (DPES-1105): a daemon without the method gives an empty loaded list, never an error. */
  holds: HoldsSlice;
  /** `decisions.list`: a daemon without the method gives an empty loaded list, never an error. */
  questions: QuestionsSlice;
  /** Set when the daemon lacks `tasks.archive` (DPES-1106); the archive controls then stay disabled. */
  archiveUnsupported: boolean;
  timelines: Record<string, Timeline>;
  /** `tasks.get` per watched task id. */
  taskDetails: Record<string, Loadable<TaskRecord>>;
  /** `sessions.list({task_id})` per watched task id. */
  taskSessions: Record<string, Loadable<SessionEntry[]>>;
  /** `sessions.get` keyed by `timelineKey`. */
  sessionDetails: Record<string, Loadable<SessionEntry>>;
  /** `sessions.output_tail` per session, keyed by `timelineKey`: the recent output the operator panel shows. */
  outputTails: Record<string, OutputTailState>;
}

type Api = ReturnType<ConnectionManager["api"]>;
type KeyedName = "taskDetails" | "taskSessions" | "sessionDetails";

export type MutationResult<T> = { ok: true; value: T } | { ok: false; error: DaemonError };

export interface ForceStopAuditRetry {
  key: string;
  journalEpoch: string;
}

const idle = <T>(): Loadable<T> => ({ status: "idle", data: null, error: null });

/**
 * No event tells the app that a turn ended with a new proposal, so while the window is visible the pending
 * proposals are read again at this interval (decisions-2 Q12).
 */
export const PROPOSALS_REFRESH_MS = 30_000;

export const timelineKey = (taskId: string, sessionId: string): string => `${taskId}/${sessionId}`;

/** Recent output of one session (DPES-883). `cursor` is the last sequence applied; the next poll asks for lines after it. */
export interface OutputTailState {
  /** False until the first answer (or failure) arrives. */
  loaded: boolean;
  available: boolean;
  ended: boolean;
  /** Newest lines, oldest first, never more than `OUTPUT_UI_LINES`. */
  lines: OutputLine[];
  /** Some older lines were never shown: dropped by the daemon ring, beyond one read, or beyond the UI cap. */
  olderDropped: boolean;
  error: DaemonError | null;
  cursor: number;
  /** ISO instant of the last successful read. The daemon's output lines carry no times of their own. */
  readAt: string | null;
}

/** Lines kept per session output tail. */
export const OUTPUT_UI_LINES = 200;
/** Most lines one `sessions.output_tail` read asks for; the daemon clamps to 100 as well. */
const OUTPUT_FETCH_LIMIT = 100;

export const EMPTY_OUTPUT_TAIL: OutputTailState = {
  loaded: false,
  available: false,
  ended: false,
  lines: [],
  olderDropped: false,
  error: null,
  cursor: 0,
  readAt: null,
};

/** Folds one `sessions.output_tail` answer into the state the read continued from. */
function mergeOutputTail(base: OutputTailState, page: SessionOutputTail): OutputTailState {
  const readAt = new Date().toISOString();
  if (!page.available) {
    return { loaded: true, available: false, ended: page.ended, lines: [], olderDropped: false, error: null, cursor: 0, readAt };
  }
  // A cursor ahead of the daemon's means its output restarted: drop what is shown.
  const restarted = page.last_sequence < base.cursor;
  const kept = restarted ? [] : base.lines;
  const known = kept.length > 0 ? kept[kept.length - 1]!.sequence : 0;
  const merged = [...kept, ...page.lines.filter((line) => line.sequence > known)];
  const lines = merged.slice(-OUTPUT_UI_LINES);
  return {
    loaded: true,
    available: true,
    ended: page.ended,
    lines,
    olderDropped: (!restarted && base.olderDropped) || page.truncated_lines || lines.length < merged.length,
    error: null,
    cursor: page.last_sequence,
    readAt,
  };
}

export interface AppDataOptions {
  coalesceMs?: number;
  tracker?: IdempotencyTracker;
}

export class AppData extends Store<AppDataSnapshot> {
  readonly tracker: IdempotencyTracker;
  private readonly coalesceMs: number;
  private refreshing = false;
  private dirty = false;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private proposalsTimer: ReturnType<typeof setInterval> | null = null;
  private readonly detach: Array<() => void> = [];
  private readonly watched = new Map<string, { reload: () => Promise<void>; holders: number }>();
  private readonly timelineLoads = new Map<string, number>();
  private readonly outputLoads = new Map<string, number>();
  private proposalsLoads = 0;
  private projectsLoads = 0;
  private holdsLoads = 0;
  private questionsLoads = 0;
  constructor(
    private readonly connection: ConnectionManager,
    options: AppDataOptions = {},
  ) {
    super({
      projects: idle(),
      tasks: idle(),
      sessions: idle(),
      approvals: idle(),
      proposals: { status: "idle", data: null, error: null, more: false },
      holds: idle(),
      questions: idle(),
      archiveUnsupported: false,
      timelines: {},
      taskDetails: {},
      taskSessions: {},
      sessionDetails: {},
      outputTails: {},
    });
    this.coalesceMs = options.coalesceMs ?? 150;
    this.tracker = options.tracker ?? new IdempotencyTracker();
    this.detach.push(
      connection.onConnected(() => {
        // A new daemon may have a different store. Reject replies and registration evidence from the old one.
        this.projectsLoads++;
        this.update({ projects: idle() });
        void this.refreshAll();
        void this.reloadTimelines();
      }),
      connection.onEvent((event) => this.onEvent(event)),
    );
    // One interval per instance. It keeps running while the window is hidden but does nothing then, so a window
    // that is shown again reads the list within one interval. Without a document (a node run) there is no window.
    if (typeof document !== "undefined") {
      this.proposalsTimer = setInterval(() => {
        if (document.hidden || this.refreshing) return;
        void this.refreshProposals();
        void this.refreshHolds();
        void this.refreshQuestions();
      }, PROPOSALS_REFRESH_MS);
    }
  }

  dispose(): void {
    for (const off of this.detach) off();
    if (this.timer !== null) clearTimeout(this.timer);
    this.timer = null;
    if (this.proposalsTimer !== null) clearInterval(this.proposalsTimer);
    this.proposalsTimer = null;
  }

  /** Refetches every snapshot; overlapping calls collapse into one rerun. */
  async refreshAll(): Promise<void> {
    if (this.refreshing) {
      this.dirty = true;
      return;
    }
    this.refreshing = true;
    try {
      do {
        this.dirty = false;
        await Promise.all([
          this.loadProjects(),
          this.loadTasks(),
          this.load("sessions", (api) => api.sessionsList(null)),
          this.load("approvals", (api) => api.approvalsList()),
          this.loadProposals(),
          this.loadHolds(),
          this.loadQuestions(),
          ...[...this.watched.values()].map(({ reload }) => reload()),
        ]);
      } while (this.dirty);
    } finally {
      this.refreshing = false;
    }
  }

  private loadTasks(): Promise<void> {
    return this.load("tasks", async (api) => {
      const previous = new Map(this.getSnapshot().tasks.data?.map((task) => [task.contract.id, task]));
      const tasks = await api.tasksList();
      for (const task of tasks) {
        const old = previous.get(task.contract.id);
        if (task.state === "Running" && old && (
          old.state !== "Running" ||
          old.attempts.at(-1)?.id !== task.attempts.at(-1)?.id ||
          old.sessions.at(-1)?.id !== task.sessions.at(-1)?.id ||
          old.cloud_run?.run_id !== task.cloud_run?.run_id
        )) {
          this.tracker.settle(`force-stop:${task.contract.id}`, null);
        }
      }
      return tasks;
    });
  }

  /** Reads the pending task approvals again. While disconnected nothing is sent; the next connect reads them. */
  async refreshApprovals(): Promise<void> {
    if (this.connection.getSnapshot().status !== "connected") return;
    await this.load("approvals", (api) => api.approvalsList());
  }

  /** A repository card may be proposed and decided between polls, without a task event. */
  async refreshProposals(): Promise<void> {
    if (this.connection.getSnapshot().status !== "connected") return;
    await Promise.all([this.loadProposals(), this.loadProjects()]);
  }

  /** Reads the holds in force again. While disconnected nothing is sent; the next connect reads them. */
  async refreshHolds(): Promise<void> {
    if (this.connection.getSnapshot().status !== "connected") return;
    await this.loadHolds();
  }

  /** Reads the open decision questions again. While disconnected nothing is sent; the next connect reads them. */
  async refreshQuestions(): Promise<void> {
    if (this.connection.getSnapshot().status !== "connected") return;
    await this.loadQuestions();
  }

  /** Same newest-read-wins guard as `loadHolds`. A daemon without decisions.list reads as no open questions. */
  private async loadQuestions(): Promise<void> {
    const generation = ++this.questionsLoads;
    const stale = () => this.questionsLoads !== generation;
    const snap = this.connection.getSnapshot();
    if (!snap.approver || !snap.capabilities.includes("holds")) {
      this.update({ questions: { status: "ready", data: [], error: null } });
      return;
    }
    const previous = this.getSnapshot().questions;
    this.update({ questions: { ...previous, status: "loading", error: null } });
    try {
      const { questions } = await this.connection.api().decisionsList();
      if (!stale()) this.update({ questions: { status: "ready", data: questions.map(mapQuestion), error: null } });
    } catch (error) {
      const failure = asDaemonError(error);
      if (stale()) return;
      if (isMissingFeature(failure)) this.update({ questions: { status: "ready", data: [], error: null } });
      else this.update({ questions: { status: "error", data: previous.data, error: failure } });
    }
  }

  /** Same newest-read-wins guard as `loadProposals`. A daemon without holds reads as nothing held. */
  private async loadHolds(): Promise<void> {
    const generation = ++this.holdsLoads;
    const stale = () => this.holdsLoads !== generation;
    const previous = this.getSnapshot().holds;
    this.update({ holds: { ...previous, status: "loading", error: null } });
    try {
      const { holds } = await this.connection.api().holdsList();
      if (!stale()) this.update({ holds: { status: "ready", data: holds.map(mapHold), error: null } });
    } catch (error) {
      const failure = asDaemonError(error);
      if (stale()) return;
      if (isMissingFeature(failure)) this.update({ holds: { status: "ready", data: [], error: null } });
      else this.update({ holds: { status: "error", data: previous.data, error: failure } });
    }
  }

  /**
   * Only the newest started read may write the slice, so a slow read that began before a decision cannot finish
   * after the post-decision read and put the old list back; an older answer is dropped, as for `timelineLoads`.
   */
  private async loadProposals(): Promise<void> {
    const generation = ++this.proposalsLoads;
    const stale = () => this.proposalsLoads !== generation;
    const previous = this.getSnapshot().proposals;
    this.update({ proposals: { ...previous, status: "loading", error: null } });
    try {
      const { proposals, more } = await this.connection.api().actionsPending();
      if (!stale()) this.update({ proposals: { status: "ready", data: proposals, error: null, more } });
    } catch (error) {
      const failure = asDaemonError(error);
      if (!stale()) this.update({ proposals: { status: "error", data: previous.data, error: failure, more: previous.more } });
    }
  }

  /** Keep ready data during a background read, but show loading on a first read or a retry after an error. */
  private async loadProjects(): Promise<void> {
    const generation = ++this.projectsLoads;
    const previous = this.getSnapshot().projects;
    if (previous.status === "idle" || previous.status === "error") {
      this.update({ projects: { status: "loading", data: previous.data, error: null } });
    }
    try {
      const data = await this.connection.api().projectsList();
      if (generation === this.projectsLoads) this.update({ projects: { status: "ready", data, error: null } });
    } catch (error) {
      if (generation === this.projectsLoads) this.update({ projects: { status: "error", data: previous.data, error: asDaemonError(error) } });
    }
  }

  private async load<K extends "tasks" | "sessions" | "approvals">(
    key: K,
    fetcher: (api: ReturnType<ConnectionManager["api"]>) => Promise<NonNullable<AppDataSnapshot[K]["data"]>>,
  ): Promise<void> {
    const previous = this.getSnapshot()[key];
    this.update({ [key]: { ...previous, status: "loading", error: null } } as Partial<AppDataSnapshot>);
    try {
      const data = await fetcher(this.connection.api());
      this.update({ [key]: { status: "ready", data, error: null } } as Partial<AppDataSnapshot>);
    } catch (error) {
      const failure = asDaemonError(error);
      this.update({ [key]: { status: "error", data: previous.data, error: failure } } as Partial<AppDataSnapshot>);
    }
  }

  /** Loads `tasks.get` and `sessions.list` for a task once without registering a refresh holder. */
  reloadTask(taskId: string): Promise<void> {
    return Promise.all([
      this.loadKeyed("taskDetails", taskId, (api) => api.tasksGet(taskId)),
      this.loadKeyed("taskSessions", taskId, (api) => api.sessionsList(taskId)),
    ]).then(() => undefined);
  }

  /** Loads `tasks.get` and `sessions.list` for a task and keeps them fresh until every watch of it is released. */
  watchTask(taskId: string): Promise<void> {
    return this.watch(`task:${taskId}`, () => this.reloadTask(taskId));
  }

  /** Releases one `watchTask`; the task stops reloading once no watch of it remains. */
  unwatchTask(taskId: string): void {
    this.unwatch(`task:${taskId}`);
  }

  /** Loads `sessions.get` for a recorded session and keeps it fresh until every watch of it is released. */
  watchSession(taskId: string, sessionId: string): Promise<void> {
    const key = timelineKey(taskId, sessionId);
    const reload = () => this.loadKeyed("sessionDetails", key, (api) => api.sessionsGet(taskId, sessionId));
    return this.watch(`session:${key}`, reload);
  }

  /** Releases one `watchSession`; the session stops reloading once no watch of it remains. */
  unwatchSession(taskId: string, sessionId: string): void {
    this.unwatch(`session:${timelineKey(taskId, sessionId)}`);
  }

  private watch(id: string, reload: () => Promise<void>): Promise<void> {
    const entry = this.watched.get(id);
    if (entry) entry.holders += 1;
    else this.watched.set(id, { reload, holders: 1 });
    return reload();
  }

  private unwatch(id: string): void {
    const entry = this.watched.get(id);
    if (!entry) return;
    entry.holders -= 1;
    if (entry.holders === 0) this.watched.delete(id);
  }

  private async loadKeyed<N extends KeyedName>(
    name: N,
    key: string,
    fetcher: (api: Api) => Promise<NonNullable<AppDataSnapshot[N][string]["data"]>>,
  ): Promise<void> {
    const write = (value: Loadable<unknown>) =>
      this.update({ [name]: { ...this.getSnapshot()[name], [key]: value } } as Partial<AppDataSnapshot>);
    const previous = this.getSnapshot()[name][key] ?? idle<unknown>();
    write({ ...previous, status: "loading", error: null });
    try {
      write({ status: "ready", data: await fetcher(this.connection.api()), error: null });
    } catch (error) {
      write({ status: "error", data: previous.data, error: asDaemonError(error) });
    }
  }

  private onEvent(event: DaemonEvent): void {
    if (this.timer === null) {
      this.timer = setTimeout(() => {
        this.timer = null;
        void this.refreshAll();
      }, this.coalesceMs);
    }
    if (event.session_id) {
      const key = timelineKey(event.task_id, event.session_id);
      const timeline = this.getSnapshot().timelines[key];
      if (timeline && timeline.status === "ready" && !timeline.more) {
        void this.loadTimeline(event.task_id, event.session_id, "more");
      }
    }
  }

  /**
   * `reset` fetches from the start; `more` continues from the saved cursor.
   * Only the latest load for a timeline may write, so an overlapping reset
   * and "more" cannot overwrite each other with a stale base.
   */
  async loadTimeline(taskId: string, sessionId: string, mode: "reset" | "more" = "reset"): Promise<void> {
    const key = timelineKey(taskId, sessionId);
    const current = this.getSnapshot().timelines[key];
    const continuing = mode === "more" && current !== undefined && current.status !== "loading";
    if (mode === "more" && current?.loadingMore) return;
    const generation = (this.timelineLoads.get(key) ?? 0) + 1;
    this.timelineLoads.set(key, generation);
    const stale = () => this.timelineLoads.get(key) !== generation;
    const base: Timeline = continuing
      ? { ...current, loadingMore: true, error: null }
      : { taskId, sessionId, status: "loading", events: [], more: false, next: 0, loadingMore: false, error: null };
    this.setTimeline(key, base);
    try {
      const after = continuing ? current.next : undefined;
      const page = await this.connection.api().sessionsEvents(taskId, sessionId, after);
      if (stale()) return;
      const seen = new Set(base.events.map((event) => event.sequence));
      const fresh = page.events.filter((event) => !seen.has(event.sequence));
      this.setTimeline(key, {
        taskId,
        sessionId,
        status: "ready",
        events: [...base.events, ...fresh],
        more: page.more,
        next: page.next_after_sequence,
        loadingMore: false,
        error: null,
      });
    } catch (error) {
      if (stale()) return;
      this.setTimeline(key, {
        ...base,
        status: base.events.length > 0 || continuing ? "ready" : "error",
        loadingMore: false,
        error: asDaemonError(error),
      });
    }
  }

  private async reloadTimelines(): Promise<void> {
    const loaded = Object.values(this.getSnapshot().timelines);
    await Promise.all(loaded.map((t) => this.loadTimeline(t.taskId, t.sessionId, "reset")));
  }

  private setTimeline(key: string, timeline: Timeline): void {
    this.update({ timelines: { ...this.getSnapshot().timelines, [key]: timeline } });
  }

  /**
   * Reads a session's recent output into `outputTails`. `reset` reads the tail from the start; `more` continues
   * after the saved cursor. Last request wins: an answer is applied only if no newer read started for the session
   * since, and `stopOutputTail` drops the read in flight.
   */
  async loadOutputTail(taskId: string, sessionId: string, mode: "reset" | "more"): Promise<void> {
    const key = timelineKey(taskId, sessionId);
    const request = (this.outputLoads.get(key) ?? 0) + 1;
    this.outputLoads.set(key, request);
    const previous = this.getSnapshot().outputTails[key] ?? EMPTY_OUTPUT_TAIL;
    const base = mode === "more" ? previous : EMPTY_OUTPUT_TAIL;
    let entry: OutputTailState;
    try {
      const page = await this.connection.api().sessionsOutputTail(taskId, sessionId, {
        limit: OUTPUT_FETCH_LIMIT,
        ...(base.cursor > 0 ? { afterSequence: base.cursor } : {}),
      });
      entry = mergeOutputTail(base, page);
    } catch (error) {
      entry = { ...previous, loaded: true, error: asDaemonError(error) };
    }
    if (this.outputLoads.get(key) !== request) return;
    this.update({ outputTails: { ...this.getSnapshot().outputTails, [key]: entry } });
  }

  /** Drops the read in flight for one session so its answer is never applied; the lines already shown stay. */
  stopOutputTail(taskId: string, sessionId: string): void {
    const key = timelineKey(taskId, sessionId);
    this.outputLoads.set(key, (this.outputLoads.get(key) ?? 0) + 1);
  }

  async registerProject(path: string): Promise<MutationResult<ProjectRow>> {
    try {
      const value = await this.connection.api().projectsRegister(path);
      void this.refreshAll();
      return { ok: true, value };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  async removeProject(projectId: string, { refresh = true } = {}): Promise<MutationResult<boolean>> {
    const scope = `project-remove:${projectId}`;
    const key = this.tracker.keyFor(scope, projectId);
    try {
      const { removed } = await this.connection.api().projectsRemove(projectId, key);
      this.tracker.settle(scope, null);
      if (refresh) void this.refreshAll();
      return { ok: true, value: removed };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      return { ok: false, error: failure };
    }
  }

  async submitTask(submission: TaskSubmission): Promise<MutationResult<TaskRecord>> {
    const scope = `submit:${submission.project_id}`;
    const key = this.tracker.keyFor(scope, JSON.stringify(submission));
    try {
      const api = this.connection.api();
      const contract: TaskSubmission = { execution_target: "local", ...submission };
      for (let retry = 0; ; retry += 1) {
        try {
          const value = await api.tasksSubmit(key, contract);
          this.tracker.settle(scope, null);
          void this.refreshAll();
          return { ok: true, value };
        } catch (error) {
          if (asDaemonError(error).kind !== "task-catalog-pending" || retry === 4) throw error;
          await new Promise<void>((resolve) => setTimeout(resolve, 250 * 2 ** retry));
        }
      }
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      return { ok: false, error: failure };
    }
  }

  /** DPES-673. Read-only: the daemon normalizes the text and stores nothing; the user confirms the criteria. */
  async normalizeWorkItem(input: string): Promise<MutationResult<WorkItemWire>> {
    try {
      const { work_item } = await this.connection.api().intakeNormalize(input);
      return { ok: true, value: work_item };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  /** The daemon acknowledges the cancel; it does not report process termination. */
  async cancelTask(taskId: string): Promise<MutationResult<TaskRecord>> {
    const scope = `cancel:${taskId}`;
    const key = this.tracker.keyFor(scope, taskId);
    try {
      const value = await this.connection.api().tasksCancel(taskId, key);
      this.tracker.settle(scope, null);
      void this.refreshAll();
      return { ok: true, value };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      if (failure.committed) void this.refreshAll();
      return { ok: false, error: failure };
    }
  }

  /**
   * Escalates a stop. It runs on a connection of its own: a cloud task's force stop calls the cloud service, and a
   * daemon connection serves one request at a time, so it must not hold up the main connection's requests and events.
   */
  async forceStopTask(
    taskId: string,
    auditRetry?: ForceStopAuditRetry,
  ): Promise<MutationResult<ForceStopResult & { auditRetry: ForceStopAuditRetry | null }>> {
    const scope = `force-stop:${taskId}`;
    const key = auditRetry?.key ?? this.tracker.keyFor(scope, taskId);
    try {
      const value = await this.connection.onSeparateConnection(async (api, journalEpoch) => {
        // Only the original journal can replay the cached proof instead of stopping a run again.
        if (!this.tracker.isCurrent(scope, key) || (auditRetry && auditRetry.journalEpoch !== journalEpoch)) {
          throw new DaemonError("conflict", "This force stop request is no longer current.");
        }
        const result = await api.tasksForceStop(taskId, key);
        return {
          ...result,
          auditRetry: !result.audit_recorded && journalEpoch !== null && this.tracker.isCurrent(scope, key)
            ? { key, journalEpoch }
            : null,
        };
      });
      if (value.audit_recorded) this.tracker.settleKey(scope, key);
      void this.refreshAll();
      return { ok: true, value };
    } catch (error) {
      const failure = asDaemonError(error);
      if (!auditRetry && !failure.indeterminate && !failure.committed) this.tracker.settleKey(scope, key);
      if (failure.committed) void this.refreshAll();
      return { ok: false, error: failure };
    }
  }

  /** Takes the single steer claim for this connection. Attach is a claim, not a change: no tracker or key. */
  async attachSession(taskId: string, sessionId: string): Promise<MutationResult<SessionClaim>> {
    try {
      const value = await this.connection.api().sessionsAttach(taskId, sessionId);
      return { ok: true, value };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  /** Releases the steer claim. A no-op on the daemon when this connection does not hold it. */
  async detachSession(taskId: string, sessionId: string): Promise<MutationResult<SessionClaim>> {
    try {
      const value = await this.connection.api().sessionsDetach(taskId, sessionId);
      return { ok: true, value };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  /** Not idempotent: a steer is never auto-retried, so no tracker or key. An unknown outcome comes back as an error. */
  async steerSession(taskId: string, sessionId: string, message: string): Promise<MutationResult<SessionSteer>> {
    try {
      const value = await this.connection.api().sessionsSteer(taskId, sessionId, message);
      this.retireStopKeys(taskId);
      return { ok: true, value };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  /**
   * Submits a cloud run on a connection of its own, since the daemon answers only after the upload. The daemon owns the
   * request id (DPES-882): a retry names the same task, and the daemon replays the run it made or resumes its id.
   */
  submitCloudRun(params: CloudSubmitParams): Promise<MutationResult<CloudSubmitReceiptWire>> {
    return this.runCloud(() => this.connection.onSeparateConnection((api) => api.cloudSubmit(params)));
  }

  cloudWork<K extends keyof CloudWorkCalls>(method: K, params: CloudWorkCalls[K]["params"]): Promise<MutationResult<CloudWorkCalls[K]["result"]>> {
    return this.runCloud(() => this.connection.onSeparateConnection((api) => api.cloudWork(method, params)));
  }

  /** One cloud run's status. */
  cloudRunStatus(runId: string): Promise<MutationResult<CloudRunViewWire>> {
    return this.runCloud(() => this.connection.onSeparateConnection((api) => api.cloudStatus(runId)));
  }

  /** One page of a cloud run's log, from `cursor`, at most `limit` entries. The daemon's default is 100. */
  cloudRunLogs(runId: string, cursor?: string, limit?: number): Promise<MutationResult<CloudLogsWire>> {
    return this.runCloud(() => this.connection.onSeparateConnection((api) => api.cloudLogs(runId, cursor, limit)));
  }

  /** Asks the cloud service to cancel a run. */
  cancelCloudRun(runId: string): Promise<MutationResult<CloudRunViewWire>> {
    return this.runCloud(() => this.connection.onSeparateConnection((api) => api.cloudCancel(runId)));
  }

  private async runCloud<T>(call: () => Promise<T>): Promise<MutationResult<T>> {
    try {
      return { ok: true, value: await call() };
    } catch (error) {
      return { ok: false, error: asDaemonError(error) };
    }
  }

  /** Records that a finished task's undelivered work is not wanted (DPES-1108), so archive can take it. User-only. */
  async discardTask(taskId: string): Promise<MutationResult<boolean>> {
    const scope = `discard:${taskId}`;
    const key = this.tracker.keyFor(scope, taskId);
    try {
      const { discarded } = await this.connection.api().tasksDiscard(taskId, key);
      this.tracker.settle(scope, null);
      return { ok: true, value: discarded };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      return { ok: false, error: failure };
    }
  }

  /** Starts a queued task now, past the worker caps and the load gate. User-only. */
  async forceStartTask(taskId: string): Promise<MutationResult<boolean>> {
    const scope = `force-start:${taskId}`;
    const key = this.tracker.keyFor(scope, taskId);
    try {
      const { forced } = await this.connection.api().tasksForceStart(taskId, key);
      this.tracker.settle(scope, null);
      void this.refreshAll();
      return { ok: true, value: forced };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      return { ok: false, error: failure };
    }
  }

  /** Sends the user's message to a task: queued for its next run (a finished task is reopened), or steered when delivery="steer" (DPES-1106, DPES-1133). User-only; the key is reused only while the outcome is unknown. */
  async messageTask(
    taskId: string,
    text: string,
    delivery?: TaskMessageDelivery,
    images?: readonly SendImage[],
  ): Promise<MutationResult<boolean>> {
    const scope = `message:${taskId}`;
    // The pictures are part of the request, so a retry with other pictures is a different request.
    const material =
      images && images.length > 0
        ? [delivery ?? "", text, ...images.map((image) => image.id)].join("\0")
        : delivery
          ? `${delivery}\0${text}`
          : text;
    const key = this.tracker.keyFor(scope, material);
    try {
      const result = await this.connection.api().tasksMessage(
        taskId,
        text,
        key,
        delivery,
        images?.map((image) => ({ mime_type: image.mimeType, data: image.data })),
      );
      this.tracker.settle(scope, null);
      this.retireStopKeys(taskId);
      return { ok: true, value: Boolean(result.queued ?? result.steered) };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      if (failure.committed) this.retireStopKeys(taskId);
      return { ok: false, error: failure };
    }
  }

  // Reopening or steering can start a new lifecycle; a retained stop key would replay the old request.
  private retireStopKeys(taskId: string): void {
    this.tracker.settle(`cancel:${taskId}`, null);
    this.tracker.settle(`force-stop:${taskId}`, null);
  }

  /** The skills a message to the task's worker can invoke with `/name`. */
  async taskSkills(taskId: string): Promise<readonly SkillSummary[]> {
    return (await this.connection.api().tasksSkills(taskId)).skills;
  }

  /** Interrupts a running worker task cleanly without cancelling it, parking it in Waiting (DPES-1133). */
  async interruptTask(taskId: string): Promise<MutationResult<boolean>> {
    const scope = `interrupt:${taskId}`;
    const key = this.tracker.keyFor(scope, taskId);
    try {
      const { interrupted } = await this.connection.api().tasksInterrupt(taskId, key);
      this.tracker.settle(scope, null);
      void this.refreshAll();
      return { ok: true, value: interrupted };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      return { ok: false, error: failure };
    }
  }

  /** Steers a running worker task with a new user directive (DPES-1133). */
  async steerTask(taskId: string, text: string): Promise<MutationResult<boolean>> {
    const scope = `steer:${taskId}`;
    const key = this.tracker.keyFor(scope, text);
    try {
      const { steered } = await this.connection.api().tasksSteer(taskId, text, key);
      this.tracker.settle(scope, null);
      if (steered) this.retireStopKeys(taskId);
      void this.refreshAll();
      return { ok: true, value: steered };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      if (failure.committed) this.retireStopKeys(taskId);
      return { ok: false, error: failure };
    }
  }

  /** Archives finished tasks (DPES-1106). Returns the ids this call newly archived. */
  async archiveTasks(taskIds: string[]): Promise<MutationResult<string[]>> {
    const scope = "archive";
    const key = this.tracker.keyFor(scope, taskIds.join("\n"));
    try {
      const { archived } = await this.connection.api().tasksArchive(taskIds, key);
      this.tracker.settle(scope, null);
      void this.refreshAll();
      return { ok: true, value: archived };
    } catch (error) {
      const failure = asDaemonError(error);
      this.tracker.settle(scope, failure);
      if (isMissingFeature(failure)) this.update({ archiveUnsupported: true });
      return { ok: false, error: failure };
    }
  }
}
