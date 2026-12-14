import { version as APP_VERSION } from "../../../package.json";
import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import App, { type AppProps } from "../../App";
import { DaemonError } from "../../daemon/errors";
import { createFixtureSources } from "../../sources/fixtures";
import { FakeDaemon, mkApproval, mkTask } from "../../test/fakeDaemon";
import { REPO, connected } from "../../test/render";
import { chooseAction } from "../../test/workstreamsUi";
import { createServices } from "../createServices";
import { DEFAULT_ROUTE, syncRouterToHash, type Route } from "../router";
import { workstreamsGlobalViews } from "../views/workstreams/register";
import { skillsGlobalViews } from "../views/skills/register";

/** Like the shared `mount`, but starts on the boot default route and accepts the shell props. */
async function mount(
  fake: FakeDaemon,
  options: { route?: Route; bridge?: boolean; waitConnected?: boolean } & Pick<AppProps, "shellSlots" | "globalViews"> = {},
) {
  const { route = DEFAULT_ROUTE, bridge = true, waitConnected = true, shellSlots, globalViews } = options;
  const services = createServices({
    connector: bridge ? fake : undefined,
    initialRoute: route,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  const user = userEvent.setup();
  const view = render(<App services={services} shellSlots={shellSlots} globalViews={globalViews} />);
  if (bridge && waitConnected) await connected();
  return { services, user, view };
}

const original = window.matchMedia;

/** Emulates the CSS media queries the shell uses for a given window width. */
function setViewport(width: number) {
  window.matchMedia = ((query: string) => {
    const max = /max-width:\s*(\d+)px/.exec(query);
    return {
      matches: max ? width <= Number(max[1]) : false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    };
  }) as unknown as typeof window.matchMedia;
}

afterEach(() => {
  window.matchMedia = original;
  window.location.hash = "";
  window.localStorage.clear();
});

/** Name, route, the view's h1 and the label of its nav link. */
const GLOBAL_ROUTES: Array<[string, Route, string, string]> = [
  ["workspace", { name: "global", view: "workspace" }, "Orchestrator Workspace", "Workspace"],
  ["workstreams", { name: "global", view: "workstreams" }, "Workstreams", "Open Workstreams page"],
  ["agents", { name: "global", view: "agents" }, "Local agents", "Local agents"],
  ["cloud-agents", { name: "global", view: "cloud-agents" }, "Cloud Agents", "Cloud agents"],
  ["skills", { name: "global", view: "skills" }, "Skills", "Skills"],
  ["review", { name: "global", view: "review" }, "Review & Decisions", "Review"],
  ["mcp", { name: "global", view: "mcp" }, "MCP", "MCP"],
  ["settings", { name: "global", view: "settings" }, "Settings", "Settings"],
  ["workflows", { name: "global", view: "workflows" }, "Workflows", "Workflows"],
];

const LEGACY_ROUTES: Array<[string, Route]> = [
  ["projects", { name: "projects" }],
  ["project", { name: "project", projectId: REPO }],
  ["tasks", { name: "tasks", projectId: REPO, filter: "open" }],
  ["task", { name: "task", projectId: REPO, taskId: "t1" }],
  ["defaults", { name: "defaults", projectId: REPO }],
];

function daemon() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: REPO }];
  fake.tasks = [mkTask("t1", REPO, { state: "Running" }), mkTask("t2", REPO, { state: "Queued" })];
  fake.approvals = [mkApproval("a1", "t1"), mkApproval("a2", "t2", "approved")];
  return fake;
}

