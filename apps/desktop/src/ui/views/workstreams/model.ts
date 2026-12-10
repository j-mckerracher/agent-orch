/**
 * Workstream view model (M7-11, OX-S4; live binding M7-23).
 *
 * Two origins feed the same shape and the UI never mixes them:
 * - live (`D9` provenance `daemon`): the workstreams, objectives, gates and task links come
 *   from `workstreams.list` / `workstreams.get`. Task state, workers, attempts and pending
 *   decisions are joined from the AppData snapshots so the tree follows live events. Tasks the
 *   daemon has not linked to any workstream are reported separately, never hidden.
 * - fixture (`D9` provenance `fixture`): read from the injected `WorkstreamSource`; every
 *   value is PLACEHOLDER DATA and `fixture:` ids are never routed or sent anywhere.
 * A failed live load is shown as such; it never falls back to fixture data.
 */
import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { isFixtureId } from "../../../daemon/api";
import type { Loadable } from "../../../daemon/appData";
import { presentError } from "../../../daemon/errors";
import { taskDisplayTitle, type Approval, type ProjectRow, type SessionEntry, type TaskContract, type TaskRecord, type TaskState } from "../../../daemon/types";
import type {
  CapHits,
  CoordinatorState,
  Measured,
  PermissionLevel,
  Workstream,
  WorkstreamLifecycle,
  WorkstreamObjective,
  WorkstreamTask,
} from "../../../sources/surfaces/types";
import type { Provenance } from "../../../sources/types";
import { basename, pendingApprovals } from "../../format";
import type { Tone } from "../../theme";
import { useGate, useServices, useStore, useSurface } from "../../services";
import { taskPermissionLevel } from "../workspace/permissionLevel";

export interface WsWorker {
  sessionId: string;
  adapter: string;
  state: string;
}

export interface WsTask {
  id: string;
  projectId: string;
  /** The objective this task is linked under; null when linked to the workstream only. */
  objectiveId: string | null;
  title?: string;
  objective: string;
  state: TaskState;
  /** The adapter the contract asks for; sessions record the adapter that actually ran. */
  agent: string;
  dependencies: string[];
  /** Recorded sessions, oldest first. Empty means none recorded. */
  workers: WsWorker[];
  /** Latest attempt number, or null when no attempt was recorded. */
  attempt: number | null;
  requiredEvidence: string;
  /** A pending approval waits on the operator for this task (live only). */
  pendingDecision: boolean;
  /** The daemon reports this task's running attempt as stalled (live only; fixture tasks are never stalled). */
  stalled: boolean;
  /** True only for a real daemon task: the one kind that has a detail route. */
  openable: boolean;
  /** The loaded task contract (kind and policy) that plan edits start from; null when no record is loaded. */
  contract: TaskContract | null;
  /** The level the task ran with, from its record; null when no record is loaded. Plan edits start from it. */
  permission: PermissionLevel | null;
}

export interface WsGroup {
  id: string;
  title: string;
  summary: string;
  /** Advisory only: the scheduler does not consult it. */
  state: WorkstreamLifecycle;
  /** The revision the next `workstreams.update` must quote. */
  revision: number;
  projectIds: string[];
  /** Declared repositories (project ids), sorted. Touched-but-undeclared repositories are `projectIds` minus these. */
  repositories: string[];
  tasks: WsTask[];
  counts: Measured<Record<TaskState, number>>;
  objectives: Measured<WorkstreamObjective[]>;
  /** Set when this workstream's detail read failed; its tasks, counts and objectives are unknown. */
  unreadReason: string | null;
  /** The parent workstream of a sub-workstream; null for a top-level workstream. */
  parentId: string | null;
  /** Sub-workstreams that are not archived; null when the daemon does not say. */
  activeChildren: number | null;
  capHits: Measured<CapHits>;
  /** Sub-workstreams only: open requests and the newest reports to the parent. Null for a top-level workstream. */
  coordination: Measured<CoordinatorState> | null;
}

