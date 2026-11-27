import { screen, waitFor, within } from "@testing-library/react";
import type { UserEvent } from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { mountAgents } from "../agents/harness";

const RUN = `run_${"0123456789abcdef".repeat(2)}`;
const COMMIT = "0123456789abcdef0123456789abcdef01234567";
const NOT_CONFIGURED = /no cloud configuration/;

const FORM: Array<[label: string, value: string]> = [
  ["Repository path", "/work/repo"],
  ["Commit", COMMIT],
  ["Task file", "/work/repo/tasks/task.md"],
  ["GitHub repository", "mc-innersource/motif-mcao"],
  ["Task id", "DPES-881"],
  ["Workflow correlation", "wf-1"],
  ["Target", "cloud"],
  ["Harness", "pi"],
  ["Model", "model-1"],
  ["Thinking", "low"],
  ["Toolchain profile", "profile-1"],
  ["Max runtime (seconds)", "600"],
];

function page(lines: string[], next: string | null) {
  return { attempt: 1, entries: [{ seq: 1, lines }], gaps: [], next_cursor: next, caught_up: next === null, watermark: 1 };
}

function statusFake(): FakeDaemon {
  const fake = new FakeDaemon();
  fake.stub("cloud.status", { run_id: RUN, state: "running", failure: null });
  return fake;
}

async function openAgents(fake: FakeDaemon): Promise<UserEvent> {
  const { user } = await mountAgents(fake, { live: true });
  await screen.findByRole("region", { name: "Cloud runs" });
  return user;
}

async function openRun(user: UserEvent): Promise<void> {
  await user.type(screen.getByLabelText("Run id"), RUN);
  await user.click(screen.getByRole("button", { name: "Open run" }));
}

async function fillSubmitForm(user: UserEvent): Promise<void> {
  await user.click(screen.getByText("Submit a cloud run"));
  for (const [label, value] of FORM) await user.type(screen.getByLabelText(label), value);
}

describe("cloud runs panel", () => {
  it("submits through cloud.submit, lists the run, and reads its status", async () => {
    const fake = statusFake();
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000000", status: "created" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    expect(await screen.findByText("State: running.")).toBeInTheDocument();
    expect(screen.getByRole("list", { name: "Cloud run list" })).toHaveTextContent(RUN);
    expect(fake.callsTo("cloud.submit")).toEqual([
      {
        method: "cloud.submit",
        params: expect.objectContaining({
          repo: "/work/repo",
          commit: COMMIT,
          origin_repository: "mc-innersource/motif-mcao",
          max_runtime_seconds: 600,
          request_uuid: expect.any(String),
        }),
      },
    ]);
  });

  // The daemon opens task_file as a filesystem path, not a path inside the repository.
  it("asks for the task file as an absolute path", async () => {
    const user = await openAgents(new FakeDaemon());
    await user.click(screen.getByText("Submit a cloud run"));

    expect(screen.getByLabelText("Task file")).toHaveAttribute("placeholder", "Absolute path to the task file");
  });

  it("shows the typed reason when the daemon has no cloud configuration, and lists no run", async () => {
    const fake = statusFake();
    fake.failNext("cloud.submit", { code: -32602, message: "cloud_not_configured" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    expect(await screen.findByText(NOT_CONFIGURED)).toBeInTheDocument();
    expect(screen.queryByText("cloud_not_configured")).toBeNull();
    expect(screen.getByText("No cloud runs this session. Submit one, or open a run by id.")).toBeInTheDocument();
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
    await user.click(await screen.findByRole("button", { name: "Read log" }));
    expect(await screen.findByLabelText("Run log")).toHaveTextContent("first");
    // The button ignores clicks while its read is pending, so wait for the read to settle first.
    expect(await screen.findByText("Read 1 log entries.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Load more log" }));
    expect(await screen.findByText("Caught up with the log.")).toBeInTheDocument();
    expect(screen.getByLabelText("Run log")).toHaveTextContent("second");
    expect(fake.callsTo("cloud.logs").map((call) => call.params)).toEqual([
      { run_id: RUN, limit: 100 },
      { run_id: RUN, cursor: "c1", limit: 100 },
    ]);
  });

  it("cancels a run only after the confirm", async () => {
    const fake = statusFake();
    fake.stub("cloud.cancel", { run_id: RUN, state: "cancelled", failure: null });
    const user = await openAgents(fake);
    await openRun(user);

    await user.click(await screen.findByRole("button", { name: "Cancel run" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Keep running" }));
    expect(fake.callsTo("cloud.cancel")).toEqual([]);

    await user.click(screen.getByRole("button", { name: "Cancel run" }));
    await user.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Confirm cancel" }));
    expect(await screen.findByText("Cancel sent. State: cancelled.")).toBeInTheDocument();
    expect(fake.callsTo("cloud.cancel")).toEqual([{ method: "cloud.cancel", params: { run_id: RUN } }]);
  });

  it("starts a new submission under a new request id after an indeterminate failure", async () => {
    const fake = statusFake();
    fake.failNext("cloud.submit", { code: -32603, message: "internal" });
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000001", status: "created" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Start new submission" }));
    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    const [first, second] = fake.callsTo("cloud.submit").map((call) => (call.params as { request_uuid: string }).request_uuid);
    expect(second).not.toBe(first);
  });

  it("disables the form's fields and its new-submission action while a submit is pending", async () => {
    const fake = statusFake();
    fake.delayNext("cloud.submit", 200);
    fake.stub("cloud.submit", { run_id: RUN, request_uuid: "0190f000-0000-7000-8000-000000000000", status: "created" });
    const user = await openAgents(fake);
    await fillSubmitForm(user);
    await user.click(screen.getByRole("button", { name: "Submit run" }));

    await waitFor(() => expect(screen.getByLabelText("Repository path")).toBeDisabled());
    expect(screen.getByRole("button", { name: "Start new submission" })).toBeDisabled();
    expect(await screen.findByText(`Submitted ${RUN}.`)).toBeInTheDocument();
    expect(screen.getByLabelText("Repository path")).toBeEnabled();
  });
});