describe("global routes in the shell", () => {
  it.each(GLOBAL_ROUTES)("renders %s inside the main landmark with aria-current on its nav item", async (_name, route, title, label) => {
    await mount(daemon(), { route });
    const main = screen.getByRole("main");
    expect(within(main).getByRole("heading", { level: 1, name: title })).toBeInTheDocument();
    expect(screen.getAllByRole("main")).toHaveLength(1);
    const current = document.querySelectorAll('.shell [aria-current="page"]');
    expect(current).toHaveLength(1);
    expect(current[0]?.getAttribute("aria-label") ?? current[0]?.textContent).toContain(label);
  });

  it("renders the workstreams view inside the main landmark", async () => {
    await mount(daemon(), { route: { name: "global", view: "workstreams" }, globalViews: workstreamsGlobalViews });
    const main = screen.getByRole("main");
    expect(within(main).getByRole("heading", { level: 1, name: "Workstreams" })).toBeInTheDocument();
  });

  it("puts a supplied activity slot in its own column on the Workspace route only", async () => {
    const shellSlots = { activity: <p data-testid="slot-activity">Activity</p> };
    const { view } = await mount(daemon(), { shellSlots });
    const column = screen.getByTestId("shell-activity");
    expect(within(column).getByTestId("slot-activity")).toBeInTheDocument();
    expect(document.querySelector(".shell-content")).toHaveClass("has-activity");
    // A control group, not a landmark.
    expect(screen.queryByRole("complementary")).not.toBeInTheDocument();
    view.unmount();
    for (const view of ["agents", "review", "settings"] as const) {
      await mount(daemon(), { route: { name: "global", view }, shellSlots });
      expect(screen.queryByTestId("shell-activity"), view).not.toBeInTheDocument();
      expect(document.querySelector(".shell-content")).not.toHaveClass("has-activity");
      cleanup();
    }
  });

  it("defaults to the workspace and has no activity column without an activity slot", async () => {
    await mount(daemon());
    expect(screen.getByRole("heading", { level: 1, name: "Orchestrator Workspace" })).toBeInTheDocument();
    expect(screen.queryByTestId("shell-activity")).not.toBeInTheDocument();
    expect(screen.queryByRole("complementary")).not.toBeInTheDocument();
  });

  it("renders supplied global view content inside the shell's main", async () => {
    await mount(daemon(), {
      route: { name: "global", view: "agents" },
      globalViews: { agents: () => <h1>Agents view</h1> },
    });
    expect(within(screen.getByRole("main")).getByRole("heading", { name: "Agents view" })).toBeInTheDocument();
  });

  it("shows a placeholder for a global view with no content yet", async () => {
    await mount(daemon(), { route: { name: "global", view: "agents" } });
    expect(within(screen.getByRole("main")).getByTestId("global-view-agents")).toBeInTheDocument();
  });
});

describe("legacy project routes in the shell", () => {
  it.each(LEGACY_ROUTES)("%s resolves with exactly one main landmark and Repositories selected", async (_name, route) => {
    await mount(daemon(), { route });
    expect(screen.getAllByRole("main")).toHaveLength(1);
    const current = document.querySelectorAll('.shell [aria-current="page"]');
    expect(current.length).toBeGreaterThanOrEqual(1);
    const sidebarCurrent = document.querySelectorAll('.shell-sidebar [aria-current="page"]');
    expect(sidebarCurrent).toHaveLength(1);
    expect(sidebarCurrent[0]).toHaveTextContent("Repositories");
  });

  it("leaves Repositories unselected on a global view", async () => {
    await mount(daemon(), { route: { name: "global", view: "workspace" } });
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    expect(within(nav).getByRole("link", { name: /^Repositories/ })).not.toHaveAttribute("aria-current");
    expect(within(nav).getByRole("link", { name: /^Workspace/ })).toHaveAttribute("aria-current", "page");
  });

  it("selects the workstreams page without selecting Repositories", async () => {
    await mount(daemon(), { route: { name: "global", view: "workstreams" } });
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    expect(within(nav).getByRole("link", { name: /^Repositories/ })).not.toHaveAttribute("aria-current");
    expect(within(nav).getByRole("link", { name: "Open Workstreams page" })).toHaveAttribute("aria-current", "page");
  });
});

