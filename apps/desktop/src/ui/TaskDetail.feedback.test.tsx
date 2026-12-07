import { screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Sources } from "../sources/types";
import { createFixtureSources } from "../sources/fixtures";
import { FakeDaemon, mkEvent, mkSession, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

/** The task page's own feedback (DPES-1170, S5b): what a control shows while its call runs, and where its result lands. */

/** Long enough that the pending state is still on screen when the test looks for it. */
const SLOW_REPLY_MS = 500;

const taskRoute = (taskId: string) => ({ name: "task", projectId: REPO, taskId }) as const;
const previewRoute = (id: string) => ({ name: "fixture-task", projectId: REPO, id }) as const;

/** A running task whose session has five events, read two at a time: the first page, then two more pages. */
function pagedTask(): FakeDaemon {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t-r", REPO, { state: "Running", sessions: [mkSession("s1")] })];
  fake.pageSize = 2;
  fake.events = [1, 2, 3, 4, 5].map((n) => mkEvent(n, "t-r", "s1"));
  return fake;
}

const timelineRows = () => within(screen.getByRole("table", { name: "Session events" })).getAllByRole("row");
const loadMore = () => screen.getByRole("button", { name: "Load more session events" });

/** A fixture control and its result share a `.ps-actions` row, so the result sits beside the control. */
const resultBeside = (name: string) => within(screen.getByRole("button", { name }).parentElement!).getByRole("status");

describe("task page feedback (DPES-1170, S5b)", () => {
  it("holds Load more session events with aria-busy while the next page is read, then shows its rows", async () => {
    const fake = pagedTask();
    const { user } = await mount(fake, { route: taskRoute("t-r"), connection: { requestTimeoutMs: SLOW_REPLY_MS * 4 } });
    await user.click(await screen.findByRole("tab", { name: "Timeline" }));
    await screen.findByRole("table", { name: "Session events" });
    fake.delayNext("sessions.events", SLOW_REPLY_MS);
    await user.click(loadMore());
    await waitFor(() => expect(loadMore()).toHaveAttribute("aria-busy", "true"));
    await waitFor(() => expect(timelineRows()).toHaveLength(5), { timeout: SLOW_REPLY_MS * 4 });
    expect(loadMore()).not.toHaveAttribute("aria-busy");
  });

  it("shows a page that failed to load beside Load more session events, keeps the rows already read, and reads the page again", async () => {
    const fake = pagedTask();
    const { user } = await mount(fake, { route: taskRoute("t-r") });
    await user.click(await screen.findByRole("tab", { name: "Timeline" }));
    await screen.findByRole("table", { name: "Session events" });
    fake.failNext("sessions.events", { code: -32000, message: "The events page could not be read." });
    await user.click(loadMore());
    const alert = await within(loadMore().parentElement!).findByRole("alert");
    expect(alert).toHaveTextContent("Loading more session events failed.");
    expect(timelineRows()).toHaveLength(3);
    await user.click(loadMore());
    await waitFor(() => expect(timelineRows()).toHaveLength(5));
    expect(within(loadMore().parentElement!).queryByRole("alert")).toBeNull();
  });

  it.each([
    {
      button: "Preview retry",
      pending: "Simulating retry…",
      result: "Simulated retry of fixture:task-failed. No new attempt was created. (new attempt fixture:attempt-simulated)",
    },
    {
      button: "Simulate launch",
      pending: "Simulating launch…",
      result: "Simulated launch of fixture:task-failed. No agent was started.",
    },
    {
      button: "Simulate cancel",
      pending: "Simulating cancel…",
      result: "Simulated cancel of fixture:task-failed. No process was stopped.",
    },
  ])("$button holds a pending state, then shows its receipt beside the button", async ({ button, pending, result }) => {
    const { user } = await mount(new FakeDaemon(), { route: previewRoute("fixture:task-failed") });
    await user.click(await screen.findByRole("button", { name: button }));
    await waitFor(() => expect(screen.getByRole("button", { name: button })).toHaveAttribute("aria-busy", "true"));
    expect(resultBeside(button)).toHaveTextContent(pending);
    await waitFor(() => expect(screen.getByRole("button", { name: button })).not.toHaveAttribute("aria-busy"));
    expect(resultBeside(button)).toHaveTextContent(result);
  });

  it("shows a refused simulated launch as an alert beside the button, and Retry launches again", async () => {
    const base = createFixtureSources();
    let refuse = true;
    const sources: Sources = {
      ...base,
      execution: {
        ...base.execution,
        simulateLaunch: async (id) => {
          if (refuse) {
            refuse = false;
            throw new Error("The simulated launch was refused.");
          }
          return base.execution.simulateLaunch(id);
        },
      },
    };
    const { user } = await mount(new FakeDaemon(), { route: previewRoute("fixture:task-failed"), sources });
    await user.click(await screen.findByRole("button", { name: "Simulate launch" }));
    const alert = await within(screen.getByRole("button", { name: "Simulate launch" }).parentElement!).findByRole("alert");
    expect(alert).toHaveTextContent("The simulated launch was refused.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() =>
      expect(resultBeside("Simulate launch")).toHaveTextContent("Simulated launch of fixture:task-failed. No agent was started."),
    );
  });
});
