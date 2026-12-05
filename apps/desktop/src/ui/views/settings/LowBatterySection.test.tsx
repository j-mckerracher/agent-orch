import { cleanup, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { SettingsWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";

const THRESHOLD = "Pause new dispatch below this battery percent";
const PER_PROJECT = "Max workers per repository";
const SAVE = "Save changes";
const WORKER_SAVED = "Saved. New limits apply to tasks that start after this.";
const ON_BATTERY: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
  low_battery_threshold_percent: 20,
  low_battery: { supported: true, paused: false, percent: 80, on_ac_power: false },
};
const WITH_WORKERS: SettingsWire = {
  ...ON_BATTERY,
  worker_limits: { max_concurrent_workers: 10, max_workers_per_project: 10 },
};

/** What an older daemon sends: no low-battery fields at all, so the section must leave the page out. */
const OLDER_DAEMON: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
  worker_limits: { max_concurrent_workers: 10, max_workers_per_project: 10 },
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

/** A connected daemon whose `settings.set` applies the threshold it is sent and answers with the result. */
async function connected(wire: SettingsWire = ON_BATTERY) {
  const fake = new FakeDaemon();
  fake.approver = true;
  let current = wire;
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    if ("low_battery_threshold_percent" in params) {
      current = { ...current, low_battery_threshold_percent: params.low_battery_threshold_percent as number | null };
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

describe("Low-battery pause section", () => {
  it("shows the saved threshold in a whole-number field", async () => {
    const { services } = await connected();
    renderSettingsPage(services, "limits");
    expect(await screen.findByRole("spinbutton", { name: THRESHOLD })).toHaveValue(20);
  });

  it("says why the field is read-only on a machine whose battery the daemon cannot read", async () => {
    const { services } = await connected({
      ...ON_BATTERY,
      low_battery_threshold_percent: null,
      low_battery: { supported: false, paused: false, percent: null, on_ac_power: null },
    });
    renderSettingsPage(services, "limits");
    const field = await screen.findByRole("spinbutton", { name: THRESHOLD });
    expect(field).toHaveAttribute("readonly");
    expect(screen.getByText(/no battery the daemon can read/)).toBeInTheDocument();
  });

  it("refuses a threshold outside 5 to 95 and says why", async () => {
    const user = userEvent.setup();
    const { services } = await connected();
    renderSettingsPage(services, "limits");
    const field = await screen.findByRole("spinbutton", { name: THRESHOLD });
    await user.clear(field);
    await user.type(field, "96");
    expect(await screen.findByRole("alert")).toHaveTextContent("Enter a whole number from 5 to 95");
  });

  it("saves a threshold as a whole number, and an empty field turns the pause off", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    renderSettingsPage(services, "limits");
    const field = await screen.findByRole("spinbutton", { name: THRESHOLD });
    await user.clear(field);
    await user.type(field, "30");
    await user.click(screen.getByRole("button", { name: SAVE }));
    const result = await screen.findByRole("status", { name: "Save result" });
    await waitFor(() => expect(result).toHaveTextContent("Saved. The pause applies from the next dispatch check."));
    expect(fake.callsTo("settings.set").map((call) => call.params)).toContainEqual(
      expect.objectContaining({ low_battery_threshold_percent: 30 }),
    );

    await user.clear(field);
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() =>
      expect(fake.callsTo("settings.set").map((call) => call.params)).toContainEqual(
        expect.objectContaining({ low_battery_threshold_percent: null }),
      ),
    );
  });

  it("saving another limit does not resend a threshold the user did not change", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(WITH_WORKERS);
    renderSettingsPage(services, "limits");
    const perProject = await screen.findByRole("spinbutton", { name: PER_PROJECT });
    await user.clear(perProject);
    await user.type(perProject, "4");
    await user.click(screen.getByRole("button", { name: SAVE }));
    const result = await screen.findByRole("status", { name: "Save result" });
    await waitFor(() => expect(result).toHaveTextContent(WORKER_SAVED));
    const sent = fake.callsTo("settings.set").map((call) => call.params as Record<string, unknown>);
    expect(sent.some((params) => "worker_limits" in params)).toBe(true);
    expect(sent.some((params) => "low_battery_threshold_percent" in params)).toBe(false);
  });

  it("says the battery charge could not be read while a threshold is set and no pause is running", async () => {
    const { services } = await connected({
      ...ON_BATTERY,
      low_battery: { supported: true, paused: false, percent: null, on_ac_power: null },
    });
    renderSettingsPage(services, "limits");
    expect(await screen.findByTestId("low-battery-unreadable")).toHaveTextContent("could not be read");
  });

  it("shows a paused battery level as a recovery level, not as below the threshold", async () => {
    const { services } = await connected({
      ...ON_BATTERY,
      low_battery: { supported: true, paused: true, percent: 24, on_ac_power: false },
    });
    renderSettingsPage(services, "limits");
    const status = await screen.findByTestId("low-battery-status");
    expect(status).toHaveTextContent("the battery is at 24%");
    expect(status).toHaveTextContent("It resumes at 25%");
    expect(status).not.toHaveTextContent("below");
  });

  it("says the pause keeps its decision when the charge cannot be read while paused", async () => {
    const { services } = await connected({
      ...ON_BATTERY,
      low_battery: { supported: true, paused: true, percent: null, on_ac_power: false },
    });
    renderSettingsPage(services, "limits");
    expect(await screen.findByTestId("low-battery-status")).toHaveTextContent("could not be read");
  });

  it("leaves_the_section_out_on_an_older_daemon_and_the_other_limits_still_save", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected(OLDER_DAEMON);
    renderSettingsPage(services, "limits");
    const perProject = await screen.findByRole("spinbutton", { name: PER_PROJECT });
    expect(screen.queryByRole("spinbutton", { name: THRESHOLD })).toBeNull();
    expect(screen.queryByText(/no battery the daemon can read/)).toBeNull();
    await user.clear(perProject);
    await user.type(perProject, "4");
    await user.click(screen.getByRole("button", { name: SAVE }));
    const result = await screen.findByRole("status", { name: "Save result" });
    await waitFor(() => expect(result).toHaveTextContent(WORKER_SAVED));
    const sent = fake.callsTo("settings.set").map((call) => call.params as Record<string, unknown>);
    expect(sent).toContainEqual(expect.objectContaining({ worker_limits: expect.objectContaining({ max_workers_per_project: 4 }) }));
    expect(sent.some((params) => "low_battery_threshold_percent" in params)).toBe(false);
  });
});