export type WsModel =
  | { status: "loading" }
  | { status: "offline"; observedAt: string; ageMs: number }
  | { status: "error"; message: string; observedAt: string; ageMs: number }
  | { status: "unavailable" | "unsupported" | "unknown"; reason: string; provenance: Provenance; observedAt: string; ageMs: number }
  | {
      status: "ready";
      mode: "live" | "fixture";
      provenance: Provenance;
      taskList: Loadable<TaskRecord[]>;
      groups: WsGroup[];
      /** Daemon tasks linked to no workstream (live only); candidates for `workstreams.link_task`. */
      unlinked: WsTask[];
      /** False when a workstream could not be read: a task linked there would wrongly look unlinked. */
      unlinkedKnown: boolean;
      stale: boolean;
    };

export function taskListNotice(taskList: Loadable<TaskRecord[]>): string {
  switch (taskList.status) {
    case "idle":
      return "AppData task list has not loaded; no task snapshot is available.";
    case "loading":
      return taskList.data === null
        ? "AppData task list is loading; no task snapshot is available yet."
        : "AppData task list is refreshing; task rows use retained data with no recorded observation time.";
    case "ready":
      return "AppData task list is ready as a separate snapshot; its observation time is not tracked. D9 counts have their own observation time.";
    case "error": {
      const reason = taskList.error ? presentError(taskList.error).reason : "The failure reason is unavailable.";
      return taskList.data === null
        ? `AppData task list refresh failed; no task snapshot is available. ${reason}`
        : `AppData task list refresh failed; task rows use retained data that may be stale. ${reason}`;
    }
    default: {
      const exhaustive: never = taskList.status;
      return exhaustive;
    }
  }
}

/** "1 task", "2 tasks". */
export function taskCount(count: number): string {
  return `${count} ${count === 1 ? "task" : "tasks"}`;
}

/** A task's display name: its short title, its objective, or its id when both are blank. */
export function taskLabelOf(
  task: Pick<WsTask, "id" | "objective"> & { title?: string | null; contract?: Pick<TaskContract, "title"> | null },
): string {
  const display = taskDisplayTitle({ title: task.title ?? task.contract?.title, objective: task.objective });
  return display.trim() === "" ? task.id : display;
}

function approvalKind(approval: Approval): string {
  const kind = approval.action.kind;
  return kind.type === "delivery" ? kind.kind : kind.type;
}

/**
 * The next evidence a task needs, derived only from its state, its predecessors and its
 * pending approvals. It is the fallback text: the view refines it with `review.evidence`
 * for tasks that may hold a candidate (see `evidence.ts`). `approvals === null` means the
 * list is not loaded.
 */
export function requiredEvidence(
  task: { id: string; state: TaskState; dependencies: readonly string[] },
  byId: ReadonlyMap<string, { state: TaskState }>,
  approvals: readonly Approval[] | null,
): string {
  const pending = approvals ? pendingApprovals(approvals).filter((approval) => approval.action.task_id === task.id) : [];
  const first = pending[0];
  if (first) {
    return `Operator decision on ${approvalKind(first)} approval for candidate ${first.action.candidate_commit.slice(0, 8)}`;
  }
  const unloaded = approvals === null ? " (approval state not loaded)" : "";
  switch (task.state) {
    case "Created":
    case "Queued": {
      const unmet = task.dependencies.filter((dependency) => byId.get(dependency)?.state !== "Succeeded");
      return unmet.length > 0 ? `Predecessors to succeed: ${unmet.join(", ")}` : "None until dispatched";
    }
    case "Running":
      return `Candidate from the running attempt${unloaded}`;
    case "Waiting":
      return "A reply to the waiting worker";
    case "Verifying":
      return `Verification result${unloaded}`;
    case "Succeeded":
      return `None: task succeeded${unloaded}`;
    case "VerificationFailed":
      return "Repair or retry decision";
    case "Failed":
      return "Retry or investigation decision";
    case "Cancelled":
      return "None: task canceled";
  }
}

function workersOf(task: TaskRecord, sessions: readonly SessionEntry[] | null): WsWorker[] {
  const listed = sessions?.filter((entry) => entry.task_id === task.contract.id).map((entry) => entry.session);
  const own = listed && listed.length > 0 ? listed : task.sessions;
  return own.map((session) => ({ sessionId: session.id, adapter: session.adapter, state: session.state }));
}

