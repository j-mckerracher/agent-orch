// @vitest-environment jsdom
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { mkdtempSync, realpathSync, rmSync } from "node:fs";
import { join } from "node:path";
import { afterAll, afterEach, beforeAll, describe, expect, it } from "vitest";
import { DaemonApi } from "../src/daemon/api";
import { DaemonSession } from "../src/daemon/session";
import { M5_03_CAPABILITIES } from "../src/daemon/types";
import { createServices } from "../src/ui/createServices";
import { emptySubmitDraft } from "../src/ui/drafts";
import { ProjectDetail } from "../src/ui/ProjectDetail";
import { ServicesProvider, type Services } from "../src/ui/services";
import { NodeConnector, fakeAgentEnv, startDaemon, workRoot, type RunningDaemon } from "./harness";

// DPES-1129: a task submitted from the New task form is queued, and an eligible task starts on its own.
let daemon: RunningDaemon;
let services: Services;
let projectId: string;
let connector: NodeConnector;
let homeDir: string;

afterEach(cleanup);

beforeAll(async () => {
  // Task worktrees are leased from ~/.treehouse, so this daemon gets its own HOME, as usage.e2e.ts does.
  homeDir = mkdtempSync(join(workRoot(), "h-"));
  daemon = await startDaemon({ ...fakeAgentEnv(), HOME: homeDir });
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
  rmSync(homeDir, { recursive: true, force: true, maxRetries: 20, retryDelay: 100 });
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

const OBJECTIVE = /^Objective/;
const AGENT = /^Agent/;
const SUBMITTED_OBJECTIVE = "Queue and start the new task";
const QUEUE_NOTICE = "Submitting queues the task. An eligible task may start an agent automatically when the scheduler can run it.";

/** The submitted task and its queue entry, read in one session. */
const observe = () =>
  direct(async (api) => {
    const task = (await api.tasksList()).find((record) => record.contract.objective === SUBMITTED_OBJECTIVE);
    const queued = (await api.queueSnapshot()).queued.find((entry) => entry.task_id === task?.contract.id);
    return { task, queued };
  });

describe("New task submission over the real daemon", () => {
  it("queues the task with the default autonomy, starts it on its own, and does not hold it for approval", async () => {
    const user = await open();
    const dialog = screen.getByRole("dialog", { name: "New task" });
    expect(within(dialog).getByText(QUEUE_NOTICE)).toBeTruthy();

    // A blank Agent is refused unless Settings names a default, and this sandbox has none, so the form names codex.
    for (const [name, value] of [[OBJECTIVE, SUBMITTED_OBJECTIVE], [AGENT, "codex"]] as const) {
      const field = screen.getByRole("textbox", { name });
      await user.clear(field);
      await user.type(field, value);
    }
    await user.click(submit());

    await waitFor(async () => {
      const { task, queued } = await observe();
      expect(task).toBeDefined();
      expect(queued?.waiting_reason).not.toBe("approval");
      expect(
        task?.sessions.some((session) => session.state === "Running" || session.state === "Exited"),
      ).toBe(true);
    }, { timeout: 20_000, interval: 250 });

    const { task } = await observe();
    expect(task?.contract.autonomy).toBe(emptySubmitDraft().autonomy);
  }, 60_000);
});
