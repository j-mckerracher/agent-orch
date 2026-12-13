import { useEffect } from "react";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { FakeDaemon, mkApproval, mkSession, mkTask } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { CloudAgentsView } from "./CloudAgentsView";

const RUN = `run_${"0123456789abcdef".repeat(2)}`;
const NOT_CONFIGURED = /no cloud configuration/;

const FORM: Array<[label: string, value: string]> = [
  ["Task id", "DPES-881"],
];

function page(lines: string[], next: string | null) {
  return { attempt: 1, entries: [{ seq: 1, lines }], gaps: [], next_cursor: next, caught_up: next === null, watermark: 1 };
}

function statusFake(): FakeDaemon {
  const fake = new FakeDaemon();
  fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
  return fake;
}

async function mountCloudAgents(fake: FakeDaemon, openedRuns: readonly string[] = []) {
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 } });
  for (const id of openedRuns) services.cloudRuns.record(id, "running");
  function Dashboard() {
    useEffect(() => {
      services.connection.start();
      return () => {
        services.connection.stop();
        services.data.dispose();
      };
    }, []);
    return <ServicesProvider services={services}><CloudAgentsView /></ServicesProvider>;
  }
  const user = userEvent.setup();
  render(<Dashboard />);
  await waitFor(() => {
    expect(services.data.getSnapshot().tasks.status).toBe("ready");
    expect(services.data.getSnapshot().approvals.status).toBe("ready");
  });
  return { user, services };
}

async function openAgents(fake: FakeDaemon): Promise<UserEvent> {
  return (await mountCloudAgents(fake)).user;
}

async function openRun(user: UserEvent): Promise<void> {
  await user.type(screen.getByLabelText("Run id"), RUN);
  await user.click(screen.getByRole("button", { name: "Open run" }));
}

async function fillSubmitForm(user: UserEvent): Promise<void> {
  await user.click(screen.getByText("Submit a cloud run"));
  for (const [label, value] of FORM) await user.type(screen.getByLabelText(label), value);
}

