// @vitest-environment jsdom
import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { DaemonApi } from "../src/daemon/api";
import { DaemonSession } from "../src/daemon/session";
import { M5_03_CAPABILITIES } from "../src/daemon/types";
import { createServices } from "../src/ui/createServices";
import { ServicesProvider } from "../src/ui/services";
import { WorkClassesSection } from "../src/ui/views/settings/WorkClassesSection";
import { NodeConnector, fakeAgentEnv, startDaemon, type RunningDaemon } from "./harness";

afterEach(cleanup);

const group = (n: number) => screen.getByRole("group", { name: `Work class ${n}` });
const SAVE = "Save work classes";

async function open(daemon: RunningDaemon) {
  const connector = new NodeConnector(daemon.dataDir);
  // A fresh session per read: a session left idle while the UI works is closed by the daemon.
  const api = {
    settingsWorkClassesGet: async () => new DaemonApi(new DaemonSession(await connector.open(M5_03_CAPABILITIES))).settingsWorkClassesGet(),
  };
  const services = createServices({ connector, connection: { backoffMs: [50], requestTimeoutMs: 8000 } });
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"), { timeout: 15000 });
  render(
    <ServicesProvider services={services}>
      <WorkClassesSection />
    </ServicesProvider>,
  );
  return { api, services };
}

// The Work classes section over the real daemon: the section edits what settings.workClasses.* stores.
describe("Work classes section over the real daemon", () => {
  it("adds a class from the live catalog, saves it, and the daemon persists exactly that", async () => {
    const daemon = await startDaemon(fakeAgentEnv());
    const { api, services } = await open(daemon);
    try {
      const user = userEvent.setup();
      await screen.findByText("No work classes yet.", undefined, { timeout: 15000 });
      await user.click(screen.getByRole("button", { name: "Add work class" }));
      await user.type(within(group(1)).getByLabelText("Name"), "review");
      await within(group(1)).findByRole("option", { name: "Codex (retired)" }, { timeout: 20000 });
      await user.selectOptions(within(group(1)).getByLabelText("Agent"), "codex");
      const modelSelect = within(group(1)).getByLabelText("Model") as HTMLSelectElement;
      await waitFor(() => expect(modelSelect.options.length).toBeGreaterThan(1), { timeout: 20000 });
      const modelId = modelSelect.options[1]!.value;
      await user.selectOptions(modelSelect, modelId);
      await user.click(screen.getByRole("button", { name: SAVE }));
      await waitFor(() => expect(screen.getByRole("status", { name: "Work classes save result" }).textContent).toMatch(/^Saved\./), { timeout: 15000 });

      const stored = await api.settingsWorkClassesGet();
      expect(stored.state).toBe("ok");
      expect(stored.classes).toEqual([{ name: "review", agent: "codex", model: modelId, effort: null }]);
      expect(JSON.parse(readFileSync(join(daemon.dataDir, "work-classes.json"), "utf8")).classes.review).toMatchObject({ agent: "codex", model: modelId });
    } finally {
      services.connection.stop();
      await daemon.stop();
    }
  }, 120000);

  it("adds a class that runs on OMP from the live catalog, saves it, and the daemon persists exactly that", async () => {
    const daemon = await startDaemon(fakeAgentEnv());
    const { api, services } = await open(daemon);
    try {
      const user = userEvent.setup();
      await screen.findByText("No work classes yet.", undefined, { timeout: 15000 });
      await user.click(screen.getByRole("button", { name: "Add work class" }));
      await user.type(within(group(1)).getByLabelText("Name"), "omp");
      await within(group(1)).findByRole("option", { name: "OMP" }, { timeout: 20000 });
      await user.selectOptions(within(group(1)).getByLabelText("Agent"), "omp");
      const modelSelect = within(group(1)).getByLabelText("Model") as HTMLSelectElement;
      await waitFor(() => expect(modelSelect.options.length).toBeGreaterThan(1), { timeout: 20000 });
      const modelId = modelSelect.options[1]!.value;
      await user.selectOptions(modelSelect, modelId);
      await user.click(screen.getByRole("button", { name: SAVE }));
      await waitFor(() => expect(screen.getByRole("status", { name: "Work classes save result" }).textContent).toMatch(/^Saved\./), { timeout: 15000 });

      const stored = await api.settingsWorkClassesGet();
      expect(stored.state).toBe("ok");
      expect(stored.classes).toEqual([{ name: "omp", agent: "omp", model: modelId, effort: null }]);
    } finally {
      services.connection.stop();
      await daemon.stop();
    }
  }, 120000);

  it("blocks a malformed name locally and the daemon stores nothing", async () => {
    const daemon = await startDaemon(fakeAgentEnv());
    const { api, services } = await open(daemon);
    try {
      const user = userEvent.setup();
      await user.click(await screen.findByRole("button", { name: "Add work class" }, { timeout: 15000 }));
      await user.type(within(group(1)).getByLabelText("Name"), "Bad Name");
      await user.click(screen.getByRole("button", { name: SAVE }));
      expect(await screen.findByText(/Work class name "Bad Name" is not valid/)).toBeTruthy();
      expect((await api.settingsWorkClassesGet()).classes).toEqual([]);
    } finally {
      services.connection.stop();
      await daemon.stop();
    }
  }, 60000);

  it("shows the daemon's refusal naming the class, keeps the draft, and the stored set is unchanged", async () => {
    const daemon = await startDaemon(fakeAgentEnv());
    // A class saved earlier for a model the agent no longer offers: written in the daemon's own file format.
    writeFileSync(
      join(daemon.dataDir, "work-classes.json"),
      JSON.stringify({ schema_version: 1, classes: { stale: { agent: "codex", model: "retired-model" } } }),
      { mode: 0o600 },
    );
    const { api, services } = await open(daemon);
    try {
      const user = userEvent.setup();
      expect(await screen.findByDisplayValue("stale", undefined, { timeout: 15000 })).toBeTruthy();
      expect((within(group(1)).getByLabelText("Agent") as HTMLSelectElement).value).toBe("codex");
      await user.click(screen.getByRole("button", { name: SAVE }));
      const refusal = await screen.findByText(/Not saved\. Work class "stale"/, undefined, { timeout: 15000 });
      expect(refusal.textContent).toMatch(/retired-model/);
      expect((within(group(1)).getByLabelText("Name") as HTMLInputElement).value).toBe("stale");
      expect((await api.settingsWorkClassesGet()).classes).toEqual([{ name: "stale", agent: "codex", model: "retired-model", effort: null }]);
    } finally {
      services.connection.stop();
      await daemon.stop();
    }
  }, 90000);
});
