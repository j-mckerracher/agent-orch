import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it } from "vitest";
import App from "../../App";
import { DaemonError } from "../../daemon/errors";
import type { WorkstreamWire } from "../../daemon/types";
import { createFixtureSources } from "../../sources/fixtures";
import { createFixtureSurfaces } from "../../sources/surfaces/fixtures";
import type { SurfaceSources } from "../../sources/surfaces/types";
import { FakeDaemon } from "../../test/fakeDaemon";
import { installFakeWorkstreams } from "../../test/fakeWorkstreams";
import { connected } from "../../test/render";
import { backToList, chooseAction, openMenu } from "../../test/workstreamsUi";
import { createServices } from "../createServices";
import { LAYOUT_STORAGE_KEY, layoutSettings } from "../layout/layoutSettings";
import type { Route } from "../router";
import { STALE_REASON } from "../views/workstreams/Manage";
import { workstreamsGlobalViews } from "../views/workstreams/register";

const AGENTS: Route = { name: "global", view: "agents" };

function ws(id: string, title: string, state: WorkstreamWire["state"] = "active", parentId?: string): WorkstreamWire {
  return { id, title, summary: "", state, revision: 1, repositories: [], ...(parentId === undefined ? {} : { parent_id: parentId }) };
}

function daemonWith(workstreams: WorkstreamWire[]): FakeDaemon {
  const fake = new FakeDaemon();
  installFakeWorkstreams(fake, { workstreams });
  return fake;
}

async function mount(fake: FakeDaemon, options: { route?: Route; surfaces?: SurfaceSources; waitConnected?: boolean } = {}) {
  const services = createServices({
    connector: fake,
    initialRoute: options.route ?? AGENTS,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
    surfaces: options.surfaces,
  });
  const user = userEvent.setup();
  render(<App services={services} globalViews={workstreamsGlobalViews} />);
  if (options.waitConnected !== false) await connected();
  return { services, user };
}

/** The sidebar row of the workstream titled `title`. */
const rowOf = (title: string) => screen.getByRole("link", { name: title }).closest("li")!;

const titlesOf = (rows: HTMLElement[]) => rows.map((row) => within(row).getByRole("link").textContent);

beforeEach(() => {
  window.localStorage.clear();
  layoutSettings().setWorkstreamsExpanded(true);
});

