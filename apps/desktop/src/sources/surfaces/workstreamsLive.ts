/**
 * Live D9 adapter (M7-23): `workstreams.list` and `workstreams.get` joined with `tasks.list`,
 * plus the real `workstreams.*` mutations.
 *
 * Rules (shared with `derived.ts`, which wires this in):
 * - Never imports fixtures. A failed read is `unavailable` or `unsupported` with daemon
 *   provenance; it is never answered with fixture data or a project-grouped stand-in.
 * - Daemon shapes are mapped, not hidden: any number of objectives, gate states
 *   pending/verified/failed with evidence task ids, workstream state and revision.
 * - Every mutation refuses `fixture:` ids before a request and carries an idempotency key that
 *   is reused only while the previous outcome is unknown. Writes pass the revision the caller read.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { isFixtureLikeId } from "./fixtureIds";
import { DaemonError, asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type {
  ObjectiveWire,
  TaskRecord,
  WorkstreamDetailWire,
  WorkstreamListItemWire,
  WorkstreamPlanEditWire,
} from "../../daemon/types";
import { mapCoordinator } from "./conversationLive";
import { countStates, measured, observation, unsupportedValue } from "./result";
import type {
  Provenance,
  SurfaceResult,
  Workstream,
  WorkstreamMutation,
  WorkstreamObjective,
  WorkstreamPlanEdit,
  WorkstreamSource,
} from "./types";

type Guarded = <T>(provenance: Provenance, now: () => number, read: () => Promise<T>) => Promise<SurfaceResult<T>>;

/** Shown for a linked task that `tasks.list` did not return; the daemon's own fields are kept. */
const UNJOINED_AGENT = "unknown";

function objectiveOf(wire: ObjectiveWire): WorkstreamObjective {
  return {
    id: wire.id,
    title: wire.title,
    description: wire.description,
    revision: wire.revision,
    gates: wire.gates.map((gate) => ({
      id: gate.id,
      label: gate.description,
      state: gate.state,
      evidenceTaskId: gate.evidence_task_id,
    })),
  };
}

function workstreamOf(summary: WorkstreamListItemWire, detail: WorkstreamDetailWire, tasks: Map<string, TaskRecord>, nowMs: number): Workstream {
  const observed = observation(nowMs);
  const parentId = detail.workstream.parent_id ?? summary.parent_id ?? null;
  const joined = detail.tasks.map((link) => {
    const record = tasks.get(link.task_id);
    const correlationIds = (record?.attempts ?? []).flatMap((attempt) => (attempt.correlation_id ? [attempt.correlation_id] : []));
    return {
      id: link.task_id,
      projectId: link.project_id,
      objectiveId: link.objective_id,
      ...(record?.contract.title ? { title: record.contract.title } : {}),
      objective: record?.contract.objective ?? "",
      state: record?.state ?? link.task_state,
      agent: record?.contract.agent ?? UNJOINED_AGENT,
      dependencies: record?.contract.dependencies ?? [],
      ...(correlationIds.length > 0 ? { correlationIds } : {}),
    };
  });
  return {
    id: summary.id,
    title: detail.workstream.title,
    summary: detail.workstream.summary,
    state: detail.workstream.state,
    revision: detail.workstream.revision,
    projectIds: detail.project_ids,
    repositories: detail.workstream.repositories ?? [],
    tasks: joined,
    counts: measured(countStates(joined.map((task) => task.state)), observed),
    objectives: measured(detail.objectives.map(objectiveOf), observed),
    parentId,
    activeChildren: summary.active_children ?? detail.active_children ?? null,
    capHits: detail.cap_hits
      ? measured(
          { depth: detail.cap_hits.depth, breadth: detail.cap_hits.breadth, lastHitAtMs: detail.cap_hits.last_hit_at_ms },
          observed,
        )
      : unsupportedValue("This daemon does not report sub-workstream cap hits."),
    coordination:
      parentId === null && detail.workstream.state !== "archived"
        ? null
        : detail.coordinator
          ? measured(mapCoordinator(detail.coordinator), observed)
          : unsupportedValue("This daemon did not report this workstream's requests and reports."),
  };
}

/** Errors the daemon answered with for one record; any other failure means the whole read is untrustworthy. */
const PER_RECORD_FAILURES: ReadonlySet<string> = new Set(["not-found", "internal", "result-too-large"]);

/** A listed workstream whose detail read failed: its tasks and objectives are unknown, not empty. */
function unreadWorkstream(summary: WorkstreamListItemWire, error: DaemonError): Workstream {
  const reason = `Details could not be read (${error.kind}: ${error.message}).`;
  return {
    id: summary.id,
    title: summary.title,
    summary: summary.summary,
    state: summary.state,
    revision: summary.revision,
    projectIds: [],
    repositories: summary.repositories ?? [],
    tasks: [],
    counts: { status: "unknown", reason },
    objectives: { status: "unknown", reason },
    parentId: summary.parent_id ?? null,
    activeChildren: summary.active_children ?? null,
    capHits: { status: "unknown", reason },
    coordination: summary.parent_id || summary.state === "archived" ? { status: "unknown", reason } : null,
    unreadReason: reason,
  };
}

