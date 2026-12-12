import { Fragment, type ReactNode } from "react";
import type { Route } from "../router";
import { useServices } from "../services";
import { NavLink } from "./NavLink";
import { SidebarWorkstreams } from "./SidebarWorkstreams";
import {
  PRIMARY_NAV_ITEMS,
  detectPlatform,
  getAriaKeyShortcuts,
  getShortcutHint,
  usePrimaryNavShortcuts,
  type Platform,
} from "./primaryNav";

/**
 * Primary navigation: the persistent destinations of the app (Workspace, Repositories, Agents, Skills, Review, MCP, Settings).
 * Repositories is the home of every project-scoped screen (project page, tasks, task, coordinator, defaults),
 * so each of those routes selects it; that is every route that is not a global view.
 */
export function SidebarNav({
  route,
  agentsCount,
  reviewCount,
  collapsed = false,
  platform,
}: {
  route: Route;
  agentsCount: ReactNode;
  reviewCount: ReactNode;
  collapsed?: boolean;
  platform?: Platform;
}) {
  const { router } = useServices();
  const effectivePlatform = platform ?? detectPlatform();
  usePrimaryNavShortcuts(router, { platform: effectivePlatform });

  return (
    <nav aria-label="Primary views" className="shell-nav">
      {PRIMARY_NAV_ITEMS.map((item) => {
        const trailing =
          item.trailingSlot === "agentsCount"
            ? agentsCount
            : item.trailingSlot === "reviewCount"
              ? reviewCount
              : undefined;
        const shortcutHint = getShortcutHint(item.digit, effectivePlatform);
        const ariaKeyShortcuts = getAriaKeyShortcuts(item.digit, effectivePlatform);

        return (
          <Fragment key={item.id}>
            {item.id === "agents" && <SidebarWorkstreams route={route} />}
            <NavLink
              to={item.to}
              current={item.isCurrent(route)}
              className="shell-nav-link"
              aria-keyshortcuts={ariaKeyShortcuts}
            >
              <span className="shell-nav-icon" aria-hidden="true">
                {item.icon}
              </span>
              <span className="shell-nav-label">{item.label}</span>
              {trailing}
              <kbd
                className="shell-nav-shortcut"
                aria-hidden="true"
                hidden={collapsed}
                style={collapsed ? { display: "none" } : undefined}
              >
                {shortcutHint}
              </kbd>
            </NavLink>
          </Fragment>
        );
      })}
    </nav>
  );
}
