import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import App from "../../App";
import { DaemonError } from "../../daemon/errors";
import { createFixtureSources } from "../../sources/fixtures";
import { createFixtureSurfaces } from "../../sources/surfaces/fixtures";
import { FakeDaemon, StubRpcError, mkApproval, mkEvent, mkTask } from "../../test/fakeDaemon";
import { fakeQueueSnapshot } from "../../test/queueSnapshot";
import { REPO, connected } from "../../test/render";
import { createServices } from "../createServices";
import { DEFAULT_ROUTE } from "../router";
import { ActivityPanel } from "./ActivityPanel";
import { DispatchControls } from "./DispatchControls";

function servicesFor(fake: FakeDaemon | null) {
  return createServices({
    connector: fake ?? undefined,
    initialRoute: DEFAULT_ROUTE,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
}

type Tester = ReturnType<typeof userEvent.setup>;

/** The <details> of a top-level section or queue sub-group, found by its visible title. */
function detailsFor(panel: HTMLElement, title: string): HTMLDetailsElement {
  const summary = within(panel).getByText(title, { selector: "summary > .ui-disclosure-title" }).closest("summary");
  return summary?.parentElement as HTMLDetailsElement;
}

async function expandSection(user: Tester, panel: HTMLElement, title: string) {
  const details = detailsFor(panel, title);
  if (!details.open) await user.click(details.querySelector("summary") as HTMLElement);
}

async function mountPanel(fake: FakeDaemon | null) {
  const services = servicesFor(fake);
  const user = userEvent.setup();
  render(<App services={services} shellSlots={{ activity: <ActivityPanel />, topDispatch: <DispatchControls /> }} />);
  if (fake) await connected();
  const panel = await screen.findByTestId("workspace-activity");
  const dispatch = screen.getByTestId("top-dispatch");
  return { services, user, panel, dispatch };
}

function liveDaemon() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [
    mkTask("t1", REPO, { state: "Running" }),
    mkTask("t2", REPO, { state: "Queued" }),
    mkTask("t3", REPO, { state: "Queued", contract: { dependencies: ["t1"] } }),
  ];
  fake.approvals = [mkApproval("a1", "t1"), mkApproval("a2", "t2", "approved")];
  return fake;
}

function runningCloudTask(id: string) {
  return mkTask(id, REPO, {
    state: "Running",
    placement: "cloud",
    cloud_run: { run_id: `run-${id}`, started_at: null, outcome_unknown: false, orchestrator: "daemon" },
  });
}

afterEach(() => {
  window.location.hash = "";
});

describe("fixture mode", () => {
  it("sends no mutation to a connected daemon when the fixture surfaces are active (Stop, Pause)", async () => {
    const fake = liveDaemon();
    const services = createServices({
      connector: fake,
      initialRoute: DEFAULT_ROUTE,
      connection: { backoffMs: [5], requestTimeoutMs: 250 },
      data: { coalesceMs: 10 },
      sources: createFixtureSources(),
      surfaces: createFixtureSurfaces(),
    });
    const user = userEvent.setup();
    render(<App services={services} shellSlots={{ activity: <ActivityPanel />, topDispatch: <DispatchControls /> }} />);
    await connected();
    const panel = await screen.findByTestId("workspace-activity");
    const dispatch = screen.getByTestId("top-dispatch");
    await expandSection(user, panel, "Execution queue");
    const before = fake.calls.length;
    await user.click(await within(panel).findByRole("button", { name: /Stop Add refresh-token expiry/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm stop" }));
    await waitFor(() => expect(within(panel).getByTestId("activity-task-fixture:task-auth-2")).toHaveTextContent(/Simulated stop of fixture:task-auth-2/));
    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));
    await waitFor(() => expect(within(dispatch).getAllByTestId("simulated-receipt")).toHaveLength(1));
    expect(fake.calls.slice(before).filter((call) => /^(tasks\.(cancel|retry|submit)|approvals\.resolve|queue\.(pause|resume))$/.test(call.method))).toEqual([]);
    expect(fake.calls.slice(before).filter((call) => /fixture:/.test(JSON.stringify(call.params)))).toEqual([]);
  });

  it("labels every placeholder group and shows the sample numbers", async () => {
    const { panel } = await mountPanel(null);
    await waitFor(() => expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("20 of 24"));
    // The card, Execution queue and Local agents each carry one.
    expect(within(panel).getAllByTestId("badge-D11").length).toBeGreaterThanOrEqual(3);
    expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("—");
    expect(within(panel).getByTestId("activity-badge")).toHaveTextContent(/sample data is not counted/);
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("—");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("— need you");
    const queue = within(panel).getByTestId("activity-queue");
    expect(within(queue).getByText("Add refresh-token expiry")).toBeInTheDocument();
    expect(within(queue).getByText("First in queue")).toBeInTheDocument();
  });

  it("simulates Stop and Pause without calling any daemon", async () => {
    const { panel, dispatch, user } = await mountPanel(null);
    await expandSection(user, panel, "Execution queue");
    await user.click(await within(panel).findByRole("button", { name: /Stop Add refresh-token expiry/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm stop" }));
    await waitFor(() => expect(within(panel).getByTestId("activity-task-fixture:task-auth-2")).toHaveTextContent(/Simulated stop of fixture:task-auth-2/));
    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));
    await waitFor(() => expect(within(dispatch).getAllByTestId("simulated-receipt")).toHaveLength(1));
  });

  it("enables the stop menu and queue settings in the top bar in fixture mode", async () => {
    const { panel, dispatch, user, services } = await mountPanel(null);
    await expandSection(user, panel, "Local agents");
    expect(within(panel).queryByRole("button", { name: "Pause new dispatch" })).toBeNull();
    expect(within(panel).queryByRole("button", { name: "Stop menu" })).toBeNull();
    expect(within(panel).queryByRole("button", { name: "Queue settings" })).toBeNull();
    const stop = within(dispatch).getByRole("button", { name: "Stop menu" });
    expect(stop).toBeEnabled();
    await user.click(stop);
    expect(within(dispatch).getByRole("button", { name: /Stop running/ })).toBeEnabled();
    expect(within(dispatch).getByRole("button", { name: /Stop queued/ })).toBeEnabled();
    const stopAll = within(dispatch).getByRole("button", { name: /Stop all in queue/ });
    expect(stopAll).toBeEnabled();
    await user.click(stopAll);
    expect(within(dispatch).getByRole("button", { name: "Confirm stop" })).toHaveFocus();
    await user.click(within(dispatch).getByRole("button", { name: "Cancel" }));
    expect(within(dispatch).getByRole("button", { name: /Stop all in queue/ })).toHaveFocus();
    const queue = within(dispatch).getByRole("button", { name: "Queue settings" });
    expect(queue).toBeEnabled();
    await user.click(queue);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "settings", settingsPage: "limits" });
  });
});

describe("live mode", () => {
  it("never shows wireframe slot or budget numbers and wires Pause new dispatch, Stop menu, and Queue settings", async () => {
    const fake = liveDaemon();
    let settings = {
      load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
      gate: { state: "open", hold: null, meters: [] },
      feed: "sampler",
      work_paused: false,
    };
    fake.stub("settings.get", () => settings);
    fake.stub("settings.set", (params: Record<string, unknown>) => {
      if (typeof params.work_paused === "boolean") settings = { ...settings, work_paused: params.work_paused };
      return settings;
    });
    const { panel, dispatch, user, services } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-status")).toHaveTextContent("1 running, 2 queued"));
    expect(panel).not.toHaveTextContent("20 running · 24 max");
    expect(panel).not.toHaveTextContent("20 of 24");
    expect(panel).not.toHaveTextContent("$26");
    await waitFor(() => expect(within(panel).queryByTestId("activity-budget")).toBeNull());
    expect(within(panel).queryAllByTestId("badge-D11")).toHaveLength(0);
    await expandSection(user, panel, "Local agents");
    expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("1 of 2 slots in use · 1 available");

    // Pause new dispatch updates the top bar and the blocking reason in Local agents.
    expect(await within(dispatch).findByRole("status", { name: "Work status: running" })).toHaveTextContent("Dispatch active");
    expect(detailsFor(panel, "Local agents")).not.toHaveClass("activity-group-attention-waiting");
    const pauseBtn = within(dispatch).getByRole("button", { name: "Pause new dispatch" });
    expect(pauseBtn).toBeEnabled();
    await user.click(pauseBtn);
    expect(await within(dispatch).findByRole("status", { name: "Work status: paused" })).toHaveTextContent("Work paused");
    expect(await within(panel).findByTestId("activity-blocked")).toHaveTextContent("2 queued tasks cannot start.");
    expect(detailsFor(panel, "Local agents")).toHaveClass("activity-group-attention-waiting");
    expect(within(panel).getByTestId("activity-blocked-paused")).toHaveTextContent("Work is paused. Resume dispatch from the top bar to let agents start.");
    expect(fake.callsTo("settings.set")[0]?.params).toMatchObject({ work_paused: true });
    const resumeBtn = within(dispatch).getByRole("button", { name: "Resume dispatch" });
    await waitFor(() => expect(resumeBtn).not.toHaveAttribute("aria-busy"));
    await user.click(resumeBtn);
    expect(await within(dispatch).findByRole("status", { name: "Work status: running" })).toHaveTextContent("Dispatch active");
    await waitFor(() => expect(within(panel).queryByTestId("activity-blocked")).toBeNull());
    expect(detailsFor(panel, "Local agents")).not.toHaveClass("activity-group-attention-waiting");
    expect(fake.callsTo("settings.set")[1]?.params).toMatchObject({ work_paused: false });

    // Stop menu cancels running tasks after confirmation.
    await user.click(within(dispatch).getByRole("button", { name: "Stop menu" }));
    await user.click(within(dispatch).getByRole("button", { name: "Stop running (1)" }));
    await user.click(within(dispatch).getByRole("button", { name: "Confirm stop" }));
    await waitFor(() => expect(fake.callsTo("tasks.cancel")).toEqual([expect.objectContaining({ params: expect.objectContaining({ task_id: "t1" }) })]));

    // Queue settings inside the Stop menu opens Settings > Limits.
    await user.click(within(dispatch).getByRole("button", { name: "Stop menu" }));
    await user.click(within(dispatch).getByRole("button", { name: "Queue settings" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "settings", settingsPage: "limits" });
  });

  it("flashes Local agents and names the meter holding the closed load gate", async () => {
    const fake = liveDaemon();
    fake.stub("settings.get", {
      load: { cpu_percent: 90, memory_percent: 85, disk_percent: 90 },
      gate: {
        state: "closed",
        hold: { meter: "disk", mean_percent: 80, limit_percent: 90, reopen_percent: 80 },
        meters: [{ meter: "disk", state: "mean", mean_percent: 80 }],
      },
      feed: "sampler",
      work_paused: false,
    });
    const { panel, user } = await mountPanel(fake);
    await waitFor(() => expect(detailsFor(panel, "Local agents")).toHaveClass("activity-group-attention-waiting"));
    expect(within(panel).getByTestId("activity-slots")).toHaveTextContent("1 running · 2 max · blocked");
    await expandSection(user, panel, "Local agents");
    expect(within(panel).getByTestId("activity-blocked")).toHaveTextContent("2 queued tasks cannot start.");
    expect(within(panel).getByTestId("activity-blocked-load")).toHaveTextContent(
      "The machine load gate is closed. Average disk use is just over 80% over the last minute. " +
        "Once closed, the gate opens only when disk use averages 80% or lower, 10 points under its 90% limit. " +
        "Free disk space on this machine, or raise the disk limit in Queue settings.",
    );
  });

  it("keeps the badge, Review nav count and top-bar count equal", async () => {
    const { panel } = await mountPanel(liveDaemon());
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("1");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("1 need you");
    expect(within(panel).getByRole("link", { name: /^Attention: 1 require attention$/ })).toBeInTheDocument();
  });

  it("marks the Attention block as waiting when at least 1 item needs the user and clears it at 0", async () => {
    const fake = liveDaemon();
    const { panel } = await mountPanel(fake);
    await waitFor(() =>
      expect(within(panel).getByTestId("activity-attention")).toHaveClass("activity-group-attention-waiting"),
    );
    fake.approvals = [mkApproval("a2", "t2", "approved")];
    act(() => fake.emit(mkEvent(1, "t1", null, "ApprovalResolved")));
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("0"));
    expect(within(panel).getByTestId("activity-attention")).not.toHaveClass("activity-group-attention-waiting");
  });

  function stubQuestion(fake: FakeDaemon, overrides: { deferred_until?: string | null; state?: string } = {}) {
    fake.stub("decisions.list", {
      questions: [
        {
          id: "q-1",
          task_id: "t1",
          task_title: "objective of t1",
          question: "Ship now?",
          options: ["Yes", "No"],
          deferred_until: null,
          state: "open",
          created_at: "2026-11-29T00:00:00Z",
          ...overrides,
        },
      ],
    });
  }

  it("marks the Attention block as waiting for a non-deferred open question even with 0 approvals", async () => {
    const fake = liveDaemon();
    fake.approvals = [];
    stubQuestion(fake);
    const { panel } = await mountPanel(fake);
    await waitFor(() =>
      expect(within(panel).getByTestId("activity-attention")).toHaveClass("activity-group-attention-waiting"),
    );
  });

  it("counts an open question on the Attention link, matching the badge", async () => {
    const fake = liveDaemon();
    fake.approvals = [];
    stubQuestion(fake);
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(within(panel).getByRole("link", { name: /^Attention: 1 require attention$/ })).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-status")).toHaveTextContent("1 require attention");
  });

  it("shows 0 on the Attention link when the only question is deferred, as the badge does not count it", async () => {
    const fake = liveDaemon();
    fake.approvals = [];
    stubQuestion(fake, { deferred_until: "2099-01-01" });
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("0"));
    expect(within(panel).getByRole("link", { name: /^Attention: 0 require attention$/ })).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-attention")).not.toHaveClass("activity-group-attention-waiting");
  });

  it("marks a stalled running task in the activity panel and no other running task", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [
      mkTask("s1", REPO, { state: "Running", stalled: { for_ms: 9 * 60_000 } }),
      mkTask("r2", REPO, { state: "Running" }),
    ];
    const { panel } = await mountPanel(fake);
    const running = await within(panel).findByTestId("activity-queue-running");
    const stalled = within(running).getByTestId("activity-task-s1");
    expect(within(stalled).getByText("Stalled")).toBeInTheDocument();
    expect(within(stalled).getByText("No events for 9 min; files unchanged since the last check")).toBeInTheDocument();
    expect(within(within(running).getByTestId("activity-task-r2")).queryByText("Stalled")).not.toBeInTheDocument();
  });

  it("splits the queue into running, up next and waiting", async () => {
    const { panel } = await mountPanel(liveDaemon());
    const waiting = await within(panel).findByTestId("activity-queue-waiting");
    expect(within(waiting).getByTestId("activity-task-t3")).toBeInTheDocument();
    expect(within(waiting).getByText("Waiting on a dependency")).toBeInTheDocument();
    expect(within(within(panel).getByTestId("activity-queue-running")).getByTestId("activity-task-t1")).toBeInTheDocument();
    const upNext = within(panel).getByTestId("activity-queue-up-next");
    expect(within(upNext).getByTestId("activity-task-t2")).toBeInTheDocument();
    expect(within(upNext).getByText("First in queue")).toBeInTheDocument();
  });

  it("shows real slot limits and capacity reasons when more tasks are queued than slots", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [
      mkTask("r1", REPO, { state: "Running" }),
      mkTask("r2", REPO, { state: "Running" }),
      mkTask("q1", REPO, { state: "Queued" }),
      mkTask("q2", REPO, { state: "Queued" }),
      mkTask("q3", REPO, { state: "Queued", contract: { dependencies: ["r1"] } }),
    ];
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("2 of 2 slots in use · 0 available"));
    const upNext = within(panel).getByTestId("activity-queue-up-next");
    expect(within(upNext).getByTestId("activity-task-q1")).toBeInTheDocument();
    expect(within(upNext).getByTestId("activity-task-q2")).toBeInTheDocument();
    expect(within(upNext).getAllByText("Waiting for capacity")).toHaveLength(2);
    expect(within(upNext).getAllByText("All 2 worker slots are in use.")).toHaveLength(2);
    expect(within(within(panel).getByTestId("activity-queue-waiting")).getByTestId("activity-task-q3")).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-status")).toHaveTextContent("2 running, 3 queued");
  });

  it("refreshes the live queue after the daemon reconnects", async () => {
    const fake = liveDaemon();
    const { panel, services } = await mountPanel(fake);
    await waitFor(() =>
      expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("1 of 2 slots in use"),
    );

    const generation = services.connection.getSnapshot().generation;
    fake.tasks = [
      mkTask("t1", REPO, { state: "Running" }),
      mkTask("t2", REPO, { state: "Running" }),
      mkTask("q1", REPO, { state: "Queued" }),
      mkTask("q2", REPO, { state: "Queued" }),
      mkTask("q3", REPO, { state: "Queued", contract: { dependencies: ["t1"] } }),
    ];
    act(() => fake.drop());

    await waitFor(() => {
      expect(services.connection.getSnapshot().status).toBe("connected");
      expect(services.connection.getSnapshot().generation).toBeGreaterThan(generation);
    });
    await waitFor(() => {
      expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("2 of 2 slots in use · 0 available");
      expect(within(panel).getByTestId("activity-status")).toHaveTextContent("2 running, 3 queued");
    });
    const upNext = within(panel).getByTestId("activity-queue-up-next");
    expect(within(upNext).getAllByText("All 2 worker slots are in use.")).toHaveLength(2);
    const waiting = within(panel).getByTestId("activity-queue-waiting");
    expect(within(waiting).getByTestId("activity-task-q3")).toBeInTheDocument();
    expect(within(waiting).getByText("Waiting for t1.")).toBeInTheDocument();
  });

  it("shows slots as unavailable, never zero or sample numbers, when queue.snapshot is malformed", async () => {
    const fake = liveDaemon();
    fake.stub("queue.snapshot", {});
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("not available"));
    expect(within(panel).getByTestId("activity-slots-value")).not.toHaveTextContent(/\b0 of\b/);
    expect(panel).not.toHaveTextContent("20 of 24");
  });

  it("reports attention as not available, not as zero, when only approvals.list fails", async () => {
    const fake = liveDaemon();
    fake.failNext("approvals.list", { code: -32603, message: "approvals boom" }, 20);
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-status")).toHaveTextContent("attention not available"));
    expect(within(panel).getByRole("link", { name: /^Attention: attention count not available$/ })).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("of");
    expect(within(panel).getByTestId("activity-task-t1")).toBeInTheDocument();
  });

  it("keeps queue and slots and says task details are missing when only tasks.list fails", async () => {
    const fake = liveDaemon();
    fake.failNext("tasks.list", { code: -32603, message: "tasks boom" }, 20);
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-tasks-degraded")).toHaveTextContent(/tasks boom/));
    expect(within(panel).getByTestId("activity-task-t1")).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-slots-value")).toHaveTextContent("of");
  });

  it("updates queue and attention count when a live event arrives", async () => {
    const fake = liveDaemon();
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("1"));
    await waitFor(() => expect(fake.callsTo("events.subscribe")).toHaveLength(1));
    fake.tasks = [...fake.tasks, mkTask("t4", REPO, { state: "Running" })];
    fake.approvals = [...fake.approvals, mkApproval("a3", "t4")];
    act(() => fake.emit(mkEvent(1, "t4", null, "TaskAdmitted")));
    await waitFor(() => {
      expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("2");
      expect(within(panel).getByTestId("activity-task-t4")).toBeInTheDocument();
      expect(within(panel).getByRole("link", { name: /^Attention: 2 require attention$/ })).toBeInTheDocument();
      expect(screen.getByTestId("nav-review-count")).toHaveTextContent("2");
      expect(screen.getByTestId("top-need-you")).toHaveTextContent("2 need you");
    });
  });

  it("stops a task through tasks.cancel only after confirmation", async () => {
    const fake = liveDaemon();
    const { panel, user } = await mountPanel(fake);
    const stop = await within(panel).findByRole("button", { name: /Stop objective of t1/ });
    await user.click(stop);
    expect(fake.callsTo("tasks.cancel")).toHaveLength(0);
    await user.click(within(panel).getByRole("button", { name: "Keep" }));
    expect(fake.callsTo("tasks.cancel")).toHaveLength(0);
    expect(within(panel).getByRole("button", { name: /Stop objective of t1/ })).toHaveFocus();
    await user.click(within(panel).getByRole("button", { name: /Stop objective of t1/ }));
    fake.delayNext("tasks.cancel", 150);
    await user.click(within(panel).getByRole("button", { name: "Confirm stop" }));
    const row = within(panel).getByTestId("activity-task-t1");
    expect(within(row).getByRole("button", { name: "Confirm stop" })).toHaveAttribute("aria-busy", "true");
    expect(within(row).getByText("Stopping…")).toBeInTheDocument();
    await waitFor(() => expect(fake.callsTo("tasks.cancel")).toHaveLength(1));
    await waitFor(() => expect(within(panel).queryByTestId("activity-task-t1")).not.toBeInTheDocument());
    expect(fake.callsTo("tasks.cancel")[0].params).toMatchObject({ task_id: "t1" });
    await waitFor(() => expect(within(panel).getByTestId("activity-notice")).toHaveTextContent("not proof"));
    await waitFor(() => expect(within(panel).getByTestId("activity-notice")).toHaveFocus());
  });

  it("keeps a failed stop beside its row, and Retry sends the stop again", async () => {
    const fake = liveDaemon();
    fake.failNext("tasks.cancel", { code: -32011, message: "task is Succeeded; it cannot be canceled" });
    const { panel, user } = await mountPanel(fake);
    const row = await within(panel).findByTestId("activity-task-t1");
    await user.click(within(row).getByRole("button", { name: /Stop objective of t1/ }));
    await user.click(within(row).getByRole("button", { name: "Confirm stop" }));
    expect(await within(row).findByRole("alert")).toHaveTextContent("Stopping the task failed");
    expect(within(panel).queryByTestId("activity-notice")).not.toBeInTheDocument();
    await user.click(within(row).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(fake.callsTo("tasks.cancel")).toHaveLength(2));
    expect(fake.callsTo("tasks.cancel")[1].params).toMatchObject({ task_id: "t1" });
  });

  it("tells the operator how to retry a cloud stop when sign-in has expired", async () => {
    const fake = liveDaemon();
    fake.tasks[0] = mkTask("t1", REPO, { state: "Running", placement: "cloud" });
    fake.failNext("tasks.cancel", { code: -32602, message: "cloud_sign_in_required" });
    const { panel, user } = await mountPanel(fake);
    const row = await within(panel).findByTestId("activity-task-t1");
    await user.click(within(row).getByRole("button", { name: /Stop objective of t1/ }));
    await user.click(within(row).getByRole("button", { name: "Confirm stop" }));

    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("Stopping the task failed. The daemon's cloud sign-in is missing or expired.");
    expect(alert).toHaveTextContent("Run gcloud auth login on this machine for CLI sign-in.");
    expect(alert).toHaveTextContent("renew the file set by GOOGLE_APPLICATION_CREDENTIALS if configured");
    expect(alert).toHaveTextContent("Otherwise, run gcloud auth application-default login.");
    await user.click(within(row).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(panel).getByTestId("activity-notice")).toHaveTextContent(
      "Stop request acknowledged; the daemon now records t1 as Canceled.",
    ));
  });

  it("offers Force stop only for Running local or started placed cloud tasks", async () => {
    const fake = liveDaemon();
    fake.tasks.push(
      runningCloudTask("t4"),
      mkTask("t5", REPO, { state: "Verifying" }),
      mkTask("t6", REPO, { state: "Running", placement: "cloud" }),
      mkTask("t7", REPO, { state: "Running", placement: "unknown" }),
      mkTask("t8", REPO, { state: "Running" }),
    );
    fake.stub("queue.snapshot", () => {
      const snapshot = fakeQueueSnapshot(fake.tasks, fake.queue);
      return {
        ...snapshot,
        running: snapshot.running.map((entry) => entry.task_id === "t8" ? { ...entry, placement: undefined } : entry),
      };
    });
    const { panel } = await mountPanel(fake);
    await within(panel).findByTestId("activity-task-t1");
    expect(within(panel).getAllByRole("button", { name: /^Force stop / })).toEqual([
      within(panel).getByRole("button", { name: /^Force stop objective of t1/ }),
      within(panel).getByRole("button", { name: /^Force stop objective of t4/ }),
    ]);
    expect(within(panel).getByRole("button", { name: /^Stop objective of t8/ })).toBeEnabled();
  });

  it("disables Force stop without the tasks capability", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ["projects", "approvals", "events", "queue"];
    fake.projects = [{ id: REPO }];
    fake.tasks = [mkTask("t1", REPO, { state: "Running" })];
    const { panel } = await mountPanel(fake);
    const row = await within(panel).findByTestId("activity-task-t1");
    expect(within(row).getByRole("button", { name: /^Force stop / })).toBeDisabled();
  });

  it("targets verified local processes only after confirmation and reports that some may remain", async () => {
    const fake = liveDaemon();
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "unconfirmed", reason: "local_stop_unverified" },
      audit_recorded: true,
    }));
    const { panel, user } = await mountPanel(fake);
    await user.click(await within(panel).findByRole("button", { name: /^Force stop objective of t1/ }));
    expect(within(panel).getByText(/Force stop targets verified processes linked to this task. Some processes may remain/)).toBeInTheDocument();
    await user.click(within(panel).getByRole("button", { name: "Keep" }));
    expect(fake.callsTo("tasks.force_stop")).toHaveLength(0);
    expect(within(panel).getByRole("button", { name: /^Force stop objective of t1/ })).toHaveFocus();

    await user.click(within(panel).getByRole("button", { name: /^Force stop objective of t1/ }));
    fake.delayNext("tasks.force_stop", 150);
    await user.click(within(panel).getByRole("button", { name: "Confirm force stop" }));
    const row = within(panel).getByTestId("activity-task-t1");
    expect(within(row).getByRole("button", { name: "Confirm force stop" })).toHaveAttribute("aria-busy", "true");
    expect(within(row).getByText("Force stopping…")).toBeInTheDocument();
    await waitFor(() => expect(fake.callsTo("tasks.force_stop")).toHaveLength(1));
    expect(fake.callsTo("tasks.cancel")).toHaveLength(0);
    expect(fake.callsTo("tasks.force_stop")[0].params).toMatchObject({ task_id: "t1" });
    const notice = await within(row).findByText(/Some may still be running/);
    expect(notice).toHaveTextContent("Force stop is not confirmed.");
    expect(notice.closest(".ps-notice")).toHaveClass("ps-notice-warn");
  });

  it("warns before asking the cloud platform to end a run and reports missing confirmation honestly", async () => {
    const fake = liveDaemon();
    fake.tasks[0] = runningCloudTask("t1");
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "unconfirmed", reason: "cloud_stop_pending", detail: "cancel_requested" },
      audit_recorded: true,
    }));
    const { panel, user } = await mountPanel(fake);
    await user.click(await within(panel).findByRole("button", { name: /^Force stop objective of t1/ }));
    expect(
      within(panel).getByText(
        "Force stop asks the cloud platform to end this run and waits for confirmation. Unsaved work may be lost.",
      ),
    ).toBeInTheDocument();
    await user.click(within(panel).getByRole("button", { name: "Confirm force stop" }));
    const notice = await within(panel).findByText(/Force stop is not confirmed/);
    expect(notice).toHaveTextContent("The service reports: cancel_requested.");
    expect(notice).toHaveTextContent("The task is Running.");
    expect(notice.textContent).not.toMatch(/stopped/i);
    expect(notice.closest(".ps-notice")).toHaveClass("ps-notice-warn");
  });

  it("allows stopping another row while a cloud force stop is pending", async () => {
    const fake = liveDaemon();
    fake.tasks[0] = runningCloudTask("t1");
    fake.delayNext("tasks.force_stop", 1200);
    fake.stub("tasks.force_stop", () => ({
      task: fake.tasks[0],
      outcome: { proof: "unconfirmed", reason: "cloud_stop_pending" },
      audit_recorded: true,
    }));
    const { panel, user } = await mountPanel(fake);
    const localRow = await within(panel).findByTestId("activity-task-t2");
    await user.click(await within(panel).findByRole("button", { name: /^Force stop objective of t1/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm force stop" }));
    await user.click(within(localRow).getByRole("button", { name: /^Stop / }));
    const confirmStop = within(localRow).getByRole("button", { name: "Confirm stop" });
    expect(confirmStop).toHaveFocus();
    await user.click(confirmStop);
    expect(within(panel).getByRole("button", { name: "Confirm force stop" })).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(fake.callsTo("tasks.cancel")[0]?.params).toMatchObject({ task_id: "t2" }));
    const localNotice = await within(panel).findByTestId("activity-notice");
    await waitFor(() => expect(localNotice).toHaveTextContent("the daemon now records t2 as Canceled"));
    expect(within(panel).getByText("Force stopping…")).toBeInTheDocument();
    const cloudRow = within(panel).getByTestId("activity-task-t1");
    expect(await within(cloudRow).findByText(/Force stop is not confirmed/)).toBeInTheDocument();
    expect(localNotice).toHaveFocus();
  });

  it("keeps the cloud proof visible and retries an unrecorded audit with the same request", async () => {
    const fake = liveDaemon();
    fake.tasks[0] = runningCloudTask("t1");
    let auditRecorded = false;
    fake.stub("tasks.force_stop", () => {
      fake.tasks[0] = { ...fake.tasks[0], state: "Cancelled" };
      return {
        task: fake.tasks[0],
        outcome: { proof: "cloud_cancelled" },
        audit_recorded: auditRecorded,
      };
    });
    const { panel, user } = await mountPanel(fake);
    await user.click(await within(panel).findByRole("button", { name: /^Force stop objective of t1/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm force stop" }));
    const notice = await within(panel).findByText(/could not be recorded in the audit trail/);
    expect(notice).toHaveTextContent("The cloud service confirmed the run cancelled.");
    expect(notice.closest(".ps-notice")).toHaveClass("ps-notice-warn");
    auditRecorded = true;
    await user.click(within(panel).getByRole("button", { name: "Retry audit" }));
    await waitFor(() => expect(fake.callsTo("tasks.force_stop")).toHaveLength(2));
    expect(fake.callsTo("tasks.force_stop")[1].params).toEqual(fake.callsTo("tasks.force_stop")[0].params);
    await waitFor(() => expect(within(panel).queryByText(/could not be recorded in the audit trail/)).not.toBeInTheDocument());
    expect(await within(panel).findByText(/The cloud service confirmed the run cancelled/)).toBeInTheDocument();
  });

  it("tells an older daemon's operator that Force stop is unsupported", async () => {
    const fake = liveDaemon();
    const { panel, user } = await mountPanel(fake);
    await user.click(await within(panel).findByRole("button", { name: /^Force stop objective of t1/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm force stop" }));
    expect(await within(panel).findByRole("alert")).toHaveTextContent("This daemon does not support Force stop. Update MCAO.");
  });

  it("stops a Verifying task through tasks.cancel", async () => {
    const fake = liveDaemon();
    fake.tasks.push(mkTask("t5", REPO, { state: "Verifying" }));
    const { panel, user } = await mountPanel(fake);
    await user.click(await within(panel).findByRole("button", { name: /Stop objective of t5/ }));
    await user.click(within(panel).getByRole("button", { name: "Confirm stop" }));
    await waitFor(() => expect(fake.callsTo("tasks.cancel")).toHaveLength(1));
    expect(fake.callsTo("tasks.cancel")[0].params).toMatchObject({ task_id: "t5" });
  });

  it("offers no Stop for Succeeded or Failed tasks", async () => {
    const fake = liveDaemon();
    fake.tasks.push(mkTask("t6", REPO, { state: "Succeeded" }), mkTask("t7", REPO, { state: "Failed" }));
    const { panel } = await mountPanel(fake);
    await within(panel).findByRole("button", { name: /Stop objective of t1/ });
    expect(within(panel).queryByRole("button", { name: /Stop objective of t[67]/ })).not.toBeInTheDocument();
  });

  it("disables Stop with a reason when the daemon is not connected", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    const services = servicesFor(fake);
    render(<App services={services} shellSlots={{ activity: <ActivityPanel /> }} />);
    const panel = await screen.findByTestId("workspace-activity");
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("—"));
    expect(within(panel).queryByRole("button", { name: /^Stop .*\(/ })).not.toBeInTheDocument();
    expect(within(panel).getByText("Queue not available.")).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-badge")).toHaveTextContent(/not available/);
    expect(within(panel).getByTestId("activity-offline")).toHaveTextContent(/observed \d+ s ago/);
  });
});

describe("accessibility", () => {
  it("adds no landmark of its own: the trigger and card live in the shell, not an aside", async () => {
    const { panel } = await mountPanel(null);
    expect(screen.queryByRole("complementary", { name: "Workspace activity" })).not.toBeInTheDocument();
    expect(panel.querySelector("aside,nav,main,[role=complementary],[role=region]")).toBeNull();
  });

  it("toggles a focusable group header", async () => {
    const { panel, user } = await mountPanel(null);
    await expandSection(user, panel, "Execution queue");
    const summary = within(panel).getByText("Local agents", { selector: "summary > .ui-disclosure-title" }).closest("summary") as HTMLElement;
    const details = summary.parentElement as HTMLDetailsElement;
    expect(details.open).toBe(false);
    summary.focus();
    expect(summary).toHaveFocus();
    await user.click(summary);
    expect(details.open).toBe(true);
    await user.click(summary);
    expect(details.open).toBe(false);
  });

  it("makes Attention a link to the Review page, not a disclosure", async () => {
    const { panel, user, services } = await mountPanel(null);
    const attention = within(panel).getByRole("link", { name: /^Attention/ });
    expect(attention).toHaveAttribute("href", "#/review");
    expect(attention.closest("details")).toBeNull();
    expect(within(panel).queryByText("Review all decisions")).not.toBeInTheDocument();
    await user.click(attention);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review" });
  });

  it.each(["click", "Enter"])("opens Local agents from Workspace activity with %s", async (input) => {
    const { panel, user } = await mountPanel(null);
    await expandSection(user, panel, "Local agents");
    const link = within(detailsFor(panel, "Local agents")).getByRole("link", { name: "Open Local agents" });
    expect(link).toHaveAttribute("href", "#/agents");

    if (input === "click") {
      await user.click(link);
    } else {
      link.focus();
      await user.keyboard("{Enter}");
    }

    expect(await screen.findByRole("heading", { level: 1, name: "Local agents" })).toBeVisible();
  });
});

describe("workspace activity column", () => {
  it("starts expanded: a labeled trigger with aria-expanded=true and a visible card it controls", async () => {
    const { panel } = await mountPanel(null);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    const card = document.getElementById(trigger.getAttribute("aria-controls") ?? "");
    expect(card).not.toBeNull();
    expect(card).toBeVisible();
  });

  it("collapses and reopens from the trigger", async () => {
    const { panel, user } = await mountPanel(null);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    await user.click(trigger);
    const card = document.getElementById(trigger.getAttribute("aria-controls") ?? "");
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(card).not.toBeVisible();
    await user.click(trigger);
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(card).toBeVisible();
    expect(card).toHaveTextContent("Execution queue");
  });

  it("shows the attention count on the trigger, matching the pending approvals", async () => {
    const { panel } = await mountPanel(liveDaemon());
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    await waitFor(() => expect(within(trigger).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(trigger).toHaveAccessibleName(/1 require attention/);
  });

  it("the_count_is_unchanged_while_the_holds_have_not_loaded", async () => {
    const fake = liveDaemon();
    // The holds read never answers, so nothing is known to be held.
    fake.stub("holds.list", () => new Promise(() => undefined));
    const { panel } = await mountPanel(fake);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    await waitFor(() => expect(within(trigger).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("1");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("1 need you");
  });

  it("the_nav_the_top_bar_and_the_badge_agree_when_something_is_held", async () => {
    const fake = liveDaemon();
    fake.approvals = [mkApproval("a1", "t1"), mkApproval("a3", "t2")];
    fake.stub("holds.list", () => ({
      holds: [{ id: "h1", subject_kind: "approval", subject_id: "t1", until_date: "2099-01-01", state: "active" }],
    }));
    const { panel } = await mountPanel(fake);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    await waitFor(() => expect(within(trigger).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("1");
    expect(screen.getByTestId("nav-review-count")).toHaveAccessibleName("1 pending decisions: 1 approvals, 0 proposed actions");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("1 need you");
  });

  it("collapses on Escape inside the panel and returns focus to the trigger", async () => {
    const { panel, user } = await mountPanel(null);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    const summary = detailsFor(panel, "Local agents").querySelector("summary") as HTMLElement;
    summary.focus();
    await user.keyboard("{Escape}");
    expect(trigger).toHaveAttribute("aria-expanded", "false");
    expect(trigger).toHaveFocus();
  });

  it("ignores Escape pressed outside the panel", async () => {
    const { panel, user } = await mountPanel(null);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    // Focus in the rest of the shell, e.g. the top-bar search or the composer, must not collapse the column.
    (document.querySelector(".shell-topbar input") as HTMLElement).focus();
    await user.keyboard("{Escape}");
    expect(trigger).toHaveAttribute("aria-expanded", "true");
  });

  it("stays open when the pointer or focus leaves it: the column never covers the conversation", async () => {
    const { panel, user } = await mountPanel(null);
    const trigger = within(panel).getByRole("button", { name: /^Workspace activity/ });
    await user.click(detailsFor(panel, "Local agents").querySelector("summary") as HTMLElement);
    await user.click(document.body);
    (document.querySelector(".shell-topbar input") as HTMLElement).focus();
    expect(trigger).toHaveAttribute("aria-expanded", "true");
    expect(document.getElementById(trigger.getAttribute("aria-controls") ?? "")).toBeVisible();
  });

  it("starts queue, slots and every queue row collapsed", async () => {
    const { panel, user } = await mountPanel(null);
    for (const title of ["Execution queue", "Local agents", "Cloud agents"]) expect(detailsFor(panel, title).open).toBe(false);
    await expandSection(user, panel, "Execution queue");
    // Running is a labeled group, not a disclosure; its rows (and their Stop control) stay collapsed.
    expect(within(panel).getByRole("group", { name: "Running" })).toBeInTheDocument();
    const runningRow = within(panel).getByText("Add refresh-token expiry", { selector: ".activity-item-title" }).closest("details") as HTMLDetailsElement;
    expect(runningRow.open).toBe(false);
    await user.click(runningRow.querySelector("summary") as HTMLElement);
    expect(runningRow.open).toBe(true);
    expect(within(runningRow).getByRole("button", { name: /^Stop Add refresh-token expiry/ })).toBeInTheDocument();
  });

  it("shows System Usage expanded as the last section", async () => {
    const { panel } = await mountPanel(null);
    const sections = panel.querySelector(".activity-sections") as HTMLElement;
    const last = sections.lastElementChild as HTMLElement;
    expect(last).toBe(within(panel).getByTestId("resource-strip"));
    expect(last).toHaveAttribute("open");
    expect(panel.querySelector('[data-testid="activity-card"]')).toContainElement(last);
  });

  it("keeps the honest empty state inside the expanded queue and shows 0 on the Attention link", async () => {
    const fake = liveDaemon();
    fake.approvals = [];
    const { panel, user } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-status")).toHaveTextContent("0 require attention"));
    await expandSection(user, panel, "Execution queue");
    expect(within(panel).getByRole("group", { name: "Unclassified" })).toHaveTextContent("Every queued task has a reported wait reason.");
    expect(within(panel).getByRole("link", { name: /^Attention: 0 require attention$/ })).toBeInTheDocument();
  });
});

describe("pending decision count", () => {
  const pendingWire = (id: string) => ({
    id,
    turn_id: "turn-1",
    index: 0,
    kind: "task.propose",
    params: { kind: "task.propose", project: "p-1", objective: "Add unit tests", agent: "codex" },
    digest: "d".repeat(64),
    depends_on: null,
    state: "pending",
    result_ref: null,
    error_code: null,
    denial: null,
    target: { project_name: "alpha" },
    created_at: "2026-11-10T21:00:00Z",
    updated_at: "2026-11-10T21:00:00Z",
    scope: { kind: "global" },
  });

  /** One pending approval (a1) plus `count` pending proposed actions the test can shorten later. */
  function daemonWithProposals(count: number, more = false) {
    const fake = liveDaemon();
    let list = Array.from({ length: count }, (_, index) => pendingWire(`proposal-${index + 1}`));
    fake.stub("actions.pending", () => ({ proposals: list, more }));
    return { fake, keep: (kept: number) => (list = list.slice(0, kept)) };
  }

  it("nav_top_bar_and_activity_badge_show_pending_approvals_plus_proposed_actions_as_one_number", async () => {
    const { fake } = daemonWithProposals(2);
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(screen.getByTestId("nav-review-count")).toHaveTextContent("3"));
    expect(screen.getByTestId("nav-review-count")).toHaveAccessibleName("3 pending decisions: 1 approvals, 2 proposed actions");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("3 need you");
    expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("3");
    expect(within(panel).getByRole("button", { name: /^Workspace activity/ })).toHaveAccessibleName(/3 require attention/);
    await waitFor(() => expect(within(panel).getByTestId("activity-status")).toHaveTextContent("3 require attention"));
  });

  it("the_count_drops_in_all_three_places_when_a_proposal_is_decided_and_the_list_is_read_again", async () => {
    const { fake, keep } = daemonWithProposals(2);
    const { services, panel } = await mountPanel(fake);
    await waitFor(() => expect(screen.getByTestId("nav-review-count")).toHaveTextContent("3"));
    keep(1);
    await act(async () => services.data.refreshProposals());
    await waitFor(() => {
      expect(screen.getByTestId("nav-review-count")).toHaveTextContent("2");
      expect(screen.getByTestId("top-need-you")).toHaveTextContent("2 need you");
      expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("2");
    });
  });

  it("the_activity_panel_and_the_default_slots_read_n_plus_when_more_proposals_are_waiting", async () => {
    const { fake } = daemonWithProposals(2, true);
    fake.approvals = [];
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("2+"));
    expect(within(panel).getByRole("link", { name: /^Attention: 2\+ require attention$/ })).toBeInTheDocument();
    expect(within(panel).getByTestId("activity-status")).toHaveTextContent("2+ require attention");
    expect(within(panel).getByRole("button", { name: /^Workspace activity/ })).toHaveAccessibleName(/2\+ require attention/);
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("2+");
    expect(screen.getByTestId("nav-review-count")).toHaveAccessibleName("2+ pending decisions: 0 approvals, 2+ proposed actions");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("2+ need you");
  });

  it("all_three_places_show_a_dash_while_the_proposals_list_has_not_loaded_though_approvals_have", async () => {
    const { fake } = daemonWithProposals(1);
    fake.failNext("actions.pending", { code: -32603, message: "store busy" }, 20);
    const { services, panel } = await mountPanel(fake);
    await waitFor(() => {
      expect(services.data.getSnapshot().approvals.status).toBe("ready");
      expect(services.data.getSnapshot().proposals.status).toBe("error");
    });
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("—");
    expect(screen.getByTestId("nav-review-count")).toHaveAccessibleName("pending decisions: not available");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("— need you");
    expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("—");
  });

  it("the_attention_link_counts_pending_proposed_actions", async () => {
    const { fake } = daemonWithProposals(1);
    fake.approvals = [];
    const { panel } = await mountPanel(fake);
    await waitFor(() => expect(within(panel).getByTestId("activity-badge")).toHaveTextContent("1"));
    expect(within(panel).getByRole("link", { name: /^Attention: 1 require attention$/ })).toBeInTheDocument();
  });
});

describe("Activity panel low-battery pause", () => {
  it("shows a low-battery pause as its own status, apart from a manual pause", async () => {
    const fake = liveDaemon();
    fake.stub("settings.get", () => ({
      load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
      gate: { state: "open", hold: null, meters: [] },
      feed: "sampler",
      work_paused: false,
      low_battery_threshold_percent: 20,
      low_battery: { supported: true, paused: true, percent: 14, on_ac_power: false },
    }));
    const { panel, dispatch } = await mountPanel(fake);
    const status = await within(dispatch).findByRole("status", { name: "Work status: paused for low battery" });
    expect(status).toHaveTextContent("Paused: battery low");
    expect(await within(panel).findByTestId("activity-blocked-battery")).toHaveTextContent("paused for low battery");
    expect(within(dispatch).getByRole("button", { name: "Pause new dispatch" })).toBeInTheDocument();
  });

  it("reports a manual pause ahead of a low-battery pause", async () => {
    const fake = liveDaemon();
    fake.stub("settings.get", () => ({
      load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
      gate: { state: "open", hold: null, meters: [] },
      feed: "sampler",
      work_paused: true,
      low_battery_threshold_percent: 20,
      low_battery: { supported: true, paused: true, percent: 14, on_ac_power: false },
    }));
    const { dispatch } = await mountPanel(fake);
    expect(await within(dispatch).findByRole("status", { name: "Work status: paused" })).toHaveTextContent("Work paused");
    expect(within(dispatch).getByRole("button", { name: "Resume dispatch" })).toBeInTheDocument();
  });

  it("keeps Stop menu openable to reach Queue settings when no tasks are running or queued", async () => {
    const fake = liveDaemon();
    fake.tasks = [];
    const { dispatch, user, services } = await mountPanel(fake);
    const stop = within(dispatch).getByRole("button", { name: "Stop menu" });
    expect(stop).toBeEnabled();
    await user.click(stop);
    expect(within(dispatch).getByText("No running or queued tasks to stop.")).toBeInTheDocument();
    await user.click(within(dispatch).getByRole("button", { name: "Queue settings" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "settings", settingsPage: "limits" });
  });
});

describe("older daemon without the low-battery fields", () => {
  it("pauses and resumes dispatch with work_paused alone and shows no battery state", async () => {
    const fake = liveDaemon();
    let settings = {
      load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
      gate: { state: "open", hold: null, meters: [] },
      feed: "sampler",
      work_paused: false,
    };
    fake.stub("settings.get", () => settings);
    fake.stub("settings.set", (params: Record<string, unknown>) => {
      // An older daemon refuses any key it does not know, so a battery key in the patch would fail the pause.
      const unknown = Object.keys(params).find((key) => key !== "idempotency_key" && key !== "work_paused");
      if (unknown) throw new StubRpcError(-32602, `unknown field ${unknown}`);
      if (typeof params.work_paused === "boolean") settings = { ...settings, work_paused: params.work_paused };
      return settings;
    });
    const { panel, dispatch, user } = await mountPanel(fake);
    await expandSection(user, panel, "Local agents");
    expect(await within(dispatch).findByRole("status", { name: "Work status: running" })).toHaveTextContent("Dispatch active");
    expect(within(panel).queryByTestId("activity-blocked-battery")).toBeNull();
    expect(within(dispatch).queryByText("Paused: battery low")).toBeNull();

    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));
    expect(await within(dispatch).findByRole("status", { name: "Work status: paused" })).toHaveTextContent("Work paused");
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({ idempotency_key: expect.any(String), work_paused: true });

    const resume = within(dispatch).getByRole("button", { name: "Resume dispatch" });
    await waitFor(() => expect(resume).not.toHaveAttribute("aria-busy"));
    await user.click(resume);
    expect(await within(dispatch).findByRole("status", { name: "Work status: running" })).toHaveTextContent("Dispatch active");
    expect(fake.callsTo("settings.set")[1]?.params).toEqual({ idempotency_key: expect.any(String), work_paused: false });
  });
});

describe("running task Open agent link", () => {
  async function expandRow(user: Tester, row: HTMLElement) {
    const details = row.querySelector("details") as HTMLDetailsElement;
    if (!details.open) await user.click(details.querySelector("summary") as HTMLElement);
    return details;
  }

  it("renders an Open agent link for every actively running task and navigates on click", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [
      mkTask("task-run-1", REPO, { state: "Running" }),
      mkTask("task/run 2", REPO, { state: "Verifying" }),
    ];
    const { panel, user, services } = await mountPanel(fake);
    await expandSection(user, panel, "Execution queue");

    const runningGroup = await within(panel).findByTestId("activity-queue-running");
    const runRow = within(runningGroup).getByTestId("activity-task-task-run-1");
    await expandRow(user, runRow);

    const openLink = within(runRow).getByRole("link", { name: "Open agent window for objective of task-run-1 (task-run-1)" });
    expect(openLink).toHaveTextContent("Open agent");
    expect(openLink).toHaveAttribute("data-testid", "activity-task-open-task-run-1");
    expect(openLink).toHaveAttribute("href", "#/agents?task=task-run-1");
    expect(openLink.closest("summary")).toBeNull();
    expect(openLink.closest(".activity-row-actions")).not.toBeNull();
    expect(within(openLink.closest(".activity-row-actions") as HTMLElement).getByRole("button", { name: /Stop objective of task-run-1/ })).toBeInTheDocument();

    const verifyingRow = within(runningGroup).getByTestId("activity-task-task/run 2");
    await expandRow(user, verifyingRow);
    const verifyingLink = within(verifyingRow).getByRole("link", { name: "Open agent window for objective of task/run 2 (task/run 2)" });
    expect(verifyingLink).toHaveAttribute("href", "#/agents?task=task%2Frun%202");

    await user.click(openLink);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents", taskId: "task-run-1" });
  });

  it("keeps the Open agent link usable when Stop is disabled", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ["projects", "approvals", "events", "queue"];
    fake.projects = [{ id: REPO }];
    fake.tasks = [mkTask("task-run-1", REPO, { state: "Running" })];
    const { panel, user, services } = await mountPanel(fake);
    await expandSection(user, panel, "Execution queue");

    const runRow = await within(panel).findByTestId("activity-task-task-run-1");
    await expandRow(user, runRow);

    const stopBtn = within(runRow).getByRole("button", { name: /Stop/ });
    expect(stopBtn).toBeDisabled();

    const openLink = within(runRow).getByTestId("activity-task-open-task-run-1");
    expect(openLink).toHaveAttribute("href", "#/agents?task=task-run-1");
    await user.click(openLink);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents", taskId: "task-run-1" });
  });

  it("renders Open agent only in the Running group and not in queued groups", async () => {
    const fake = liveDaemon();
    const { panel, user } = await mountPanel(fake);
    await expandSection(user, panel, "Execution queue");

    const runningGroup = await within(panel).findByTestId("activity-queue-running");
    const upNextGroup = within(panel).getByTestId("activity-queue-up-next");
    const waitingGroup = within(panel).getByTestId("activity-queue-waiting");

    await expandRow(user, within(runningGroup).getByTestId("activity-task-t1"));
    await expandRow(user, within(upNextGroup).getByTestId("activity-task-t2"));
    await expandRow(user, within(waitingGroup).getByTestId("activity-task-t3"));

    expect(within(runningGroup).getByTestId("activity-task-open-t1")).toBeInTheDocument();
    expect(upNextGroup.querySelectorAll('[data-testid^="activity-task-open-"]')).toHaveLength(0);
    expect(waitingGroup.querySelectorAll('[data-testid^="activity-task-open-"]')).toHaveLength(0);
    expect(within(panel).getByTestId("activity-queue-unclassified").querySelectorAll('[data-testid^="activity-task-open-"]')).toHaveLength(0);
  });

  it("preserves the Stop confirmation flow and restores both Open agent and Stop on Keep", async () => {
    const fake = liveDaemon();
    const { panel, user } = await mountPanel(fake);
    await expandSection(user, panel, "Execution queue");

    const runRow = await within(panel).findByTestId("activity-task-t1");
    await expandRow(user, runRow);

    expect(within(runRow).getByTestId("activity-task-open-t1")).toBeVisible();
    await user.click(within(runRow).getByRole("button", { name: /Stop objective of t1/ }));

    expect(within(runRow).getByRole("button", { name: "Confirm stop" })).toBeVisible();
    expect(within(runRow).getByRole("button", { name: "Keep" })).toBeVisible();
    expect(within(runRow).queryByTestId("activity-task-open-t1")).not.toBeInTheDocument();

    await user.click(within(runRow).getByRole("button", { name: "Keep" }));

    expect(within(runRow).getByTestId("activity-task-open-t1")).toBeVisible();
    expect(within(runRow).getByRole("button", { name: /Stop objective of t1/ })).toBeVisible();
  });

  it("alerts when queued cloud tasks are blocked on cloud sign-in", async () => {
    const fake = liveDaemon();
    fake.stub("queue.snapshot", {
      as_of_sequence: 1,
      epoch: "epoch-1",
      limits: { max_concurrent_workers: 10, max_workers_per_project: 2 },
      dispatch_blocked: false,
      running: [],
      queued: [],
      cloud: { running: 0, queued: 2, max_concurrent_runs: 37, wait_reason: "cloud_sign_in_required" },
    });
    const { panel, user } = await mountPanel(fake);

    const alert = await within(panel).findByTestId("activity-cloud-sign-in");
    expect(alert).toHaveAttribute("role", "alert");
    expect(alert).toHaveTextContent("Cloud sign-in required. 2 queued cloud tasks cannot start.");
    expect(alert).toHaveTextContent("gcloud auth login");
    expect(within(detailsFor(panel, "Local agents")).getByText("0 running · 10 max", { exact: true })).toBeVisible();
    const cloud = within(detailsFor(panel, "Cloud agents"));
    expect(cloud.getByText("0 running · 37 max", { exact: true })).toBeVisible();
    await expandSection(user, panel, "Cloud agents");
    expect(cloud.getByText("2 queued", { exact: true })).toBeVisible();
  });

  it("shows cloud counts without inventing a maximum for an older daemon", async () => {
    const fake = liveDaemon();
    fake.stub("queue.snapshot", {
      as_of_sequence: 1,
      epoch: "epoch-1",
      limits: { max_concurrent_workers: 10, max_workers_per_project: 2 },
      dispatch_blocked: false,
      running: [],
      queued: [],
      cloud: { running: 0, queued: 2 },
    });
    const { panel, user } = await mountPanel(fake);

    const cloud = within(detailsFor(panel, "Cloud agents"));
    expect(await cloud.findByText("0 running · max unavailable", { exact: true })).toBeVisible();
    await expandSection(user, panel, "Cloud agents");
    expect(cloud.getByText("2 queued", { exact: true })).toBeVisible();
  });
});
