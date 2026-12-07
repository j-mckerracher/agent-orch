import { act, cleanup, render, renderHook, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { CLEAR_MS } from "../../action";
import { CliPermissionCard, useGrantHold } from "./CliPermissionCard";

afterEach(cleanup);

describe("CliPermissionCard", () => {
  it("allows selecting duration and scope and invokes onGrant then onRetry", async () => {
    const order: string[] = [];
    const onGrant = vi.fn(async () => {
      order.push("grant");
    });
    const onRetry = vi.fn(() => {
      order.push("retry");
    });
    const onDismiss = vi.fn();
    const user = userEvent.setup();

    render(
      <CliPermissionCard
        cli="gh"
        projectId="p-12345678"
        projectLabel="my-repo"
        connected={true}
        approver={true}
        onGrant={onGrant}
        onRetry={onRetry}
        onDismiss={onDismiss}
      />,
    );

    expect(screen.getByRole("heading", { name: /Agent tried to run gh/ })).toBeInTheDocument();
    expect(screen.getByLabelText("Duration")).toHaveValue("30d");
    expect(screen.getByLabelText("Scope")).toHaveValue("machine");

    await user.selectOptions(screen.getByLabelText("Duration"), "1h");
    await user.selectOptions(screen.getByLabelText("Scope"), "project");
    await user.click(screen.getByRole("button", { name: "Allow & Retry" }));

    expect(onGrant).toHaveBeenCalledWith({
      cli: "gh",
      scope: { kind: "project", id: "p-12345678" },
      duration: "1h",
    });
    expect(onRetry).toHaveBeenCalledTimes(1);
    expect(order).toEqual(["grant", "retry"]);
  });

  it("grants without calling onRetry when Allow is clicked and supports Dismiss", async () => {
    const onGrant = vi.fn(async () => undefined);
    const onRetry = vi.fn();
    const onDismiss = vi.fn();
    const user = userEvent.setup();

    render(
      <CliPermissionCard
        cli="aws"
        connected={true}
        approver={true}
        onGrant={onGrant}
        onRetry={onRetry}
        onDismiss={onDismiss}
      />,
    );

    await user.click(screen.getByRole("button", { name: "Allow" }));
    expect(onGrant).toHaveBeenCalledWith({
      cli: "aws",
      scope: { kind: "machine" },
      duration: "30d",
    });
    expect(onRetry).not.toHaveBeenCalled();

    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("disables controls and explains when session is not the approver", () => {
    render(
      <CliPermissionCard
        cli="kubectl"
        projectId="p-12345678"
        connected={true}
        approver={false}
        onGrant={vi.fn(async () => undefined)}
        onRetry={vi.fn()}
        onDismiss={vi.fn()}
      />,
    );

    expect(screen.getByText(APPROVER_REQUIRED_NOTICE)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Allow & Retry" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Allow" })).toBeDisabled();
    expect(screen.getByLabelText("Duration")).toBeDisabled();
    expect(screen.getByLabelText("Scope")).toBeDisabled();
    expect(screen.getByRole("button", { name: "Dismiss" })).toBeEnabled();
  });

  it("holds Allow pending while the grant is in flight, then reports what was allowed", async () => {
    let finish = (): void => {};
    const onGrant = vi.fn(() => new Promise<void>((resolve) => (finish = () => resolve())));
    const user = userEvent.setup();

    render(<CliPermissionCard cli="aws" connected={true} approver={true} onGrant={onGrant} onDismiss={vi.fn()} />);

    await user.click(screen.getByRole("button", { name: "Allow" }));
    expect(screen.getByRole("button", { name: "Allow" })).toHaveAttribute("aria-busy", "true");
    finish();
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("Allowed aws."));
    expect(screen.getByRole("button", { name: "Allow" })).toBeDisabled();
  });

  it("reports a failed retry in the card after the grant succeeds, and does not grant twice", async () => {
    const onGrant = vi.fn(async () => undefined);
    const onRetry = vi.fn(async () => {
      throw new Error("the agent did not restart");
    });
    const user = userEvent.setup();

    render(
      <CliPermissionCard cli="gh" connected={true} approver={true} onGrant={onGrant} onRetry={onRetry} onDismiss={vi.fn()} />,
    );

    await user.click(screen.getByRole("button", { name: "Allow & Retry" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Allowed gh, but the retry failed."));
    expect(screen.getByRole("status")).toHaveTextContent(/^Allowed gh\.$/);
    expect(onGrant).toHaveBeenCalledTimes(1);
    expect(screen.getByRole("button", { name: "Allow & Retry" })).toBeDisabled();
  });

  it("shows a failed grant as an alert and leaves Allow available", async () => {
    const onGrant = vi.fn(async () => {
      throw new Error("the daemon refused the grant");
    });
    const user = userEvent.setup();

    render(<CliPermissionCard cli="kubectl" connected={true} approver={true} onGrant={onGrant} onDismiss={vi.fn()} />);

    await user.click(screen.getByRole("button", { name: "Allow" }));
    expect(await screen.findByRole("alert")).toBeInTheDocument();
    expect(screen.getByRole("status").textContent).toBe("");
    expect(screen.getByRole("button", { name: "Allow" })).toBeEnabled();
  });
});

describe("useGrantHold", () => {
  it("holds a granted card for CLEAR_MS, then lets it go", () => {
    vi.useFakeTimers();
    try {
      const { result } = renderHook(() => useGrantHold());
      act(() => result.current.hold("gh"));
      expect(result.current.held.has("gh")).toBe(true);
      act(() => vi.advanceTimersByTime(CLEAR_MS - 1));
      expect(result.current.held.has("gh")).toBe(true);
      act(() => vi.advanceTimersByTime(1));
      expect(result.current.held.has("gh")).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });
});