/**
 * One task row. The D9 link supplies membership; a loaded AppData record, when present, is
 * fresher and supplies state, contract fields, workers and attempts.
 */
function wsTaskOf(
  base: WorkstreamTask,
  record: TaskRecord | undefined,
  sessions: readonly SessionEntry[] | null,
  approvals: readonly Approval[] | null,
  states: ReadonlyMap<string, { state: TaskState }>,
): WsTask {
  const state = record?.state ?? base.state;
  const dependencies = record?.contract.dependencies ?? base.dependencies;
  return {
    id: base.id,
    projectId: base.projectId,
    objectiveId: base.objectiveId,
    ...(record?.contract.title || base.title ? { title: record?.contract.title ?? base.title } : {}),
    objective: record?.contract.objective ?? base.objective,
    state,
    agent: record?.contract.agent ?? base.agent,
    dependencies,
    workers: record ? workersOf(record, sessions) : [],
    attempt:
      record?.attempts.reduce<number | null>(
        (latest, current) => (latest === null || current.attempt_number > latest ? current.attempt_number : latest),
        null,
      ) ?? null,
    requiredEvidence: requiredEvidence({ id: base.id, state, dependencies }, states, approvals),
    pendingDecision: pendingApprovals(approvals ?? []).some((approval) => approval.action.task_id === base.id),
    stalled: record?.stalled != null,
    openable: !isFixtureId(base.id),
    contract: record?.contract ?? null,
    permission: record ? taskPermissionLevel(record) : null,
  };
}

/** Pure derivation of the live model from the D9 workstreams and the AppData snapshots. */
export function deriveLiveGroups(
  workstreams: readonly Workstream[],
  tasks: readonly TaskRecord[] | null,
  sessions: readonly SessionEntry[] | null,
  approvals: readonly Approval[] | null,
): { groups: WsGroup[]; unlinked: WsTask[]; unlinkedKnown: boolean } {
  const records = new Map((tasks ?? []).map((task) => [task.contract.id, task]));
  const states = new Map<string, { state: TaskState }>(
    workstreams.flatMap((ws) => ws.tasks.map((task) => [task.id, { state: task.state }] as const)),
  );
  for (const [id, record] of records) states.set(id, { state: record.state });

  const groups = workstreams.map<WsGroup>((ws) => {
    const own = ws.tasks.map((task) => wsTaskOf(task, records.get(task.id), sessions, approvals, states));
    return {
      id: ws.id,
      title: ws.title,
      summary: ws.summary,
      state: ws.state,
      revision: ws.revision,
      projectIds: ws.projectIds,
      repositories: ws.repositories,
      tasks: own,
      counts: ws.counts,
      objectives: ws.objectives,
      unreadReason: ws.unreadReason ?? null,
      parentId: ws.parentId,
      activeChildren: ws.activeChildren,
      capHits: ws.capHits,
      coordination: ws.coordination,
    };
  });

  const unlinkedKnown = groups.every((group) => group.unreadReason === null);
  const linked = new Set(workstreams.flatMap((ws) => ws.tasks.map((task) => task.id)));
  const unlinked = (unlinkedKnown ? tasks ?? [] : [])
    .filter((record) => !linked.has(record.contract.id))
    .map((record) =>
      wsTaskOf(
        {
          id: record.contract.id,
          projectId: record.contract.project_id,
          objectiveId: null,
          objective: record.contract.objective,
          state: record.state,
          agent: record.contract.agent,
          dependencies: record.contract.dependencies,
        },
        record,
        sessions,
        approvals,
        states,
      ),
    );
  return { groups, unlinked, unlinkedKnown };
}

