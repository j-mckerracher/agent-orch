import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeDaemon, mkEvent, mkTask } from "../../../test/fakeDaemon";
import { CLEAR_MS, MIN_PENDING_MS } from "../../action";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { CloudAgentsView } from "./CloudAgentsView";
import { CloudRunLogs, LOG_POLL_INTERVAL_MS } from "./CloudRunLogs";
import type { VisibleCloudRow } from "./model";

const RUN = `run_${"0123456789abcdef".repeat(2)}`;
/** How long a held cancel takes to answer, in fake time: over the pending minimum, under the request timeout. */
const HOLD_MS = 1_000;

/** Moves the fake clock on so every timer due by then runs, and the replies they release settle. */
const settle = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));

function statusFake(): FakeDaemon {
  const fake = new FakeDaemon();
  fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
  fake.stub("cloud.logs", { attempt: 1, entries: [], gaps: [], next_cursor: null, caught_up: true, watermark: 0 });
  return fake;
}

let services: Services | undefined;

/** Mounts the run on a connected fake daemon and lets its first status read finish. */
async function mountRun(fake: FakeDaemon): Promise<void> {
  services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 60_000 } });
  services.cloudRuns.record(RUN, "running");
  services.connection.start();
  await settle(50);
  render(
    <ServicesProvider services={services}>
      <CloudAgentsView />
    </ServicesProvider>,
  );
  await settle(MIN_PENDING_MS * 2);
}

async function mountLogs(fake: FakeDaemon, state = "running") {
  services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 60_000 } });
  services.connection.start();
  await settle(50);
  const row: VisibleCloudRow = {
    key: RUN, runId: RUN, title: RUN, repository: null, task: null, approval: null,
    rememberedState: state, observation: undefined, state, queuedTask: false,
  };
  const view = render(<ServicesProvider services={services}><CloudRunLogs row={row} enabled /></ServicesProvider>);
  await settle(MIN_PENDING_MS * 2);
  return {
    setState: (next: string) => view.rerender(
      <ServicesProvider services={services!}><CloudRunLogs row={{ ...row, state: next }} enabled /></ServicesProvider>,
    ),
  };
}

/** Opens the cancel confirm from the run and presses Confirm cancel. */
function confirmCancel(): void {
  fireEvent.click(screen.getByRole("button", { name: "Cancel run" }));
  fireEvent.click(screen.getByRole("button", { name: "Confirm cancel" }));
}

