// @vitest-environment jsdom
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { realpathSync } from "node:fs";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { DaemonApi } from "../src/daemon/api";
import { DaemonSession } from "../src/daemon/session";
import { M5_03_CAPABILITIES } from "../src/daemon/types";
import { createServices } from "../src/ui/createServices";
import { ProjectDetail } from "../src/ui/ProjectDetail";
import { ServicesProvider } from "../src/ui/services";
import { NodeConnector, noAgentsEnv, startDaemon, type RunningDaemon } from "./harness";

// DPES-673: the New task form over the real daemon. Paste -> intake.normalize -> confirm every criterion -> tasks.submit.
let daemon: RunningDaemon;
let services: ReturnType<typeof createServices>;
let projectId: string;
let connector: NodeConnector;

afterEach(cleanup);

beforeAll(async () => {
  daemon = await startDaemon(noAgentsEnv());
  connector = new NodeConnector(daemon.dataDir);
  projectId = realpathSync(daemon.repo);
  await direct((api) => api.projectsRegister(daemon.repo));
  services = createServices({ connector, connection: { backoffMs: [50], requestTimeoutMs: 8000 } });
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"), { timeout: 10_000 });
}, 60_000);

afterAll(async () => {
  services?.connection.stop();
  await daemon?.stop();
});

async function direct<T>(fn: (api: DaemonApi) => Promise<T>): Promise<T> {
  const session = new DaemonSession(await connector.open(M5_03_CAPABILITIES));
  try {
    return await fn(new DaemonApi(session));
  } finally {
    session.close();
  }
}

const submit = () => screen.getByRole("button", { name: "Create task" }) as HTMLButtonElement;

async function open() {
  render(
    <ServicesProvider services={services}>
      <ProjectDetail projectId={projectId} tab="tasks" />
    </ServicesProvider>,
  );
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "New task" }));
  await waitFor(() => expect((screen.getByRole("button", { name: "Read work item" }) as HTMLButtonElement).tagName).toBe("BUTTON"));
  return user;
}

async function readItem(user: ReturnType<typeof userEvent.setup>, text: string) {
  await user.click(screen.getByRole("textbox", { name: /Work item/ }));
  await user.paste(text);
  await user.click(screen.getByRole("button", { name: "Read work item" }));
  return screen.findByRole("region", { name: "Work item review" }, { timeout: 10_000 }).catch((error) => {
    throw new Error(`${error.message.split("\n")[0]} alerts=${screen.queryAllByRole("alert").map((a) => a.textContent).join(" || ")}`);
  });
}

const OBJECTIVE = /^Objective/;

/** The daemon has no default agent in this sandbox, so the form names one. */
const fillObjective = async (user: ReturnType<typeof userEvent.setup>, objective: string) => {
  // Drafts live in the shared services, so an earlier test's text can still be in the form.
  for (const [name, value] of [[OBJECTIVE, objective], [/^Agent/, "codex"]] as const) {
    const field = screen.getByRole("textbox", { name });
    await user.clear(field);
    await user.type(field, value);
  }
};
const BODY = "DPES-673 Intake step\nAdd an intake step.\nAcceptance criteria:\n1. Paste is normalized\n2. Every criterion is confirmed";

describe("work item intake over the real daemon", () => {
  it("normalizes pasted text, holds Submit until every criterion is confirmed, then stores the confirmed work_item", async () => {
    const user = await open();
    const review = await readItem(user, BODY);
    expect(within(review).getByText("Source: Jira DPES-673")).toBeTruthy();
    expect(within(review).getByText("DPES-673 Intake step")).toBeTruthy();
    const boxes = within(review).getAllByRole("checkbox") as HTMLInputElement[];
    expect(boxes).toHaveLength(2);
    expect(boxes.every((box) => !box.checked)).toBe(true);

    await fillObjective(user, "Ship the intake step");
    expect(submit().disabled).toBe(true);
    expect(screen.getByText(/Confirm every acceptance criterion before submitting \(2 not confirmed\)/)).toBeTruthy();

    await user.click(boxes[0]!);
    expect(submit().disabled).toBe(true);
    expect(screen.getByText(/\(1 not confirmed\)/)).toBeTruthy();

    await user.click(boxes[1]!);
    expect(submit().disabled).toBe(false);
    await user.click(submit());

    await waitFor(async () => {
      const tasks = await direct((api) => api.tasksList());
      expect(tasks.some((task) => task.contract.objective === "Ship the intake step")).toBe(true);
    }, { timeout: 10_000 });
    const tasks = await direct((api) => api.tasksList());
    const stored = tasks.find((task) => task.contract.objective === "Ship the intake step")!;
    expect(stored.contract.work_item?.title).toBe("DPES-673 Intake step");
    expect(stored.contract.work_item?.source).toEqual({ kind: "jira", reference: "DPES-673" });
    expect(stored.contract.work_item?.acceptance_criteria.map((c) => c.confirmed)).toEqual([true, true]);
  }, 60_000);

  it("marks a drafted criterion and keeps Submit disabled until it is confirmed too", async () => {
    const user = await open();
    const review = await readItem(user, "Make the board faster");
    expect(within(review).getByText("Source: Pasted text")).toBeTruthy();
    expect(within(review).getByText(/drafted/)).toBeTruthy();
    const boxes = within(review).getAllByRole("checkbox") as HTMLInputElement[];
    expect(boxes).toHaveLength(1);
    await user.type(screen.getByRole("textbox", { name: OBJECTIVE }), "Drafted case");
    expect(submit().disabled).toBe(true);
    await user.click(boxes[0]!);
    expect(submit().disabled).toBe(false);
  }, 60_000);

  it("a bare key records source and title=key, nothing fetched", async () => {
    const user = await open();
    const review = await readItem(user, "DPES-999");
    expect(within(review).getByText("Source: Jira DPES-999")).toBeTruthy();
    expect(within(review).getByText("DPES-999", { selector: "strong" })).toBeTruthy();
  }, 60_000);

  it("discarding the work item submits the task with none", async () => {
    const user = await open();
    await readItem(user, BODY);
    await fillObjective(user, "No work item task");
    expect(submit().disabled).toBe(true);
    await user.click(screen.getByRole("button", { name: "Discard work item" }));
    expect(screen.queryByRole("region", { name: "Work item review" })).toBeNull();
    expect(submit().disabled).toBe(false);
    await user.click(submit());
    await waitFor(async () => {
      const tasks = await direct((api) => api.tasksList());
      expect(tasks.some((task) => task.contract.objective === "No work item task")).toBe(true);
    }, { timeout: 10_000 });
    const tasks = await direct((api) => api.tasksList());
    expect(tasks.find((task) => task.contract.objective === "No work item task")!.contract.work_item).toBeUndefined();
  }, 60_000);

  it("surfaces the daemon refusal of over-limit input without creating a draft", async () => {
    const user = await open();
    const area = screen.getByRole("textbox", { name: /Work item/ });
    await user.click(area);
    await user.paste("x".repeat(20_001));
    await user.click(screen.getByRole("button", { name: "Read work item" }));
    await waitFor(() => expect(screen.getAllByRole("alert").length).toBeGreaterThan(0), { timeout: 10_000 });
    expect(screen.queryByRole("region", { name: "Work item review" })).toBeNull();
  }, 60_000);
});
