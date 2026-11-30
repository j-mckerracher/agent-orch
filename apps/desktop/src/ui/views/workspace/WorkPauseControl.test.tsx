import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { SettingsWire } from "../../../daemon/types";
import { createFixtureSources } from "../../../sources/fixtures";
import { populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { stubConversation } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { WorkspaceView } from "./WorkspaceView";

const BASE_SETTINGS: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: {
    state: "open",
    hold: null,
    meters: [
      { meter: "cpu", state: "mean", mean_percent: 20 },
      { meter: "memory", state: "mean", mean_percent: 40 },
      { meter: "disk", state: "mean", mean_percent: 30 },
    ],
  },
  feed: "sampler",
  autonomous_actions: true,
  work_paused: false,
};

const created: Services[] = [];
afterEach(() => {
  cleanup();
  for (const services of created.splice(0)) services.connection.stop();
});

function setupDaemon(initialPaused = false) {
  let settings: SettingsWire = { ...BASE_SETTINGS, work_paused: initialPaused };
  const fake = populate(new FakeDaemon());
  stubConversation(fake, "completed");
  fake.stub("monitoring.get", { authority: "none", mode: "on", paused: [], unseen: [], epoch: "e1" });
  fake.stub("settings.get", () => settings);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    if (typeof params.work_paused === "boolean") {
      settings = { ...settings, work_paused: params.work_paused };
    }
    return settings;
  });
  return fake;
}

async function mountWorkspace(fake: FakeDaemon) {
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  created.push(services);
  const user = userEvent.setup();
  render(
    <ServicesProvider services={services}>
      <WorkspaceView />
    </ServicesProvider>,
  );
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  return user;
}

describe("Workspace Pause Work control", () => {
  it("shows running status and Pause Work button, then pauses and resumes via settings.set", async () => {
    const fake = setupDaemon(false);
    const user = await mountWorkspace(fake);

    const status = await screen.findByRole("status", { name: "Work status: running" });
    expect(status).toHaveTextContent("Work running");
    const pauseButton = screen.getByRole("button", { name: "Pause Work" });
    expect(pauseButton).not.toHaveAttribute("aria-pressed");

    await user.click(pauseButton);

    await waitFor(() => expect(screen.getByRole("status", { name: "Work status: paused" })).toHaveTextContent("Work paused"));
    const resumeButton = screen.getByRole("button", { name: "Resume Work" });
    expect(resumeButton).not.toHaveAttribute("aria-pressed");
    expect(fake.callsTo("settings.set")[0]?.params).toMatchObject({ work_paused: true });

    await user.click(resumeButton);

    await waitFor(() => expect(screen.getByRole("status", { name: "Work status: running" })).toHaveTextContent("Work running"));
    expect(screen.getByRole("button", { name: "Pause Work" })).not.toHaveAttribute("aria-pressed");
    expect(fake.callsTo("settings.set")[1]?.params).toMatchObject({ work_paused: false });
  });

  it("renders paused indicator when daemon starts with work_paused true", async () => {
    const fake = setupDaemon(true);
    await mountWorkspace(fake);

    const status = await screen.findByRole("status", { name: "Work status: paused" });
    expect(status).toHaveTextContent("Work paused");
    expect(screen.getByRole("button", { name: "Resume Work" })).not.toHaveAttribute("aria-pressed");
  });

  it("shows unknown status and disables the button when settings.get fails", async () => {
    const fake = populate(new FakeDaemon());
    stubConversation(fake, "completed");
    fake.stub("monitoring.get", { authority: "none", mode: "on", paused: [], unseen: [], epoch: "e1" });
    fake.failNext("settings.get", { code: -32603, message: "internal" }, 5);
    await mountWorkspace(fake);

    const status = await screen.findByRole("status", { name: "Work status: unknown" });
    expect(status).toHaveTextContent("Work status unknown");
    expect(screen.getByRole("button", { name: "Pause Work" })).toBeDisabled();
  });
});
