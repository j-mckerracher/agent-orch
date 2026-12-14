import { useEffect } from "react";
import type { Route } from "../router";

export type Platform = "mac" | "other";

export function detectPlatform(customNav?: { userAgent?: string; platform?: string }): Platform {
  if (typeof navigator !== "undefined") {
    const nav = customNav ?? navigator;
    const p = nav.platform ?? "";
    const ua = nav.userAgent ?? "";
    if (/Mac|iPhone|iPod|iPad/i.test(p) || /Macintosh|Mac OS X/i.test(ua)) {
      return "mac";
    }
  }
  return "other";
}

export function getShortcutHint(digit: number, platform: Platform): string {
  return platform === "mac" ? `⌘${digit}` : `Ctrl+${digit}`;
}

export function getAriaKeyShortcuts(digit: number, platform: Platform): string {
  return platform === "mac" ? `Meta+${digit}` : `Control+${digit}`;
}

export interface PrimaryNavItem {
  id: "workspace" | "repositories" | "agents" | "cloud-agents" | "skills" | "review" | "mcp" | "settings" | "workflows";
  label: string;
  digit: number;
  icon: string;
  to: Route;
  isCurrent: (route: Route) => boolean | "true";
  trailingSlot?: "agentsCount" | "reviewCount";
}

export const PRIMARY_NAV_ITEMS: readonly PrimaryNavItem[] = [
  {
    id: "workspace",
    label: "Workspace",
    digit: 1,
    icon: "▦",
    to: { name: "global", view: "workspace" },
    isCurrent: (route) => route.name === "global" && route.view === "workspace",
  },
  {
    id: "repositories",
    label: "Repositories",
    digit: 2,
    icon: "▤",
    to: { name: "projects" },
    isCurrent: (route) => route.name !== "global",
  },
  {
    id: "agents",
    label: "Local agents",
    digit: 3,
    icon: "☷",
    to: { name: "global", view: "agents" },
    isCurrent: (route) => route.name === "global" && route.view === "agents",
    trailingSlot: "agentsCount",
  },
  {
    id: "cloud-agents",
    label: "Cloud agents",
    digit: 4,
    icon: "☁",
    to: { name: "global", view: "cloud-agents" },
    isCurrent: (route) => route.name === "global" && route.view === "cloud-agents",
  },
  {
    id: "skills",
    label: "Skills",
    digit: 5,
    icon: "✦",
    to: { name: "global", view: "skills" },
    isCurrent: (route) => route.name === "global" && route.view === "skills",
  },
  {
    id: "review",
    label: "Review",
    digit: 6,
    icon: "✓",
    to: { name: "global", view: "review" },
    isCurrent: (route) => route.name === "global" && route.view === "review",
    trailingSlot: "reviewCount",
  },
  {
    id: "mcp",
    label: "MCP",
    digit: 7,
    icon: "⬡",
    to: { name: "global", view: "mcp" },
    isCurrent: (route) => route.name === "global" && route.view === "mcp",
  },
  {
    id: "settings",
    label: "Settings",
    digit: 8,
    icon: "⚙",
    to: { name: "global", view: "settings" },
    isCurrent: (route) => route.name === "global" && route.view === "settings",
  },
  {
    id: "workflows",
    label: "Workflows",
    digit: 9,
    icon: "❖",
    to: { name: "global", view: "workflows" },
    isCurrent: (route) => route.name === "global" && route.view === "workflows",
  },
] as const;


export function isModalOpen(doc?: Document): boolean {
  if (!doc) return false;
  if (doc.querySelector("dialog[open]")) return true;
  const modals = doc.querySelectorAll<HTMLElement>('[aria-modal="true"]');
  for (const modal of modals) {
    if (!modal.hidden && modal.getAttribute("aria-hidden") !== "true" && modal.style.display !== "none") {
      return true;
    }
  }
  return false;
}

export function handlePrimaryNavEvent(
  event: KeyboardEvent,
  router: { navigate: (route: Route) => void },
  platform: Platform,
  doc?: Document,
): boolean {
  // Ignore already-handled events
  if (event.defaultPrevented) return false;

  // Ignore composing events (IME)
  if (event.isComposing || event.keyCode === 229) return false;

  // Ignore open native dialogs or ARIA modals
  if (isModalOpen(doc ?? (typeof document !== "undefined" ? document : undefined))) return false;

  // Ignore Alt or Shift
  if (event.altKey || event.shiftKey) return false;

  // Check primary modifier (wrong or mixed primary modifiers)
  if (platform === "mac") {
    if (!event.metaKey || event.ctrlKey) return false;
  } else {
    if (!event.ctrlKey || event.metaKey) return false;
  }

  const digit = /^[1-9]$/.test(event.key) ? event.key : /^(?:Digit|Numpad)([1-9])$/.exec(event.code)?.[1];
  const item = PRIMARY_NAV_ITEMS.find((navItem) => String(navItem.digit) === digit);
  if (!item) return false;

  // Valid match: preventDefault and navigate through router
  event.preventDefault();
  router.navigate(item.to);
  return true;
}

export interface UsePrimaryNavShortcutsOptions {
  platform?: Platform;
  targetWindow?: Window;
}

export function usePrimaryNavShortcuts(
  router: { navigate: (route: Route) => void },
  options: UsePrimaryNavShortcutsOptions = {},
): void {
  const platform = options.platform ?? detectPlatform();
  const targetWindow = options.targetWindow ?? (typeof window !== "undefined" ? window : undefined);

  useEffect(() => {
    if (!targetWindow) return;
    const handleKeyDown = (event: KeyboardEvent) => {
      handlePrimaryNavEvent(event, router, platform, targetWindow.document);
    };
    targetWindow.addEventListener("keydown", handleKeyDown);
    return () => {
      targetWindow.removeEventListener("keydown", handleKeyDown);
    };
  }, [router, platform, targetWindow]);
}
