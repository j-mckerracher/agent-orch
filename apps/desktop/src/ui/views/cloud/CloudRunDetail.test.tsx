import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeDaemon, mkEvent, mkTask } from "../../../test/fakeDaemon";
import { CLEAR_MS, MIN_PENDING_MS } from "../../action";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { CloudAgentsView } from "./CloudAgentsView";

const RUN = `run_${"0123456789abcdef".repeat(2)}`;
/** How long a held cancel takes to answer, in fake time: over the pending minimum, under the request timeout. */
const HOLD_MS = 1_000;

/** Moves the fake clock on so every timer due by then runs, and the replies they release settle. */
const settle = (ms = 0) => act(() => vi.advanceTimersByTimeAsync(ms));

function statusFake(): FakeDaemon {
  const fake = new FakeDaemon();
  fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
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
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancelled", failure: null });
    await mountRun(fake);

    confirmCancel();
    await settle(MIN_PENDING_MS * 2);
    expect(screen.getByText("Cancel sent. State: cancelled.")).toBeInTheDocument();

    await settle(CLEAR_MS * 2);
    expect(screen.getByText("Cancel sent. State: cancelled.")).toBeInTheDocument();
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
});
