/**
 * Live D11 adapter (M7-20): workspace activity from `queue.snapshot` (capability `queue`),
 * joined with `tasks.list` and `approvals.list`.
 * Updated: 2026-11-11 03:46:08 -0700 MST.
 *
 * Rules:
 * - Never imports fixtures. `queue.snapshot` is authoritative when supported. Only missing-feature
 *   errors fall back to `tasks.list` and `approvals.list`; other snapshot failures stay unavailable.
 * - The task-list fallback reports `Running`, `Verifying`, and `Queued` task states plus requested
 *   approvals. It cannot establish wait reasons, queue order, slot limits, or a pause state, so
 *   those remain unknown or unsupported. A task-list failure fails the fallback; approval failure
 *   degrades only attention.
 * - In the snapshot path, failed `tasks.list` or `approvals.list` reads degrade only their own
 *   part, named in `degraded`, and are never shown as empty. The two reads are not atomic: the pair
 *   is re-read when they disagree on `Running` or `Queued`, and the snapshot stays authoritative.
 * - Snapshot `slots.used` counts `running` only, so `Verifying` rows do not use a slot. Its limit
 *   is global; the per-project limit is named in the wait detail.
 * - `dispatchPaused` is unsupported because the daemon has no pause. The snapshot's
 *   `dispatch_blocked` is a restart gate, not a pause, and is reported as text only.
 * - `simulate*` calls reject: they exist for fixture adapters only. This adapter has no mutation.
 */
import type { DaemonApi } from "../../daemon/api";
import type { ConnectionManager } from "../../daemon/connection";
import { DaemonError, asDaemonError, isMissingFeature, presentError } from "../../daemon/errors";
import type { QueueQueuedEntry, QueueSnapshotWire } from "../../daemon/queue";
import { PLACEMENT_UNRECOGNISED, QUEUED_NEXT_STEP, UNRECOGNISED_NEXT_STEP, placementReasonLine } from "../../ui/cloudOverflowCopy";
import { taskDisplayTitle, type Approval, type TaskRecord } from "../../daemon/types";
import { measured, notOk, observation, okResult, unsupportedValue } from "./result";
import type {
  ActivitySnapshot,
  ActivitySource,
  AttentionItem,
  Measured,
  Observation,
  Provenance,
  QueueEntry,
  QueueWait,
  SurfaceResult,
  WaitingReason,
} from "./types";

const MAX_READ_ATTEMPTS = 3;
const OBJECTIVE_UNAVAILABLE = "Objective not available";
const AGENT_UNAVAILABLE = "agent not reported";

const daemonProvenance = (methods: readonly string[]): Provenance => ({ kind: "daemon", id: "D11", methods });
const PROVENANCE = daemonProvenance(["queue.snapshot", "tasks.list", "approvals.list"]);
const QUEUE_PROVENANCE = daemonProvenance(["queue.snapshot"]);
const TASK_LIST_PROVENANCE = daemonProvenance(["tasks.list", "approvals.list"]);
const EMPTY_PROVENANCE = daemonProvenance([]);

const fixtureOnly = (what: string) => new DaemonError("method-unavailable", `Simulated ${what} exists only for fixture data.`);

function approvalKind(approval: Approval): string {
  const kind = approval.action.kind;
  return kind.type === "delivery" ? kind.kind : kind.type;
}

function attentionOf(approvals: readonly Approval[], projects: ReadonlyMap<string, string>): AttentionItem[] {
  return approvals
    .filter((approval) => approval.state.state === "requested")
    .map<AttentionItem>((approval) => ({
      approvalId: approval.id,
      taskId: approval.action.task_id,
      projectId: projects.get(approval.action.task_id) ?? null,
      kind: approvalKind(approval),
      priority: "unknown",
    }));
}

function reasonOf(failed: DaemonError): string {
  return `${presentError(failed).reason} (${failed.kind}: ${failed.message})`;
}