/** Maps the fixture D9 workstreams to the same shape. Placeholder tasks have no detail route. */
export function groupsFromSource(workstreams: readonly Workstream[]): WsGroup[] {
  const byId = new Map(workstreams.flatMap((ws) => ws.tasks.map((task) => [task.id, task] as const)));
  return workstreams.map<WsGroup>((ws) => ({
    id: ws.id,
    title: ws.title,
    summary: ws.summary,
    state: ws.state,
    revision: ws.revision,
    projectIds: ws.projectIds,
    repositories: ws.repositories,
    tasks: ws.tasks.map<WsTask>((task) => ({
      id: task.id,
      projectId: task.projectId,
      objectiveId: task.objectiveId,
      ...(task.title ? { title: task.title } : {}),
      objective: task.objective,
      state: task.state,
      agent: task.agent,
      dependencies: task.dependencies,
      workers: [],
      attempt: null,
      requiredEvidence: requiredEvidence(task, byId, []),
      pendingDecision: false,
      stalled: false,
      openable: false,
      contract: null,
      permission: null,
    })),
    counts: ws.counts,
    objectives: ws.objectives,
    unreadReason: null,
    parentId: ws.parentId,
    activeChildren: ws.activeChildren,
    capHits: ws.capHits,
    coordination: ws.coordination,
  }));
}

/** A registered repository holds the id and is not archived. */
export function isRegistered(id: string, registered: readonly ProjectRow[]): boolean {
  return registered.some((row) => row.id === id && row.archived !== true);
}

/** One declared repository, named by its folder. `removed` is true when the registered list no longer holds it, or holds it archived. */
export interface RepositoryRow {
  id: string;
  name: string;
  removed: boolean;
}

/**
 * The declared repositories in the daemon's order. `registered` is the loaded `projects.list`; null means it is not
 * loaded, so nothing is known to be removed.
 */
export function declaredRepositories(repositories: readonly string[], registered: readonly ProjectRow[] | null): RepositoryRow[] {
  return repositories.map((id) => ({
    id,
    name: basename(id),
    removed: registered !== null && !isRegistered(id, registered),
  }));
}

/** Known pool or tool container segments that hold temporary worktrees, never primary checkouts. */
const WORKTREE_CONTAINER_SEGMENTS = new Set([".treehouse", ".worktrees"]);
const WORKTREE_CONTAINER_PARENTS = new Set([".git", ".claude", "agent-orch"]);

/**
 * A linked worktree is not a repository to declare. The daemon confirms live worktrees with
 * `root_state: "linked_worktree"`; known pool paths also match so deleted slots (`root_state: "missing"`)
 * and older daemons that omit `root_state` stay excluded without hiding ordinary checkouts under a
 * generic `worktrees` folder.
 */
export function isWorktreeProject(row: Pick<ProjectRow, "id" | "root_state">): boolean {
  if (row.root_state === "linked_worktree") return true;
  const parents = row.id.replace(/[/\\]+$/, "").split(/[/\\]/).slice(0, -1).map((segment) => segment.toLowerCase());
  return parents.some(
    (segment, index) =>
      WORKTREE_CONTAINER_SEGMENTS.has(segment) ||
      (segment === "worktrees" && index > 0 && WORKTREE_CONTAINER_PARENTS.has(parents[index - 1]!)),
  );
}

/** The registered repositories a workstream can declare: not archived, and not a linked worktree. */
export function selectableRepositories(registered: readonly ProjectRow[]): ProjectRow[] {
  return registered.filter((row) => row.archived !== true && !isWorktreeProject(row));
}

/** The repositories whose path contains the query, ignoring case and surrounding spaces; a blank query keeps them all. */
export function filterRepositories(rows: readonly ProjectRow[], query: string): readonly ProjectRow[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") return rows;
  return rows.filter((row) => row.id.toLowerCase().includes(needle));
}

/** The registered repositories a workstream does not declare yet: the choices of its Add control. */
export function addableRepositories(repositories: readonly string[], registered: readonly ProjectRow[]): ProjectRow[] {
  return selectableRepositories(registered).filter((row) => !repositories.includes(row.id));
}

/** Repositories that linked tasks touch but the workstream does not declare, shown apart so they can be declared. */
export function touchedRepositories(group: Pick<WsGroup, "projectIds" | "repositories">): string[] {
  return group.projectIds.filter((id) => !group.repositories.includes(id));
}

/**
 * Where the repository list stands for the forms that offer it: `loading` before any read has finished, `failed` when
 * the first read failed, `stale` when a later read failed and the rows shown are from before it, and `ready` otherwise.
 */
export type RepositoryListState = "loading" | "failed" | "stale" | "ready";