describe("cloud run detail", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    services?.connection.stop();
    services?.data.dispose();
    services = undefined;
    vi.useRealTimers();
  });

  it("shows the task's newest timestamped activity without a local session", async () => {
    const fake = statusFake();
    const createdAt = "2026-01-01T00:02:00Z";
    fake.tasks = [mkTask("cloud-task", "/code/agent-repo", {
      contract: { execution_target: "cloud" },
      state: "Running",
      sessions: [],
      events: ["TaskAdmitted"],
      cloud_run: { run_id: RUN, started_at: "2026-01-01T00:01:00Z", outcome_unknown: false, orchestrator: "Desktop reliability" },
    })];
    const started = { sequence: 2, kind: "task.transition", audit: "ExecutionStarted", created_at: createdAt };
    const earlier = { sequence: 1, kind: "task.transition", audit: null, created_at: "2026-01-01T00:01:00Z" };
    fake.events = [earlier, started].map(({ sequence, kind, audit, created_at }) => ({
      ...mkEvent(sequence, "cloud-task", null, kind),
      created_at,
      payload: { audit },
    }));
    fake.stub("tasks.recent_events", [started, earlier]);

    await mountRun(fake);

    const details = within(screen.getByRole("region", { name: "Run details" }));
    const activity = details.getAllByRole("listitem");
    expect(activity[0]).toHaveTextContent("Execution started");
    expect(activity[0]?.querySelector("time")).toHaveAttribute("datetime", createdAt);
    expect(activity[1]).toHaveTextContent("Task transition");
    expect(details.queryByText("Task admitted")).not.toBeInTheDocument();

    const candidateAt = "2026-01-01T00:03:00Z";
    fake.stub("tasks.recent_events", [
      { sequence: 3, kind: "task.transition", audit: "CandidateRecorded", created_at: candidateAt },
      started,
    ]);
    act(() => fake.emit({
      ...mkEvent(3, "cloud-task", null, "task.transition"),
      created_at: candidateAt,
      payload: { audit: "CandidateRecorded", state: "Verifying" },
    }));
    await settle();

    const updated = details.getAllByRole("listitem");
    expect(updated[0]).toHaveTextContent("Candidate recorded");
    expect(updated[1]).toHaveTextContent("Execution started");
    expect(details.queryByText("Task transition")).not.toBeInTheDocument();
  });

  it("waits for a slow status read before checking again", async () => {
    const fake = statusFake();
    fake.delayNext("cloud.status", 25_000);
    await mountRun(fake);

    await settle(20_000);
    expect(fake.callsTo("cloud.status")).toHaveLength(1);

    await settle(16_000);
    expect(fake.callsTo("cloud.status")).toHaveLength(2);
  });

  it("holds a cancel: Confirm is busy, the dialog stays open and Keep running is disabled until the call settles", async () => {
    const fake = statusFake();
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancelled", failure: null });
    fake.delayNext("cloud.cancel", HOLD_MS);
    await mountRun(fake);

    confirmCancel();
    expect(screen.getByRole("button", { name: "Confirm cancel" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("dialog", { name: "Cancel this cloud run?" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Keep running" })).toBeDisabled();

    await settle(HOLD_MS + MIN_PENDING_MS);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.getByText("Cancel sent. State: cancelled.")).toBeInTheDocument();
    expect(fake.callsTo("cloud.cancel")).toHaveLength(1);
  });

  it("keeps the cancel result on screen after CLEAR_MS", async () => {
    const fake = statusFake();
    fake.stub("cloud.cancel", { run_id: RUN, state: "succeeded", failure: null });
    await mountRun(fake);

    confirmCancel();
    await settle(MIN_PENDING_MS * 2);
    expect(screen.getByText("Run already finished. State: Succeeded.")).toBeInTheDocument();

    await settle(CLEAR_MS * 2);
    expect(screen.getByText("Run already finished. State: Succeeded.")).toBeInTheDocument();
  });

  it("a refused cancel shows its reason with Retry, and Retry cancels again", async () => {
    const fake = statusFake();
    fake.failNext("cloud.cancel", { code: -32602, message: "run already finished" });
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancelled", failure: null });
    await mountRun(fake);

    confirmCancel();
    await settle(MIN_PENDING_MS * 2);
    expect(screen.getByRole("alert")).toHaveTextContent("Cancel run failed: run already finished");
    expect(screen.queryByRole("dialog")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await settle(MIN_PENDING_MS * 2);
    expect(screen.getByText("Cancel sent. State: cancelled.")).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(fake.callsTo("cloud.cancel")).toHaveLength(2);
  });

  it("polls logs every 5 seconds serially and stops once a terminal run is caught up", async () => {
    const fake = statusFake();
    let runState = "running";
    fake.stub("cloud.status", () => ({ run_id: RUN, state: runState, failure: null }));
    let calls = 0;
    fake.stub("cloud.logs", (params: Record<string, unknown>) => {
      calls += 1;
      if (calls === 1) {
        return { attempt: 1, entries: [{ seq: 1, lines: ["line 1"] }], gaps: [], next_cursor: "c1", caught_up: true, watermark: 1 };
      }
      if (calls === 2) {
        expect(params.cursor).toBe("c1");
        return { attempt: 1, entries: [{ seq: 2, lines: ["line 2"] }], gaps: [], next_cursor: "c2", caught_up: true, watermark: 2 };
      }
      return { attempt: 1, entries: [], gaps: [], next_cursor: "c2", caught_up: true, watermark: 2 };
    });

    await mountRun(fake);
    const logsPane = within(screen.getByRole("region", { name: "Run logs" }));
    expect(logsPane.getByLabelText("Run log")).toHaveTextContent("line 1");
    expect(fake.callsTo("cloud.logs")).toHaveLength(1);

    await settle(LOG_POLL_INTERVAL_MS);
    expect(logsPane.getByLabelText("Run log").textContent).toBe("line 1\nline 2");
    expect(fake.callsTo("cloud.logs")).toHaveLength(2);

    // A slow log read must finish before the next 5 s poll is scheduled.
    fake.delayNext("cloud.logs", LOG_POLL_INTERVAL_MS + 2_000);
    runState = "succeeded";
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);

    // Let status refresh observe "succeeded" and the delayed log read settle; polling stops.
    await settle(10_000);
    const countAfterTerminal = fake.callsTo("cloud.logs").length;
    await settle(LOG_POLL_INTERVAL_MS * 3);
    expect(fake.callsTo("cloud.logs")).toHaveLength(countAfterTerminal);
  });

  it("retries a failed terminal poll even when the previous page was caught up", async () => {
    const fake = statusFake();
    fake.stub("cloud.logs", { attempt: 1, entries: [{ seq: 1, lines: ["final line"] }], gaps: [], next_cursor: "c1", caught_up: true, watermark: 1 });
    const { setState } = await mountLogs(fake);
    setState("succeeded");
    fake.failNext("cloud.logs", { code: -32603, message: "temporary failure" });

    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(2);
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);
    await settle(LOG_POLL_INTERVAL_MS * 2);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);
  });

  it("serializes Retry with background polling and reads the page only once", async () => {
    const fake = statusFake();
    fake.stub("cloud.logs", { attempt: 1, entries: [{ seq: 1, lines: ["line"] }], gaps: [], next_cursor: "c1", caught_up: true, watermark: 1 });
    await mountLogs(fake);
    fake.failNext("cloud.logs", { code: -32603, message: "temporary failure" });
    fireEvent.click(screen.getByRole("button", { name: "Check for new lines" }));
    await settle(MIN_PENDING_MS * 2);
    fake.delayNext("cloud.logs", LOG_POLL_INTERVAL_MS + 2_000);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);
    await settle(3_000);
    expect(screen.getByLabelText("Run log").textContent).toBe("line\nline");
  });

  it("keeps polling after a terminal poll is skipped during a manual read", async () => {
    const fake = statusFake();
    fake.stub("cloud.logs", { attempt: 1, entries: [{ seq: 1, lines: ["line"] }], gaps: [], next_cursor: "c1", caught_up: true, watermark: 1 });
    const { setState } = await mountLogs(fake);
    fake.delayNext("cloud.logs", LOG_POLL_INTERVAL_MS + 2_000);
    fireEvent.click(screen.getByRole("button", { name: "Check for new lines" }));
    setState("succeeded");
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(2);
    await settle(LOG_POLL_INTERVAL_MS);
    expect(fake.callsTo("cloud.logs")).toHaveLength(3);
  });

  it("follows new lines after the log window reaches its cap", async () => {
    const fake = statusFake();
    let calls = 0;
    fake.stub("cloud.logs", () => {
      calls += 1;
      return {
        attempt: 1, entries: [{ seq: calls, lines: calls === 1 ? Array(2_000).fill("old line") : ["new line"] }],
        gaps: [], next_cursor: `c${calls}`, caught_up: true, watermark: calls,
      };
    });
    await mountLogs(fake);
    const pre = screen.getByLabelText("Run log");
    Object.defineProperties(pre, {
      clientHeight: { configurable: true, value: 100 },
      scrollHeight: { configurable: true, get: () => pre.textContent?.includes("new line") ? 1_200 : 1_000 },
    });
    pre.scrollTop = 900;

    await settle(LOG_POLL_INTERVAL_MS);
    expect(pre.textContent?.split("\n")).toHaveLength(2_000);
    expect(pre.textContent).toContain("new line");
    expect(pre.scrollTop).toBe(1_200);
  });
});
