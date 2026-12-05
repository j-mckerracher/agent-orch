import { screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { FakeDaemon, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";
import { parseRoute } from "./router";

function seeded() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t-failed", REPO, { state: "Failed" }), mkTask("t-q", REPO)];
  fake.stub("agents.capabilities", [{ agent: "codex", installed: true, launchable: true, capabilities: null }]);
  fake.stub("tasks.retry", (params: Record<string, unknown>) => {
    const taskId = String(params.task_id);
    const queued = mkTask(taskId, REPO, {
      state: "Queued",
      attempts: [{ id: "attempt-1", task_id: taskId, attempt_number: 1, state: "Pending" }],
    });
    const index = fake.tasks.findIndex((task) => task.contract.id === taskId);
    if (index >= 0) fake.tasks[index] = queued;
    return queued;
  });
  return fake;
}

describe("daemon-backed D1-D6 screens", () => {
  it("no longer shows agent detection on the project page", async () => {
    await mount(seeded(), { route: { name: "project", projectId: REPO }, daemonSources: true });
    await screen.findByRole("table", { name: "Tasks" });
    expect(screen.queryByText(/Agent detection/)).not.toBeInTheDocument();
  });

  it("hides the fixture-only execution preview", async () => {
    await mount(seeded(), { route: { name: "tasks", projectId: REPO, filter: "open" }, daemonSources: true });
    await screen.findByRole("table", { name: "Tasks" });
    expect(screen.queryByRole("region", { name: /Execution preview/ })).not.toBeInTheDocument();
  });

  it("retries a failed task through tasks.retry and shows a plain status", async () => {
    const fake = seeded();
    const { user } = await mount(fake, {
      route: { name: "task", projectId: REPO, taskId: "t-failed" },
      daemonSources: true,
    });
    const button = await screen.findByRole("button", { name: "Retry" });
    expect(screen.queryByRole("button", { name: "Preview retry" })).not.toBeInTheDocument();
    await user.click(button);
    expect(await screen.findByText("The retry request was accepted by the daemon.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("task-state")).toHaveTextContent("Queued"));
    await user.click(screen.getByRole("tab", { name: /Attempts/ }));
    const attempts = within(screen.getByRole("region", { name: "Attempts" }));
    expect(attempts.getAllByRole("listitem")[0]).toHaveTextContent("#1 attempt-1: Pending");
    expect(fake.callsTo("tasks.retry")).toHaveLength(1);
    expect(screen.queryByText(/simulated/i)).not.toBeInTheDocument();
  });

  it("keeps retry acknowledgement historical when the latest task state is failed", async () => {
    const fake = seeded();
    fake.stub("tasks.retry", (params: Record<string, unknown>) => {
      const taskId = String(params.task_id);
      const queuedAcknowledgement = mkTask(taskId, REPO, {
        state: "Queued",
        attempts: [{ id: "attempt-1", task_id: taskId, attempt_number: 1, state: "Pending" }],
      });
      const latest = mkTask(taskId, REPO, {
        state: "Failed",
        attempts: [1, 2].map((attempt_number) => ({
          id: `attempt-${attempt_number}`,
          task_id: taskId,
          attempt_number,
          state: "Failed" as const,
        })),
      });
      const index = fake.tasks.findIndex((task) => task.contract.id === taskId);
      if (index >= 0) fake.tasks[index] = latest;
      return queuedAcknowledgement;
    });
    const { user } = await mount(fake, {
      route: { name: "task", projectId: REPO, taskId: "t-failed" },
      daemonSources: true,
    });
    await user.click(await screen.findByRole("button", { name: "Retry" }));

    expect(await screen.findByText("The retry request was accepted by the daemon.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId("task-state")).toHaveTextContent("Failed"));
    await user.click(screen.getByRole("tab", { name: /Attempts/ }));
    const attempts = within(screen.getByRole("region", { name: "Attempts" }));
    expect(attempts.getAllByRole("listitem")).toHaveLength(2);
    expect(attempts.getAllByRole("listitem")[0]).toHaveTextContent("#1 attempt-1: Failed");
    expect(attempts.getAllByRole("listitem")[1]).toHaveTextContent("#2 attempt-2: Failed");
    expect(screen.queryByText(/daemon now records the task as Queued with 1 attempt/)).not.toBeInTheDocument();
  });

  it("hides retry for a task the daemon would refuse", async () => {
    await mount(seeded(), { route: { name: "task", projectId: REPO, taskId: "t-q" }, daemonSources: true });
    await screen.findByTestId("task-state");
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry task" })).not.toBeInTheDocument();
  });

  it("opens the project page, with no Coordinator tab, for an old coordinator hash", async () => {
    await mount(seeded(), { route: parseRoute("#/project/%2Fwork%2Frepo/coordinator"), daemonSources: true });
    expect(await screen.findByRole("table", { name: "Tasks" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 1, name: "repo" })).toBeInTheDocument();
    const tabs = within(screen.getByRole("tablist", { name: "Repository pages" })).getAllByRole("tab");
    expect(tabs.map((tab) => tab.textContent)).not.toContain("Coordinator");
    expect(screen.getByRole("tab", { name: "Tasks" })).toHaveAttribute("aria-selected", "true");
  });

  it("shows the journal identity from the real Welcome epoch", async () => {
    const fake = seeded();
    await mount(fake, { route: { name: "project", projectId: REPO }, daemonSources: true });
    // A healthy connection hides the strip; an incomplete history brings it back with the continuity note.
    fake.pushStreamError(-32015, "slow");
    const continuity = await screen.findByTestId("journal-continuity");
    await waitFor(() => expect(continuity).toHaveTextContent("never proof that history is complete"));
    expect(continuity).not.toHaveTextContent(/placeholder/i);
  });
});
