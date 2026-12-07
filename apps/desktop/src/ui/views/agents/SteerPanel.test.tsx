import { act, fireEvent, render, screen, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { SessionClaim, SessionSteer } from "../../../daemon/api";
import { DaemonError } from "../../../daemon/errors";
import { SteerPanel, type SteerActions, type SteerResult, type SteerTarget } from "./SteerPanel";

const ok = <T,>(value: T): SteerResult<T> => ({ ok: true, value });
const refused = (error: DaemonError): SteerResult<never> => ({ ok: false, error });
const claim = (writer: boolean): SessionClaim => ({ task_id: "t1", session_id: "s1", writer });
const steered = (disposition: SessionSteer["disposition"]): SteerResult<SessionSteer> =>
  ok({ task_id: "t1", session_id: "s1", disposition });

const PI: SteerTarget = { taskId: "t1", sessionId: "s1", adapter: "pi", running: true };

function fakeActions(overrides: Partial<SteerActions> = {}): SteerActions {
  return {
    attach: vi.fn(async () => ok(claim(true))),
    detach: vi.fn(async () => ok(claim(false))),
    steer: vi.fn(async () => steered("queued")),
    ...overrides,
  };
}

const mount = (actions: SteerActions | null, target: SteerTarget = PI) =>
  render(<SteerPanel target={target} actions={actions} />);

async function attachAsWriter(user: UserEvent) {
  await user.click(screen.getByRole("button", { name: "Attach to steer" }));
  await screen.findByText("Attached. You can steer this session.");
  return screen.getByRole("textbox", { name: "Steer message" });
}

describe("SteerPanel", () => {
  it("state 1: without a live daemon it says so and offers no controls", () => {
    mount(null);
    const section = screen.getByRole("region", { name: "Steer session" });
    expect(section).toHaveTextContent("Steering needs the live daemon.");
    expect(within(section).queryByRole("button")).toBeNull();
    expect(within(section).queryByRole("textbox")).toBeNull();
  });

  it("state 2: a session that is not running gets a reason and no attach control", () => {
    mount(fakeActions(), { ...PI, running: false });
    expect(screen.getByText("The session is not running; there is nothing to steer.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Attach to steer" })).toBeNull();
    expect(screen.getByRole("button", { name: "Steering unavailable" })).toBeDisabled();
  });

  it("state 3: a non-Pi session names its adapter and offers no attach control", () => {
    mount(fakeActions(), { ...PI, adapter: "codex" });
    expect(
      screen.getByText("Steering is supported only for Pi sessions. This session runs codex."),
    ).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Attach to steer" })).toBeNull();
  });

  it("state 4: observers see a read-only note and attach on request", async () => {
    const user = userEvent.setup();
    const actions = fakeActions();
    mount(actions);
    expect(screen.getByText("Viewing is read-only until you attach.")).toBeInTheDocument();
    expect(await attachAsWriter(user)).toBeInTheDocument();
    expect(actions.attach).toHaveBeenCalledTimes(1);
  });

  it("state 5: a refused attach shows the error and stays observing", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      attach: vi.fn(async () =>
        refused(new DaemonError("steer-refused", "the session is not running", -32026)),
      ),
    });
    mount(actions);
    await user.click(screen.getByRole("button", { name: "Attach to steer" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Attaching to the session failed.");
    expect(alert).toHaveTextContent("the session is not running");
    expect(screen.getByRole("button", { name: "Attach to steer" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Steer message" })).toBeNull();
  });

  it("state 5: a claim another connection holds leaves this one observing, without a message box", async () => {
    const user = userEvent.setup();
    mount(fakeActions({ attach: vi.fn(async () => ok(claim(false))) }));
    await user.click(screen.getByRole("button", { name: "Attach to steer" }));
    expect(
      await screen.findByText("Another connection holds the steer claim for this session. Viewing is read-only."),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Attach to steer" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Steer message" })).toBeNull();
  });

  it("state 6: the writer sees the message box, byte count, disabled Send and Detach", async () => {
    const user = userEvent.setup();
    mount(fakeActions());
    await attachAsWriter(user);
    expect(screen.getByText("0 of 8192 bytes")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Send steer" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Detach" })).toBeEnabled();
    expect(screen.getByText("Pi delivers a steer after its current tool calls finish.")).toBeInTheDocument();
  });

  it("state 6: Detach returns to the observer state", async () => {
    const user = userEvent.setup();
    const actions = fakeActions();
    mount(actions);
    await attachAsWriter(user);
    await user.click(screen.getByRole("button", { name: "Detach" }));
    expect(actions.detach).toHaveBeenCalledTimes(1);
    expect(await screen.findByRole("button", { name: "Attach to steer" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Steer message" })).toBeNull();
  });

  it("state 6: Send stays disabled for empty and whitespace-only text", async () => {
    const user = userEvent.setup();
    mount(fakeActions());
    const box = await attachAsWriter(user);
    const send = screen.getByRole("button", { name: "Send steer" });
    await user.type(box, "   ");
    expect(send).toBeDisabled();
    await user.clear(box);
    await user.type(box, "go");
    expect(send).toBeEnabled();
  });

  it("state 6: counts UTF-8 bytes and disables Send over 8192 bytes", async () => {
    const user = userEvent.setup();
    mount(fakeActions());
    const box = await attachAsWriter(user);
    const send = screen.getByRole("button", { name: "Send steer" });
    fireEvent.change(box, { target: { value: "é".repeat(4096) } });
    expect(screen.getByText("8192 of 8192 bytes")).toBeInTheDocument();
    expect(send).toBeEnabled();
    fireEvent.change(box, { target: { value: "é".repeat(4097) } });
    expect(screen.getByText(/8194 of 8192 bytes/)).toBeInTheDocument();
    expect(screen.getByText(/Over the limit/)).toBeInTheDocument();
    expect(send).toBeDisabled();
  });

  it("state 7: a queued steer clears the text and says it is not a read receipt", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({ steer: vi.fn(async () => steered("queued")) });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(actions.steer).toHaveBeenCalledWith("stop");
    expect(
      await screen.findByText(
        "Pi queued the steer. It is delivered after the current tool calls; that is not a read receipt.",
      ),
    ).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Steer message" })).toHaveValue("");
  });

  it("state 7: a handled steer clears the text and says Pi handled it", async () => {
    const user = userEvent.setup();
    mount(fakeActions({ steer: vi.fn(async () => steered("handled")) }));
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(await screen.findByText("Pi handled the steer.")).toBeInTheDocument();
    expect(box).toHaveValue("");
  });

  it("state 8: a refused steer keeps the text for editing and shows the refusal", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      steer: vi.fn(async () => refused(new DaemonError("steer-refused", "Pi refused the steer: no open turn", -32026))),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Sending the steer failed.");
    expect(alert).toHaveTextContent("Pi refused the steer: no open turn");
    expect(box).toHaveValue("stop");
    expect(screen.getByRole("button", { name: "Send steer" })).toBeInTheDocument();
  });

  it("state 8: a steer-not-writer refusal drops back to the observer state and keeps the error", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      steer: vi.fn(async () =>
        refused(new DaemonError("steer-not-writer", "attach to this session before steering it", -32028)),
      ),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("attach to this session before steering it");
    expect(screen.getByRole("button", { name: "Attach to steer" })).toBeInTheDocument();
    expect(screen.queryByRole("textbox", { name: "Steer message" })).toBeNull();
  });

  it("state 9: an unconfirmed steer shows the duplicate warning, keeps the text, and never retries", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      steer: vi.fn(async () =>
        refused(
          new DaemonError(
            "steer-unconfirmed",
            "the agent did not confirm the steer; delivery is unknown",
            -32027,
          ),
        ),
      ),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(await screen.findByText("Delivery is unknown. Send again only if a duplicate is acceptable.")).toBeInTheDocument();
    expect(await screen.findByRole("alert")).toHaveTextContent("the agent did not confirm the steer; delivery is unknown");
    expect(box).toHaveValue("stop");
    await act(() => new Promise((done) => setTimeout(done, 50)));
    expect(actions.steer).toHaveBeenCalledTimes(1);
  });

  it("state 10: a daemon without the method says to update it", async () => {
    const user = userEvent.setup();
    mount(
      fakeActions({
        attach: vi.fn(async () => refused(new DaemonError("method-unavailable", "unknown method", -32601))),
      }),
    );
    await user.click(screen.getByRole("button", { name: "Attach to steer" }));
    expect(await screen.findByText("This daemon does not support steering. Update the daemon.")).toBeInTheDocument();
  });

  it("disables both buttons and the text while a steer is in flight, then clears on success", async () => {
    const user = userEvent.setup();
    let finish: (result: SteerResult<SessionSteer>) => void = () => {};
    const actions = fakeActions({
      steer: vi.fn(() => new Promise<SteerResult<SessionSteer>>((done) => (finish = done))),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(screen.getByRole("button", { name: "Send steer" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Detach" })).toBeDisabled();
    expect(box).toBeDisabled();
    await act(async () => finish(steered("handled")));
    expect(actions.steer).toHaveBeenCalledTimes(1);
    expect(await screen.findByText("Pi handled the steer.")).toBeInTheDocument();
    expect(box).toHaveValue("");
  });

  it("holds a steer: Send is busy and the status says it is sending, until the call settles", async () => {
    const user = userEvent.setup();
    let finish: (result: SteerResult<SessionSteer>) => void = () => {};
    const actions = fakeActions({
      steer: vi.fn(() => new Promise<SteerResult<SessionSteer>>((done) => (finish = done))),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(screen.getByRole("button", { name: "Send steer" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("status")).toHaveTextContent("Sending the steer…");
    await act(async () => finish(steered("handled")));
    expect(await screen.findByText("Pi handled the steer.")).toBeInTheDocument();
  });

  it("a refused steer offers Retry, and Retry sends the same text again", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      steer: vi
        .fn<(message: string) => Promise<SteerResult<SessionSteer>>>()
        .mockResolvedValueOnce(refused(new DaemonError("steer-refused", "Pi refused the steer: no open turn", -32026)))
        .mockResolvedValueOnce(steered("handled")),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Sending the steer failed.");
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Pi handled the steer.")).toBeInTheDocument();
    expect(actions.steer).toHaveBeenCalledTimes(2);
    expect(actions.steer).toHaveBeenNthCalledWith(1, "stop");
    expect(actions.steer).toHaveBeenNthCalledWith(2, "stop");
  });

  it("editing the draft after a refused steer removes its Retry", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      steer: vi.fn(async () => refused(new DaemonError("steer-refused", "Pi refused the steer: no open turn", -32026))),
    });
    mount(actions);
    const box = await attachAsWriter(user);
    await user.type(box, "stop");
    await user.click(screen.getByRole("button", { name: "Send steer" }));
    expect(await screen.findByRole("button", { name: "Retry" })).toBeInTheDocument();
    await user.type(box, "!");
    expect(screen.queryByRole("button", { name: "Retry" })).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("holds a detach: Detach is busy and the status says it is detaching, until the call settles", async () => {
    const user = userEvent.setup();
    let finish: (result: SteerResult<SessionClaim>) => void = () => {};
    const actions = fakeActions({
      detach: vi.fn(() => new Promise<SteerResult<SessionClaim>>((done) => (finish = done))),
    });
    mount(actions);
    await attachAsWriter(user);
    await user.click(screen.getByRole("button", { name: "Detach" }));
    expect(screen.getByRole("button", { name: "Detach" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("status")).toHaveTextContent("Detaching from the session…");
    await act(async () => finish(ok(claim(false))));
    expect(await screen.findByText("Detached. Viewing is read-only.")).toBeInTheDocument();
  });

  it("holds an attach: Attach is busy and the status says it is attaching, until the call settles", async () => {
    const user = userEvent.setup();
    let finish: (result: SteerResult<SessionClaim>) => void = () => {};
    const actions = fakeActions({
      attach: vi.fn(() => new Promise<SteerResult<SessionClaim>>((done) => (finish = done))),
    });
    mount(actions);
    await user.click(screen.getByRole("button", { name: "Attach to steer" }));
    expect(screen.getByRole("button", { name: "Attach to steer" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("status")).toHaveTextContent("Attaching to the session…");
    await act(async () => finish(ok(claim(true))));
    expect(await screen.findByText("Attached. You can steer this session.")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Steer message" })).toBeInTheDocument();
  });

  it("a refused attach offers Retry, and Retry attaches again", async () => {
    const user = userEvent.setup();
    const actions = fakeActions({
      attach: vi
        .fn<() => Promise<SteerResult<SessionClaim>>>()
        .mockResolvedValueOnce(refused(new DaemonError("steer-refused", "the session is not running", -32026)))
        .mockResolvedValueOnce(ok(claim(true))),
    });
    mount(actions);
    await user.click(screen.getByRole("button", { name: "Attach to steer" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Attaching to the session failed.");
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Attached. You can steer this session.")).toBeInTheDocument();
    expect(actions.attach).toHaveBeenCalledTimes(2);
  });
});
