import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../../App";
import { createFixtureSurfaces, type SurfaceFixtureOptions } from "../../sources/surfaces/fixtures";
import type { SurfaceResult, SystemMetrics } from "../../sources/surfaces/types";
import { FakeDaemon } from "../../test/fakeDaemon";
import { createServices } from "../createServices";
import { DEFAULT_ROUTE } from "../router";
import { ServicesProvider, type Services, type SurfaceState } from "../services";
import { ActivityPanel } from "./ActivityPanel";
import { ResourceStrip, ResourceStripView, formatAge } from "./ResourceStrip";

const NOW = Date.parse("2026-01-01T12:00:00Z");
const fixtureProvenance = { kind: "fixture", id: "D13", fixture: "system-metrics" } as const;
const daemonProvenance = { kind: "daemon", id: "D13", methods: [] } as const;

const created: Services[] = [];
afterEach(() => {
  while (created.length) created.pop()!.connection.stop();
  vi.useRealTimers();
  window.location.hash = "";
});

function fixtureServices(options: SurfaceFixtureOptions = {}): Services {
  const services = createServices({
    surfaces: createFixtureSurfaces({ now: () => NOW, ...options }),
    initialRoute: DEFAULT_ROUTE,
    connection: { backoffMs: [5], requestTimeoutMs: 100 },
  });
  created.push(services);
  return services;
}

function renderStrip(services: Services, defaultOpen = true) {
  return render(
    <ServicesProvider services={services}>
      <ResourceStrip defaultOpen={defaultOpen} now={() => NOW} />
    </ServicesProvider>,
  );
}

const ok = (data: Partial<SystemMetrics>): SurfaceState<SystemMetrics> => {
  const base = { observedAt: new Date(NOW - 4000).toISOString(), ageMs: 4000 };
  const measured = (value: number, unit: string, label: string) => ({
    status: "ok" as const,
    ...base,
    value: { value, unit, kind: "utilization" as const, label },
  });
  return {
    status: "ok",
    provenance: daemonProvenance,
    ...base,
    data: {
      cpu: measured(10, "%", "CPU"),
      memory: measured(20, "%", "RAM"),
      disk: measured(30, "%", "Volume"),
      gpu: { status: "unsupported", reason: "no gpu meter" },
      ...data,
    },
  };
};

