import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { PstackStatusRecord } from "../../../daemon/types";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { PstackPluginSection } from "./PstackPluginSection";
import type { SettingsModel } from "./useSettings";

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const liveModel: SettingsModel = {
  live: true,
  load: { status: "loading" },
  gateAnnouncement: "",
  reload: async () => {},
  save: async () => ({ kind: "saved" }),
};

async function mountWithDaemon(fake: FakeDaemon) {
  const services = createServices({ connector: fake });
  services.connection.start();
  stops.push(() => services.connection.stop());
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  render(
    <ServicesProvider services={services}>
      <PstackPluginSection model={liveModel} pollIntervalMs={5} />
    </ServicesProvider>,
  );
  return services;
}

describe("PstackPluginSection", () => {
  it("shows Installed and omits the install button when the plugin is present", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.pstack_status", (): PstackStatusRecord => ({
      installed: true,
      state: "installed",
      installer: "claude",
      reason: null,
      updated_at_ms: null,
    }));

    await mountWithDaemon(fake);
    expect(await screen.findByText("Installed")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Install pstack plugin/i })).not.toBeInTheDocument();
  });

  it("shows manual commands for the detected installer and installs when clicked", async () => {
    const user = userEvent.setup();
    const fake = new FakeDaemon();
    let phase: "idle" | "installing" | "installed" = "idle";
    fake.stub("agents.pstack_status", (): PstackStatusRecord => ({
      installed: phase === "installed",
      state: phase,
      installer: "codex",
      reason: phase === "installed" ? "Installed pstack@mayo-skills." : null,
      updated_at_ms: null,
    }));
    fake.stub("agents.pstack_install", (): PstackStatusRecord => {
      phase = "installing";
      setTimeout(() => {
        phase = "installed";
      }, 15);
      return {
        installed: false,
        state: "installing",
        installer: "codex",
        reason: null,
        updated_at_ms: null,
      };
    });

    await mountWithDaemon(fake);
    expect(await screen.findByText("Not installed")).toBeInTheDocument();
    expect(screen.getByText(/codex plugin marketplace add mc-innersource\/mayo-skills/)).toBeInTheDocument();
    expect(screen.getByText(/codex plugin add pstack@mayo-skills/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Install pstack plugin" }));
    expect(await screen.findByText("Installed")).toBeInTheDocument();
    expect(fake.callsTo("agents.pstack_install")).toHaveLength(1);
  });

  it("refreshes status after a manual terminal install or polling error", async () => {
    const user = userEvent.setup();
    const fake = new FakeDaemon();
    let installed = false;
    fake.stub("agents.pstack_status", (): PstackStatusRecord => ({
      installed,
      state: installed ? "installed" : "idle",
      installer: "copilot",
      reason: null,
      updated_at_ms: null,
    }));

    await mountWithDaemon(fake);
    expect(await screen.findByText("Not installed")).toBeInTheDocument();
    expect(screen.getByText(/copilot plugin install pstack@mayo-skills/)).toBeInTheDocument();

    installed = true;
    await user.click(screen.getByRole("button", { name: "Refresh status" }));
    expect(await screen.findByText("Installed")).toBeInTheDocument();
  });

  it("displays daemon failure reason and disables install when no CLI is found", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.pstack_status", (): PstackStatusRecord => ({
      installed: false,
      state: "failed",
      installer: null,
      reason: "No supported agent CLI (claude, copilot, or codex) was found.",
      updated_at_ms: 123,
    }));

    await mountWithDaemon(fake);
    expect(await screen.findByText("Install failed")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("No supported agent CLI");
    expect(screen.getByRole("button", { name: "Install pstack plugin" })).toBeDisabled();
  });

  it("disables install when the daemon session is not an approver", async () => {
    const fake = new FakeDaemon();
    fake.approver = false;
    fake.stub("agents.pstack_status", (): PstackStatusRecord => ({
      installed: false,
      state: "idle",
      installer: "claude",
      reason: null,
      updated_at_ms: null,
    }));

    await mountWithDaemon(fake);
    expect(await screen.findByText("Not installed")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Install pstack plugin" })).toBeDisabled();
  });
});
