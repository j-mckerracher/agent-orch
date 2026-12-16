import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DaemonError } from "../../../daemon/errors";
import { createFixtureSources } from "../../../sources/fixtures";
import { createFixtureSurfaces } from "../../../sources/surfaces/fixtures";
import { FakeDaemon, mkEvent } from "../../../test/fakeDaemon";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import type { Services } from "../../services";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

function settings(page?: string, services = createServices({ surfaces: createFixtureSurfaces() })) {
  renderSettingsPage(services, page);
  return services.connection;
}

const reset = () => within(screen.getByRole("region", { name: "Factory reset" }));
const resetButton = () => reset().getByRole("button", { name: "Reset MCAO" });

function nativeSettings(page?: string, services?: Services) {
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  return settings(page, services);
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  invoke.mockReset();
});

describe("Factory reset", () => {
  it.each(["factory reset", "reset MCAO"])("finds Factory reset in desktop Settings for %s", async (query) => {
    const user = userEvent.setup();
    nativeSettings("agents");
    await user.type(screen.getByRole("searchbox", { name: "Find a setting" }), query);
    const results = within(screen.getByRole("list", { name: "Search results" }));
    await user.click(results.getByRole("button", { name: /Factory reset/ }));
    expect(resetButton()).toBeEnabled();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("does not offer reset or list it in Settings search outside the desktop app", async () => {
    const user = userEvent.setup();
    settings("storage");
    expect(screen.queryByRole("region", { name: "Factory reset" })).not.toBeInTheDocument();
    await user.type(screen.getByRole("searchbox", { name: "Find a setting" }), "factory reset");
    expect(screen.getByText("No setting matches.")).toBeInTheDocument();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("ignores repeats while waiting for the native dialog and goes back to idle when it is cancelled", async () => {
    let cancel!: () => void;
    invoke.mockReturnValue(new Promise<void>((resolve) => {
      cancel = resolve;
    }));
    nativeSettings("storage");
    const button = resetButton();

    fireEvent.click(button);
    expect(button).toHaveAttribute("aria-busy", "true");
    fireEvent.click(button);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("desktop_factory_reset");

    await act(async () => cancel());
    expect(button).not.toHaveAttribute("aria-busy");
    expect(reset().getByRole("status")).toBeEmptyDOMElement();
    expect(reset().queryByRole("alert")).not.toBeInTheDocument();
  });

  it("blocks reset until an unconfirmed Cloud Work submission is resolved", async () => {
    const user = userEvent.setup();
    window.localStorage.setItem("motif.cloud-work.pending-approval", '{"request_uuid":"pending"}');
    nativeSettings("storage");

    await user.click(resetButton());
    expect(await reset().findByRole("alert")).toHaveTextContent("Check your unconfirmed submission in Cloud Work");
    expect(invoke).not.toHaveBeenCalled();

    window.localStorage.removeItem("motif.cloud-work.pending-approval");
    invoke.mockResolvedValueOnce(undefined);
    await user.click(resetButton());
    expect(invoke).toHaveBeenCalledWith("desktop_factory_reset");
  });

  it("shows native recovery instructions and lets the user try again without a bridge", async () => {
    const user = userEvent.setup();
    const message = "Finish running work, then try the reset again.";
    invoke.mockRejectedValueOnce({ kind: "uncommitted", message }).mockResolvedValueOnce(undefined);
    const connection = nativeSettings("storage");

    await user.click(resetButton());
    expect(await reset().findByRole("alert")).toHaveTextContent(message);
    expect(resetButton()).not.toHaveAttribute("aria-busy");
    expect(connection.getSnapshot().status).toBe("idle");

    await user.click(resetButton());
    expect(reset().queryByRole("alert")).not.toBeInTheDocument();
    expect(invoke).toHaveBeenCalledTimes(2);
  });

  it.each([
    {
      outcome: "an uncommitted refusal",
      kind: "uncommitted",
      message: "Return the dirty worktree before retrying the reset.",
      status: "connected",
      resumedFrom: 1,
    },
    {
      outcome: "an unverified profile",
      kind: "failed",
      message: "Desktop factory reset requires MCAO's default data directory and desktop profile.",
      status: "unavailable",
      resumedFrom: null,
    },
    {
      outcome: "a reset that may have committed",
      kind: "failed",
      message: "The daemon did not confirm that its reset finished. Quit and reopen MCAO before retrying.",
      status: "unavailable",
      resumedFrom: null,
    },
  ])("ends up $status after $outcome when reset has exceeded the retry window", async ({ kind, message, status, resumedFrom }) => {
    const fake = new FakeDaemon();
    fake.events = [mkEvent(1, "t", null)];
    const services = createServices({
      connector: fake,
      sources: createFixtureSources(),
      surfaces: createFixtureSurfaces(),
      connection: { backoffMs: [1], maxAutoAttempts: 1 },
    });
    const connection = nativeSettings("storage", services);
    let refuse!: (error: unknown) => void;
    invoke.mockReturnValueOnce(new Promise<void>((_, reject) => {
      refuse = reject;
    }));

    try {
      await act(async () => connection.start());
      await waitFor(() => expect(connection.getSnapshot()).toMatchObject({ status: "connected", lastSequence: 1 }));

      fireEvent.click(resetButton());
      fake.openError = new DaemonError("daemon-unavailable", "MCAO is in maintenance");
      act(() => fake.drop());
      await waitFor(() => expect(connection.getSnapshot().status).toBe("unavailable"));

      await act(async () => {
        fake.openError = null;
        refuse({ kind, message });
      });

      expect(reset().getByRole("alert")).toHaveTextContent(message);
      expect(resetButton()).toBeEnabled();
      await waitFor(() => expect(connection.getSnapshot()).toMatchObject({ status, resumedFrom }));
    } finally {
      act(() => connection.stop());
      services.data.dispose();
    }
  });
});