describe("sidebar Workstreams group", () => {
  it("starts expanded", async () => {
    await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    expect(screen.getByRole("button", { name: "Workstreams" })).toHaveAttribute("aria-expanded", "true");
    expect(await screen.findByRole("link", { name: "Alpha stream" })).toBeInTheDocument();
  });

  it("collapses and expands the list from its button, without navigating, and stores the choice", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    const route = services.router.getSnapshot();
    const hash = window.location.hash;
    const toggle = screen.getByRole("button", { name: "Workstreams" });
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByRole("link", { name: "Alpha stream" })).toBeNull();
    expect(services.router.getSnapshot()).toBe(route);
    expect(window.location.hash).toBe(hash);
    expect(JSON.parse(window.localStorage.getItem(LAYOUT_STORAGE_KEY)!)).toMatchObject({ workstreamsExpanded: false });
    await user.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(await screen.findByRole("link", { name: "Alpha stream" })).toBeInTheDocument();
  });

  it("opens the Workstreams page from the arrow on any route", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]), { route: { name: "global", view: "settings" } });
    const arrow = screen.getByRole("link", { name: "Open Workstreams page" });
    expect(arrow).toHaveAttribute("href", "#/workstreams");
    await user.click(arrow);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workstreams" });
  });

  it("marks the Open Workstreams page link as current section rather than page on a detail route", async () => {
    await mount(daemonWith([ws("ws-a", "Alpha stream")]), {
      route: { name: "global", view: "workstreams", workstreamId: "ws-a" },
    });
    await screen.findByRole("heading", { level: 1, name: "Alpha stream" });
    expect(screen.getByRole("link", { name: "Open Workstreams page" })).toHaveAttribute("aria-current", "true");
    expect(screen.getByRole("link", { name: "Alpha stream" })).toHaveAttribute("aria-current", "page");
  });

  it("shows the list again from the arrow while a workstream is open", async () => {
    const { user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]), {
      route: { name: "global", view: "workstreams", workstreamId: "ws-a" },
    });
    await screen.findByRole("heading", { level: 1, name: "Alpha stream" });
    await user.click(screen.getByRole("link", { name: "Open Workstreams page" }));
    expect(await screen.findByRole("heading", { level: 1, name: "Workstreams" })).toBeInTheDocument();
    expect(screen.queryByTestId("ws-detail")).toBeNull();
  });

  it("lists active and suspended workstreams in model order, hides archived ones, and marks suspended rows", async () => {
    await mount(daemonWith([ws("ws-a", "Alpha stream"), ws("ws-b", "Beta stream", "suspended"), ws("ws-c", "Gamma stream", "archived")]));
    const rows = await screen.findAllByTestId("sidebar-ws-row");
    expect(titlesOf(rows)).toEqual(["Alpha stream", "Beta stream"]);
    expect(rows[0]).not.toHaveAttribute("data-state");
    expect(rows[1]).toHaveAttribute("data-state", "suspended");
    expect(rows[1]).toHaveTextContent("Suspended");
    expect(screen.queryByRole("link", { name: "Gamma stream" })).toBeNull();
  });

  it("nests a sub-workstream under its parent, and lists it top-level once the parent is archived", async () => {
    await mount(
      daemonWith([
        ws("ws-a", "Alpha stream"),
        ws("ws-d", "Delta stream", "active", "ws-a"),
        ws("ws-c", "Gamma stream", "archived"),
        ws("ws-e", "Epsilon stream", "active", "ws-c"),
      ]),
    );
    const rows = await screen.findAllByTestId("sidebar-ws-row");
    expect(titlesOf(rows)).toEqual(["Alpha stream", "Delta stream", "Epsilon stream"]);
    expect(rows[0]).not.toHaveAttribute("data-nested");
    expect(rows[1]).toHaveAttribute("data-nested", "true");
    expect(rows[2]).not.toHaveAttribute("data-nested");
  });

  it("lists eight top-level workstreams with all their sub-workstreams, then links to the page for the rest", async () => {
    const tops = Array.from({ length: 10 }, (_, index) => ws(`ws-${index + 1}`, `Stream ${index + 1}`));
    await mount(daemonWith([...tops, ws("ws-3a", "Child of three", "active", "ws-3"), ws("ws-3b", "Second child", "active", "ws-3")]));
    const rows = await screen.findAllByTestId("sidebar-ws-row");
    expect(rows).toHaveLength(10);
    expect(titlesOf(rows)).toContain("Child of three");
    expect(titlesOf(rows)).toContain("Second child");
    expect(screen.queryByRole("link", { name: "Stream 9" })).toBeNull();
    expect(screen.getByRole("link", { name: "Show 2 more" })).toHaveAttribute("href", "#/workstreams");
  });

  it("shows no link to the page when there are eight or fewer top-level workstreams", async () => {
    await mount(daemonWith(Array.from({ length: 8 }, (_, index) => ws(`ws-${index + 1}`, `Stream ${index + 1}`))));
    expect(await screen.findAllByTestId("sidebar-ws-row")).toHaveLength(8);
    expect(screen.queryByRole("link", { name: /^Show \d+ more$/ })).toBeNull();
  });

  it("opens a workstream from its title on the Overview tab, and marks that title as the current page", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    await user.click(await screen.findByRole("link", { name: "Alpha stream" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workstreams", workstreamId: "ws-a" });
    expect(await screen.findByRole("heading", { level: 1, name: "Alpha stream" })).toBeInTheDocument();
    expect(screen.getByRole("tab", { name: "Overview" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("link", { name: "Alpha stream" })).toHaveAttribute("aria-current", "page");
  });

  it("lists the title, the status and the six tabs in the plus menu, with counts and no create entries", async () => {
    const { user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    const menu = await openMenu(user, "Alpha stream sections");
    expect(within(menu).getByText("On track")).toBeInTheDocument();
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual([
      "Overview",
      "Tasks 0",
      "Objectives 0",
      "Dependencies",
      "Activity",
      "Knowledge",
    ]);
  });

  it("opens the chosen tab from the plus menu on the detail page", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    await chooseAction(user, "Alpha stream sections", "Knowledge");
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workstreams", workstreamId: "ws-a", tab: "knowledge" });
    expect(await screen.findByRole("tab", { name: "Knowledge" })).toHaveAttribute("aria-selected", "true");
  });

  it("selects a tab again from the plus menu after the detail moved to another tab", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]), {
      route: { name: "global", view: "workstreams", workstreamId: "ws-a", tab: "knowledge" },
    });
    expect(await screen.findByRole("tab", { name: "Knowledge" })).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("tab", { name: /^Tasks/ }));
    expect(services.router.getSnapshot()).toMatchObject({ workstreamId: "ws-a", tab: "tasks" });
    await chooseAction(user, "Alpha stream sections", "Knowledge");
    expect(screen.getByRole("tab", { name: "Knowledge" })).toHaveAttribute("aria-selected", "true");
  });

  it("offers resume, prioritize and archive in the dots menu, and resumes through the daemon", async () => {
    const fake = daemonWith([ws("ws-a", "Alpha stream"), ws("ws-b", "Beta stream", "suspended")]);
    const { user } = await mount(fake);
    const menu = await openMenu(user, "Actions for Beta stream");
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual([
      "Resume workstream",
      "Prioritize",
      "Archive workstream",
    ]);
    await user.click(within(menu).getByRole("menuitem", { name: "Resume workstream" }));
    await waitFor(() => expect(rowOf("Beta stream")).not.toHaveTextContent("Suspended"));
    expect(fake.callsTo("workstreams.update")[0]?.params).toMatchObject({ workstream_id: "ws-b", state: "active" });
  });

  it("suspends an active workstream, and archives one only after the confirm dialog", async () => {
    const fake = daemonWith([ws("ws-a", "Alpha stream"), ws("ws-b", "Beta stream")]);
    const { user } = await mount(fake);
    await chooseAction(user, "Actions for Alpha stream", "Suspend workstream");
    await waitFor(() => expect(rowOf("Alpha stream")).toHaveTextContent("Suspended"));
    expect(fake.callsTo("workstreams.update")[0]?.params).toMatchObject({ workstream_id: "ws-a", state: "suspended" });
    await chooseAction(user, "Actions for Beta stream", "Archive workstream");
    expect(await screen.findByRole("dialog")).toBeInTheDocument();
    expect(fake.callsTo("workstreams.update")).toHaveLength(1);
    await user.click(screen.getByRole("button", { name: /Confirm archive/ }));
    await waitFor(() => expect(screen.queryByRole("link", { name: "Beta stream" })).toBeNull());
  });

  it("disables Prioritize on the first workstream and says why", async () => {
    const { user } = await mount(daemonWith([ws("ws-a", "Alpha stream"), ws("ws-b", "Beta stream")]));
    const menu = await openMenu(user, "Actions for Alpha stream");
    const prioritize = within(menu).getByRole("menuitem", { name: "Prioritize" });
    expect(prioritize).toHaveAttribute("aria-disabled", "true");
    expect(prioritize).toHaveAccessibleDescription('"Alpha stream" is already first.');
    expect(within(menu).getByRole("menuitem", { name: "Suspend workstream" })).not.toHaveAttribute("aria-disabled");
  });

  it("disables every workstream item with the stale reason once the connection is lost", async () => {
    const fake = daemonWith([ws("ws-a", "Alpha stream"), ws("ws-b", "Beta stream")]);
    const { user } = await mount(fake);
    await screen.findAllByTestId("sidebar-ws-row");
    fake.openError = new DaemonError("disconnected", "down");
    fake.drop();
    await screen.findByTestId("connection-status");
    const menu = await openMenu(user, "Actions for Beta stream");
    for (const label of ["Suspend workstream", "Prioritize", "Archive workstream"]) {
      const item = within(menu).getByRole("menuitem", { name: label });
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveAccessibleDescription(STALE_REASON);
    }
    expect(screen.getAllByTestId("sidebar-ws-row")).toHaveLength(2);
  });

  it("says No workstreams yet. when the daemon has none, and never shows a count", async () => {
    await mount(daemonWith([]));
    expect(await screen.findByText("No workstreams yet.")).toBeInTheDocument();
    expect(screen.queryByTestId("sidebar-ws-row")).toBeNull();
  });

  it("says No active workstreams. when every workstream is archived", async () => {
    await mount(daemonWith([ws("ws-c", "Gamma stream", "archived")]));
    expect(await screen.findByText("No active workstreams.")).toBeInTheDocument();
    expect(screen.queryByText("No workstreams yet.")).toBeNull();
  });

  it("shows the loading note, not an empty list, while the workstreams load", async () => {
    await mount(daemonWith([]), { surfaces: createFixtureSurfaces({ scenario: "loading" }) });
    expect(await screen.findByText("Loading workstreams…")).toBeInTheDocument();
    expect(screen.queryByText("No workstreams yet.")).toBeNull();
  });

  it("shows the unknown note with the reason when the source reports unknown", async () => {
    await mount(daemonWith([]), { surfaces: createFixtureSurfaces({ scenario: "unknown" }) });
    expect(await screen.findByText("Workstreams unknown: Fixture scenario: workstream state is unknown.")).toBeInTheDocument();
    expect(screen.queryByText("No workstreams yet.")).toBeNull();
  });

  it("shows the unknown note with the reason when the source is unavailable", async () => {
    await mount(daemonWith([]), { surfaces: createFixtureSurfaces({ scenario: "unavailable" }) });
    expect(await screen.findByText("Workstreams unknown: Fixture scenario: the workstream source is unavailable.")).toBeInTheDocument();
  });

  it("says the list could not be read when the daemon fails the read", async () => {
    const fake = daemonWith([ws("ws-a", "Alpha stream")]);
    fake.failNext("workstreams.list", { code: -32603, message: "boom" }, 50);
    await mount(fake);
    expect(await screen.findByText("Workstreams unknown: the list could not be read.")).toBeInTheDocument();
    expect(screen.queryByTestId("sidebar-ws-row")).toBeNull();
  });

  it("says the daemon is not connected while the connection is down", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    await mount(fake, { waitConnected: false });
    expect(await screen.findByText("Workstreams unknown: the daemon is not connected.", undefined, { timeout: 3000 })).toBeInTheDocument();
  });

  it("returns to the list with Back, and no row is then the current page", async () => {
    const { services, user } = await mount(daemonWith([ws("ws-a", "Alpha stream")]), {
      route: { name: "global", view: "workstreams", workstreamId: "ws-a" },
    });
    await screen.findByRole("heading", { level: 1, name: "Alpha stream" });
    expect(screen.getByRole("link", { name: "Alpha stream" })).toHaveAttribute("aria-current", "page");
    await backToList(user);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workstreams" });
    expect(screen.getByRole("link", { name: "Alpha stream" })).not.toHaveAttribute("aria-current");
  });

  it("keeps the row menus in the tab order, with names for their triggers", async () => {
    await mount(daemonWith([ws("ws-a", "Alpha stream")]));
    expect(await screen.findByRole("button", { name: "Actions for Alpha stream" })).not.toHaveAttribute("tabindex", "-1");
    expect(screen.getByRole("button", { name: "Alpha stream sections" })).toHaveAttribute("title", "Workstream menu");
  });
});