describe("ResourceStrip with D13 fixtures", () => {
  it("shows four rows with value, unit, scope and age, labeled PLACEHOLDER DATA", async () => {
    renderStrip(fixtureServices());
    const cpu = await screen.findByRole("meter", { name: "CPU utilization" });
    expect(cpu).toHaveAttribute("aria-valuenow", "44");
    expect(cpu).toHaveAttribute("aria-valuemin", "0");
    expect(cpu).toHaveAttribute("aria-valuemax", "100");
    expect(cpu).toHaveAttribute("aria-valuetext", "44%, scope CPU, observed 2 s ago");

    const disk = screen.getByRole("meter", { name: "Disk capacity used" });
    expect(disk).toHaveAttribute("aria-valuenow", "71");
    expect(disk).toHaveAttribute("aria-valuetext", "71%, scope Data volume, observed 30 s ago");

    expect(screen.getAllByRole("meter")).toHaveLength(2);
    expect(screen.getAllByTestId("badge-D13")[0]).toHaveTextContent("PLACEHOLDER DATA (D13)");
  });

  it("prints a measured value without a total as number and unit, never as a drawn gauge", async () => {
    renderStrip(fixtureServices());
    const memory = await screen.findByRole("group", { name: "Memory capacity used" });
    expect(within(memory).getByText("18.5 GiB")).toBeInTheDocument();
    expect(memory).toHaveTextContent("Scope: Memory in use");
    expect(memory).toHaveTextContent("no total reported, so no scale is drawn");
    expect(within(memory).queryByRole("meter")).toBeNull();
  });

  it("keeps memory a named group (no invented range) that still carries value, unit, scope and age as text", async () => {
    renderStrip(fixtureServices());
    const memory = await screen.findByRole("group", { name: "Memory capacity used" });
    expect(memory).not.toHaveAttribute("role", "meter");
    expect(memory).not.toHaveAttribute("aria-valuenow");
    expect(memory).not.toHaveAttribute("aria-valuemax");
    expect(memory).toHaveTextContent(/18\.5 GiB/);
    expect(memory).toHaveTextContent(/Scope: Memory in use · observed \d+ s ago/);
  });

  it("shows GPU as unsupported text, not as zero or a healthy meter", async () => {
    renderStrip(fixtureServices());
    const gpu = await screen.findByRole("group", { name: "GPU utilization" });
    expect(gpu).toHaveAttribute("data-state", "unsupported");
    expect(gpu).toHaveTextContent("unsupported");
    expect(gpu).toHaveTextContent("No cross-platform GPU meter exists on this platform.");
    expect(gpu).not.toHaveTextContent(/\b0\s?%/);
    expect(screen.queryByRole("meter", { name: /GPU/ })).toBeNull();
  });

  it("summarizes the values while collapsed and keeps the badge visible", async () => {
    renderStrip(fixtureServices(), false);
    expect(await screen.findByTestId("resource-strip-compact")).toHaveTextContent(
      "CPU 44% · Memory 18.5 GiB · GPU unsupported · Disk 71%",
    );
    expect(screen.getByTestId("badge-D13")).toBeVisible();
    expect(screen.getByTestId("resource-strip")).not.toHaveAttribute("open");
  });

  it.each([
    ["unavailable", "Fixture scenario: the metrics source is unavailable."],
    ["unsupported", "Fixture scenario: system metrics are not supported."],
    ["unknown", "Fixture scenario: system metrics are unknown."],
  ] as const)("renders the %s scenario as text on every row, with no meter or invented metric value", async (scenario, reason) => {
    renderStrip(fixtureServices({ scenario }));
    await waitFor(() => {
      const current = screen.getAllByRole("group").filter((group) => group.classList.contains("rs-item"));
      expect(current).toHaveLength(4);
      expect(current.every((group) => group.getAttribute("data-state") === scenario)).toBe(true);
    });
    expect(screen.queryAllByRole("meter")).toHaveLength(0);
    const groups = screen.getAllByRole("group").filter((group) => group.classList.contains("rs-item"));
    expect(groups).toHaveLength(4);
    for (const group of groups) {
      expect(group).toHaveAttribute("data-state", scenario);
      expect(group).toHaveTextContent(scenario);
      expect(group).toHaveTextContent(reason);
      expect(group.querySelector(".ui-meter-value")).toHaveTextContent(scenario);
    }
    expect(screen.getByTestId("badge-D13")).toBeInTheDocument();
  });

  it("distinguishes the three failure states by their text", async () => {
    const texts: string[] = [];
    for (const scenario of ["unavailable", "unsupported", "unknown"] as const) {
      const { unmount } = renderStrip(fixtureServices({ scenario }));
      await screen.findAllByRole("group");
      texts.push(screen.getByTestId("resource-strip-compact").textContent ?? "");
      unmount();
    }
    expect(new Set(texts).size).toBe(3);
  });

  it("says it is loading and shows no value while the source has not answered", async () => {
    renderStrip(fixtureServices({ scenario: "loading" }));
    expect(await screen.findAllByText("Waiting for the metrics source.")).toHaveLength(4);
    expect(screen.queryAllByRole("meter")).toHaveLength(0);
    expect(screen.getByTestId("resource-strip-compact")).toHaveTextContent("CPU loading… · Memory loading…");
  });
});

describe("ResourceStrip in live mode", () => {
  it("reports unsupported when the daemon has no host.metrics, with no placeholder badge and none of the illustrative numbers", async () => {
    const services = createServices({ connector: new FakeDaemon(), connection: { backoffMs: [5], requestTimeoutMs: 100 } });
    created.push(services);
    services.connection.start();
    renderStrip(services);
    expect(await screen.findAllByText(/method-unavailable: method unavailable: host\.metrics/)).toHaveLength(4);
    expect(screen.queryByTestId("badge-D13")).toBeNull();
    expect(screen.queryAllByRole("meter")).toHaveLength(0);
    const strip = screen.getByTestId("resource-strip");
    expect(strip).not.toHaveTextContent(/PLACEHOLDER|44|18\.5|71/);
  });
});

