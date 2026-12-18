import { version as APP_VERSION } from "../../../package.json";
import type { CSSProperties, ReactNode } from "react";
import { useLayoutSettings, type LayoutSettings } from "../layout/layoutSettings";
import type { Route } from "../router";
import { SidebarSplitter } from "./SidebarSplitter";
import { SidebarNav } from "./SidebarNav";
import { NotificationsOnboarding } from "./NotificationsOnboarding";
import type { ShellSlots } from "./slots";
import { useShellTier } from "./useShellTier";
import type { Platform } from "./primaryNav";
import "./shell.css";

export interface AppShellProps {
  route: Route;
  /** The connection strip (C1) and update notice; the strip region is empty (and hidden by CSS) while the connection is healthy. */
  connection: ReactNode;
  slots: ShellSlots;
  /**
   * Whether the shell supplies the page's single `<main>` landmark. The legacy project
   * screens render their own `<main>`, so for them this is false and the region is a
   * plain `<div>`; global views are rendered inside the shell's `<main>`.
   */
  mainLandmark: boolean;
  /** Test seam; defaults to the application-wide persisted layout. */
  layout?: LayoutSettings;
  /** Test seam; defaults to detecting the OS platform. */
  platform?: Platform;
  children: ReactNode;
}

/**
 * Global shell with persistent connection strip, sidebar, top bar and main. The activity slot sits in its
 * own column beside main above 960 px (Workspace route only); at narrower widths it stacks above main.
 * Slot contracts live in `slots.ts`; breakpoints in `shell.css`.
 */
export function AppShell({ route, connection, slots, mainLandmark, layout, platform, children }: AppShellProps) {
  const tier = useShellTier();
  const { sidebarWidth, sidebarCollapsed, setSidebarWidth, setSidebarCollapsed, reset } = useLayoutSettings(layout);
  // At 760 px and below the sidebar is a full-width block, so there is no edge to resize or collapse.
  const resizable = tier !== "narrow";
  const bodyStyle =
    sidebarWidth === null ? undefined : ({ "--shell-sidebar-width": `${sidebarWidth}px` } as CSSProperties);
  // Main is the scroll container only in the full and medium tiers, so only there must it be keyboard-focusable (axe scrollable-region-focusable).
  const mainTabIndex = tier === "full" || tier === "medium" ? 0 : -1;
  const hasActivity = route.name === "global" && route.view === "workspace" && !!slots.activity;
  const main = mainLandmark ? (
    <main id="shell-main" className="shell-main" tabIndex={mainTabIndex}>
      {children}
    </main>
  ) : (
    <div id="shell-main" className="shell-main" tabIndex={mainTabIndex}>
      {children}
    </div>
  );

  return (
    <div className="shell" data-shell-tier={tier}>
      <a
        className="shell-skip"
        href="#shell-main"
        onClick={(event) => {
          // The hash carries the route, so focus the region instead of following the anchor.
          event.preventDefault();
          const main = document.getElementById("shell-main");
          const banner = document.querySelector<HTMLElement>(".shell-strip");
          if (main && banner) {
            // The body is the scroller at narrow widths and the strip is pinned over it, so the height goes on the body.
            banner.parentElement?.style.setProperty("--shell-strip-height", `${banner.getBoundingClientRect().height}px`);
          }
          main?.focus();
        }}
      >
        Skip to main content
      </a>
      <div className="shell-body" style={bodyStyle} data-sidebar-collapsed={resizable && sidebarCollapsed ? "" : undefined}>
        {/* Over the content column only: the sidebar runs the full window height, as in the wireframe. */}
        <header
          className="shell-strip"
          aria-label="Connection status"
          tabIndex={0}
          data-testid="shell-connection"
        >
          {connection}
        </header>
        <section id="shell-sidebar" className="shell-sidebar" aria-label="Sidebar" data-testid="shell-sidebar">
          <header className="shell-brand">
            <div>
              <strong>MCAO</strong>
              <span className="shell-brand-name">Mayo Clinic Agent Orchestrator</span>
            </div>
          </header>
          <div className="shell-sidebar-body">
            <SidebarNav
              route={route}
              agentsCount={slots.agentsCount}
              reviewCount={slots.reviewCount}
              collapsed={resizable && sidebarCollapsed}
              platform={platform}
            />
          </div>
        </section>
        {resizable && (
          <SidebarSplitter
            controls="shell-sidebar"
            width={sidebarWidth ?? (tier === "full" ? 214 : 185)}
            collapsed={sidebarCollapsed}
            onResize={setSidebarWidth}
            onToggle={() => setSidebarCollapsed(!sidebarCollapsed)}
            onReset={reset}
          />
        )}
        <div className={`shell-content${hasActivity ? " has-activity" : ""}`}>
          <section className="shell-topbar" aria-label="Workspace summary">
            <div className="shell-topbar-search">{slots.topSearch}</div>
            {slots.topDispatch && <div className="shell-topbar-dispatch">{slots.topDispatch}</div>}
            <div className="shell-topbar-need">{slots.topNeedYou}</div>
            <div className="shell-topbar-usage">{slots.topUsage}</div>
            {slots.topDebug && <div className="shell-topbar-debug">{slots.topDebug}</div>}
          </section>

          {main}
          {/* A control group, not a landmark: it sits in the activity column beside main (see shell.css). */}
          {hasActivity && (
            <div className="shell-activity" data-testid="shell-activity">
              {slots.activity}
            </div>
          )}
        </div>
      </div>
      <div className="shell-version" data-testid="shell-version" aria-label={`Version ${APP_VERSION}`}>
        {`v${APP_VERSION}`}
      </div>
      {/* Outside the main/div switch above, so a route change never remounts it and a pending answer survives navigation. */}
      <NotificationsOnboarding />
    </div>
  );
}
