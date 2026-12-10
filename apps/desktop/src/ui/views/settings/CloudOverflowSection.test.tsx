import { cleanup, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { SettingsWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import type { Services } from "../../services";

const SECTION = "When this machine is over its limits";
const SWITCH = "Overflow to cloud";
const AFTER = "Wait before overflow (seconds)";
const SAVE = "Save changes";
const RANGE_ERROR = "Enter a whole number of seconds, at least 30.";
const WITH_CLOUD: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
  cloud_overflow: { enabled: true, after_seconds: 120, agent: "omp", model: "gpt-5", thinking: "high" },
};
/** What an older daemon sends: no overflow group, so the section must leave the page out. */
const OLDER_DAEMON: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
  gate: { state: "open", hold: null, meters: [] },
  feed: "sampler",
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

/** A connected daemon whose `settings.set` applies the overflow patch it is sent and answers with the result. */
async function connected(wire: SettingsWire = WITH_CLOUD) {
  const fake = new FakeDaemon();
  fake.approver = true;
  let current = wire;
  fake.stub("settings.get", () => current);
  fake.stub("settings.set", (params: Record<string, unknown>) => {
    const patch = params.cloud_overflow as { enabled?: boolean; after_seconds?: number } | undefined;
    if (patch && current.cloud_overflow) {
      current = {
        ...current,
        cloud_overflow: {
          ...current.cloud_overflow,
          ...(patch.enabled === undefined ? {} : { enabled: patch.enabled }),
          ...(patch.after_seconds === undefined ? {} : { after_seconds: patch.after_seconds }),
        },
      };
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

const cloudPage = (services: Services) => renderSettingsPage(services, "cloud");
const sentOverflow = (fake: FakeDaemon) =>
  fake.callsTo("settings.set").map((call) => (call.params as Record<string, unknown>).cloud_overflow).filter((patch) => patch !== undefined);

describe("Overflow to cloud section", () => {
  it("names the cloud agent, model and thinking, and says what is sent", async () => {
    const { services } = await connected();
    cloudPage(services);
    const region = await screen.findByRole("region", { name: SECTION });
    expect(within(region).getByText("Cloud agent: omp, model gpt-5, thinking high.")).toBeInTheDocument();
    expect(
      within(region).getByText(
        "Overflowed tasks run on omp (gpt-5). What is sent: the repository reference, the pushed base commit, the task's objective and identifiers, and the run settings. The requester is named only when cloud attribution is on. No file content and no secrets.",
      ),
    ).toBeInTheDocument();
  });

  it("the switch saves the moment it changes and sends the patch", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    cloudPage(services);
    const toggle = await screen.findByRole("switch", { name: SWITCH });
    expect(toggle).toBeChecked();
    await user.click(toggle);
    await waitFor(() => expect(sentOverflow(fake)).toEqual([{ enabled: false }]));
    await waitFor(() => expect(screen.getByRole("switch", { name: SWITCH })).not.toBeChecked());
  });

  it("a wait under 30 seconds shows the message in the section and sends nothing", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    cloudPage(services);
    const region = await screen.findByRole("region", { name: SECTION });
    const field = within(region).getByRole("spinbutton", { name: AFTER });
    expect(field).toHaveValue(120);
    await user.clear(field);
    await user.type(field, "20");
    expect(field).toHaveAttribute("aria-invalid", "true");
    expect(within(region).getByRole("alert")).toHaveTextContent(RANGE_ERROR);
    await user.click(screen.getByRole("button", { name: SAVE }));
    expect(sentOverflow(fake)).toEqual([]);
  });

  it("a wait of 30 seconds or more saves with the page's Save bar in whole seconds", async () => {
    const user = userEvent.setup();
    const { fake, services } = await connected();
    cloudPage(services);
    const region = await screen.findByRole("region", { name: SECTION });
    const field = within(region).getByRole("spinbutton", { name: AFTER });
    await user.clear(field);
    await user.type(field, "45");
    await user.click(screen.getByRole("button", { name: SAVE }));
    await waitFor(() => expect(sentOverflow(fake)).toEqual([{ after_seconds: 45 }]));
  });

  it("an older daemon that sends no overflow group leaves the section out", async () => {
    const user = userEvent.setup();
    const { services } = await connected(OLDER_DAEMON);
    renderSettingsPage(services, "limits");
    await screen.findByRole("button", { name: SAVE });
    await user.click(screen.getByRole("button", { name: "Cloud" }));
    expect(await screen.findByRole("region", { name: "Repositories" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: SECTION })).not.toBeInTheDocument();
  });
});
