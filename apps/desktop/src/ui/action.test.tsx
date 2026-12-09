import { act, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ActionStatus, CLEAR_MS, MIN_PENDING_MS, type KeyedActions, useAction, useKeyedActions, type Outcome } from "./action";
import { Button } from "./theme";

let action!: ReturnType<typeof useAction>;
function Harness() {
  action = useAction();
  return (
    <>
      <Button pending={action.pending} onClick={() => void 0}>
        Go
      </Button>
      <ActionStatus action={action} />
    </>
  );
}

const saved: Outcome = { kind: "saved", text: "Saved. Done." };

describe("useAction", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    render(<Harness />);
  });
  afterEach(() => vi.useRealTimers());

  it("goes idle → pending → saved, keeps pending for the minimum time, then clears the success", async () => {
    let finish!: () => void;
    let run!: Promise<void>;
    act(() => {
      run = action.run("Saving…", () => new Promise<Outcome>((resolve) => { finish = () => resolve(saved); }));
    });
    expect(screen.getByText("Saving…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Go" })).toHaveAttribute("aria-busy", "true");

    await act(async () => finish());
    expect(screen.getByText("Saving…")).toBeInTheDocument(); // answered at once, still shown
    await act(async () => { await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); await run; });
    expect(screen.getByText("Saved. Done.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Go" })).not.toHaveAttribute("aria-busy");

    act(() => { vi.advanceTimersByTime(CLEAR_MS); });
    expect(screen.queryByText("Saved. Done.")).not.toBeInTheDocument();
  });

  it("shows a thrown error as an alert that stays, and Retry runs the action again", async () => {
    const fn = vi.fn<() => Promise<Outcome>>().mockRejectedValueOnce(new Error("Disk is full.")).mockResolvedValueOnce(saved);
    await act(async () => { void action.run("Saving…", fn); await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });

    expect(screen.getByRole("alert")).toHaveTextContent("Disk is full.");
    act(() => { vi.advanceTimersByTime(CLEAR_MS * 2); });
    expect(screen.getByRole("alert")).toBeInTheDocument();

    await act(async () => { screen.getByRole("button", { name: "Retry" }).click(); await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });
    expect(fn).toHaveBeenCalledTimes(2);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByText("Saved. Done.")).toBeInTheDocument();
  });

  it("Dismiss clears a failure alert without success text, and a repeat failure shows it again", async () => {
    const fn = vi.fn<() => Promise<Outcome>>().mockRejectedValue(new Error("Disk is full."));
    await act(async () => { void action.run("Saving…", fn); await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });

    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("Disk is full.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(within(alert).getByRole("button", { name: "Dismiss" })).toBeInTheDocument();

    act(() => { within(alert).getByRole("button", { name: "Dismiss" }).click(); });
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.getByRole("status")).toBeEmptyDOMElement();

    await act(async () => { void action.run("Saving…", fn); await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });
    expect(screen.getByRole("alert")).toHaveTextContent("Disk is full.");
  });

  it("ignores a second run while one is pending, and clear() removes a result", async () => {
    const fn = vi.fn(async () => saved);
    await act(async () => { void action.run("Saving…", fn); void action.run("Saving…", fn); await vi.advanceTimersByTimeAsync(MIN_PENDING_MS); });
    expect(fn).toHaveBeenCalledTimes(1);

    act(() => action.clear());
    expect(screen.queryByText("Saved. Done.")).not.toBeInTheDocument();
  });

  it("keeps the status region mounted for announcements, and a pending button ignores clicks without being disabled", () => {
    expect(screen.getByRole("status")).toBeInTheDocument();
    const onClick = vi.fn();
    const { rerender } = render(<Button pending onClick={onClick}>Pending</Button>);
    const button = screen.getByRole("button", { name: "Pending" });
    button.click();
    expect(onClick).not.toHaveBeenCalled();
    expect(button).not.toBeDisabled();
    expect(button).toHaveAttribute("aria-disabled", "true");
    rerender(<Button onClick={onClick}>Pending</Button>);
    screen.getByRole("button", { name: "Pending" }).click();
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("renders a committed outcome as a lasting warning without Retry", async () => {
    await act(async () => {
      void action.run("Canceling…", async () => ({ kind: "committed", text: "Finished; do not repeat." }));
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(screen.getByText("Finished; do not repeat.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    await act(async () => { await vi.advanceTimersByTimeAsync(CLEAR_MS * 2); });
    expect(screen.getByText("Finished; do not repeat.")).toBeInTheDocument();
  });
});

type Row = "alpha" | "beta";
const alphaSaved: Outcome = { kind: "saved", text: "Alpha saved." };
const betaSaved: Outcome = { kind: "saved", text: "Beta saved." };
let work: Record<Row, () => Promise<Outcome>>;
let rows!: KeyedActions<Row>;

function RowsHarness() {
  rows = useKeyedActions<Row>();
  return (
    <>
      {(["alpha", "beta"] as const).map((key) => (
        <div role="group" aria-label={key} key={key}>
          <Button pending={rows.actionFor(key).pending} onClick={() => void rows.run(key, `Saving ${key}…`, work[key])}>
            Save {key}
          </Button>
          <ActionStatus action={rows.actionFor(key)} />
        </div>
      ))}
    </>
  );
}

const rowOf = (key: Row) => screen.getByRole("group", { name: key });
const buttonOf = (key: Row) => within(rowOf(key)).getByRole("button", { name: `Save ${key}` });

/** A run that stays pending until the test finishes or fails it. */
function hold() {
  let settle!: { resolve: (outcome: Outcome) => void; reject: (error: Error) => void };
  const fn = vi.fn(() => new Promise<Outcome>((resolve, reject) => { settle = { resolve, reject }; }));
  return { fn, finish: (outcome: Outcome) => settle.resolve(outcome), fail: (error: Error) => settle.reject(error) };
}

describe("useKeyedActions", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    work = { alpha: vi.fn(async () => alphaSaved), beta: vi.fn(async () => betaSaved) };
    render(<RowsHarness />);
  });
  afterEach(() => vi.useRealTimers());

  it("runs rows in parallel, each with its own pending and result, and ignores a second run of a pending row", async () => {
    const alpha = hold();
    const beta = hold();
    work = { alpha: alpha.fn, beta: beta.fn };
    act(() => {
      buttonOf("alpha").click();
      buttonOf("beta").click();
      void rows.run("alpha", "Saving alpha…", alpha.fn);
    });
    expect(alpha.fn).toHaveBeenCalledTimes(1);
    expect(beta.fn).toHaveBeenCalledTimes(1);
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Saving alpha…");
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Saving beta…");
    expect(buttonOf("alpha")).toHaveAttribute("aria-busy", "true");
    expect(buttonOf("beta")).toHaveAttribute("aria-busy", "true");

    await act(async () => {
      alpha.finish(alphaSaved);
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Alpha saved.");
    expect(buttonOf("alpha")).not.toHaveAttribute("aria-busy");
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Saving beta…");
    expect(buttonOf("beta")).toHaveAttribute("aria-busy", "true");
  });

  it("a failure in one row leaves the other row's result alone", async () => {
    const alpha = hold();
    const beta = hold();
    work = { alpha: alpha.fn, beta: beta.fn };
    act(() => {
      buttonOf("alpha").click();
      buttonOf("beta").click();
    });

    await act(async () => {
      alpha.fail(new Error("Alpha failed."));
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).getByRole("alert")).toHaveTextContent("Alpha failed.");
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Saving beta…");
    expect(buttonOf("beta")).toHaveAttribute("aria-busy", "true");

    await act(async () => {
      beta.finish(betaSaved);
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Beta saved.");
    expect(within(rowOf("beta")).queryByRole("alert")).not.toBeInTheDocument();
    expect(within(rowOf("alpha")).getByRole("alert")).toHaveTextContent("Alpha failed.");
  });

  it("Retry re-runs only the row that failed", async () => {
    const alphaRun = vi
      .fn<() => Promise<Outcome>>()
      .mockRejectedValueOnce(new Error("Alpha failed."))
      .mockResolvedValueOnce(alphaSaved);
    const betaRun = vi.fn(async () => betaSaved);
    work = { alpha: alphaRun, beta: betaRun };
    await act(async () => {
      buttonOf("alpha").click();
      buttonOf("beta").click();
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).getByRole("alert")).toHaveTextContent("Alpha failed.");

    await act(async () => {
      within(rowOf("alpha")).getByRole("button", { name: "Retry" }).click();
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(alphaRun).toHaveBeenCalledTimes(2);
    expect(betaRun).toHaveBeenCalledTimes(1);
    expect(within(rowOf("alpha")).queryByRole("alert")).not.toBeInTheDocument();
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Alpha saved.");
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Beta saved.");
  });

  it("clear(key) clears only that row", async () => {
    await act(async () => {
      buttonOf("alpha").click();
      buttonOf("beta").click();
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Alpha saved.");

    act(() => rows.clear("alpha"));
    expect(within(rowOf("alpha")).queryByText("Alpha saved.")).not.toBeInTheDocument();
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Beta saved.");
    act(() => rows.retry("alpha"));
    expect(work.alpha).toHaveBeenCalledTimes(1);
  });

  it("clear(key) is ignored while that row runs", async () => {
    const alpha = hold();
    work = { alpha: alpha.fn, beta: vi.fn(async () => betaSaved) };
    act(() => {
      buttonOf("alpha").click();
    });
    act(() => rows.clear("alpha"));
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Saving alpha…");

    await act(async () => {
      alpha.finish(alphaSaved);
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).getByRole("status")).toHaveTextContent("Alpha saved.");
  });

  it("each row's success clears on its own timer", async () => {
    const alpha = hold();
    const beta = hold();
    work = { alpha: alpha.fn, beta: beta.fn };
    act(() => {
      buttonOf("alpha").click();
    });
    await act(async () => {
      alpha.finish(alphaSaved);
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    act(() => {
      buttonOf("beta").click();
    });
    await act(async () => {
      beta.finish(betaSaved);
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });

    // Alpha's success was shown first, so it clears first; beta keeps its own CLEAR_MS.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(CLEAR_MS - MIN_PENDING_MS);
    });
    expect(within(rowOf("alpha")).queryByText("Alpha saved.")).not.toBeInTheDocument();
    expect(within(rowOf("beta")).getByRole("status")).toHaveTextContent("Beta saved.");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_PENDING_MS);
    });
    expect(within(rowOf("beta")).queryByText("Beta saved.")).not.toBeInTheDocument();
  });
});
