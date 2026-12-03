import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { SettingsWire, WorkerLimitsWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import type { Services } from "../../services";

const CONCURRENT = "Max concurrent workers";
const PER_PROJECT = "Max workers per repository";
const SAVE = "Save changes";
const WITH_LIMITS: SettingsWire = {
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

/** A connected daemon whose `settings.set` applies the worker limits it is sent and answers with the result. */
async function connected(wire: SettingsWire = WITH_LIMITS, approver: boolean | null = true) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  let current = wire;
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    const limits = params.worker_limits as WorkerLimitsWire | undefined;
    if (limits) current = { ...current, worker_limits: limits };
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

const limitsPage = (services: Services) => renderSettingsPage(services, "limits");

describe("Worker limits section", () => {
  it("worker_limits_shows_two_whole_number_inputs_with_the_saved_values_and_the_range", async () => {
    const { services } = await connected();
    limitsPage(services);
    const region = await screen.findByRole("region", { name: "Worker limits" });
    const concurrent = within(region).getByRole("spinbutton", { name: CONCURRENT });
    expect(concurrent).toHaveValue(10);
    expect(within(region).getByRole("spinbutton", { name: PER_PROJECT })).toHaveValue(10);
    expect(concurrent).toHaveAccessibleDescription("Whole number from 1 to 64.");
  });

  it("worker_limits_is_left_out_when_the_daemon_does_not_send_it", async () => {
    const { services } = await connected({ ...WITH_LIMITS, worker_limits: undefined });
    limitsPage(services);
    await screen.findByRole("button", { name: SAVE });
    expect(screen.queryByRole("region", { name: "Worker limits" })).not.toBeInTheDocument();
  });

  it("worker_limits_refuses_a_value_outside_1_to_64_and_says_why_save_is_blocked", async () => {
    const user = userEvent.setup();
    const { services } = await connected();
    limitsPage(services);
    const field = await screen.findByRole("spinbutton", { name: CONCURRENT });
    await user.clear(field);
    await user.type(field, "65");
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(field).toHaveAccessibleDescription(/Enter a whole number from 1 to 64\./);
    expect(screen.getByRole("button", { name: SAVE })).toHaveAccessibleDescription("Fix the fields marked as invalid before saving.");
  });

  it("worker_limits_save_sends_the_whole_group_and_says_so", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    limitsPage(services);
    const perProject = await screen.findByRole("spinbutton", { name: PER_PROJECT });
    await user.clear(perProject);
    await user.type(perProject, "4");
    await user.click(screen.getByRole("button", { name: SAVE }));
    const result = await screen.findByRole("status", { name: "Save result" });
    await waitFor(() => expect(result).toHaveTextContent("Saved. New limits apply to tasks that start after this."));
    // The group is replaced whole: the untouched concurrent limit goes with the changed per-project one.
    const sent = fake.callsTo("settings.set").find((call) => "worker_limits" in (call.params as Record<string, unknown>));
    expect(sent?.params).toMatchObject({ worker_limits: { max_concurrent_workers: 10, max_workers_per_project: 4 } });
    expect(perProject).toHaveValue(4);
  });

  it("worker_limits_fixture_mode_says_nothing_was_saved", async () => {
    const user = userEvent.setup();
    renderSettingsPage(createServices(), "limits");
    await user.click(await screen.findByRole("button", { name: SAVE }));
    expect(await screen.findByText("Fixture data: nothing was saved.")).toBeInTheDocument();
  });

  it("worker_limits_locks_its_fields_for_a_non_approver_and_says_why", async () => {
    const { services } = await connected(WITH_LIMITS, false);
    limitsPage(services);
    expect(await screen.findByRole("spinbutton", { name: CONCURRENT })).toHaveAttribute("readonly");
    expect(screen.getByRole("button", { name: SAVE })).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
  });

  it("worker_limits_keeps_an_edit_typed_while_a_save_is_pending", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    // The page saves its sections one after another, so the load limits go first. Hold both replies briefly.
    fake.delayNext("settings.set", 150, 2);
    limitsPage(services);
    const perProject = await screen.findByRole("spinbutton", { name: PER_PROJECT });
    await user.clear(perProject);
    await user.type(perProject, "4");
    await user.click(screen.getByRole("button", { name: SAVE }));
    // Type once the worker-limits save is on the wire, so the edit lands while that save is pending.
    await waitFor(() => expect(fake.callsTo("settings.set")).toHaveLength(2));
    await user.clear(perProject);
    await user.type(perProject, "6");
    const result = await screen.findByRole("status", { name: "Save result" });
    await waitFor(() => expect(result).toHaveTextContent("Saved. New limits apply to tasks that start after this."));
    expect(fake.callsTo("settings.set").find((call) => "worker_limits" in (call.params as Record<string, unknown>))?.params).toMatchObject({ worker_limits: { max_workers_per_project: 4 } });
    expect(perProject).toHaveValue(6);
  });
});
