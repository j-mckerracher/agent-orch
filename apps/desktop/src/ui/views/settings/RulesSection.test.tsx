import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { SettingsWire } from "../../../daemon/types";
import { createFixtureSurfaces } from "../../../sources/surfaces/fixtures";
import { MAX_RULES_BYTES, RULES_TOO_LONG_ERROR } from "../../../sources/surfaces/projectDefaults";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import { type Services } from "../../services";
import { ORCHESTRATOR_RULES_LABEL, ORCHESTRATOR_RULES_REFUSED_TEXT } from "./RulesSection";

const SAVE = "Save changes";
const RESULT = "Save result";

const BASE: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const page = (services: Services) => renderSettingsPage(services, "orchestrator");

async function connected(wire: SettingsWire, approver: boolean | null = true) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  let current = wire;
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    if ("orchestrator_rules" in params) {
      current = { ...current, orchestrator_rules: params.orchestrator_rules as string | null };
    }
    return current;
  });
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  return { fake, services };
}

describe("Orchestrator rules section", () => {
  it("rules_shows_saved_text_and_byte_counter", async () => {
    const { services } = await connected({ ...BASE, orchestrator_rules: "Always delegate." });
    page(services);
    expect(await screen.findByRole("heading", { level: 3, name: "Orchestrator rules" })).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL })).toHaveValue("Always delegate.");
    expect(screen.getByText(/16 \/ 4,096 bytes/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: SAVE })).toBeEnabled();
  });

  it("rules_is_hidden_when_daemon_omits_orchestrator_rules", async () => {
    const { services } = await connected(BASE);
    page(services);
    await waitFor(() => expect(screen.queryByRole("heading", { name: "Orchestrator rules" })).not.toBeInTheDocument());
  });

  it("rules_save_trims_and_clears_when_empty", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected({ ...BASE, orchestrator_rules: null });
    page(services);
    const box = await screen.findByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL });
    await user.type(box, "  Prefer small PRs.  ");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(screen.getByRole("status", { name: RESULT })).toHaveTextContent("Saved."));
    expect(fake.callsTo("settings.set")[0]!.params).toEqual({
      idempotency_key: expect.any(String),
      orchestrator_rules: "Prefer small PRs.",
    });

    await user.clear(box);
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(screen.getByRole("status", { name: RESULT })).toHaveTextContent("Cleared."));
    expect(fake.callsTo("settings.set")[1]!.params).toEqual({
      idempotency_key: expect.any(String),
      orchestrator_rules: null,
    });
  });

  it("rules_blocks_oversized_input_before_sending", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected({ ...BASE, orchestrator_rules: null });
    page(services);
    const box = await screen.findByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL });
    fireEvent.change(box, { target: { value: "x".repeat(MAX_RULES_BYTES + 1) } });
    expect(screen.getByRole("alert")).toHaveTextContent(RULES_TOO_LONG_ERROR);
    await user.click(screen.getByRole("button", { name: SAVE }));
    expect(fake.callsTo("settings.set")).toHaveLength(0);
  });

  it("rules_shows_refusal_message_and_keeps_typed_text_on_invalid_params", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected({ ...BASE, orchestrator_rules: null });
    fake.failNext("settings.set", { code: -32602, message: "invalid params" });
    page(services);
    await user.type(await screen.findByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL }), "Rule text");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(screen.getByRole("status", { name: RESULT })).toHaveTextContent(ORCHESTRATOR_RULES_REFUSED_TEXT));
    expect(screen.getByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL })).toHaveValue("Rule text");
  });

  it("rules_locks_for_non_approver_and_fixture_save_is_simulated", async () => {
    const { services } = await connected({ ...BASE, orchestrator_rules: "Delegate." }, false);
    const first = page(services);
    expect(await screen.findByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL })).toBeDisabled();
    expect(screen.getByRole("button", { name: SAVE })).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
    first.unmount();

    const user = userEvent.setup();
    page(createServices({ surfaces: createFixtureSurfaces() }));
    await user.type(await screen.findByRole("textbox", { name: ORCHESTRATOR_RULES_LABEL }), "Delegate.");
    await user.click(screen.getByRole("button", { name: SAVE }));
    expect(await screen.findByText("Fixture data: nothing was saved.")).toBeInTheDocument();
  });
});