function failure<T>(error: unknown, provenance: Provenance, now: () => number): SurfaceResult<T> {
  const failed = asDaemonError(error);
  const reason = reasonOf(failed);
  return notOk(provenance, isMissingFeature(failed) ? "unsupported" : "unavailable", reason, observation(now()));
}

/** A failed read retained when the remaining data can still form a partial snapshot. */
type Part<T> = { ok: true; value: T } | { ok: false; reason: string };

type Reading =
  | {
      source: "queue.snapshot";
      snapshot: QueueSnapshotWire;
      tasks: Part<TaskRecord[]>;
      approvals: Part<Approval[]>;
    }
  | { source: "tasks.list"; tasks: TaskRecord[]; approvals: Part<Approval[]> };
type ReadResult = Reading | { source: "failure"; error: unknown; provenance: Provenance };

function settle<T>(result: PromiseSettledResult<T>): Part<T> {
  return result.status === "fulfilled"
    ? { ok: true, value: result.value }
    : { ok: false, reason: reasonOf(asDaemonError(result.reason)) };
}

function agree(snapshot: QueueSnapshotWire, tasks: readonly TaskRecord[]): boolean {
  const running = new Set(snapshot.running.map((entry) => entry.task_id));
  const queued = new Set(snapshot.queued.map((entry) => entry.task_id));
  return tasks.every((task) => {
    const id = task.contract.id;
    return running.has(id) === (task.state === "Running") && queued.has(id) === (task.state === "Queued");
  });
}

async function read(connection: ConnectionManager): Promise<ReadResult> {
  let api: DaemonApi;
  try {
    api = connection.api();
  } catch (error) {
    return { source: "failure", error, provenance: EMPTY_PROVENANCE };
  }

  let reading: Extract<Reading, { source: "queue.snapshot" }> | null = null;
  for (let attempt = 0; attempt < MAX_READ_ATTEMPTS; attempt++) {
    let snapshot: QueueSnapshotWire;
    try {
      snapshot = await api.queueSnapshot();
    } catch (error) {
      if (!isMissingFeature(asDaemonError(error))) {
        return { source: "failure", error, provenance: QUEUE_PROVENANCE };
      }
      const [tasks, approvals] = await Promise.allSettled([api.tasksList(), api.approvalsList()]);
      if (tasks.status === "rejected") {
        return { source: "failure", error: tasks.reason, provenance: TASK_LIST_PROVENANCE };
      }
      return { source: "tasks.list", tasks: tasks.value, approvals: settle(approvals) };
    }

    const [tasks, approvals] = await Promise.allSettled([api.tasksList(), api.approvalsList()]);
    reading = { source: "queue.snapshot", snapshot, tasks: settle(tasks), approvals: settle(approvals) };
    // Without a task list there is nothing to compare, and a re-read would not repair it.
    if (!reading.tasks.ok || agree(snapshot, reading.tasks.value)) break;
  }
  return reading!;
}

const LOAD_METER_NAME: Record<string, string> = { cpu: "CPU", memory: "memory", disk: "disk" };
const LOAD_RESOURCE: Record<string, string> = { cpu: "CPU capacity", memory: "free memory", disk: "disk space" };
const CHECK_DISPATCH = "If the task stays queued, check the daemon log for scheduler or launch errors. Check the selected agent's CLI sign-in and provider usage limits; queue status does not establish whether quota is exhausted.";
const WAIT_FOR_LOAD = "Reduce machine load or wait for capacity to recover. The daemon checks again automatically; do not resubmit the task.";