export function repositoryListState(projects: Loadable<ProjectRow[]>): RepositoryListState {
  if (projects.status === "error") return projects.data === null ? "failed" : "stale";
  return projects.data === null ? "loading" : "ready";
}

/** Succeeded tasks out of all tasks, from the live task rows; null when the tasks could not be read. */
export function progressOf(group: Pick<WsGroup, "tasks" | "unreadReason">): { done: number; total: number } | null {
  if (group.unreadReason !== null) return null;
  return { done: group.tasks.filter((task) => task.state === "Succeeded").length, total: group.tasks.length };
}

/**
 * The status chip. "Needs attention" uses the signal behind the top bar's "N require attention":
 * a task of this workstream with a pending approval.
 */
export function workstreamStatus(group: Pick<WsGroup, "state" | "tasks" | "unreadReason">): { label: string; tone: Tone } {
  if (group.state === "archived") return { label: "Archived", tone: "neutral" };
  if (group.state === "suspended") return { label: "Suspended", tone: "warn" };
  if (group.unreadReason !== null) return { label: "Tasks unknown", tone: "neutral" };
  return group.tasks.some((task) => task.pendingDecision) ? { label: "Needs attention", tone: "warn" } : { label: "On track", tone: "ok" };
}

/*
 * Every consumer of D9 (this view and the Workspace target picker) reloads when a
 * workstream mutation lands, so none of them keeps showing the pre-mutation revision.
 */
let version = 0;
const listeners = new Set<() => void>();

export function reloadWorkstreams(): void {
  version += 1;
  for (const listener of listeners) listener();
}

export function useWorkstreamsVersion(): number {
  return useSyncExternalStore(
    (listener) => {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
    () => version,
  );
}

/**
 * Loads the workstream model for the Workstreams view. The mode is chosen by the
 * D9 source's provenance and never changes at runtime: a failed live load is shown as
 * such, never replaced by fixture data.
 */
export function useWorkstreamModel(): WsModel {
  const { data, surfaces } = useServices();
  const gate = useGate();
  const { tasks, sessions, approvals } = useStore(data);
  const source = surfaces.workstreams;
  const provenance = source.provenance;
  const fixture = provenance.kind === "fixture";
  const reloads = useWorkstreamsVersion();
  // The daemon emits no workstream events: re-read on a mutation or when the task set changes.
  const membership = tasks.data?.map((task) => task.contract.id).join("\n") ?? "-";
  const state = useSurface(() => source.workstreams(), `ws-model:${reloads}:${membership}`, provenance);

  // The last good live answer stays on screen, labeled stale, while the connection is down.
  const [kept, setKept] = useState<Workstream[] | null>(null);
  useEffect(() => {
    if (!fixture && state.status === "ok") setKept(state.data);
  }, [fixture, state]);

  const loaded =
    state.status === "ok" ? state.data : !fixture && (state.status === "loading" || !gate.connected) ? kept : null;
  const derived = useMemo(() => {
    if (!loaded) return null;
    return fixture
      ? { groups: groupsFromSource(loaded), unlinked: [] as WsTask[], unlinkedKnown: true }
      : deriveLiveGroups(loaded, tasks.data, sessions.data, approvals.data);
  }, [loaded, fixture, tasks.data, sessions.data, approvals.data]);

  if (derived) {
    return {
      status: "ready",
      mode: fixture ? "fixture" : "live",
      provenance,
      taskList: tasks,
      groups: derived.groups,
      unlinked: derived.unlinked,
      unlinkedKnown: derived.unlinkedKnown,
      stale: !fixture && !gate.connected,
    };
  }
  if (state.status === "loading" || state.status === "ok") return { status: "loading" };
  if (fixture || state.status === "unsupported") {
    return { status: state.status, reason: state.reason, provenance: state.provenance, observedAt: state.observedAt, ageMs: state.ageMs };
  }
  if (!gate.connected) {
    return gate.settling ? { status: "loading" } : { status: "offline", observedAt: state.observedAt, ageMs: state.ageMs };
  }
  return state.status === "unknown"
    ? { status: "unknown", reason: state.reason, provenance: state.provenance, observedAt: state.observedAt, ageMs: state.ageMs }
    : { status: "error", message: state.reason, observedAt: state.observedAt, ageMs: state.ageMs };
}
