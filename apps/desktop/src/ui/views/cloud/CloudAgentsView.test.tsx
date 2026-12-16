import { useEffect } from "react";
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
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
  fake.stub("cloud.logs", { attempt: 1, entries: [], gaps: [], next_cursor: null, caught_up: true, watermark: 0 });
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
  afterEach(() => {
    localStorage.removeItem("motif.cloud-work.last-reference");
    localStorage.removeItem("motif.cloud-work.pending-approval");
  });

  it("displays measured input paths and requires attestation before repo-less submission and saving", async () => {
    const fake = statusFake();
    const approval = { request_uuid: "0190f000-0000-7000-8000-000000000000", approval_sha256: "a".repeat(64) };
    const digest = "b".repeat(64);
    const file = { name: "example.txt", media_type: "text/plain", size_bytes: 12, sha256: digest };
    const reference = { run_id: RUN, kind: "files", source_sha256: digest, outputs: [{ name: "findings.txt", media_type: "text/plain" }] };
    fake.stub("cloud.work_preview", { approval, source_sha256: "c".repeat(64), inputs: [{ path: "/tmp/example.txt", ...file }] });
    fake.stub("cloud.work_submit", { reference, status: "queued" });
    fake.stub("cloud.work_status", { run_id: RUN, state: "succeeded", attempt: 1 });
    fake.stub("cloud.work_result", { report: "# Findings\n## Sources\n## Open questions", outputs: [{ ...file, name: "findings.txt" }], package_sha256: digest });
    fake.stub("cloud.work_save", { saved: "findings.txt" });
    const user = await openAgents(fake);
    await user.click(screen.getByText("Run without a repository"));
    await user.selectOptions(screen.getByLabelText("Result type"), "files");
    await user.selectOptions(screen.getByLabelText("Data policy"), "synthetic");
    await user.type(screen.getByLabelText("Task instructions"), "Summarize the example");
    await user.type(screen.getByLabelText("Input file paths"), "/tmp/example.txt");
    await user.type(screen.getByLabelText("Output filenames"), "findings.txt");
    fake.delayNext("cloud.work_preview", 120);
    const measure = screen.getByRole("button", { name: "Measure inputs" });
    await user.click(measure);
    expect(measure).toHaveFocus();
    const preview = within(await screen.findByRole("region", { name: "Review measured work" }));
    expect(preview.getByText("/tmp/example.txt")).toBeVisible();
    expect(preview.getByText(digest)).toBeVisible();
    const submit = preview.getByRole("button", { name: "Send to cloud" });
    expect(submit).toBeDisabled();
    expect(fake.callsTo("cloud.work_submit")).toHaveLength(0);
    const attest = screen.getByLabelText(/attest/i);
    await waitFor(() => expect(attest).toBeEnabled());
    await user.click(attest);
    await user.click(submit);
    const refresh = await screen.findByRole("button", { name: "Refresh work status" });
    await waitFor(() => expect(refresh).toBeEnabled());
    await user.click(refresh);
    const inspect = await screen.findByRole("button", { name: "Inspect report" });
    await waitFor(() => expect(inspect).toBeEnabled());
    await user.click(inspect);
    expect(await screen.findByText(/# Findings/)).toBeVisible();
    const saveDirectory = screen.getByLabelText("Save directory");
    await waitFor(() => expect(saveDirectory).toBeEnabled());
    await user.type(saveDirectory, "/tmp/results");
    const save = screen.getByRole("button", { name: "Save findings.txt" });
    await waitFor(() => expect(save).toBeEnabled());
    await user.click(save);
    expect(JSON.parse(localStorage.getItem("motif.cloud-work.last-reference") ?? "null")).toEqual(reference);
    expect(localStorage.getItem("motif.cloud-work.pending-approval")).toBeNull();
    await waitFor(() => expect(fake.callsTo("cloud.work_save")[0]?.params).toEqual({
      reference, package_sha256: digest, name: "findings.txt", directory: "/tmp/results",
    }));
    expect(fake.callsTo("cloud.submit")).toHaveLength(0);
  });
  async function measureReport(fake: FakeDaemon) {
    const approval = { request_uuid: "0190f000-0000-7000-8000-000000000000", approval_sha256: "a".repeat(64) };
    const source_sha256 = "b".repeat(64);
    fake.stub("cloud.work_preview", { approval, source_sha256, inputs: [] });
    const user = await openAgents(fake);
    await user.click(screen.getByText("Run without a repository"));
    await user.selectOptions(screen.getByLabelText("Data policy"), "synthetic");
    await user.type(screen.getByLabelText("Task instructions"), "Summarize synthetic data");
    await user.click(screen.getByRole("button", { name: "Measure inputs" }));
    const attest = await screen.findByLabelText(/attest/i);
    await waitFor(() => expect(attest).toBeEnabled());
    await user.click(attest);
    return {
      user,
      attest,
      submit: screen.getByRole("button", { name: "Send to cloud" }),
      reference: { run_id: RUN, kind: "report", source_sha256, outputs: [] },
    };
  }

  it("requires fresh attestation and clears retry state only for a confirmed run", async () => {
    const fake = statusFake();
    const { user, attest, submit, reference } = await measureReport(fake);
    fake.stub("cloud.work_submit", { reference, status: "submission_unconfirmed" });
    fake.stub("cloud.work_status", { run_id: RUN, state: "running", attempt: 1 });
    await user.click(submit);
    await screen.findByRole("alert");
    await user.click(attest);
    expect(submit).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(fake.callsTo("cloud.work_submit")).toHaveLength(1);
    expect(localStorage.getItem("motif.cloud-work.pending-approval")).not.toBeNull();
    await user.click(screen.getByRole("button", { name: "Refresh work status" }));
    await waitFor(() => expect(localStorage.getItem("motif.cloud-work.pending-approval")).toBeNull());
  });

  it("keeps the earlier request after a later retry is definitively refused", async () => {
    const fake = statusFake();
    const { user, submit } = await measureReport(fake);
    fake.failNext("cloud.work_submit", { code: -32603, message: "internal error" });
    await user.click(submit);
    await screen.findByRole("alert");
    const previous = localStorage.getItem("motif.cloud-work.pending-approval");
    expect(previous).not.toBeNull();
    fake.failNext("cloud.work_submit", { code: -32011, message: "Cloud dispatch is paused" });
    await user.click(submit);
    expect(await screen.findByRole("alert")).toHaveTextContent("Cloud dispatch is paused");
    expect(localStorage.getItem("motif.cloud-work.pending-approval")).toBe(previous);
  });

  it("keeps recovery information when the saved run status is unknown", async () => {
    const fake = statusFake();
    const { user, submit, reference } = await measureReport(fake);
    fake.stub("cloud.work_submit", { reference, status: "unknown" });
    await user.click(submit);
    expect(await screen.findByRole("alert")).toHaveTextContent("Submission was not confirmed");
    const stored = JSON.parse(localStorage.getItem("motif.cloud-work.pending-approval") ?? "null");
    expect(stored).toMatchObject({ run_id: RUN });
  });

  it("reports a start refusal even if the run reference could not be saved", async () => {
    const fake = statusFake();
    const { user, submit, reference } = await measureReport(fake);
    fake.stub("cloud.work_submit", { reference, status: "start_not_accepted" });
    const original = Storage.prototype.setItem;
    const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (this: Storage, key, value) {
      if (key === "motif.cloud-work.last-reference") throw new Error("storage unavailable");
      original.call(this, key, value);
    });
    try {
      await user.click(submit);
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("The cloud refused to start this run");
      expect(alert).toHaveTextContent("Copy its run reference");
    } finally {
      set.mockRestore();
    }
  });

  it("does not submit when the retry identity cannot be made durable", async () => {
    const fake = statusFake();
    const { user, submit } = await measureReport(fake);
    const set = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage unavailable");
    });
    try {
      await user.click(submit);
      expect(await screen.findByRole("alert")).toHaveTextContent("Nothing was sent");
      expect(fake.callsTo("cloud.work_submit")).toHaveLength(0);
    } finally {
      set.mockRestore();
    }
  });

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

    await user.click(details.getByRole("tab", { name: "Activity" }));
    await user.click(details.getByRole("button", { name: "Refresh status" }));
    expect(await details.findByText("The cloud service could not confirm a current state.")).toBeInTheDocument();

    fake.stub("cloud.status", {
      run: { run_id: RUN, state: "succeeded", attempt: 3, last_seen_at: lastSeen, freshness: "stale" },
      result_available: true,
    });
    await user.click(details.getByRole("button", { name: "Refresh status" }));
    expect(await details.findByText("State: succeeded.")).toBeInTheDocument();
    expect(within(table).getByRole("columnheader", { name: "Cloud execution" })).toBeInTheDocument();
    expect(within(table).getByText("Succeeded")).toBeInTheDocument();
    expect(within(table).getByText("Waiting for local update")).toBeInTheDocument();
    expect(details.getByText("Cloud execution · Succeeded")).toBeInTheDocument();
    expect(details.getByText("Task · Waiting for local update")).toBeInTheDocument();
    expect(details.getByText("Verification · Evidence unavailable")).toBeInTheDocument();
    expect(details.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
  });

  it.each([
    { state: "current", truncated: false, noChanges: true },
    { state: "current", truncated: true, noChanges: false },
    { state: "stale", truncated: false, noChanges: false },
  ])("reports no changes only from a complete current candidate snapshot ($state, truncated $truncated)", async ({
    state, truncated, noChanges,
  }) => {
    const fake = statusFake();
    fake.tasks = [mkTask("cloud-task", "/code/agent-repo", {
      contract: { execution_target: "cloud" },
      state: "Verifying",
      cloud_run: { run_id: RUN, started_at: null, outcome_unknown: false, orchestrator: "Global orchestrator" },
    })];
    fake.stub("cloud.status", { run: { run_id: RUN, state: "succeeded" }, result_available: true });
    fake.stub("review.evidence", {
      state,
      review_state: "awaiting_decision",
      candidate: { commit: "candidate-sha" },
      verification: [],
      snapshot: {
        candidate_commit: "candidate-sha",
        files: [],
        files_truncated: truncated,
        diff_state: "complete",
      },
    });

    const user = await openAgents(fake);
    await user.click(screen.getByRole("tab", { name: "Evidence" }));
    expect(await screen.findByText("candidate-sha")).toBeInTheDocument();
    if (state === "stale") {
      expect(screen.getByText("Verification · Evidence stale")).toBeInTheDocument();
      expect(screen.queryByText("Candidate review", { selector: "dt" })).not.toBeInTheDocument();
    } else {
      expect(screen.getByText("Awaiting decision", { selector: "dd" })).toBeInTheDocument();
    }
    if (noChanges) {
      expect(screen.getByText("The candidate contains no file changes.")).toBeInTheDocument();
    } else {
      expect(screen.queryByText("The candidate contains no file changes.")).not.toBeInTheDocument();
    }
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

  it("shows logs in the horizontal pane above run controls and reads pages from the last cursor", async () => {
    const fake = statusFake();
    fake.stub("cloud.logs", (params: Record<string, unknown>) =>
      params.cursor === undefined ? page(["first"], "c1") : page(["second"], null),
    );
    const user = await openAgents(fake);
    await openRun(user);
    const details = within(screen.getByRole("region", { name: "Run details" }));
    expect(details.queryByRole("tab", { name: "Logs" })).toBeNull();
    const logsPane = within(await screen.findByRole("region", { name: "Run logs" }));
    expect(await logsPane.findByLabelText("Run log")).toHaveTextContent("first");
    expect(await logsPane.findByText("Read 1 log entry.")).toBeInTheDocument();

    await user.click(logsPane.getByRole("button", { name: "Load more log" }));
    expect(await logsPane.findByText("Caught up with the log.")).toBeInTheDocument();
    expect(logsPane.getByLabelText("Run log")).toHaveTextContent("second");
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