describe("ConnectionStrip hosting", () => {
  it.each([...GLOBAL_ROUTES.map(([name, route]) => [`global ${name}`, route] as const), ...LEGACY_ROUTES.map(([name, route]) => [`legacy ${name}`, route] as const)])(
    "is hidden on %s while the connection is healthy",
    async (_name, route) => {
      await mount(daemon(), { route });
      expect(screen.getByTestId("shell-connection")).toBeEmptyDOMElement();
      expect(screen.queryByTestId("connection-status")).not.toBeInTheDocument();
    },
  );

  it("is visible in fixture mode on a global route", async () => {
    await mount(new FakeDaemon(), { bridge: false, route: { name: "global", view: "review" } });
    expect(within(screen.getByTestId("shell-connection")).getByTestId("fixture-banner")).toBeInTheDocument();
  });

  it("is visible when the daemon is unavailable (no-bridge style failure)", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    await mount(fake, { waitConnected: false, route: { name: "global", view: "agents" } });
    await waitFor(() =>
      expect(within(screen.getByTestId("shell-connection")).getByTestId("connection-status")).not.toHaveTextContent(
        "Connected",
      ),
    );
  });

  it("exposes the strip, while the connection is down, as a top-level named banner containing the live status", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    await mount(fake, { waitConnected: false, route: { name: "global", view: "agents" } });
    const banner = screen.getByRole("banner", { name: "Connection status" });
    expect(banner).toHaveAttribute("data-testid", "shell-connection");
    expect(banner.parentElement).toHaveClass("shell-body");
    const status = within(banner).getByTestId("connection-status");
    expect(status).toHaveAttribute("role", "status");
    expect(status).not.toHaveTextContent("Connected");
  });

  it("keeps the skip link working while the strip is shown", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    const { user } = await mount(fake, { waitConnected: false });
    await user.tab();
    expect(screen.getByRole("link", { name: "Skip to main content" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(screen.getByRole("main")).toHaveFocus();
  });
});

