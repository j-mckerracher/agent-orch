import { screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { FakeDaemon, mkSession, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

/** Steering a running task (DPES-1170): what is in flight while a steer is held, and what a refused steer offers. */

const taskRoute = (taskId: string) => ({ name: "task", projectId: REPO, taskId }) as const;

/** A running task with no open question, so the composer offers Steer. */
function runningTask() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t-r", REPO, { state: "Running", sessions: [mkSession("s1", { state: "Running" })] })];
  fake.stub("decisions.list", { questions: [] });
  return fake;
}

/**
 * Holds the next call to `method` until the returned `release` runs, then answers it as the fake would have at once.
 * The fake answers these methods in a switch rather than through its stubs, so its handler is wrapped for one call.
 */
function holdNext(fake: FakeDaemon, method: string): () => void {
  const handle = fake.handle.bind(fake);
  let open: () => void = () => undefined;
  const released = new Promise<void>((done) => {
    open = () => done();
  });
  fake.handle = (channel, message) => {
    if (message.method !== method) return handle(channel, message);
    fake.handle = handle;
    void released.then(() => handle(channel, message));
  };
  return () => open();
}

describe("task steer", () => {
  it("says Steering the agent… while the steer is held, then confirms it", async () => {
    const fake = runningTask();
    const release = holdNext(fake, "tasks.steer");
    const { user } = await mount(fake, { route: taskRoute("t-r"), connection: { requestTimeoutMs: 5_000 } });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    await waitFor(() => expect(box).toBeEnabled());
    await user.type(box, "Check the lockfile first");
    await user.click(screen.getByRole("button", { name: "Steer" }));

    expect(await screen.findByText("Steering the agent…")).toHaveAttribute("role", "status");
    release();
    expect(await screen.findByText("Steered. The agent received your message.")).toHaveAttribute("role", "status");
    expect(box).toHaveValue("");
  });

  it("shows a refused steer as an alert, keeps the draft, and Retry steers again", async () => {
    const fake = runningTask();
    fake.failNext("tasks.steer", { code: -32026, message: "Pi refused the steer: no open turn" });
    const { user } = await mount(fake, { route: taskRoute("t-r") });
    const box = await screen.findByRole("textbox", { name: "Message to the agent" });
    await waitFor(() => expect(box).toBeEnabled());
    await user.type(box, "Check the lockfile first");
    await user.click(screen.getByRole("button", { name: "Steer" }));

    const refusal = await screen.findByText("Sending the message failed.");
    expect(refusal.closest('[role="alert"]')).not.toBeNull();
    expect(box).toHaveValue("Check the lockfile first");

    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Steered. The agent received your message.")).toBeInTheDocument();
    expect(fake.callsTo("tasks.steer")).toMatchObject([
      { params: { text: "Check the lockfile first" } },
      { params: { text: "Check the lockfile first" } },
    ]);
  });
});
