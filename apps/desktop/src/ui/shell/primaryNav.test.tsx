import type { ReactNode } from "react";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import App from "../../App";
import { FakeDaemon } from "../../test/fakeDaemon";
import { createServices } from "../createServices";
import { DEFAULT_ROUTE, RouterStore } from "../router";
import { ServicesProvider } from "../services";
import {
  PRIMARY_NAV_ITEMS,
  detectPlatform,
  getAriaKeyShortcuts,
  getShortcutHint,
  handlePrimaryNavEvent,
  isModalOpen,
} from "./primaryNav";
import { SidebarNav } from "./SidebarNav";

afterEach(() => {
  cleanup();
  document.body.innerHTML = "";
});

function renderWithServices(ui: ReactNode, options: { router?: RouterStore } = {}) {
  const router = options.router ?? new RouterStore();
  const services = createServices({ initialRoute: router.getSnapshot() });
  services.router = router;
  const result = render(<ServicesProvider services={services}>{ui}</ServicesProvider>);
  return { ...result, router, services };
}

describe("one ordered primary navigation definition (DPES-1352)", () => {
  it("keeps existing shortcuts and puts Cloud agents next to Local agents", () => {
    expect(PRIMARY_NAV_ITEMS.map((item) => ({ label: item.label, digit: item.digit }))).toEqual([
      { label: "Workspace", digit: 1 },
      { label: "Repositories", digit: 2 },
      { label: "Local agents", digit: 3 },
      { label: "Cloud agents", digit: 8 },
      { label: "Skills", digit: 4 },
      { label: "Review", digit: 5 },
      { label: "MCP", digit: 6 },
      { label: "Settings", digit: 7 },
    ]);
  });

  it("maps each primary navigation item to the expected route", () => {
    expect(PRIMARY_NAV_ITEMS.map((item) => item.to)).toEqual([
      { name: "global", view: "workspace" },
      { name: "projects" },
      { name: "global", view: "agents" },
      { name: "global", view: "cloud-agents" },
      { name: "global", view: "skills" },
      { name: "global", view: "review" },
      { name: "global", view: "mcp" },
      { name: "global", view: "settings" },
    ]);
  });
});

