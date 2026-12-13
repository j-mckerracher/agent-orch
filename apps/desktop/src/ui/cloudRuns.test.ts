import { describe, expect, it } from "vitest";
import type { CloudLogsWire } from "../daemon/types";
import { CLOUD_RUNS_LIMIT, CloudRunsStore, EMPTY_LOG_WINDOW, LOG_WINDOW_LINES, appendLogPage } from "./cloudRuns";

function page(lines: string[], next: string | null): CloudLogsWire {
  return { attempt: 1, entries: [{ seq: 1, lines }], gaps: [], next_cursor: next, caught_up: next === null, watermark: 1 };
}

describe("cloud runs list", () => {
  it("keeps only the newest CLOUD_RUNS_LIMIT runs", () => {
    const store = new CloudRunsStore();
    for (let i = 0; i < CLOUD_RUNS_LIMIT + 5; i++) store.record(`run_${i}`, null);
    const { runs } = store.getSnapshot();
    expect(runs).toHaveLength(CLOUD_RUNS_LIMIT);
    expect(runs[0]).toEqual({ runId: `run_${CLOUD_RUNS_LIMIT + 4}`, state: null });
  });

  it("keeps a listed run in its place when its state changes", () => {
    const store = new CloudRunsStore();
    store.record("run_a", "running");
    store.record("run_b", "running");
    store.record("run_a", "done");
    expect(store.getSnapshot().runs).toEqual([
      { runId: "run_b", state: "running" },
      { runId: "run_a", state: "done" },
    ]);
  });

  it("preserves the association from a submit receipt through later status reads", () => {
    const store = new CloudRunsStore();
    store.record("run_a", "running");
    store.record("run_a", null, "task-a");
    expect(store.getSnapshot().runs).toEqual([{ runId: "run_a", state: "running", taskId: "task-a" }]);
    store.record("run_a", "failed");
    expect(store.getSnapshot().runs).toEqual([{ runId: "run_a", state: "failed", taskId: "task-a" }]);
  });
});

describe("cloud log window", () => {
  it("keeps the newest LOG_WINDOW_LINES lines and counts the rest as dropped", () => {
    const lines = Array.from({ length: LOG_WINDOW_LINES + 3 }, (_, i) => `line ${i}`);
    const log = appendLogPage(EMPTY_LOG_WINDOW, page(lines, "c1"));
    expect(log.lines).toHaveLength(LOG_WINDOW_LINES);
    expect(log.lines[0]).toBe("line 3");
    expect(log.dropped).toBe(3);
  });

  it("keeps the last cursor when a page brings none", () => {
    const first = appendLogPage(EMPTY_LOG_WINDOW, page(["a"], "c1"));
    expect(appendLogPage(first, page([], null)).cursor).toBe("c1");
  });
});
