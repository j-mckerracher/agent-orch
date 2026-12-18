import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CLEAR_MS } from "../action";
import { DebugLogsButton } from "./DebugLogsButton";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

type TauriWindow = typeof globalThis & { __TAURI_INTERNALS__?: object };

async function flush() {
  await act(async () => {
    await Promise.resolve();
  });
}

beforeEach(() => {
  vi.useFakeTimers();
  (globalThis as TauriWindow).__TAURI_INTERNALS__ = {};
  invoke.mockReset();
});

afterEach(() => {
  cleanup();
  delete (globalThis as TauriWindow).__TAURI_INTERNALS__;
  vi.useRealTimers();
});

describe("DebugLogsButton", () => {
  it("renders strictly the bug glyph with accessible label", () => {
    render(<DebugLogsButton />);
    const button = screen.getByTestId("debug-logs-button");
    expect(button.textContent).toBe("🐛");
    expect(button).toHaveAttribute("aria-label", "Export debug logs");
    expect(button).toHaveAttribute("title", "Export debug logs to Desktop");
    expect(screen.getByRole("status")).toBeEmptyDOMElement();
  });

  it("invokes desktop_export_debug_logs, announces saved filename, and clears after timeout", async () => {
    invoke.mockResolvedValue({
      filename: "motif-debug-logs-20261217.zip",
      path: "/Users/test/Desktop/motif-debug-logs-20261217.zip",
      entryCount: 4,
      skippedCount: 0,
    });

    render(<DebugLogsButton />);
    fireEvent.click(screen.getByTestId("debug-logs-button"));
    await flush();

    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("desktop_export_debug_logs");
    expect(screen.getByRole("status")).toHaveTextContent("Saved motif-debug-logs-20261217.zip to Desktop");

    act(() => {
      vi.advanceTimersByTime(CLEAR_MS);
    });
    expect(screen.getByRole("status")).toBeEmptyDOMElement();
  });

  it("ignores re-entrant clicks while export is in flight", async () => {
    let resolveExport!: (value: unknown) => void;
    invoke.mockImplementation(
      () =>
        new Promise((resolve) => {
          resolveExport = resolve;
        }),
    );

    render(<DebugLogsButton />);
    const button = screen.getByTestId("debug-logs-button");

    fireEvent.click(button);
    expect(button).toHaveAttribute("aria-busy", "true");
    expect(button).not.toBeDisabled();

    fireEvent.click(button);
    fireEvent.click(button);
    expect(invoke).toHaveBeenCalledTimes(1);

    resolveExport({
      filename: "motif-debug-logs.zip",
      path: "/Users/test/Desktop/motif-debug-logs.zip",
      entryCount: 2,
      skippedCount: 0,
    });
    await flush();

    expect(button).not.toHaveAttribute("aria-busy");
    expect(screen.getByRole("status")).toHaveTextContent("Saved motif-debug-logs.zip to Desktop");
  });

  it("shows an error alert when export fails and clears on retry", async () => {
    invoke.mockRejectedValueOnce("Desktop directory is not writable");

    render(<DebugLogsButton />);
    const button = screen.getByTestId("debug-logs-button");

    fireEvent.click(button);
    await flush();

    expect(screen.getByRole("alert")).toHaveTextContent("Desktop directory is not writable");

    invoke.mockResolvedValueOnce({
      filename: "motif-debug-logs-retry.zip",
      path: "/Users/test/Desktop/motif-debug-logs-retry.zip",
      entryCount: 1,
      skippedCount: 0,
    });
    fireEvent.click(button);
    await flush();

    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toHaveTextContent("Saved motif-debug-logs-retry.zip to Desktop");
  });

  it("reports a clear error outside Tauri without calling invoke", async () => {
    delete (globalThis as TauriWindow).__TAURI_INTERNALS__;

    render(<DebugLogsButton />);
    fireEvent.click(screen.getByTestId("debug-logs-button"));
    await flush();

    expect(invoke).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent("Debug log export is only available in the desktop app.");
  });
});
