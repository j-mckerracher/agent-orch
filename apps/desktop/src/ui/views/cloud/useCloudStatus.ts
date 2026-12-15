import { useCallback, useEffect, useRef, useState } from "react";
import type { MutationResult } from "../../../daemon/appData";
import { DaemonError } from "../../../daemon/errors";
import { TERMINAL_STATES } from "../../format";
import { useServices } from "../../services";
import type { CloudRow } from "./model";

const STATUS_REFRESH_MS = 10_000;
const STATUS_BATCH = 6;

export interface RemoteCloudRun {
  state: string;
  attempt: number | null;
  lastSeenAt: string | null;
  freshness: "fresh" | "stale" | "clock_anomaly" | null;
  verification: "unverified_dev_waiver" | null;
  failure: string | null;
  resultAvailable: boolean | null;
}

export interface CloudObservation {
  view: RemoteCloudRun | null;
  checkedAt: number;
  failed: boolean;
}

export type ReadCloudStatus = (runId: string) => Promise<MutationResult<RemoteCloudRun>>;

export function isTerminalRunState(state: string): boolean {
  return state === "succeeded" || state === "failed" || state === "timed_out" || state === "cancelled";
}

export function readCloudView(value: unknown, runId: string): RemoteCloudRun | null {
  if (typeof value !== "object" || value === null) return null;
  const run = "run" in value ? value.run : value;
  if (typeof run !== "object" || run === null || !("run_id" in run) || run.run_id !== runId
    || !("state" in run) || typeof run.state !== "string" || !/^[a-z][a-z_]*$/.test(run.state)) return null;
  const attempt = "attempt" in run && typeof run.attempt === "number" && Number.isSafeInteger(run.attempt) && run.attempt > 0
    ? run.attempt : null;
  const lastSeenAt = "last_seen_at" in run && typeof run.last_seen_at === "string" && Number.isFinite(Date.parse(run.last_seen_at))
    ? run.last_seen_at : null;
  const freshness = "freshness" in run && (run.freshness === "fresh" || run.freshness === "stale" || run.freshness === "clock_anomaly")
    ? run.freshness : null;
  const verification = "verification" in run && run.verification === "unverified_dev_waiver" ? run.verification : null;
  const failure = "failure" in run && typeof run.failure === "object" && run.failure !== null
    && "message" in run.failure && typeof run.failure.message === "string" ? run.failure.message : null;
  const resultAvailable = "result_available" in value && typeof value.result_available === "boolean" ? value.result_available : null;
  return { state: run.state, attempt, lastSeenAt, freshness, verification, failure, resultAvailable };
}

export function cloudHeartbeatDelayed(view: RemoteCloudRun): boolean {
  return !isTerminalRunState(view.state) && (view.freshness === "stale" || view.freshness === "clock_anomaly");
}

export function statusDelayed(observation: CloudObservation | undefined): boolean {
  return observation?.failed === true || (observation?.view != null && cloudHeartbeatDelayed(observation.view));
}

export function useCloudStatus(rows: readonly CloudRow[], enabled: boolean) {
  const { data, cloudRuns } = useServices();
  const currentRows = useRef(rows);
  currentRows.current = rows;
  const current = useRef(new Map<string, CloudObservation>());
  const pending = useRef(new Map<string, Promise<MutationResult<RemoteCloudRun>>>());
  const batch = useRef<Promise<unknown> | null>(null);
  const [observations, setObservations] = useState<ReadonlyMap<string, CloudObservation>>(current.current);
  let runCount = 0;
  for (const row of rows) if (row.runId !== null) runCount += 1;

  const acceptStatus = useCallback((runId: string, view: RemoteCloudRun) => {
    const observation = { view, checkedAt: Date.now(), failed: false };
    const next = new Map(current.current);
    next.set(runId, observation);
    current.current = next;
    setObservations(next);
    if (!statusDelayed(observation)
      && cloudRuns.getSnapshot().runs.some((entry) => entry.runId === runId)) cloudRuns.record(runId, view.state);
  }, [cloudRuns]);

  const readStatus = useCallback<ReadCloudStatus>((runId) => {
    const waiting = pending.current.get(runId);
    if (waiting) return waiting;
    const previous = current.current.get(runId);
    const request = data.cloudRunStatus(runId).then((response): MutationResult<RemoteCloudRun> => {
      const view = response.ok ? readCloudView(response.value, runId) : null;
      // A cancel response may have supplied a newer state while this read was pending.
      if (current.current.get(runId) === previous) {
        if (view) acceptStatus(runId, view);
        else if (currentRows.current.some((row) => row.runId === runId)) {
          const next = new Map(current.current);
          next.set(runId, { view: previous?.view ?? null, checkedAt: Date.now(), failed: true });
          current.current = next;
          setObservations(next);
        }
      }
      if (!response.ok) return response;
      if (view) return { ok: true, value: view };
      return { ok: false, error: new DaemonError("protocol", "The cloud service returned an unreadable run status.") };
    }).finally(() => pending.current.delete(runId));
    pending.current.set(runId, request);
    return request;
  }, [data, acceptStatus]);

  useEffect(() => {
    if (!enabled || runCount === 0) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      if (batch.current === null) {
        const active: Array<{ id: string; checkedAt: number }> = [];
        const historical: typeof active = [];
        const now = Date.now();
        for (const row of currentRows.current) {
          const id = row.runId;
          if (id === null || pending.current.has(id)) continue;
          const seen = current.current.get(id);
          if (seen?.view && !statusDelayed(seen) && isTerminalRunState(seen.view.state)) continue;
          if (seen && now - seen.checkedAt < STATUS_REFRESH_MS) continue;
          const remoteState = seen?.view?.state ?? row.rememberedState;
          const activeRun = remoteState === null ? row.task === null : !isTerminalRunState(remoteState);
          const activeTask = row.task !== null && (!TERMINAL_STATES.has(row.task.state) || row.task.cloud_run?.outcome_unknown);
          const queue = activeRun || activeTask || row.approval ? active : historical;
          queue.push({ id, checkedAt: seen?.checkedAt ?? 0 });
        }

        // Keep one slot for history even when the active queue could fill the batch.
        const activeLimit = historical.length === 0 ? STATUS_BATCH : STATUS_BATCH - 1;
        const requests: Promise<MutationResult<RemoteCloudRun>>[] = [];
        for (const { id } of active.sort((a, b) => a.checkedAt - b.checkedAt)) {
          if (requests.length === activeLimit) break;
          requests.push(readStatus(id));
        }
        for (const { id } of historical.sort((a, b) => a.checkedAt - b.checkedAt)) {
          if (requests.length === STATUS_BATCH) break;
          requests.push(readStatus(id));
        }
        batch.current = Promise.all(requests).finally(() => { batch.current = null; });
      }
      await batch.current;
      if (alive) timer = setTimeout(() => void poll(), STATUS_REFRESH_MS);
    };
    void poll();
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  }, [enabled, runCount, readStatus]);

  return { observations, readStatus, acceptStatus };
}