describe("Cloud Agents", () => {
  it("keeps stale cloud state unknown while showing the real last-seen time and attempt", async () => {
    const fake = statusFake();
    const lastSeen = "2026-01-01T00:01:00Z";
    fake.tasks = [mkTask("cloud-task", "/code/agent-repo", {
      contract: { execution_target: "cloud" },
      state: "Running",
      cloud_run: { run_id: RUN, started_at: "2026-01-01T00:00:00Z", outcome_unknown: false, orchestrator: "Desktop reliability" },
    })];
    fake.stub("cloud.status", {
      run: { run_id: RUN, state: "running", attempt: 3, last_seen_at: lastSeen, freshness: "stale" },
      result_available: true,
    });
    const user = await openAgents(fake);

    expect(await screen.findByText(/Status delayed for 1 run/)).toBeInTheDocument();
    const table = screen.getByRole("table", { name: "Cloud runs" });
    expect(within(table).getByText("Unknown")).toBeInTheDocument();
    expect(within(table).getByText(/ago$/)).toHaveAttribute("datetime", lastSeen);
    const details = within(screen.getByRole("region", { name: "Run details" }));
    expect(details.getByText("3", { selector: "dd" })).toBeInTheDocument();
    expect(details.getByText("Desktop reliability", { selector: "dd" })).toBeInTheDocument();
    const activity = details.getAllByRole("listitem");
    expect(activity[0]).toHaveTextContent("Cloud worker last seen");
    expect(activity[1]).toHaveTextContent("Daemon recorded the cloud start");
    expect(within(screen.getByRole("region", { name: "Fleet token budget" })).getByText("Unavailable")).toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: "Evidence" }));
    expect(screen.getByText("The cloud service reports a result. This does not verify it.")).toBeInTheDocument();
    expect(screen.getByText("Verification evidence unavailable.")).toBeInTheDocument();
  });

  it("combines managed and opened runs, searches by repository or run id, and hands approval to Inbox", async () => {
    const REVIEW = `run_${"a".repeat(32)}`;
    const fake = statusFake();
    fake.stub("cloud.status", ({ run_id }: Record<string, unknown>) => ({
      run_id,
      state: run_id === REVIEW ? "succeeded" : "running",
      failure: null,
    }));
    fake.tasks = [
      mkTask("cloud-active", "/code/agent-repo", {
        contract: { execution_target: "cloud", title: "Trace startup" },
        state: "Running",
        cloud_run: { run_id: RUN, started_at: "2026-01-01T00:00:00Z", outcome_unknown: false, orchestrator: "Desktop reliability" },
        attempts: [{ id: "attempt-2", task_id: "cloud-active", attempt_number: 2, state: "Running" }],
        sessions: [mkSession("remote-session", { attempt_id: "attempt-2" })],
      }),
      mkTask("cloud-review", "/code/review-repo", {
        contract: { title: "Confirm import" },
        placement: "cloud",
        state: "Succeeded",
        events: ["TaskAdmitted", "VerificationPassed"],
        cloud_run: { run_id: REVIEW, started_at: null, outcome_unknown: false, orchestrator: "Global orchestrator" },
      }),
      mkTask("cloud-finished", "/code/old-repo", {
        contract: { execution_target: "cloud", title: "Finished cloud task" },
        state: "Failed",
      }),
      mkTask("local-active", "/code/local-repo", { contract: { title: "Keep local" }, state: "Running" }),
    ];
    fake.stub("tasks.recent_events", ({ task_id }: Record<string, unknown>) => task_id === "cloud-active" ? [{
      sequence: 1, kind: "task.transition", audit: "ExecutionStarted", created_at: "2026-01-01T00:00:00Z",
    }] : []);
    fake.approvals = [mkApproval("approval-review", "cloud-review")];
    fake.answerReviewEvidence(null);
    const { user, services } = await mountCloudAgents(fake, [RUN]);
    const table = screen.getByRole("table", { name: "Cloud runs" });
    const details = within(screen.getByRole("region", { name: "Run details" }));

    expect(within(table).getAllByRole("button", { name: "Trace startup" })).toHaveLength(1);
    expect(within(table).queryByRole("button", { name: "Keep local" })).toBeNull();
    expect(details.getByRole("heading", { name: "Trace startup" })).toBeInTheDocument();
    expect(await details.findByText("Execution started")).toBeInTheDocument();
    expect(details.getByText("2", { selector: "dd" })).toBeInTheDocument();

    const search = screen.getByRole("searchbox", { name: "Search task, repository, or run ID" });
    await user.type(search, "review-repo");
    expect(within(table).queryByRole("button", { name: "Trace startup" })).toBeNull();
    expect(within(table).getByRole("button", { name: "Confirm import" })).toBeInTheDocument();
    await user.clear(search);
    await user.type(search, REVIEW);
    expect(within(table).getByRole("button", { name: "Confirm import" })).toBeInTheDocument();
    await user.clear(search);
    await user.click(screen.getByRole("button", { name: "Recent · 1" }));
    expect(within(table).getByRole("button", { name: "Finished cloud task" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "In Inbox · 1" }));
    expect(within(table).getByText("Awaiting approval")).toBeInTheDocument();
    expect(within(table).getByText("Verification passed")).toBeInTheDocument();

    await user.click(screen.getByRole("tab", { name: "Evidence" }));
    expect(await screen.findByText("Candidate commit")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Open in Inbox" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review", taskId: "cloud-review" });
  });

  it("submits through cloud.submit, lists the run, and reads its status", async () => {
    const fake = statusFake();
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000000", status: "running" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("table", { name: "Cloud runs" })).toHaveTextContent("Running"));
    expect(screen.getByRole("table", { name: "Cloud runs" })).toHaveTextContent(RUN);
    expect(fake.callsTo("cloud.submit")).toEqual([
      {
        method: "cloud.submit",
        params: { task_id: "DPES-881" },
      },
    ]);
  });

  it("asks only for the task id", async () => {
    const user = await openAgents(new FakeDaemon());
    await user.click(screen.getByText("Submit a cloud run"));

    expect(screen.getByLabelText("Task id")).toBeInTheDocument();
    expect(screen.queryByLabelText("Assignment id (optional)")).toBeNull();
    expect(screen.queryByLabelText("Task file")).toBeNull();
  });

  it("shows the typed reason when the daemon has no cloud configuration, and lists no run", async () => {
    const fake = statusFake();
    fake.failNext("cloud.submit", { code: -32602, message: "cloud_not_configured" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByText(NOT_CONFIGURED)).toBeInTheDocument();
    expect(screen.queryByText("cloud_not_configured")).toBeNull();
    expect(screen.getByText("No cloud runs to show.")).toBeInTheDocument();
  });

  it("shows the same typed reason when a status read is refused", async () => {
    const fake = new FakeDaemon();
    fake.failNext("cloud.status", { code: -32602, message: "cloud_not_configured" });
    const user = await openAgents(fake);
    await openRun(user);

    expect(await screen.findByText(/Read status failed: .*no cloud configuration/)).toBeInTheDocument();
  });

  it("reads the log one page at a time, from the cursor the last page gave", async () => {
    const fake = statusFake();
    fake.stub("cloud.logs", (params: Record<string, unknown>) =>
      params.cursor === undefined ? page(["first"], "c1") : page(["second"], null),
    );
    const user = await openAgents(fake);
    await openRun(user);
    await user.click(await screen.findByRole("tab", { name: "Logs" }));
    await user.click(screen.getByRole("button", { name: "Read log" }));
    expect(await screen.findByLabelText("Run log")).toHaveTextContent("first");
    expect(await screen.findByText("Read 1 log entry.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Load more log" }));
    expect(await screen.findByText("Caught up with the log.")).toBeInTheDocument();
    expect(screen.getByLabelText("Run log")).toHaveTextContent("second");
    expect(fake.callsTo("cloud.logs").map((call) => call.params)).toEqual([
      { run_id: RUN, limit: 100 },
      { run_id: RUN, cursor: "c1", limit: 100 },
    ]);
  });

  it("keeps the default run selected and shows its receipt after a confirmed cancel", async () => {
    const other = `run_${"b".repeat(32)}`;
    const fake = statusFake();
    fake.stub("cloud.status", ({ run_id }: Record<string, unknown>) => ({ run_id, state: "running", failure: null }));
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancelled", failure: null });
    const { user } = await mountCloudAgents(fake, [other, RUN]);
    const details = screen.getByRole("region", { name: "Run details" });
    expect(within(details).getByRole("heading", { name: RUN })).toBeInTheDocument();

    await user.click(await within(details).findByRole("button", { name: "Cancel run" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Keep running" }));
    expect(fake.callsTo("cloud.cancel")).toEqual([]);

    await user.click(screen.getByRole("button", { name: "Cancel run" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Confirm cancel" }));
    expect(await within(details).findByText("Cancel sent. State: cancelled.")).toBeInTheDocument();
    expect(within(details).getByRole("heading", { name: RUN })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Recent · 1" })).toHaveAttribute("aria-pressed", "true");
    expect(fake.callsTo("cloud.cancel")).toEqual([{ method: "cloud.cancel", params: { run_id: RUN } }]);
  });

  it("retries the same task after an indeterminate failure, and the daemon replays the run it made", async () => {
    const fake = statusFake();
    fake.failNext("cloud.submit", { code: -32603, message: "internal" });
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000001", status: "running" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Submit run" }));
    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    expect(fake.callsTo("cloud.submit").map((call) => call.params)).toEqual([
      { task_id: "DPES-881" },
      { task_id: "DPES-881" },
    ]);
  });

  it("disables the form's fields while a submit is pending", async () => {
    const fake = statusFake();
    fake.delayNext("cloud.submit", 200);
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000000", status: "running" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    await waitFor(() => expect(screen.getByLabelText("Task id")).toBeDisabled());
    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    expect(screen.getByLabelText("Task id")).toBeEnabled();
  });
});
