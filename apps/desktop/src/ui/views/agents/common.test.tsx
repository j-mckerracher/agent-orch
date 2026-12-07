import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { LoadRegion } from "./common";

describe("LoadRegion", () => {
  it("says what it is loading, in a status region", () => {
    render(
      <LoadRegion what="tasks" load={{ status: "loading" }} emptyTitle="No tasks">
        {() => null}
      </LoadRegion>,
    );
    expect(screen.getByRole("status")).toHaveTextContent("Loading tasks…");
  });

  it("says a failed load in an alert, and Retry calls onRetry", async () => {
    const user = userEvent.setup();
    const onRetry = vi.fn();
    render(
      <LoadRegion
        what="tasks"
        load={{ status: "error", message: "the daemon stopped answering" }}
        emptyTitle="No tasks"
        onRetry={onRetry}
      >
        {() => null}
      </LoadRegion>,
    );
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("tasks could not be loaded");
    expect(alert).toHaveTextContent("the daemon stopped answering");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(onRetry).toHaveBeenCalledTimes(1);
  });
});
