import { Fragment, type ReactNode } from "react";
import type { GlobalView, Route } from "../router";
import { NavLink } from "./NavLink";
import { SidebarWorkstreams } from "./SidebarWorkstreams";

interface NavItem {
  label: string;
  icon: string;
  to: Route;
  /** Whether `route` selects this item; `"true"` marks the section of a deeper page that carries `aria-current="page"` itself. */
  isCurrent: (route: Route) => boolean | "true";
  /** Trailing slot, e.g. the review count. */
  trailing?: ReactNode;
}

const globalItem = (view: GlobalView) => (route: Route) => route.name === "global" && route.view === view;

/**
 * Primary navigation: the persistent destinations of the app. Projects is the home of every project-scoped screen
 * (project page, tasks, task, knowledge, defaults), so each of those routes selects it; that is every route that is not
 * a global view.
 */
export function SidebarNav({ route, agentsCount, reviewCount }: { route: Route; agentsCount: ReactNode; reviewCount: ReactNode }) {
  const items: NavItem[] = [
    {
      label: "Workspace",
      icon: "▦",
      to: { name: "global", view: "workspace" },
      isCurrent: globalItem("workspace"),
    },
    {
      label: "Repositories",
      icon: "▤",
      to: { name: "projects" },
      isCurrent: (current) => current.name !== "global",
    },
    {
      label: "Agents",
      icon: "☷",
      to: { name: "global", view: "agents" },
      isCurrent: globalItem("agents"),
      trailing: agentsCount,
    },
    {
      label: "Skills",
      icon: "✦",
      to: { name: "global", view: "skills" },
      isCurrent: globalItem("skills"),
    },
    {
      label: "Review",
      icon: "✓",
      to: { name: "global", view: "review" },
      isCurrent: globalItem("review"),
      trailing: reviewCount,
    },
    {
      label: "MCP",
      icon: "◈",
      to: { name: "global", view: "mcp" },
      isCurrent: globalItem("mcp"),
    },
    {
      label: "Settings",
      icon: "⚙",
      to: { name: "global", view: "settings" },
      isCurrent: globalItem("settings"),
    },
  ];
  return (
    <nav aria-label="Primary views" className="shell-nav">
      {items.map((item) => (
        <Fragment key={item.label}>
          {/* Workstreams is an expandable group of its own, listed just before Agents. */}
          {item.label === "Agents" && <SidebarWorkstreams route={route} />}
          <NavLink to={item.to} current={item.isCurrent(route)} className="shell-nav-link">
            <span className="shell-nav-icon" aria-hidden="true">
              {item.icon}
            </span>
            <span className="shell-nav-label">{item.label}</span>
            {item.trailing}
          </NavLink>
        </Fragment>
      ))}
    </nav>
  );
}