describe("navigation", () => {
  it("exposes landmarks: one named nav, one main, and no nested main", async () => {
    await mount(daemon());
    expect(screen.getAllByRole("navigation")).toHaveLength(1);
    expect(screen.getByRole("navigation", { name: "Primary views" })).toBeInTheDocument();
    expect(screen.getAllByRole("main")).toHaveLength(1);
  });

  it("offers a skip link that moves focus to main without changing the route", async () => {
    const { user, services } = await mount(daemon());
    const route = services.router.getSnapshot();
    await user.tab();
    const skip = screen.getByRole("link", { name: "Skip to main content" });
    expect(skip).toHaveFocus();
    await user.keyboard("{Enter}");
    const main = screen.getByRole("main");
    expect(main).toHaveFocus();
    expect(window.getComputedStyle(main).outlineWidth).toBe("3px");
    expect(services.router.getSnapshot()).toEqual(route);
  });

  it("is keyboard operable: focus a link and press Enter", async () => {
    const { user, services } = await mount(daemon());
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    const agents = within(nav).getByRole("link", { name: /^Local agents/ });
    agents.focus();
    expect(agents).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents" });
    expect(within(nav).getByRole("link", { name: /^Local agents/ })).toHaveAttribute("aria-current", "page");
    expect(within(nav).getByRole("link", { name: /^Workspace/ })).not.toHaveAttribute("aria-current");
  });

  it("tabs through every primary destination in order", async () => {
    const { user } = await mount(daemon());
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    const destinations = Array.from(nav.querySelectorAll<HTMLElement>(".shell-nav-link"));
    expect(destinations.map((node) => node.textContent)).toEqual([
      expect.stringContaining("Workspace"),
      expect.stringContaining("Repositories"),
      expect.stringContaining("Local agents"),
      expect.stringContaining("Cloud agents"),
      expect.stringContaining("Skills"),
      expect.stringContaining("Review"),
      expect.stringContaining("MCP"),
      expect.stringContaining("Settings"),
      expect.stringContaining("Workstreams"),
      expect.stringContaining("Workflows"),
    ]);
    destinations[0]!.focus();
    // Tab also stops on the Workstreams rows and their menu buttons between two destinations.
    for (const destination of destinations.slice(1)) {
      for (let step = 0; step < 20 && document.activeElement !== destination; step += 1) await user.tab();
      expect(destination).toHaveFocus();
    }
  });

  it("reaches the Workstreams page from the sidebar arrow, and from its view the legacy project list (S1)", async () => {
    const { user, services } = await mount(daemon(), { globalViews: workstreamsGlobalViews });
    await user.click(within(screen.getByRole("navigation", { name: "Primary views" })).getByRole("link", { name: "Open Workstreams page" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workstreams" });
    await chooseAction(user, "More actions", "Manage repositories");
    expect(services.router.getSnapshot()).toEqual({ name: "projects" });
    expect(await screen.findByText("repo")).toBeInTheDocument();
  });

  it("reaches the Skills nav link and shows the skills view there", async () => {
    const { user, services } = await mount(daemon(), { globalViews: skillsGlobalViews });
    await user.click(within(screen.getByRole("navigation", { name: "Primary views" })).getByRole("link", { name: /^Skills/ }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "skills" });
    expect(await screen.findByRole("heading", { level: 1, name: "Skills" })).toBeInTheDocument();
  });

  it("links carry the hash form so deep links and new-window opens work", async () => {
    await mount(daemon());
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    expect(within(nav).getByRole("link", { name: /^Workspace/ })).toHaveAttribute("href", "#/workspace");
    expect(within(nav).getByRole("link", { name: /^Repositories/ })).toHaveAttribute("href", "#/projects");
    expect(within(nav).getByRole("link", { name: /^Local agents/ })).toHaveAttribute("href", "#/agents");
    expect(within(nav).getByRole("link", { name: "Cloud agents" })).toHaveAttribute("href", "#/cloud-agents");
    expect(within(nav).getByRole("link", { name: /^Skills/ })).toHaveAttribute("href", "#/skills");
    expect(within(nav).getByRole("link", { name: /^Review/ })).toHaveAttribute("href", "#/review");
    expect(within(nav).getByRole("link", { name: /^MCP/ })).toHaveAttribute("href", "#/mcp");
    expect(within(nav).getByRole("link", { name: /^Settings/ })).toHaveAttribute("href", "#/settings");
    expect(within(nav).getByRole("link", { name: /^Workflows/ })).toHaveAttribute("href", "#/workflows");
    expect(within(nav).getByRole("link", { name: "Open Workstreams page" })).toHaveAttribute("href", "#/workstreams");
  });

  it("has separate agent destinations and no workstream tree", async () => {
    await mount(daemon());
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    const destinations = Array.from(nav.querySelectorAll(".shell-nav-link"));
    expect(destinations.map((node) => node.textContent?.trim())).toEqual([
      expect.stringContaining("Workspace"),
      expect.stringContaining("Repositories"),
      expect.stringContaining("Local agents"),
      expect.stringContaining("Cloud agents"),
      expect.stringContaining("Skills"),
      expect.stringContaining("Review"),
      expect.stringContaining("MCP"),
      expect.stringContaining("Settings"),
      expect.stringContaining("Workstreams"),
      expect.stringContaining("Workflows"),
    ]);
    expect(screen.queryByRole("tree")).not.toBeInTheDocument();
    expect(screen.queryByTestId("workstream-tree")).not.toBeInTheDocument();
  });

  it("opens the project list from the Repositories link", async () => {
    const { user, services } = await mount(daemon());
    await user.click(within(screen.getByRole("navigation", { name: "Primary views" })).getByRole("link", { name: /^Repositories/ }));
    expect(services.router.getSnapshot()).toEqual({ name: "projects" });
    expect(await screen.findByText("repo")).toBeInTheDocument();
  });

  it("still offers Manage repositories in the Workstreams view", async () => {
    const { user, services } = await mount(daemon(), { route: { name: "global", view: "workstreams" }, globalViews: workstreamsGlobalViews });
    await chooseAction(user, "More actions", "Manage repositories");
    expect(services.router.getSnapshot()).toEqual({ name: "projects" });
    expect(await screen.findByText("repo")).toBeInTheDocument();
  });

  it("follows the browser hash: deep link in, back and forward out", async () => {
    window.location.hash = "#/agents";
    const { services, user } = await mount(daemon(), { route: { name: "global", view: "agents" } });
    const off = syncRouterToHash(services.router);
    try {
      expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents" });
      await user.click(within(screen.getByRole("navigation", { name: "Primary views" })).getByRole("link", { name: /^Review/ }));
      expect(window.location.hash).toBe("#/review");
      await act(async () => {
        window.history.back();
        await new Promise((resolve) => setTimeout(resolve, 30));
      });
      expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents" });
      await act(async () => {
        window.history.forward();
        await new Promise((resolve) => setTimeout(resolve, 30));
      });
      expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review" });
    } finally {
      off();
    }
  });
});

describe("counts and placeholders", () => {
  it("derives the nav badges and the one need-you count from the same lists", async () => {
    await mount(daemon(), { route: { name: "global", view: "agents" } });
    await waitFor(() => expect(screen.getByTestId("nav-review-count")).toHaveTextContent("1"));
    expect(screen.getByTestId("nav-review-count")).toHaveAccessibleName("1 pending decisions: 1 approvals, 0 proposed actions");
    expect(screen.getByTestId("nav-agents-count")).toHaveTextContent("1");
    expect(screen.getByTestId("nav-agents-count")).toHaveAccessibleName("1 running");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("1 need you");
  });

  it("shows one need-you count linking to Review and navigates on click", async () => {
    const { user, services } = await mount(daemon(), { route: { name: "global", view: "agents" } });
    expect(screen.queryByTestId("top-counts")).not.toBeInTheDocument();
    expect(screen.queryByText(/require attention/)).not.toBeInTheDocument();
    expect(screen.queryByTestId("top-counts-placeholder")).not.toBeInTheDocument();
    const top = screen.getByRole("region", { name: "Workspace summary" });
    await waitFor(() => expect(within(top).getByTestId("top-need-you")).toHaveTextContent("1 need you"));
    expect(within(top).getAllByRole("link")).toHaveLength(1);
    const pill = within(screen.getByTestId("top-need-you")).getByRole("link");
    expect(pill).toHaveAttribute("href", "#/review");
    await user.click(pill);
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review" });
  });

  it("shows a placeholder, never 0, where no list has loaded; the running badge stays hidden", async () => {
    const fake = new FakeDaemon();
    fake.openError = new DaemonError("disconnected", "down");
    await mount(fake, { waitConnected: false });
    expect(screen.getByTestId("nav-review-count")).toHaveTextContent("—");
    expect(screen.getByTestId("top-need-you")).toHaveTextContent("— need you");
    expect(screen.getByTestId("top-need-you")).not.toHaveTextContent(/\b0\b/);
    expect(screen.queryByTestId("nav-agents-count")).not.toBeInTheDocument();
    expect(screen.getByTestId("slot-top-usage")).toHaveTextContent("Usage: not available");
  });

  it("hides the running badge when no task runs", async () => {
    const fake = daemon();
    fake.tasks = [mkTask("t2", REPO, { state: "Queued" })];
    await mount(fake, { route: { name: "global", view: "agents" } });
    await waitFor(() => expect(screen.getByTestId("nav-review-count")).toHaveTextContent("1"));
    expect(screen.queryByTestId("nav-agents-count")).not.toBeInTheDocument();
  });
});

describe("slots", () => {
  it("places supplied slot content in the matching regions", async () => {
    await mount(daemon(), {
      shellSlots: {
        agentsCount: <span data-testid="s-agents">G</span>,
        reviewCount: <span data-testid="s-review">R</span>,
        topUsage: <span data-testid="s-usage">U</span>,
        topSearch: <span data-testid="s-search">S</span>,
        topNeedYou: <span data-testid="s-need">C</span>,
        topDispatch: <span data-testid="s-dispatch">D</span>,
      },
    });
    const primary = screen.getByRole("navigation", { name: "Primary views" });
    expect(within(primary).getByTestId("s-review")).toBeInTheDocument();
    expect(within(primary).getByTestId("s-agents")).toBeInTheDocument();
    const top = screen.getByRole("region", { name: "Workspace summary" });
    for (const id of ["s-usage", "s-search", "s-need", "s-dispatch"]) expect(within(top).getByTestId(id)).toBeInTheDocument();
  });

  it("has no theme toggle in the shell: it lives in Settings > Appearance", async () => {
    await mount(daemon());
    expect(screen.queryByRole("button", { name: /dark mode/i })).not.toBeInTheDocument();
    expect(screen.queryByTestId("slot-theme-toggle")).not.toBeInTheDocument();
  });

});

describe("responsive behavior", () => {
  it.each([
    [1280, "full"],
    [1150, "medium"],
    [960, "stacked"],
    [760, "narrow"],
    [480, "narrow"],
  ])("at %i px (tier %s) every region is present", async (width, tier) => {
    setViewport(width);
    await mount(daemon());
    expect(document.querySelector(".shell")).toHaveAttribute("data-shell-tier", tier);
    expect(screen.getByTestId("shell-connection")).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Workspace summary" })).toBeInTheDocument();
    expect(screen.getByRole("main")).toBeInTheDocument();
    expect(screen.getByTestId("shell-sidebar")).toBeInTheDocument();
  });

  it.each([
    [1280, 0],
    [1150, 0],
    [960, -1],
    [760, -1],
    [390, -1],
  ])("at %i px the main region has tabindex %i (focusable only where it is the scroller)", async (width, tabIndex) => {
    setViewport(width);
    await mount(daemon());
    expect(screen.getByRole("main")).toHaveAttribute("tabindex", String(tabIndex));
  });

  it("keeps the sidebar open and has no menu button above the narrow breakpoint", async () => {
    setViewport(961);
    await mount(daemon());
    expect(screen.queryByRole("button", { name: "Menu" })).not.toBeInTheDocument();
    expect(screen.getByRole("navigation", { name: "Primary views" })).toBeVisible();
  });

  it.each([760, 480])("keeps primary navigation visible and keyboard operable at %i px", async (width) => {
    setViewport(width);
    const { user, services } = await mount(daemon());
    const nav = screen.getByRole("navigation", { name: "Primary views" });
    expect(nav).toBeVisible();
    expect(screen.queryByRole("button", { name: "Menu" })).not.toBeInTheDocument();
    expect(nav.querySelectorAll(".shell-nav-link")).toHaveLength(10);

    const agents = within(nav).getByRole("link", { name: /^Local agents/ });
    agents.focus();
    await user.keyboard("{Enter}");
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "agents" });
    expect(screen.getByRole("navigation", { name: "Primary views" })).toBeVisible();
    expect(screen.getByTestId("shell-connection")).toBeInTheDocument();
  });
});

describe("app version indicator", () => {
  it.each([
    [1280, "full"],
    [960, "stacked"],
    [760, "narrow"],
  ])("renders app version in the shell at %i px (%s tier) and stays visible when the sidebar collapses", async (width, tier) => {
    setViewport(width);
    const { user } = await mount(daemon());
    expect(document.querySelector(".shell")).toHaveAttribute("data-shell-tier", tier);
    const version = screen.getByTestId("shell-version");
    expect(version).toHaveTextContent(`v${APP_VERSION}`);
    expect(version).toHaveAttribute("aria-label", `Version ${APP_VERSION}`);

    if (width > 760) {
      await user.click(screen.getByRole("button", { name: "Collapse sidebar" }));
      expect(screen.getByTestId("shell-version")).toBeVisible();
      expect(screen.getByTestId("shell-version")).toHaveTextContent(`v${APP_VERSION}`);
      await user.click(screen.getByRole("button", { name: "Expand sidebar" }));
    }
  });
});
