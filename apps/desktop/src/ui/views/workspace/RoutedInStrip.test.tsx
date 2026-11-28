import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { RoutedIn } from "../../../sources/surfaces/types";
import { RoutedInStrip } from "./RoutedInStrip";
import { ROUTED_IN_HEADING, ROUTED_IN_HELP, labelFor } from "./routedInModel";

afterEach(cleanup);

const row = (taskId: string, extra: Partial<RoutedIn> = {}): RoutedIn => ({
  taskId,
  title: "Fix the login bug",
  routedAt: "2026-11-16T21:04:11Z",
  state: "queued",
  ...extra,
});

describe("RoutedInStrip", () => {
  it("routed_in_strip_is_hidden_when_the_field_is_absent", () => {
    render(<RoutedInStrip snapshot={{}} workstream />);
    expect(screen.queryByRole("region", { name: ROUTED_IN_HEADING })).toBeNull();
  });

  it("routed_in_strip_is_hidden_when_the_list_is_empty", () => {
    render(<RoutedInStrip snapshot={{ routedIn: [] }} workstream />);
    expect(screen.queryByRole("region", { name: ROUTED_IN_HEADING })).toBeNull();
  });

  it("routed_in_strip_is_never_shown_for_the_global_conversation", () => {
    render(<RoutedInStrip snapshot={{ routedIn: [row("t-1")] }} workstream={false} />);
    expect(screen.queryByRole("region", { name: ROUTED_IN_HEADING })).toBeNull();
  });

  it("routed_in_strip_lists_rows_with_the_help_line", () => {
    render(<RoutedInStrip snapshot={{ routedIn: [row("t-12ab")] }} workstream />);
    const region = screen.getByRole("region", { name: ROUTED_IN_HEADING });
    expect(region.textContent).toContain(labelFor(row("t-12ab")));
    expect(region.textContent).toContain(ROUTED_IN_HELP);
  });

  it("routed_in_strip_speaks_a_row_that_arrives_later", () => {
    const { container, rerender } = render(<RoutedInStrip snapshot={{ routedIn: [row("t-1")] }} workstream />);
    const live = container.querySelector('[aria-live="polite"]');
    expect(live?.textContent).toBe("");

    rerender(<RoutedInStrip snapshot={{ routedIn: [row("t-2"), row("t-1")] }} workstream />);
    expect(live?.textContent).toBe(`Routed here: ${labelFor(row("t-2"))}`);
  });

  it("routed_in_strip_hides_terminal_tasks_and_lets_the_user_dismiss_active_rows", () => {
    const { container, rerender } = render(
      <RoutedInStrip snapshot={{ routedIn: [row("t-done", { state: "cancelled" })] }} workstream />,
    );
    expect(screen.queryByRole("region", { name: ROUTED_IN_HEADING })).toBeNull();
    const live = container.querySelector('[aria-live="polite"]');
    expect(live?.className).toContain("ws-visually-hidden");

    rerender(<RoutedInStrip snapshot={{ routedIn: [row("t-live", { state: "running" })] }} workstream />);
    expect(screen.getByRole("region", { name: ROUTED_IN_HEADING })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: /dismiss/i }));
    expect(screen.queryByRole("region", { name: ROUTED_IN_HEADING })).toBeNull();

    rerender(
      <RoutedInStrip
        snapshot={{ routedIn: [row("t-new", { state: "queued" }), row("t-live", { state: "running" })] }}
        workstream
      />,
    );
    const region = screen.getByRole("region", { name: ROUTED_IN_HEADING });
    expect(region.textContent).toContain("t-new");
    expect(region.textContent).not.toContain("t-live");
  });

  it("routed_in_strip_keeps_dismissal_across_remount_without_announcing_older_rows", () => {
    const four = ["t-1", "t-2", "t-3", "t-4"].map((id) => row(id, { state: "running" }));
    const { container, unmount } = render(<RoutedInStrip snapshot={{ routedIn: four }} workstream />);
    const live = container.querySelector('[aria-live="polite"]');
    expect(live?.textContent).toBe("");

    fireEvent.click(screen.getByRole("button", { name: /dismiss/i }));
    expect(live?.textContent).toBe("");
    expect(screen.getByRole("region", { name: ROUTED_IN_HEADING }).textContent).toContain("t-4");

    unmount();
    render(<RoutedInStrip snapshot={{ routedIn: four }} workstream />);
    const region = screen.getByRole("region", { name: ROUTED_IN_HEADING });
    expect(region.textContent).toContain("t-4");
    expect(region.textContent).not.toContain("t-1");
  });
});
