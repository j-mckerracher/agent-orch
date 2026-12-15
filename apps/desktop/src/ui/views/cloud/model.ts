import { taskDisplayTitle, type Approval, type TaskRecord } from "../../../daemon/types";
import type { CloudRunEntry } from "../../cloudRuns";
import { basename, isCloudTask, taskStateLabel, TERMINAL_STATES } from "../../format";
import { isTerminalRunState, statusDelayed, type CloudObservation } from "./useCloudStatus";

export interface CloudRow {
  key: string;
  task: TaskRecord | null;
  approval: Approval | null;
  title: string;
  repository: string | null;
  runId: string | null;
  rememberedState: string | null;
}

const QUEUED_RUN_STATES: readonly string[] = ["queued", "awaiting_upload", "dispatching", "starting"];

export function cloudRows(tasks: readonly TaskRecord[], runs: readonly CloudRunEntry[], approvals: readonly Approval[]): CloudRow[] {
  const byRun = new Map(runs.map((run) => [run.runId, run]));
  const byTask = new Map<string, CloudRunEntry>();
  for (const run of runs) {
    if (run.taskId && !byTask.has(run.taskId)) byTask.set(run.taskId, run);
  }
  const requested = new Map<string, Approval>();
  for (const approval of approvals) {
    if (approval.state.state === "requested") requested.set(approval.action.task_id, approval);
  }
  const rows: CloudRow[] = [];
  const included = new Set<string>();
  for (const task of tasks) {
    const { id, project_id: projectId } = task.contract;
    const submitted = byTask.get(id);
    if (!isCloudTask(task) && !submitted) continue;
    const runId = task.cloud_run?.run_id ?? submitted?.runId ?? null;
    if (runId && included.has(runId)) continue;
    if (runId) included.add(runId);
    rows.push({
      key: `task:${id}`,
      task,
      approval: requested.get(id) ?? null,
      title: taskDisplayTitle(task.contract),
      repository: basename(projectId),
      runId,
      rememberedState: runId === null ? null : (byRun.get(runId)?.state ?? null),
    });
  }
  for (const { runId, state } of runs) {
    if (included.has(runId)) continue;
    rows.push({ key: `run:${runId}`, runId, title: runId, repository: null, task: null, approval: null, rememberedState: state });
  }
  return rows;
}

export type CloudGroup = "flight" | "inbox" | "recent";

export interface VisibleCloudRow extends CloudRow {
  observation: CloudObservation | undefined;
  state: string | null;
  queuedTask: boolean;
}

export function cloudInventory(
  rows: readonly CloudRow[],
  observations: ReadonlyMap<string, CloudObservation>,
  connected: boolean,
) {
  const groups: Record<CloudGroup, VisibleCloudRow[]> = { flight: [], inbox: [], recent: [] };
  let running = 0;
  let queued = 0;
  let unknown = 0;
  let delayed = 0;
  for (const row of rows) {
    const observation = row.runId === null ? undefined : observations.get(row.runId);
    const noCloudAnswer = row.task?.cloud_run?.outcome_unknown === true;
    const unknownState = !connected || statusDelayed(observation);
    const state = unknownState ? null : (observation?.view?.state ?? (noCloudAnswer ? null : row.rememberedState));
    const queuedTask = row.runId === null && !noCloudAnswer && (row.task?.state === "Created" || row.task?.state === "Queued");
    const item = { ...row, observation, state, queuedTask };
    // Inbox is the approval subset of work still in flight, even after the remote worker finishes.
    if (row.approval) groups.inbox.push(item);
    const lastRemoteState = observation?.view?.state ?? row.rememberedState;
    const terminal = lastRemoteState !== null && isTerminalRunState(lastRemoteState);
    const activeRemote = lastRemoteState !== null && !terminal;
    const activeTask = row.task !== null && !TERMINAL_STATES.has(row.task.state);
    if (activeRemote || activeTask || row.approval || (!row.task && !terminal) || (noCloudAnswer && state === null)) {
      groups.flight.push(item);
      if (state === "running") running += 1;
      if (queuedTask || (state !== null && QUEUED_RUN_STATES.includes(state))) queued += 1;
      if (state === null && !queuedTask) unknown += 1;
    } else {
      groups.recent.push(item);
    }
    if (row.runId !== null && statusDelayed(observation)) delayed += 1;
  }
  groups.recent.sort((a, b) => {
    const at = a.observation?.view?.lastSeenAt;
    const bt = b.observation?.view?.lastSeenAt;
    return (bt ? Date.parse(bt) : 0) - (at ? Date.parse(at) : 0);
  });
  return { groups, running, queued, unknown, delayed };
}

export function taskLabels(row: VisibleCloudRow): { task: string; verification: string } {
  const { task, approval } = row;
  if (!task) return { task: "Task unavailable", verification: "Evidence unavailable" };
  let verification = "Evidence unavailable";
  if (task.state === "Verifying") verification = "Verifying";
  if (task.state === "VerificationFailed") verification = "Verification failed";
  if (task.state === "Succeeded") {
    for (let index = task.events.length - 1; index >= 0; index--) {
      const event = task.events[index];
      if (event === "VerificationPassed") { verification = "Verification passed"; break; }
      if (event === "VerificationNotRun") { verification = "Verification did not run"; break; }
      if (event === "ExecutionStarted" || event === "RetryScheduled") break;
    }
  }
  const remoteFinished = row.state !== null && isTerminalRunState(row.state);
  return {
    task: approval ? "Awaiting approval" : task.state === "Running"
      ? (remoteFinished ? "Waiting for local update" : "In progress")
      : taskStateLabel(task.state, task.waiting_on),
    verification,
  };
}

export function cloudStateText(state: string | null, queuedTask = false): string {
  if (state === null) return queuedTask ? "Not started" : "Unknown";
  if (state === "cancelled") return "Canceled";
  return state.charAt(0).toUpperCase() + state.slice(1).replaceAll("_", " ");
}
