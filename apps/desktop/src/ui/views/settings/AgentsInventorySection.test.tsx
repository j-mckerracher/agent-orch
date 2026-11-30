import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { createFixtureSources } from "../../../sources/fixtures";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { renderSettingsPage } from "../../../test/settingsPage";

const CODEX = {
  agent: "codex",
  installed: true,
  launchable: true,
  capabilities: {
    streaming: true,
    interactive_input: false,
    structured_output: true,
    cancellation: true,
    session_resumption: true,
    approvals: false,
    model_selection: false,
  },
};
const OMP = { ...CODEX, agent: "omp" };

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

async function settings(fake: FakeDaemon, { live = true } = {}) {
  const services = createServices({
    connector: live ? fake : undefined,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: live ? undefined : createFixtureSources(),
  });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  if (live) {
    fake.stub("agents.harness_check_status", (params: Record<string, unknown>) => ({
      agent: params.agent,
      state: "idle",
      reason: null,
      checked_at_ms: null,
    }));
    services.connection.start();
    await until(() => services.connection.getSnapshot().status === "connected", "connected");
  }
  renderSettingsPage(services, "agents");
  return userEvent.setup();
}

describe("Settings > Agents inventory", () => {
  it("lists each adapter with the daemon's exact installed and launchable flags, inside Settings", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", [CODEX, { agent: "pi", installed: true, launchable: false, capabilities: null }]);
    await settings(fake);
    const section = within(await screen.findByTestId("agents-inventory"));
    // The adapters are one click deeper: a collapsed disclosure on the Agents page.
    expect(screen.getByTestId("installed-adapters")).not.toHaveAttribute("open");
    expect(screen.getByText("Installed adapters")).toBeInTheDocument();
    const table = await section.findByRole("table", { name: "Adapter inventory" });
    const codex = within(table).getByRole("row", { name: /Codex/ });
    expect(within(codex).getByText("Installed and launchable")).toBeInTheDocument();
    expect(within(codex).getByText("installed: yes; launchable: yes")).toBeInTheDocument();
    const capabilities = within(codex).getByRole("list", { name: "Codex (retired) capabilities" });
    for (const flag of ["Streaming: Yes", "Interactive input: No", "Session resumption: Yes", "Model selection: No"]) {
      expect(within(capabilities).getByText(flag)).toBeInTheDocument();
    }
    const pi = within(table).getByRole("row", { name: /Pi/ });
    expect(within(pi).getByText("Installed, not launchable")).toBeInTheDocument();
    expect(within(pi).getAllByText("Unknown")).toHaveLength(2);
    expect(within(pi).getByText("Not reported")).toBeInTheDocument();
    for (const pill of within(table).getAllByText("Unknown")) expect(pill).toHaveClass("settings-flag");
  });

  it("shows a retryable error when the inventory cannot load", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", [CODEX]);
    fake.failNext("agents.capabilities", { code: -32603, message: "probe failed" }, 5);
    const user = await settings(fake);
    const section = within(await screen.findByTestId("agents-inventory"));
    expect(await section.findByRole("alert")).toHaveTextContent("Adapter inventory could not be loaded");
    await user.click(section.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(fake.callsTo("agents.capabilities").length).toBeGreaterThan(1));
  });

  it("Retry on an unreadable inventory says it is loading again until the read answers", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", [CODEX]);
    fake.failNext("agents.capabilities", { code: -32603, message: "probe failed" }, 5);
    const user = await settings(fake);
    const section = within(await screen.findByTestId("agents-inventory"));
    expect(await section.findByRole("alert")).toHaveTextContent("Adapter inventory could not be loaded");
    fake.delayNext("agents.capabilities", 200, 10);
    await user.click(section.getByRole("button", { name: "Retry" }));
    expect(await section.findByRole("status")).toHaveTextContent("Loading Adapter inventory…");
  });

  it("says when the daemon reports no adapters, never an idle-worker count", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", []);
    await settings(fake);
    expect(await screen.findByText("No adapters reported")).toBeInTheDocument();
  });

  it("labels the fixture inventory as placeholder data", async () => {
    await settings(new FakeDaemon(), { live: false });
    expect(await within(await screen.findByTestId("agents-inventory")).findByTestId("badge-D1")).toHaveTextContent("PLACEHOLDER DATA (D1)");
  });

  it("offers a harness test only on installed adapters, and its status read starts no run", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", [OMP, { agent: "pi", installed: false, launchable: false, capabilities: null }]);
    await settings(fake);
    const table = within(await screen.findByTestId("agents-inventory")).getByRole("table", { name: "Adapter inventory" });
    expect(await within(table).findByRole("button", { name: "Test harness" })).toBeInTheDocument();
    expect(within(table).getAllByRole("button", { name: "Test harness" })).toHaveLength(1);
    expect(within(table).getByRole("row", { name: /OMP/ })).toContainElement(within(table).getByRole("button", { name: "Test harness" }));
    expect(fake.callsTo("agents.harness_check_status").map((call) => call.params)).toEqual([{ agent: "omp" }]);
    expect(fake.callsTo("agents.harness_check")).toHaveLength(0);
  });

  it("offers no harness test for an installed adapter that runs no tasks", async () => {
    const fake = new FakeDaemon();
    fake.stub("agents.capabilities", [OMP, { agent: "pi", installed: true, launchable: true, capabilities: null }]);
    await settings(fake);
    const table = within(await screen.findByTestId("agents-inventory")).getByRole("table", { name: "Adapter inventory" });
    expect(await within(table).findByRole("button", { name: "Test harness" })).toBeInTheDocument();
    expect(within(table).getAllByRole("button", { name: "Test harness" })).toHaveLength(1);
    expect(fake.callsTo("agents.harness_check_status").map((call) => call.params)).toEqual([{ agent: "omp" }]);
  });
});
