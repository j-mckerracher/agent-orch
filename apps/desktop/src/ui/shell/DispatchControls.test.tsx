import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../../App";
import { DaemonError } from "../../daemon/errors";
import { createFixtureSources } from "../../sources/fixtures";
import { createFixtureSurfaces } from "../../sources/surfaces/fixtures";
import type { SettingsReceipt, SettingsSource } from "../../sources/surfaces/types";
import { FakeDaemon, mkTask } from "../../test/fakeDaemon";
import { REPO, connected } from "../../test/render";
import { createServices } from "../createServices";
import { DEFAULT_ROUTE } from "../router";
import type { Services } from "../services";
import { DispatchControls } from "./DispatchControls";

type SetGroups = SettingsSource["setGroups"];

afterEach(() => {
  window.location.hash = "";
});

function liveDaemon() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t1", REPO, { state: "Running" }), mkTask("t2", REPO, { state: "Queued" })];
  fake.stub("settings.get", {
    load: { cpu_percent: 80, memory_percent: 85, disk_percent: 90 },
    gate: { state: "open", hold: null, meters: [] },
    feed: "sampler",
    work_paused: false,
  });
  return fake;
}

/** Only `setGroups` is replaced, so each test decides how the save settles; the live settings still answer reads. */
async function mountControls(setGroups: SetGroups) {
  const live = createServices({
    connector: liveDaemon(),
    initialRoute: DEFAULT_ROUTE,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  const services: Services = { ...live, surfaces: { ...live.surfaces, settings: { ...live.surfaces.settings, setGroups } } };
  const user = userEvent.setup();
  render(<App services={services} shellSlots={{ topDispatch: <DispatchControls /> }} />);
  await connected();
  const dispatch = screen.getByTestId("top-dispatch");
  await waitFor(() => expect(within(dispatch).getByRole("button", { name: "Pause new dispatch" })).toBeEnabled());
  return { user, dispatch };
}

function pauseGroup(dispatch: HTMLElement): HTMLElement {
  const group = dispatch.querySelector<HTMLElement>(".top-dispatch-pause-group");
  if (!group) throw new Error("the pause control has no .top-dispatch-pause-group");
  return group;
}

describe("pause new dispatch feedback", () => {
  it("holds the control and its status as pending while the save is in flight", async () => {
    const setGroups = vi.fn<SetGroups>(() => new Promise<SettingsReceipt>(() => undefined));
    const { user, dispatch } = await mountControls(setGroups);

    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));

    expect(within(dispatch).getByRole("button", { name: "Pause new dispatch" })).toHaveAttribute("aria-busy", "true");
    expect(within(pauseGroup(dispatch)).getByRole("status")).toHaveTextContent("Pausing new dispatch…");
    expect(setGroups).toHaveBeenCalledWith({ workPaused: true });
  });

  it("shows the saved result beside the control while the Stop menu stays open", async () => {
    let save!: (receipt: SettingsReceipt) => void;
    const setGroups = vi.fn<SetGroups>(() => new Promise<SettingsReceipt>((resolve) => { save = resolve; }));
    const saved = await createFixtureSurfaces().settings.setGroups({ workPaused: true });
    const { user, dispatch } = await mountControls(setGroups);

    await user.click(within(dispatch).getByRole("button", { name: "Stop menu" }));
    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));
    await act(async () => save(saved));

    await waitFor(() =>
      expect(within(pauseGroup(dispatch)).getByRole("status")).toHaveTextContent("Work paused: orchestrators stopped assigning new work."),
    );
    expect(within(dispatch).getByRole("button", { name: "Stop menu" })).toHaveAttribute("aria-expanded", "true");
  });

  it("shows a failed save beside the control with Retry, and Retry saves again", async () => {
    const setGroups = vi
      .fn<SetGroups>()
      .mockRejectedValueOnce(new DaemonError("timeout", "The daemon did not answer in time."))
      .mockReturnValueOnce(new Promise<SettingsReceipt>(() => undefined));
    const { user, dispatch } = await mountControls(setGroups);

    await user.click(within(dispatch).getByRole("button", { name: "Pause new dispatch" }));
    const failure = await within(pauseGroup(dispatch)).findByRole("alert");
    expect(failure).toHaveTextContent("The daemon did not answer in time.");

    await user.click(within(failure).getByRole("button", { name: "Retry" }));
    expect(setGroups).toHaveBeenCalledTimes(2);
    expect(within(pauseGroup(dispatch)).getByRole("status")).toHaveTextContent("Pausing new dispatch…");
  });
});
