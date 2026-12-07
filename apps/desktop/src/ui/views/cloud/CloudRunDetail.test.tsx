import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { CLEAR_MS, MIN_PENDING_MS } from "../../action";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { CloudRunDetail } from "./CloudRunDetail";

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

/** Mounts the run on a connected fake daemon and lets its first status read finish. */
async function mountRun(fake: FakeDaemon): Promise<void> {
  const services = createServices({ connector: fake, connection: { backoffMs: [5] } });
  services.connection.start();
  await settle(50);
  expect(services.connection.getSnapshot().status).toBe("connected");
  render(
    <ServicesProvider services={services}>
      <CloudRunDetail runId={RUN} />
    </ServicesProvider>,
  );
  await settle(MIN_PENDING_MS * 2);
  expect(screen.getByText("State: running.")).toBeInTheDocument();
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
    vi.useRealTimers();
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
