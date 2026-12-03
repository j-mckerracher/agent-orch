import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../App";
import { createServices } from "./createServices";
import { ambientBackgroundRegistration, appGlobalViews, appShellSlots } from "./registry";
import type { GlobalView, Route } from "./router";

beforeEach(() => {
  // The ambient layer is on by default and jsdom has no 2D canvas; it draws nothing here.
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage.clear();
});

const VIEWS: GlobalView[] = ["workspace", "workstreams", "agents", "skills", "review", "mcp", "settings"];
// System Usage sits on the Limits page of Settings and in the Workspace activity column.
const route = (view: GlobalView): Route => ({ name: "global", view, ...(view === "settings" ? { settingsPage: "limits" } : {}) });

describe("M7 wiring", () => {
  it("registers a view for every global route and fills every shell slot", () => {
    expect(Object.keys(appGlobalViews).sort()).toEqual([...VIEWS].sort());
    for (const slot of ["activity", "topUsage", "topSearch", "topNeedYou", "topDispatch"] as const) {
      expect(appShellSlots[slot], slot).toBeTruthy();
    }
  });

  it.each(VIEWS)("renders %s instead of the placeholder, with the wired shell regions", async (view) => {
    const services = createServices({ initialRoute: route(view) });
    render(<App services={services} shellSlots={appShellSlots} globalViews={appGlobalViews} />);
    expect(screen.queryByTestId(`global-view-${view}`)).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("heading", { level: 1 })).toBeInTheDocument());
    // System Usage shows in the Workspace activity column and on Settings > Limits, nowhere else.
    expect(screen.queryByRole("region", { name: "Device resources" })).not.toBeInTheDocument();
    expect(document.querySelector('[data-testid="resource-strip"]') !== null).toBe(view === "settings" || view === "workspace");
    expect(screen.queryByTestId("slot-top-usage")).not.toBeInTheDocument();
    // The activity column belongs to the Workspace route alone.
    expect(screen.queryByRole("button", { name: /^Workspace activity/ }) !== null).toBe(view === "workspace");
    expect(screen.getByTestId("top-dispatch")).toBeInTheDocument();
  });

  it("turns the ambient background on by default, with the switch beside the theme toggle in Settings > Appearance", async () => {
    const services = createServices({ initialRoute: { name: "global", view: "settings", settingsPage: "appearance" } });
    render(
      <>
        <App services={services} shellSlots={appShellSlots} globalViews={appGlobalViews} />
        {ambientBackgroundRegistration.layer}
      </>,
    );
    const section = await screen.findByTestId("settings-appearance");
    const control = within(section).getByRole("button", { name: /^background/i });
    expect(control).toHaveAttribute("aria-pressed", "true");
    expect(within(section).getByRole("button", { name: /dark mode/i })).toBeInTheDocument();
    expect(document.querySelector('[data-testid="ambient-background"]')).not.toBeNull();
    await waitFor(() => expect(window.localStorage.length).toBe(0));
  });
});