function waitingOf(entry: QueueQueuedEntry, snapshot: QueueSnapshotWire): QueueWait {
  // A placed entry runs on the cloud: its queue wait reason does not describe it, so the cloud reason is the wait.
  if (entry.placement.kind === "cloud") {
    const line = placementReasonLine(entry.placement.reason, "queued");
    return { reason: "capacity", summary: line, detail: line, nextStep: QUEUED_NEXT_STEP };
  }
  if (entry.placement.kind === "unrecognised") {
    return { reason: "unknown", summary: PLACEMENT_UNRECOGNISED, detail: PLACEMENT_UNRECOGNISED, nextStep: UNRECOGNISED_NEXT_STEP };
  }
  const on = entry.waiting_on;
  const wait = (reason: WaitingReason, summary: string, detail: string, nextStep: string): QueueWait => ({
    reason,
    summary,
    detail,
    nextStep,
  });
  switch (entry.waiting_reason) {
    case "dependency":
      return wait("dependency", on ? `Waiting for ${on}` : "Waiting for a dependency",
        on ? `Waiting for ${on}.` : "Waiting for a dependency.",
        "Check the dependency task's status. This task can start only after its dependencies succeed.");
    case "global_cap":
      return wait("capacity", `All ${snapshot.limits.max_concurrent_workers} worker slots in use`,
        `All ${snapshot.limits.max_concurrent_workers} worker slots are in use.`,
        "Wait for a running task to finish, or review worker limits in Settings. The daemon checks again automatically.");
    case "project_cap":
      return wait("capacity", "Repository worker limit reached",
        `This repository already runs ${snapshot.limits.max_workers_per_project} workers, its per-repository limit.`,
        "Wait for a task in this repository to finish, or review the per-repository worker limit in Settings.");
    case "load": {
      const { load } = entry;
      if (!load) return wait("capacity", "Waiting for machine capacity", "Waiting for machine capacity.", WAIT_FOR_LOAD);
      const held = `Waiting for machine capacity: ${LOAD_METER_NAME[load.meter] ?? load.meter} ${load.mean_percent} percent, limit ${load.limit_percent}.`;
      return wait("capacity",
        `Waiting for ${LOAD_RESOURCE[load.meter] ?? `${load.meter} capacity`} (${load.mean_percent}% used)`,
        `${held} New launches wait for a rolling average of ${load.reopen_percent} percent or lower.`,
        load.meter === "disk"
          ? "Free disk space on the machine running the daemon. The daemon checks again automatically; do not resubmit the task."
          : WAIT_FOR_LOAD);
    }
    case "approval":
      return entry.waiting_detail === "project_not_registered"
        ? wait("approval", "Repository not registered", "The repository is not registered.", "Register the repository before this task can start.")
        : wait("approval", "Start authorization withheld", "Start authorization is withheld.",
          "Check pending decisions in Review & Decisions and the repository's start authorization.");
    case "decision":
      return wait("approval", "Waiting for your decision", "This task has an open question for you.",
        "Answer or defer it under Needs your decision in Review & Decisions.");
    case "other":
      switch (entry.waiting_detail) {
        case "worktree_owned":
          return wait("unknown", on ? `Worktree in use by ${on}` : "Shared worktree in use",
            on ? `Waiting for ${on} to release the shared worktree.` : "Waiting for a shared worktree to be released.",
            "Check the task using this worktree and wait for it to finish. Do not delete an active task's worktree.");
        case "workstream_suspended":
          return wait("paused", "Workstream suspended", "This task's workstream is suspended.",
            "Make the workstream active in Workstreams when you want this task to start.");
        case "dispatch_pending":
          return wait("unknown", "No blocker reported",
            "The scheduler reports no blocker, but an agent launch is not confirmed.", CHECK_DISPATCH);
        case "dispatch_blocked":
          return wait("unknown", "Restart gate blocking launches", "The daemon's restart gate is blocking all launches.",
            "Check the daemon log for recovery_gate_blocked and resolve the reported recovery issue. The daemon checks again automatically; do not resubmit the task.");
        case "work_paused":
          return wait("paused", "Work paused", "Work assignment is paused by the user.",
            "Resume dispatch from the top bar when you are ready for agents to start queued tasks.");
        case "battery_low":
          return wait("paused", "Paused: battery low",
            "The automatic low-battery pause holds new dispatch while the battery is below the threshold you set.",
            "It lifts when the battery recovers or the machine is plugged in. Turn the threshold off under Settings > Limits to stop the pause.");
        case "not_queued":
          return wait("unknown", "No longer queued", "The daemon no longer lists this task as queued.",
            "Refresh task status to see its current state.");
        default:
          return wait("unknown", "No reason reported", "The daemon reports no further reason.", CHECK_DISPATCH);
      }
    default:
      return wait("unknown", "Unrecognized wait reason",
        `The daemon reported a wait reason this app does not recognize: ${entry.waiting_reason}.`, CHECK_DISPATCH);
  }
}