describe("ResourceStrip with a watched source", () => {
  const liveResult = (value: number, extra: Partial<SystemMetrics> = {}): SurfaceResult<SystemMetrics> => {
    const state = ok({
      cpu: {
        status: "ok",
        observedAt: new Date(NOW - 1000).toISOString(),
        ageMs: 1000,
        value: { value, unit: "%", kind: "utilization", label: "CPU" },
      },
      ...extra,
    });
    if (state.status !== "ok") throw new Error("unreachable");
    return { status: "ok", provenance: daemonProvenance, observedAt: state.observedAt, ageMs: state.ageMs, data: state.data };
  };

  function watchedServices() {
    const services = fixtureServices();
    let push: (result: SurfaceResult<SystemMetrics>) => void = () => undefined;
    const stop = vi.fn();
    const watch = vi.fn((onResult: (result: SurfaceResult<SystemMetrics>) => void) => {
      push = onResult;
      return stop;
    });
    const metrics = vi.fn();
    const watched: Services = {
      ...services,
      surfaces: { ...services.surfaces, metrics: { provenance: daemonProvenance, metrics, watch } },
    };
    return { services: watched, watch, stop, metrics, push: (result: SurfaceResult<SystemMetrics>) => push(result) };
  }

  it("shows each pushed reading with no placeholder badge, and never reads once itself", async () => {
    const { services, push, metrics } = watchedServices();
    renderStrip(services);
    act(() => push(liveResult(42)));
    expect(await screen.findByRole("meter", { name: "CPU utilization" })).toHaveAttribute("aria-valuenow", "42");
    act(() => push(liveResult(57)));
    expect(await screen.findByRole("meter", { name: "CPU utilization" })).toHaveAttribute("aria-valuenow", "57");
    expect(screen.queryByTestId("badge-D13")).toBeNull();
    expect(metrics).not.toHaveBeenCalled();
  });
  it("preserves observation age when a reading arrives while hidden", async () => {
    let clock = NOW;
    const { services, watch, push } = watchedServices();
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const setHidden = (hidden: boolean) => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    };
    render(
      <ServicesProvider services={services}>
        <ResourceStrip defaultOpen now={() => clock} />
      </ServicesProvider>,
    );
    expect(watch).toHaveBeenCalledTimes(1);
    try {
      act(() => setHidden(true));
      clock = NOW + 120_000;
      act(() => push(liveResult(42)));
      const meter = await screen.findByRole("meter", { name: "CPU utilization" });
      expect(meter).toHaveAttribute("aria-valuetext", expect.stringContaining("observed 1 s ago"));
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      Reflect.deleteProperty(document, "hidden");
    }
  });

  it("stops watching when unmounted", () => {
    const { services, watch, stop } = watchedServices();
    const { unmount } = renderStrip(services);
    expect(watch).toHaveBeenCalledTimes(1);
    unmount();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("shows the deferral note while a pass holds tasks, and clears it when a pass admits them", async () => {
    const { services, push } = watchedServices();
    renderStrip(services);
    act(() => push(liveResult(42, { admission: { deferredTasks: 1, reason: "cpu_over_threshold" } })));
    expect(await screen.findByText("Launches deferred: CPU over threshold, 1 task waiting.")).toBeInTheDocument();
    act(() => push(liveResult(10, { admission: { deferredTasks: 0, reason: "admitted" } })));
    await waitFor(() => expect(screen.queryByTestId("resource-strip-deferred")).toBeNull());
  });
});

describe("ResourceStripView", () => {
  const view = (state: SurfaceState<SystemMetrics>, provenance = daemonProvenance) =>
    render(<ResourceStripView state={state} provenance={provenance} nowMs={NOW} defaultOpen />);

  it("draws a meter only for a real percentage and clamps nothing silently", () => {
    view(ok({}));
    expect(screen.getAllByRole("meter").map((meter) => meter.getAttribute("aria-valuenow"))).toEqual(["10", "20", "30"]);
    expect(screen.getByRole("meter", { name: "CPU utilization" })).toHaveAttribute(
      "aria-valuetext",
      "10%, scope CPU, observed 4 s ago",
    );
  });

  it("treats an out-of-range or non-finite percentage as unknown instead of clamping it", () => {
    const bad = { observedAt: new Date(NOW).toISOString(), ageMs: 0 };
    view(
      ok({
        cpu: { status: "ok", ...bad, value: { value: 140, unit: "%", kind: "utilization", label: "CPU" } },
        memory: { status: "ok", ...bad, value: { value: Number.NaN, unit: "%", kind: "capacity", label: "RAM" } },
        disk: { status: "ok", ...bad, value: { value: -3, unit: "%", kind: "capacity", label: "Volume" } },
      }),
    );
    expect(screen.queryAllByRole("meter")).toHaveLength(0);
    for (const name of ["CPU utilization", "Memory capacity used", "Disk capacity used"]) {
      expect(screen.getByRole("group", { name })).toHaveAttribute("data-state", "unknown");
    }
    expect(screen.getAllByText(/outside 0-100%/)).toHaveLength(2);
  });

  it("mixes measured and failed values per meter", () => {
    view(ok({ disk: { status: "unavailable", reason: "volume not mounted" } }));
    expect(screen.getAllByRole("meter")).toHaveLength(2);
    expect(screen.getByRole("group", { name: "Disk capacity used" })).toHaveTextContent("unavailable");
    expect(screen.getByText("volume not mounted")).toBeInTheDocument();
  });

  it("uses the failure result's own provenance for the badge", () => {
    const failed: SurfaceResult<SystemMetrics> = {
      status: "unsupported",
      reason: "nope",
      provenance: fixtureProvenance,
      observedAt: new Date(NOW).toISOString(),
      ageMs: 0,
    };
    view(failed, daemonProvenance);
    expect(screen.getByTestId("badge-D13")).toBeInTheDocument();
    expect(screen.getByRole("group", { name: "CPU utilization" })).toHaveTextContent(/observed 0 s ago/);
    expect(screen.getByTestId("resource-strip-compact")).toHaveTextContent(/observed 0 s ago/);
  });

  it("exposes each measured percentage as a 0-100 meter with its value, scope and age", () => {
    view(ok({}));
    const cpu = screen.getByRole("meter", { name: "CPU utilization" });
    expect(cpu).toHaveAttribute("aria-valuemin", "0");
    expect(cpu).toHaveAttribute("aria-valuemax", "100");
    expect(cpu).toHaveAttribute("aria-valuenow", "10");
    expect(cpu).toHaveAttribute("aria-valuetext", "10%, scope CPU, observed 4 s ago");
    expect(screen.getByRole("meter", { name: "Memory capacity used" })).toHaveAttribute("aria-valuenow", "20");
    expect(screen.getByRole("meter", { name: "Disk capacity used" })).toHaveAttribute("aria-valuenow", "30");
    expect(screen.queryByRole("meter", { name: "GPU utilization" })).toBeNull();
  });

  it("shows the scope and observed age as visible text beneath each bar", () => {
    view(ok({}));
    const cpuRow = screen.getByRole("meter", { name: "CPU utilization" }).closest(".rs-item")!;
    expect(cpuRow).toHaveTextContent("Scope: CPU · observed 4 s ago");
  });
});

describe("ResourceStrip behavior", () => {
  it("toggles from the keyboard-focusable summary", async () => {
    const user = userEvent.setup();
    renderStrip(fixtureServices(), false);
    await screen.findByTestId("resource-strip-compact");
    const strip = screen.getByTestId("resource-strip") as HTMLDetailsElement;
    await user.tab();
    expect(strip.querySelector("summary")).toHaveFocus();
    await user.click(screen.getByText("System Usage"));
    expect(strip.open).toBe(true);
    expect(screen.getByRole("meter", { name: "CPU utilization" })).toBeInTheDocument();
  });

  it("keeps aging the observation after the snapshot, so a stale value does not look current", async () => {
    let clock = NOW;
    const services = fixtureServices();
    render(
      <ServicesProvider services={services}>
        <ResourceStrip defaultOpen now={() => clock} />
      </ServicesProvider>,
    );
    await screen.findByRole("meter", { name: "CPU utilization" });
    expect(screen.getByRole("meter", { name: "CPU utilization" })).toHaveAttribute("aria-valuetext", expect.stringContaining("observed 2 s ago"));
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    // A new `now` identity restarts the interval under fake timers.
    const later = () => clock;
    clock = NOW + 120_000;
    const { unmount } = render(
      <ServicesProvider services={services}>
        <ResourceStrip defaultOpen now={later} />
      </ServicesProvider>,
    );
    await waitFor(() => expect(screen.getAllByRole("meter", { name: "CPU utilization" })).toHaveLength(2));
    await act(async () => {
      vi.advanceTimersByTime(5000);
    });
    const meters = screen.getAllByRole("meter", { name: "CPU utilization" });
    expect(meters[1]).toHaveAttribute("aria-valuetext", expect.stringContaining("observed 2 min ago"));
    unmount();
  });
  it("stops aging while the window is hidden and catches up when it is shown again", async () => {
    let clock = NOW;
    const services = fixtureServices();
    const setHidden = (hidden: boolean) => {
      Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
      document.dispatchEvent(new Event("visibilitychange"));
    };
    const fixture = services.surfaces.metrics;
    const snapshot = await fixture.metrics();
    const source = {
      provenance: fixture.provenance,
      metrics: fixture.metrics,
      watch: (onResult: (result: SurfaceResult<SystemMetrics>) => void) => {
        onResult(snapshot);
        return () => undefined;
      },
    };
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
    const spy = vi.spyOn(globalThis, "setInterval");
    const now = () => clock;
    render(
      <ServicesProvider services={services}>
        <ResourceStrip defaultOpen now={now} source={source} />
      </ServicesProvider>,
    );
    const meter = await screen.findByRole("meter", { name: "CPU utilization" });
    const ticks = spy.mock.calls.length;
    expect(ticks).toBeGreaterThan(0);
    try {
      act(() => setHidden(true));
      clock = NOW + 120_000;
      await act(async () => {
        vi.advanceTimersByTime(30_000);
      });
      expect(meter).toHaveAttribute("aria-valuetext", expect.stringContaining("observed 2 s ago"));
      expect(vi.getTimerCount()).toBe(0);
      act(() => setHidden(false));
      expect(meter).toHaveAttribute("aria-valuetext", expect.stringContaining("observed 2 min ago"));
      expect(vi.getTimerCount()).toBe(1);
    } finally {
      Reflect.deleteProperty(document, "hidden");
      spy.mockRestore();
    }
  });
});

describe("formatAge", () => {
  it.each([
    [0, "0 s ago"],
    [59_000, "59 s ago"],
    [60_000, "1 min ago"],
    [3_600_000, "1 h ago"],
    [172_800_000, "2 d ago"],
  ])("formats %i ms", (age, text) => {
    expect(formatAge(new Date(NOW - age).toISOString(), 0, NOW)).toBe(text);
  });

  it("never reports a negative age and falls back to the reported age for an unusable timestamp", () => {
    expect(formatAge(new Date(NOW + 5000).toISOString(), 0, NOW)).toBe("0 s ago");
    expect(formatAge("not a date", 7000, NOW)).toBe("7 s ago");
  });
});

describe("ResourceStrip in the shell", () => {
  it("renders as the last section of the workspace activity popover, in fixture mode", async () => {
    const services = fixtureServices();
    render(
      <App
        services={services}
        shellSlots={{ activity: <ActivityPanel />, resources: <ResourceStrip defaultOpen now={() => NOW} /> }}
      />,
    );
    const panel = await screen.findByTestId("workspace-activity");
    expect(within(panel).getByRole("button", { name: /^Workspace activity/ })).toHaveAttribute("aria-expanded", "true");
    const section = within(panel).getByTestId("resource-strip");
    expect(section.parentElement).toHaveClass("activity-sections");
    expect(section.parentElement?.lastElementChild).toBe(section);
    expect(section).toHaveAttribute("open");
    expect(section).toBeVisible();
    expect(await within(section).findByRole("meter", { name: "CPU utilization" })).toHaveAttribute("aria-valuenow", "44");
    expect(await within(section).findByTestId("resource-strip-compact")).toHaveTextContent("CPU 44%");
    expect(within(section).getByTestId("badge-D13")).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Device resources" })).not.toBeInTheDocument();
    expect(document.querySelector(".shell-resources")).toBeNull();
  });

  it("omits System Usage from the popover when the resources slot is null", async () => {
    const services = fixtureServices();
    render(<App services={services} shellSlots={{ activity: <ActivityPanel />, resources: null }} />);
    const panel = await screen.findByTestId("workspace-activity");
    expect(within(panel).queryByTestId("resource-strip")).toBeNull();
    expect(within(panel).queryByRole("meter")).toBeNull();
  });
});

describe("ResourceStrip host start gate", () => {
  const view = (state: SurfaceState<SystemMetrics>) =>
    render(<ResourceStripView state={state} provenance={daemonProvenance} nowMs={NOW} defaultOpen />);

  it("shows no deferral note while launches are admitted", () => {
    view(ok({ admission: { deferredTasks: 0, reason: "admitted" } }));
    expect(screen.getAllByRole("meter")).toHaveLength(3);
    expect(screen.queryByTestId("resource-strip-deferred")).toBeNull();
  });

  it("shows no deferral note when the only reason is a meter that could not be read", () => {
    view(ok({ admission: { deferredTasks: 0, reason: "admitted_metric_unknown" } }));
    expect(screen.queryByTestId("resource-strip-deferred")).toBeNull();
  });

  it.each([
    ["running_agents_at_limit", "running agents at limit"],
    ["cpu_over_threshold", "CPU over threshold"],
    ["memory_over_threshold", "memory over threshold"],
    ["disk_over_threshold", "disk over threshold"],
  ] as const)("names the %s breach and the number of queued tasks it holds", (reason, text) => {
    view(ok({ admission: { deferredTasks: 2, reason } }));
    expect(screen.getByText(`Launches deferred: ${text}, 2 tasks waiting.`)).toBeInTheDocument();
  });

  it("uses the singular for one queued task", () => {
    view(ok({ admission: { deferredTasks: 1, reason: "memory_over_threshold" } }));
    expect(screen.getByText("Launches deferred: memory over threshold, 1 task waiting.")).toBeInTheDocument();
  });

  it("omits the last check when the reason code is not one this app knows", () => {
    view(ok({ admission: { deferredTasks: 1, reason: null } }));
    expect(screen.getByText("Launches deferred: 1 task waiting.")).toBeInTheDocument();
  });

  it.each(["admitted", "admitted_metric_unknown"] as const)(
    "says the reason was not kept when tasks stay deferred after a %s check",
    (reason) => {
      view(ok({ admission: { deferredTasks: 2, reason } }));
      expect(
        screen.getByText("Launches deferred: 2 tasks waiting. The reason was not kept: a later start check was admitted."),
      ).toBeInTheDocument();
      expect(screen.queryByText(/no limit reached/)).toBeNull();
      expect(screen.queryByText(/meter could not be read/)).toBeNull();
    },
  );

  it("clears the deferral text when deferred tasks return to zero", () => {
    const { rerender } = view(ok({ admission: { deferredTasks: 1, reason: "memory_over_threshold" } }));
    expect(screen.getByTestId("resource-strip-deferred")).toBeInTheDocument();
    rerender(<ResourceStripView state={ok({ admission: { deferredTasks: 0, reason: "admitted" } })} provenance={daemonProvenance} nowMs={NOW} defaultOpen />);
    expect(screen.queryByTestId("resource-strip-deferred")).toBeNull();
    expect(screen.queryByText(/deferred/)).toBeNull();
  });

  it("renders the usage rows and no note when the daemon predates the start gate", () => {
    view(ok({}));
    expect(screen.getByRole("meter", { name: "CPU utilization" })).toHaveAttribute("aria-valuenow", "10");
    expect(screen.queryByText(/deferred/)).toBeNull();
  });
});
