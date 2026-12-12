import { cleanup, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { SettingsWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";

const BASE_WIRE: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
  dispatch_defaults: { default_agent: null, providers: {} },
  cloud_defaults: {
    harness: "deepagents",
    model: null,
    effort: null,
    default_model: "gemini-3.8-flash",
    default_effort: "medium",
    models: [
      "gemini-3.8-flash",
      "gemini-4-neon",
      "gemini-4-hydrogen",
      "gemini-4-carbon",
      "gemini-4-carbon-cyber-permissive",
      "gemini-4-argon",
      "gemini-3.7-flash",
      "gemini-3.6-flash",
      "gemini-3.5-flash-lite",
      "gemini-3.5-flash",
      "gemini-3.1-flash-lite",
    ],
    efforts: ["low", "medium", "high"],
  },
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

async function liveAgentsPage(wire: SettingsWire = BASE_WIRE) {
  const fake = new FakeDaemon();
  fake.approver = true;
  let current = structuredClone(wire);
  fake.stub("agents.capabilities", []);
  fake.stub("agents.catalog", []);
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    const patch = params.cloud_defaults as { model?: string | null; effort?: string | null } | undefined;
    if (patch && current.cloud_defaults) {
      current = {
        ...current,
        cloud_defaults: {
          ...current.cloud_defaults,
          ...(patch.model === undefined ? {} : { model: patch.model }),
          ...(patch.effort === undefined ? {} : { effort: patch.effort }),
        },
      };
    }
    return current;
  });
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
  });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  renderSettingsPage(services, "agents");
  return { fake };
}

describe("CloudAgentsSection", () => {
  it("cloud_agents_section_lists_models_and_efforts_and_saves_selection", async () => {
    const user = userEvent.setup();
    const { fake } = await liveAgentsPage();
    const section = await screen.findByRole("region", { name: "Cloud agents" });
    const modelSelect = within(section).getByLabelText("Cloud default model");
    const effortSelect = within(section).getByLabelText("Cloud default effort");

    expect(within(modelSelect).getAllByRole("option").map((opt) => opt.textContent)).toEqual([
      "Default (gemini-3.8-flash)",
      "gemini-3.8-flash",
      "gemini-4-neon",
      "gemini-4-hydrogen",
      "gemini-4-carbon",
      "gemini-4-carbon-cyber-permissive",
      "gemini-4-argon",
      "gemini-3.7-flash",
      "gemini-3.6-flash",
      "gemini-3.5-flash-lite",
      "gemini-3.5-flash",
      "gemini-3.1-flash-lite",
    ]);
    expect(within(effortSelect).getAllByRole("option").map((opt) => opt.textContent)).toEqual([
      "Default (medium)",
      "low",
      "medium",
      "high",
    ]);

    await user.selectOptions(modelSelect, "gemini-3.8-flash");
    await user.selectOptions(effortSelect, "high");
    await user.click(screen.getByRole("button", { name: "Save changes" }));

    expect(await screen.findByText("Saved. New cloud tasks use these defaults.")).toBeInTheDocument();
    const cloudPatches = fake
      .callsTo("settings.set")
      .map((call) => (call.params as Record<string, unknown>).cloud_defaults)
      .filter((patch) => patch !== undefined);
    expect(cloudPatches).toEqual([{ model: "gemini-3.8-flash", effort: "high" }]);
  });

  it("cloud_agents_section_hides_when_daemon_omits_cloud_defaults", async () => {
    const { cloud_defaults: _, ...olderWire } = BASE_WIRE;
    await liveAgentsPage(olderWire);
    await screen.findByLabelText("Default provider");
    expect(screen.queryByRole("region", { name: "Cloud agents" })).not.toBeInTheDocument();
  });
});