function snapshotOf(reading: Reading, at: Observation): ActivitySnapshot {
  if (reading.source === "tasks.list") return taskListSnapshotOf(reading);
  const { snapshot } = reading;
  const tasks = reading.tasks.ok ? reading.tasks.value : [];
  const approvals = reading.approvals.ok ? reading.approvals.value : [];
  const byId = new Map(tasks.map((task) => [task.contract.id, task]));
  const projects = new Map(tasks.map((task) => [task.contract.id, task.contract.project_id]));

  const running: QueueEntry[] = snapshot.running.map((entry) => {
    const task = byId.get(entry.task_id);
    const cloudRunId = task?.cloud_run?.run_id;
    return {
      taskId: entry.task_id,
      projectId: entry.project_id,
      objective: task ? taskDisplayTitle(task.contract) : OBJECTIVE_UNAVAILABLE,
      agent: entry.agent,
      state: "Running",
      waiting: null,
      ...(entry.stalled ? { stalled: { forMs: entry.stalled.for_ms } } : {}),
      placement: entry.placement,
      forceStopAvailable: entry.placement.kind === "cloud"
        ? typeof cloudRunId === "string" && cloudRunId.length > 0
        : entry.placement.kind === "local" && entry.placementReported === true,
    };
  });
  // Verifying tasks hold no slot, so the snapshot omits them; they are still active work.
  for (const task of tasks) {
    if (task.state !== "Verifying") continue;
    running.push({
      taskId: task.contract.id,
      projectId: task.contract.project_id,
      objective: taskDisplayTitle(task.contract),
      agent: task.contract.agent,
      state: "Verifying",
      waiting: null,
    });
  }
  const queued: QueueEntry[] = snapshot.queued.map((entry) => {
    const task = byId.get(entry.task_id);
    return {
      taskId: entry.task_id,
      projectId: entry.project_id,
      objective: task ? taskDisplayTitle(task.contract) : OBJECTIVE_UNAVAILABLE,
      agent: task?.contract.agent ?? AGENT_UNAVAILABLE,
      state: "Queued",
      waiting: waitingOf(entry, snapshot),
      placement: entry.placement,
    };
  });

  const attention = attentionOf(approvals, projects);

  const next = snapshot.queued.find((entry) => entry.position === 1);
  let upNext: Measured<string>;
  if (snapshot.dispatch_blocked) {
    upNext = { status: "unknown", reason: "The daemon's restart gate is blocking all launches." };
  } else if (next) {
    upNext = measured(next.task_id, at);
  } else {
    upNext = { status: "unknown", reason: "No queued task has a dispatch position." };
  }

  return {
    running,
    queued,
    attention,
    slots: measured({ used: snapshot.running.filter((entry) => entry.placement.kind === "local").length, limit: snapshot.limits.max_concurrent_workers }, at),
    upNext,
    dispatchPaused: unsupportedValue(
      snapshot.dispatch_blocked
        ? "The daemon has no pause contract. Its restart gate is blocking all launches, which is not a pause you can set."
        : "The daemon has no dispatch pause contract.",
    ),
    ...(reading.tasks.ok && reading.approvals.ok
      ? {}
      : {
          degraded: {
            ...(reading.tasks.ok ? {} : { tasks: reading.tasks.reason }),
            ...(reading.approvals.ok ? {} : { approvals: reading.approvals.reason }),
          },
        }),
    ...(snapshot.cloud
      ? {
          cloud: {
            running: snapshot.cloud.running,
            queued: snapshot.cloud.queued,
            maxConcurrentRuns: snapshot.cloud.max_concurrent_runs ?? null,
            waitReason: snapshot.cloud.wait_reason ?? null,
          },
        }
      : {}),
  };
}

