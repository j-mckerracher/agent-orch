import { act, renderHook } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { mkTask } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { cloudRows } from "./model";
import { useCloudStatus } from "./useCloudStatus";

afterEach(() => {
  vi.useRealTimers();
});

it("keeps refreshing active runs while finished runs wait for their first status read", async () => {
  vi.useFakeTimers();
  const finished = Array.from({ length: 60 }, (_, index) => `finished-${index}`);
  const active = Array.from({ length: 6 }, (_, index) => `active-${index}`);
  const rows = cloudRows([...finished, ...active].map((runId) => mkTask(runId, "/code/repo", {
    state: runId.startsWith("active-") ? "Running" : "Succeeded",
    contract: { execution_target: "cloud" },
    cloud_run: { run_id: runId, started_at: null, outcome_unknown: false, orchestrator: "Cloud" },
  })), [], []);
  const services = createServices();
  const wrapper = ({ children }: { children: ReactNode }) => <ServicesProvider services={services}>{children}</ServicesProvider>;
  let activeState = "starting";
  const read = vi.spyOn(services.data, "cloudRunStatus").mockImplementation(async (runId) => ({
    ok: true,
    value: { run_id: runId, state: runId.startsWith("active-") ? activeState : "succeeded", failure: null },
  }));
  const { result } = renderHook(() => useCloudStatus(rows, true), { wrapper });

  let previousCallCount = 0;
  const finishedReads = new Set<string>();
  for (const [tick, state] of ["starting", "running", "succeeded"].entries()) {
    activeState = state;
    await act(() => vi.advanceTimersByTimeAsync(tick === 0 ? 0 : 10_000));

    expect(result.current.observations.get("active-0")?.view?.state).toBe(state);
    const reads = read.mock.calls.slice(previousCallCount);
    expect(reads.length).toBeLessThanOrEqual(6);
    const historicalReads = reads.filter(([runId]) => runId.startsWith("finished-"));
    expect(historicalReads.length).toBeGreaterThan(0);
    for (const [runId] of historicalReads) {
      expect(finishedReads.has(runId)).toBe(false);
      expect(result.current.observations.get(runId)?.view?.state).toBe("succeeded");
      finishedReads.add(runId);
    }
    previousCallCount = read.mock.calls.length;
  }
});
