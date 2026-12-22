import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  OPEN_WSL_FOLDER_LABEL,
  OPEN_WSL_FOLDER_OPENED_TEXT,
  OPEN_WSL_FOLDER_RETRY_LABEL,
  OpenWslFolder,
  openingText,
  openWslFolderFailureText,
} from "./OpenWslFolder";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const CODES = [
  "wsl_distro_not_pinned",
  "wsl_distro_pin_invalid",
  "wsl_home_invalid",
  "wsl_path_outside_home",
  "wsl_unavailable",
  "wsl_timed_out",
  "wsl_translation_failed",
  "explorer_unavailable",
];

describe("Open WSL folder action", () => {
  it("renders_nothing_where_the_host_command_does_not_exist", () => {
    render(<OpenWslFolder available={false} open={vi.fn()} />);
    expect(screen.queryByRole("button")).not.toBeInTheDocument();
  });

  it("says_how_long_startup_can_take_while_the_open_is_pending_then_reports_the_request", async () => {
    const user = userEvent.setup();
    let finish!: () => void;
    const open = vi.fn(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<OpenWslFolder available open={open} boundSeconds={60} />);
    await user.click(screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL }));
    expect(screen.getByRole("status")).toHaveTextContent(openingText(60));
    expect(screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL })).toHaveAttribute("aria-disabled", "true");
    await user.click(screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL }));
    expect(open).toHaveBeenCalledTimes(1);
    await act(async () => finish());
    expect(screen.getByRole("status")).toHaveTextContent(OPEN_WSL_FOLDER_OPENED_TEXT);
  });

  it("shows_a_distinct_recoverable_message_for_every_host_code_and_retries_from_it", async () => {
    const user = userEvent.setup();
    const texts = new Set<string>();
    for (const code of CODES) {
      const open = vi.fn().mockRejectedValueOnce(new Error(code)).mockResolvedValueOnce(undefined);
      const { unmount } = render(<OpenWslFolder available open={open} boundSeconds={60} />);
      await user.click(screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL }));
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent(openWslFolderFailureText(code, 60));
      texts.add(alert.textContent ?? "");
      await user.click(screen.getByRole("button", { name: OPEN_WSL_FOLDER_RETRY_LABEL }));
      expect(await screen.findByRole("status")).toHaveTextContent(OPEN_WSL_FOLDER_OPENED_TEXT);
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      unmount();
    }
    expect(texts.size).toBe(CODES.length);
  });

  it("falls_back_to_a_generic_retry_message_for_an_unknown_failure", async () => {
    const user = userEvent.setup();
    render(<OpenWslFolder available open={() => Promise.reject(new Error("boom"))} />);
    await user.click(screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The folder could not be opened. Try again.");
  });

  it("stops_waiting_after_the_bound_plus_margin_and_ignores_a_late_answer", async () => {
    vi.useFakeTimers();
    let finish!: () => void;
    const open = vi.fn(() => new Promise<void>((resolve) => (finish = resolve)));
    render(<OpenWslFolder available open={open} boundSeconds={60} />);
    await act(async () => screen.getByRole("button", { name: OPEN_WSL_FOLDER_LABEL }).click());
    await act(async () => vi.advanceTimersByTime(64_999));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await act(async () => vi.advanceTimersByTime(2));
    expect(screen.getByRole("alert")).toHaveTextContent(openWslFolderFailureText("wsl_timed_out", 60));
    expect(screen.getByRole("button", { name: OPEN_WSL_FOLDER_RETRY_LABEL })).not.toHaveAttribute("aria-disabled");
    await act(async () => finish());
    expect(screen.getByRole("alert")).toBeInTheDocument();
    expect(screen.queryByText(OPEN_WSL_FOLDER_OPENED_TEXT)).not.toBeInTheDocument();
  });
});