function taskListSnapshotOf(reading: Extract<Reading, { source: "tasks.list" }>): ActivitySnapshot {
  const projects = new Map(reading.tasks.map((task) => [task.contract.id, task.contract.project_id]));
  const running: QueueEntry[] = reading.tasks
    .filter((task) => task.state === "Running" || task.state === "Verifying")
    .map((task): QueueEntry => ({
      taskId: task.contract.id,
      projectId: task.contract.project_id,
      objective: taskDisplayTitle(task.contract),
      agent: task.contract.agent,
      state: task.state,
      waiting: null,
    }));
  const queued: QueueEntry[] = reading.tasks
    .filter((task) => task.state === "Queued")
    .map((task): QueueEntry => ({
      taskId: task.contract.id,
      projectId: task.contract.project_id,
      objective: taskDisplayTitle(task.contract),
      agent: task.contract.agent,
      state: "Queued",
      waiting: {
        reason: "unknown",
        summary: "Wait reason unavailable",
        detail: "Queue order and wait reason are unavailable without queue.snapshot.",
        nextStep: `Update the daemon to a version that supports queue diagnostics. ${CHECK_DISPATCH}`,
      },
    }));

  return {
    running,
    queued,
    attention: attentionOf(reading.approvals.ok ? reading.approvals.value : [], projects),
    slots: unsupportedValue("Scheduler slot limits are unavailable without queue.snapshot."),
    upNext: { status: "unknown", reason: "Dispatch order is unavailable without queue.snapshot." },
    dispatchPaused: unsupportedValue("The daemon has no dispatch pause contract."),
    ...(reading.approvals.ok ? {} : { degraded: { approvals: reading.approvals.reason } }),
  };
}

async function readActivity(connection: ConnectionManager, now: () => number): Promise<SurfaceResult<ActivitySnapshot>> {
  let provenance = EMPTY_PROVENANCE;
  try {
    const reading = await read(connection);
    if (reading.source === "failure") return failure(reading.error, reading.provenance, now);
    provenance = reading.source === "tasks.list" ? TASK_LIST_PROVENANCE : PROVENANCE;
    const at = observation(now());
    return okResult(provenance, snapshotOf(reading, at), at);
  } catch (error) {
    return failure(error, provenance, now);
  }
}

export function createDerivedActivity(connection: ConnectionManager, now: () => number): ActivitySource {
  // Simultaneous callers share one read; a call arriving later mid-flight queues one trailing read so state changes are not missed.
  let inFlight: { promise: Promise<SurfaceResult<ActivitySnapshot>>; startedAt: number } | null = null;
  let trailing: Promise<SurfaceResult<ActivitySnapshot>> | null = null;
  const runRead = (): Promise<SurfaceResult<ActivitySnapshot>> => {
    const entry = {
      startedAt: now(),
      promise: readActivity(connection, now).finally(() => {
        if (inFlight === entry) inFlight = null;
      }),
    };
    inFlight = entry;
    return entry.promise;
  };
  return {
    provenance: PROVENANCE,
    activity() {
      if (!inFlight) return runRead();
      if (now() - inFlight.startedAt < 50) return inFlight.promise;
      trailing ??= inFlight.promise.then(
        () => {
          trailing = null;
          return runRead();
        },
        () => {
          trailing = null;
          return runRead();
        },
      );
      return trailing;
    },
    simulatePauseDispatch: () => Promise.reject(fixtureOnly("pause of dispatch")),
    simulateStop: () => Promise.reject(fixtureOnly("stop")),
    simulateForceStop: () => Promise.reject(fixtureOnly("force stop")),
  };
}