export function createLiveWorkstreams(
  connection: ConnectionManager,
  now: () => number,
  keys: IdempotencyTracker,
  guarded: Guarded,
  provenance: Provenance,
): Pick<
  WorkstreamSource,
  | "workstreams"
  | "create"
  | "update"
  | "prioritize"
  | "addObjective"
  | "reviseObjective"
  | "setGate"
  | "linkTask"
  | "unlinkTask"
  | "addRepository"
  | "removeRepository"
  | "addTask"
  | "splitTask"
  | "combineTasks"
  | "removeTask"
  | "reassignTask"
  | "setTaskPolicy"
> {
  const receipt = (id: string, revision: number | null): WorkstreamMutation => ({
    id,
    revision,
    at: new Date(now()).toISOString(),
  });
  const planEdit = (edit: WorkstreamPlanEditWire): WorkstreamPlanEdit => ({
    ...receipt(edit.created[0] ?? "", null),
    created: edit.created,
    replaced: edit.replaced,
  });

  async function mutate<T>(
    scope: string,
    fingerprint: unknown,
    ids: readonly (string | undefined)[],
    send: (key: string) => Promise<T>,
  ): Promise<T> {
    if (ids.some((id) => id !== undefined && isFixtureLikeId(id))) {
      throw new DaemonError("invalid-params", "Fixture ids are never sent to the daemon.");
    }
    const key = keys.keyFor(scope, JSON.stringify(fingerprint));
    inFlight = null;
    try {
      const result = await send(key);
      keys.settle(scope, null);
      return result;
    } catch (error) {
      keys.settle(scope, asDaemonError(error));
      throw error;
    } finally {
      inFlight = null;
    }
  }

  // Simultaneous callers share one read; a call arriving after a mutation or later mid-flight queues one trailing read.
  let inFlight: { promise: Promise<SurfaceResult<Workstream[]>>; startedAt: number } | null = null;
  let trailing: Promise<SurfaceResult<Workstream[]>> | null = null;
  const runRead = (): Promise<SurfaceResult<Workstream[]>> => {
    const entry = {
      startedAt: now(),
      promise: guarded(provenance, now, async () => {
        const api = connection.api();
        const list = await api.workstreamsList();
        const details = await Promise.allSettled(list.map((item) => api.workstreamsGet(item.id)));
        // A connection-level failure, or every detail failing, fails the read; one bad record does not.
        for (const detail of details) {
          if (detail.status === "rejected" && !PER_RECORD_FAILURES.has(asDaemonError(detail.reason).kind)) throw detail.reason;
        }
        if (details.length > 0 && details.every((detail) => detail.status === "rejected")) {
          throw (details[0] as PromiseRejectedResult).reason;
        }
        // Tasks are read after the links so a linked task is never newer than the snapshot of it.
        const tasks = new Map((await api.tasksList()).map((task) => [task.contract.id, task]));
        const nowMs = now();
        return list.map((item, index) => {
          const detail = details[index]!;
          return detail.status === "fulfilled"
            ? workstreamOf(item, detail.value, tasks, nowMs)
            : unreadWorkstream(item, asDaemonError(detail.reason));
        });
      }).finally(() => {
        if (inFlight === entry) inFlight = null;
      }),
    };
    inFlight = entry;
    return entry.promise;
  };
  return {
    workstreams: () => {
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

    create: (title, summary, repositories) =>
      mutate("ws:create", [title, summary, repositories], [...(repositories ?? [])], async (key) => {
        const created = await connection.api().workstreamsCreate(title, summary, key, repositories);
        return receipt(created.id, created.revision);
      }),

    update: (target, change) =>
      mutate("ws:update:" + target.id, [target.revision, change], [target.id], async (key) => {
        const updated = await connection.api().workstreamsUpdate(
          { workstream_id: target.id, expected_revision: target.revision, ...change },
          key,
        );
        return receipt(updated.id, updated.revision);
      }),

    prioritize: (workstreamId) =>
      mutate("ws:prioritize:" + workstreamId, null, [workstreamId], async (key) => {
        const moved = await connection.api().workstreamsPrioritize(workstreamId, key);
        return receipt(moved.id, moved.revision);
      }),

    addObjective: (workstreamId, objective) =>
      mutate("ws:add-objective:" + workstreamId, objective, [workstreamId], async (key) => {
        const added = await connection.api().workstreamsAddObjective(
          workstreamId,
          {
            title: objective.title,
            ...(objective.description === undefined ? {} : { description: objective.description }),
            ...(objective.gates === undefined ? {} : { gates: objective.gates.map((description) => ({ description })) }),
          },
          key,
        );
        return receipt(added.id, added.revision);
      }),

    reviseObjective: (target, change) =>
      mutate("ws:revise-objective:" + target.id, [target.revision, change], [target.id], async (key) => {
        const revised = await connection.api().workstreamsReviseObjective(
          {
            objective_id: target.id,
            expected_revision: target.revision,
            ...(change.title === undefined ? {} : { title: change.title }),
            ...(change.description === undefined ? {} : { description: change.description }),
            ...(change.addGates === undefined ? {} : { add_gates: change.addGates.map((description) => ({ description })) }),
          },
          key,
        );
        return receipt(revised.id, revised.revision);
      }),

    setGate: (target, gateId, state, evidenceTaskId) =>
      mutate(
        `ws:set-gate:${target.id}:${gateId}`,
        [target.revision, state, evidenceTaskId],
        [target.id, gateId, evidenceTaskId],
        async (key) => {
          const gated = await connection.api().workstreamsSetGate(
            {
              objective_id: target.id,
              expected_revision: target.revision,
              gate_id: gateId,
              state,
              ...(evidenceTaskId === undefined ? {} : { evidence_task_id: evidenceTaskId }),
            },
            key,
          );
          return receipt(gated.id, gated.revision);
        },
      ),

    linkTask: (workstreamId, taskId, objectiveId) =>
      mutate(`ws:link:${workstreamId}:${taskId}`, objectiveId ?? null, [workstreamId, taskId, objectiveId], async (key) => {
        const link = await connection.api().workstreamsLinkTask(workstreamId, taskId, objectiveId, key);
        return receipt(link.task_id, null);
      }),

    unlinkTask: (workstreamId, taskId) =>
      mutate(`ws:unlink:${workstreamId}:${taskId}`, null, [workstreamId, taskId], async (key) => {
        const unlinked = await connection.api().workstreamsUnlinkTask(workstreamId, taskId, key);
        // The daemon answers ok with removed=false when nothing was linked; that is not a removal.
        if (!unlinked.removed) throw new DaemonError("not-found", "The task is not linked to this workstream.");
        return receipt(taskId, null);
      }),

    addRepository: (target, projectId) =>
      mutate(`ws:repository:add:${target.id}`, [target.revision, projectId], [target.id, projectId], async (key) => {
        const updated = await connection.api().workstreamsAddRepository(
          { workstream_id: target.id, project_id: projectId, expected_revision: target.revision },
          key,
        );
        return receipt(updated.id, updated.revision);
      }),

    removeRepository: (target, projectId) =>
      mutate(`ws:repository:remove:${target.id}`, [target.revision, projectId], [target.id, projectId], async (key) => {
        const updated = await connection.api().workstreamsRemoveRepository(
          { workstream_id: target.id, project_id: projectId, expected_revision: target.revision },
          key,
        );
        return receipt(updated.id, updated.revision);
      }),

    addTask: (workstreamId, task) =>
      mutate(`ws:add-task:${workstreamId}`, task, [workstreamId, task.projectId, task.objectiveId], async (key) =>
        planEdit(
          await connection.api().workstreamsAddTask(
            workstreamId,
            task.objectiveId,
            {
              project_id: task.projectId,
              parent_id: null,
              objective: task.objective,
              kind: task.kind,
              profile: "standard",
              ...(task.agent === "" ? {} : { agent: task.agent }),
              dependencies: [],
              ...(task.kind === "Investigate" ? { verification: "None", delivery: "ReportOnly" } : {}),
              execution_target: "local",
              autonomy: "ApprovalRequired",
              max_retries: 1,
              max_repairs: 1,
            },
            key,
          ),
        ),
      ),

    splitTask: (workstreamId, taskId, objectives) =>
      mutate(`ws:split:${workstreamId}:${taskId}`, objectives, [workstreamId, taskId], async (key) =>
        planEdit(await connection.api().workstreamsSplitTask(workstreamId, taskId, objectives, key)),
      ),

    combineTasks: (workstreamId, taskIds, objective) =>
      mutate(`ws:combine:${workstreamId}`, [taskIds, objective], [workstreamId, ...taskIds], async (key) =>
        planEdit(await connection.api().workstreamsCombineTasks(workstreamId, taskIds, objective, key)),
      ),

    removeTask: (workstreamId, taskId) =>
      mutate(`ws:remove:${workstreamId}:${taskId}`, null, [workstreamId, taskId], async (key) => {
        const removed = await connection.api().workstreamsRemoveTask(workstreamId, taskId, key);
        if (!removed.removed) throw new DaemonError("not-found", "The task is not linked to this workstream.");
        return { ...receipt(removed.task_id, null), cancelled: removed.cancelled };
      }),

    reassignTask: (workstreamId, taskId, agent) =>
      mutate(`ws:reassign:${workstreamId}:${taskId}`, agent, [workstreamId, taskId], async (key) =>
        planEdit(await connection.api().workstreamsReassignTask(workstreamId, taskId, agent, undefined, key)),
      ),

    setTaskPolicy: (workstreamId, taskId, policy) =>
      mutate(`ws:policy:${workstreamId}:${taskId}`, policy, [workstreamId, taskId], async (key) =>
        planEdit(
          await connection.api().workstreamsSetTaskPolicy(
            workstreamId,
            taskId,
            {
              permission: policy.permission,
              autonomy: policy.autonomy,
              delivery: policy.delivery,
              max_retries: policy.maxRetries,
              max_repairs: policy.maxRepairs,
            },
            key,
          ),
        ),
      ),
  };
}