describe("platform detection and hints", () => {
  it("detects macOS from userAgent or platform", () => {
    expect(detectPlatform({ platform: "MacIntel", userAgent: "" })).toBe("mac");
    expect(detectPlatform({ platform: "", userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" })).toBe("mac");
    expect(detectPlatform({ platform: "Win32", userAgent: "Windows NT 10.0" })).toBe("other");
    expect(detectPlatform({ platform: "Linux x86_64", userAgent: "Linux" })).toBe("other");
  });

  it("formats platform-specific visual hints and aria-keyshortcuts", () => {
    expect(getShortcutHint(1, "mac")).toBe("⌘1");
    expect(getShortcutHint(1, "other")).toBe("Ctrl+1");
    expect(getAriaKeyShortcuts(1, "mac")).toBe("Meta+1");
    expect(getAriaKeyShortcuts(1, "other")).toBe("Control+1");
  });
});

describe("keyboard shortcuts across routes and platforms", () => {
  const routes = [
    { digit: "1", label: "Workspace", expected: { name: "global", view: "workspace" } },
    { digit: "2", label: "Repositories", expected: { name: "projects" } },
    { digit: "3", label: "Local agents", expected: { name: "global", view: "agents" } },
    { digit: "8", label: "Cloud agents", expected: { name: "global", view: "cloud-agents" } },
    { digit: "4", label: "Skills", expected: { name: "global", view: "skills" } },
    { digit: "5", label: "Review", expected: { name: "global", view: "review" } },
    { digit: "6", label: "MCP", expected: { name: "global", view: "mcp" } },
    { digit: "7", label: "Settings", expected: { name: "global", view: "settings" } },
  ];

  it.each(routes)("macOS: Cmd+$digit navigates to $label and prevents default", ({ digit, expected }) => {
    const router = new RouterStore({ name: "global", view: "settings" });
    const navigateSpy = vi.spyOn(router, "navigate");
    const event = new KeyboardEvent("keydown", {
      key: digit,
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    const handled = handlePrimaryNavEvent(event, router, "mac");

    expect(handled).toBe(true);
    expect(event.defaultPrevented).toBe(true);
    expect(navigateSpy).toHaveBeenCalledWith(expected);
  });

  it.each(routes)("non-macOS: Ctrl+$digit navigates to $label and prevents default", ({ digit, expected }) => {
    const router = new RouterStore({ name: "global", view: "settings" });
    const navigateSpy = vi.spyOn(router, "navigate");
    const event = new KeyboardEvent("keydown", {
      key: digit,
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    const handled = handlePrimaryNavEvent(event, router, "other");

    expect(handled).toBe(true);
    expect(event.defaultPrevented).toBe(true);
    expect(navigateSpy).toHaveBeenCalledWith(expected);
  });
});

describe("modifier rejection", () => {
  it("rejects wrong primary modifier (Ctrl on macOS, Cmd on non-macOS)", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    // Ctrl+1 on Mac
    const macCtrl = new KeyboardEvent("keydown", { key: "1", ctrlKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(macCtrl, router, "mac")).toBe(false);
    expect(macCtrl.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();

    // Cmd+1 on non-Mac
    const winCmd = new KeyboardEvent("keydown", { key: "1", metaKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(winCmd, router, "other")).toBe(false);
    expect(winCmd.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("rejects mixed primary modifiers (Cmd+Ctrl)", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const eventMac = new KeyboardEvent("keydown", { key: "1", metaKey: true, ctrlKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(eventMac, router, "mac")).toBe(false);
    expect(eventMac.defaultPrevented).toBe(false);

    const eventWin = new KeyboardEvent("keydown", { key: "1", metaKey: true, ctrlKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(eventWin, router, "other")).toBe(false);
    expect(eventWin.defaultPrevented).toBe(false);

    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("rejects Alt modifier", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, altKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(event, router, "mac")).toBe(false);
    expect(event.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("rejects Shift modifier", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, shiftKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(event, router, "mac")).toBe(false);
    expect(event.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("rejects out-of-range digits and non-digits without preventing default", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    for (const key of ["0", "9", "a", "Escape", "Enter"]) {
      const event = new KeyboardEvent("keydown", { key, metaKey: true, cancelable: true });
      expect(handlePrimaryNavEvent(event, router, "mac")).toBe(false);
      expect(event.defaultPrevented).toBe(false);
    }
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("ignores already-handled events (defaultPrevented)", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, cancelable: true });
    event.preventDefault();
    expect(handlePrimaryNavEvent(event, router, "mac")).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("ignores composing events (IME)", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const composing = new KeyboardEvent("keydown", { key: "1", metaKey: true, isComposing: true, cancelable: true });
    expect(handlePrimaryNavEvent(composing, router, "mac")).toBe(false);
    expect(composing.defaultPrevented).toBe(false);

    const keyCode229 = new KeyboardEvent("keydown", { key: "1", metaKey: true, keyCode: 229, cancelable: true });
    expect(handlePrimaryNavEvent(keyCode229, router, "mac")).toBe(false);
    expect(keyCode229.defaultPrevented).toBe(false);

    expect(navigateSpy).not.toHaveBeenCalled();
  });
});

describe("modal suppression", () => {
  it("detects open modals and dialogs correctly", () => {
    expect(isModalOpen(document)).toBe(false);

    const dialog = document.createElement("dialog");
    document.body.appendChild(dialog);
    expect(isModalOpen(document)).toBe(false);

    dialog.setAttribute("open", "");
    expect(isModalOpen(document)).toBe(true);

    dialog.removeAttribute("open");
    expect(isModalOpen(document)).toBe(false);

    const ariaModal = document.createElement("div");
    ariaModal.setAttribute("aria-modal", "true");
    document.body.appendChild(ariaModal);
    expect(isModalOpen(document)).toBe(true);

    ariaModal.hidden = true;
    expect(isModalOpen(document)).toBe(false);

    ariaModal.hidden = false;
    ariaModal.setAttribute("aria-hidden", "true");
    expect(isModalOpen(document)).toBe(false);

    ariaModal.removeAttribute("aria-hidden");
    ariaModal.style.display = "none";
    expect(isModalOpen(document)).toBe(false);
  });

  it("suppresses navigation when an ARIA modal is open", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const modal = document.createElement("div");
    modal.setAttribute("role", "dialog");
    modal.setAttribute("aria-modal", "true");
    document.body.appendChild(modal);

    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(event, router, "mac", document)).toBe(false);
    expect(event.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });

  it("suppresses navigation when an open native dialog is present", () => {
    const router = new RouterStore();
    const navigateSpy = vi.spyOn(router, "navigate");

    const dialog = document.createElement("dialog");
    dialog.setAttribute("open", "");
    document.body.appendChild(dialog);

    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, cancelable: true });
    expect(handlePrimaryNavEvent(event, router, "mac", document)).toBe(false);
    expect(event.defaultPrevented).toBe(false);
    expect(navigateSpy).not.toHaveBeenCalled();
  });
});

describe("focused textarea and text input behavior", () => {
  it("preserves navigation and prevents default from a focused textarea on macOS", async () => {
    const router = new RouterStore({ name: "global", view: "settings" });
    renderWithServices(
      <div>
        <textarea data-testid="chat-textarea" defaultValue="Hello world" />
        <input type="text" data-testid="search-input" defaultValue="Searching..." />
        <SidebarNav
          route={router.getSnapshot()}
          agentsCount={null}
          reviewCount={null}
          platform="mac"
        />
      </div>,
      { router },
    );

    const textarea = screen.getByTestId("chat-textarea");
    textarea.focus();
    expect(textarea).toHaveFocus();

    // Trigger Cmd+1 while focused in textarea
    fireEvent.keyDown(window, { key: "1", metaKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "global", view: "workspace" });

    // Trigger Cmd+2 to navigate to Repositories
    fireEvent.keyDown(window, { key: "2", metaKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "projects" });
  });

  it("preserves navigation and prevents default from a focused textarea on non-macOS", async () => {
    const router = new RouterStore({ name: "global", view: "settings" });
    renderWithServices(
      <div>
        <textarea data-testid="chat-textarea" defaultValue="Hello world" />
        <SidebarNav
          route={router.getSnapshot()}
          agentsCount={null}
          reviewCount={null}
          platform="other"
        />
      </div>,
      { router },
    );

    const textarea = screen.getByTestId("chat-textarea");
    textarea.focus();
    expect(textarea).toHaveFocus();

    fireEvent.keyDown(window, { key: "1", ctrlKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "global", view: "workspace" });

    fireEvent.keyDown(window, { key: "3", ctrlKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "global", view: "agents" });
  });

  it("preserves navigation from a focused text input", async () => {
    const router = new RouterStore({ name: "global", view: "workspace" });
    renderWithServices(
      <div>
        <input type="text" data-testid="search-input" defaultValue="Searching..." />
        <SidebarNav
          route={router.getSnapshot()}
          agentsCount={null}
          reviewCount={null}
          platform="mac"
        />
      </div>,
      { router },
    );

    const input = screen.getByTestId("search-input");
    input.focus();
    expect(input).toHaveFocus();

    fireEvent.keyDown(window, { key: "4", metaKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "global", view: "skills" });
  });
});

describe("accessible hints and collapsed mode", () => {
  it("renders platform-specific right-aligned kbd hints hidden from accessible names on macOS", () => {
    const router = new RouterStore();
    renderWithServices(
      <SidebarNav
        route={router.getSnapshot()}
        agentsCount={null}
        reviewCount={null}
        platform="mac"
      />,
      { router },
    );

    const nav = screen.getByRole("navigation", { name: "Primary views" });
    const links = within(nav).getAllByRole("link").filter((link) => link.hasAttribute("aria-keyshortcuts"));

    expect(links).toHaveLength(8);

    // Check accessible names exclude the shortcut text
    expect(links[0]).toHaveAccessibleName("Workspace");
    expect(links[1]).toHaveAccessibleName("Repositories");
    expect(links[2]).toHaveAccessibleName("Local agents");
    expect(links[3]).toHaveAccessibleName("Cloud agents");
    expect(links[4]).toHaveAccessibleName("Skills");
    expect(links[5]).toHaveAccessibleName("Review");
    expect(links[6]).toHaveAccessibleName("MCP");
    expect(links[7]).toHaveAccessibleName("Settings");

    // Check aria-keyshortcuts on each link
    expect(links[0]).toHaveAttribute("aria-keyshortcuts", "Meta+1");
    expect(links[1]).toHaveAttribute("aria-keyshortcuts", "Meta+2");
    expect(links[2]).toHaveAttribute("aria-keyshortcuts", "Meta+3");
    expect(links[3]).toHaveAttribute("aria-keyshortcuts", "Meta+8");
    expect(links[4]).toHaveAttribute("aria-keyshortcuts", "Meta+4");
    expect(links[5]).toHaveAttribute("aria-keyshortcuts", "Meta+5");
    expect(links[6]).toHaveAttribute("aria-keyshortcuts", "Meta+6");
    expect(links[7]).toHaveAttribute("aria-keyshortcuts", "Meta+7");

    // Check visual kbd elements
    const kbds = document.querySelectorAll(".shell-nav-shortcut");
    expect(kbds).toHaveLength(8);
    expect(Array.from(kbds).map((k) => k.textContent)).toEqual(["⌘1", "⌘2", "⌘3", "⌘8", "⌘4", "⌘5", "⌘6", "⌘7"]);
    for (const kbd of kbds) {
      expect(kbd).toHaveAttribute("aria-hidden", "true");
      expect(kbd).toBeVisible();
    }
  });

  it("renders platform-specific kbd hints and aria-keyshortcuts on non-macOS", () => {
    const router = new RouterStore();
    renderWithServices(
      <SidebarNav
        route={router.getSnapshot()}
        agentsCount={null}
        reviewCount={null}
        platform="other"
      />,
      { router },
    );

    const nav = screen.getByRole("navigation", { name: "Primary views" });
    const links = within(nav).getAllByRole("link").filter((link) => link.hasAttribute("aria-keyshortcuts"));

    expect(links[0]).toHaveAttribute("aria-keyshortcuts", "Control+1");
    expect(links[3]).toHaveAttribute("aria-keyshortcuts", "Control+8");
    expect(links[7]).toHaveAttribute("aria-keyshortcuts", "Control+7");

    const kbds = document.querySelectorAll(".shell-nav-shortcut");
    expect(Array.from(kbds).map((k) => k.textContent)).toEqual([
      "Ctrl+1",
      "Ctrl+2",
      "Ctrl+3",
      "Ctrl+8",
      "Ctrl+4",
      "Ctrl+5",
      "Ctrl+6",
      "Ctrl+7",
    ]);
  });

  it("hides kbd hints in collapsed mode", () => {
    const router = new RouterStore();
    renderWithServices(
      <SidebarNav
        route={router.getSnapshot()}
        agentsCount={null}
        reviewCount={null}
        collapsed={true}
        platform="mac"
      />,
      { router },
    );

    const kbds = document.querySelectorAll(".shell-nav-shortcut");
    expect(kbds).toHaveLength(8);
    for (const kbd of kbds) {
      expect(kbd).not.toBeVisible();
      expect(kbd).toHaveAttribute("hidden");
    }
  });
});

describe("window listener cleanup on unmount", () => {
  it("cleans up the keydown listener when unmounted", () => {
    const router = new RouterStore({ name: "global", view: "workspace" });
    const { unmount } = renderWithServices(
      <SidebarNav
        route={router.getSnapshot()}
        agentsCount={null}
        reviewCount={null}
        platform="mac"
      />,
      { router },
    );

    // Before unmount: shortcuts navigate
    fireEvent.keyDown(window, { key: "7", metaKey: true, bubbles: true, cancelable: true });
    expect(router.getSnapshot()).toEqual({ name: "global", view: "settings" });

    // Unmount
    unmount();

    // After unmount: keydowns are not captured
    const event = new KeyboardEvent("keydown", { key: "1", metaKey: true, bubbles: true, cancelable: true });
    window.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    expect(router.getSnapshot()).toEqual({ name: "global", view: "settings" });
  });
});

describe("integration through full App component", () => {
  it("navigates through existing router when mounting full App", () => {
    const fake = new FakeDaemon();
    const services = createServices({ connector: fake, initialRoute: DEFAULT_ROUTE, connection: { maxAutoAttempts: 0 } });
    render(<App services={services} platform="mac" />);

    // Starts on workspace
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "workspace" });

    // Press Cmd+4 to navigate to Skills
    fireEvent.keyDown(window, { key: "4", metaKey: true, bubbles: true, cancelable: true });
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "skills" });

    // Press Cmd+6 to navigate to MCP
    fireEvent.keyDown(window, { key: "6", metaKey: true, bubbles: true, cancelable: true });
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "mcp" });

    // Press Cmd+2 to navigate to Repositories
    fireEvent.keyDown(window, { key: "2", metaKey: true, bubbles: true, cancelable: true });
    expect(services.router.getSnapshot()).toEqual({ name: "projects" });
  });
});
