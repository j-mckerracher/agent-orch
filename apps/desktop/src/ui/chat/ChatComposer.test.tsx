import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import {
  ChatComposer,
  COMPOSER_DEFAULT_ROWS,
  COMPOSER_MAX_HEIGHT,
  COMPOSER_MIN_HEIGHT,
  COMPOSER_RESIZE_STEP,
  COMPOSER_RESIZE_STEP_LARGE,
  type ChatComposerProps,
} from "./ChatComposer";

function Harness(props: Partial<ChatComposerProps> & { initial?: string }) {
  const [value, setValue] = useState(props.initial ?? "");
  return (
    <ChatComposer
      label="Message"
      sendLabel="Send"
      value={value}
      onChange={setValue}
      onSend={props.onSend ?? vi.fn()}
      canSend={props.canSend ?? value.trim() !== ""}
      blocked={props.blocked ?? null}
      {...props}
    />
  );
}

describe("ChatComposer", () => {
  it("cycles Up/Down through history and restores live draft", async () => {
    const user = userEvent.setup();
    render(<Harness history={["first", "second", "third"]} initial="working draft" />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    box.focus();
    box.setSelectionRange(0, 0);

    await user.keyboard("{ArrowUp}");
    expect(box.value).toBe("third");

    await user.keyboard("{ArrowUp}");
    expect(box.value).toBe("second");

    await user.keyboard("{ArrowUp}");
    expect(box.value).toBe("first");

    await user.keyboard("{ArrowUp}");
    expect(box.value).toBe("first");

    box.setSelectionRange(box.value.length, box.value.length);
    await user.keyboard("{ArrowDown}");
    expect(box.value).toBe("second");

    box.setSelectionRange(box.value.length, box.value.length);
    await user.keyboard("{ArrowDown}");
    expect(box.value).toBe("third");

    box.setSelectionRange(box.value.length, box.value.length);
    await user.keyboard("{ArrowDown}");
    expect(box.value).toBe("working draft");
  });

  it("supports 100-message history list cleanly", async () => {
    const history = Array.from({ length: 100 }, (_, i) => `item-${i + 1}`);
    const user = userEvent.setup();
    render(<Harness history={history} />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    box.focus();
    box.setSelectionRange(0, 0);

    await user.keyboard("{ArrowUp}");
    expect(box.value).toBe("item-100");

    for (let i = 0; i < 99; i++) {
      box.setSelectionRange(0, 0);
      await user.keyboard("{ArrowUp}");
    }
    expect(box.value).toBe("item-1");
  });

  it("only recalls on ArrowUp when caret is on first line and ArrowDown when caret is on last line", () => {
    render(<Harness history={["older", "line1\nline2"]} initial={"draft1\ndraft2"} />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    box.focus();

    box.setSelectionRange(box.value.length, box.value.length);
    fireEvent.keyDown(box, { key: "ArrowUp" });
    expect(box.value).toBe("draft1\ndraft2");

    box.setSelectionRange(0, 0);
    fireEvent.keyDown(box, { key: "ArrowUp" });
    expect(box.value).toBe("line1\nline2");

    box.setSelectionRange(2, 2);
    fireEvent.keyDown(box, { key: "ArrowDown" });
    expect(box.value).toBe("line1\nline2");

    box.setSelectionRange(box.value.length, box.value.length);
    fireEvent.keyDown(box, { key: "ArrowDown" });
    expect(box.value).toBe("draft1\ndraft2");
  });

  it("queues on Enter, steers on button or Ctrl/Cmd+Shift+Enter, and interrupts on Stop or Esc when running", async () => {
    const user = userEvent.setup();
    const onSend = vi.fn();
    const onSteer = vi.fn();
    const onInterrupt = vi.fn();
    render(
      <Harness
        running
        initial="follow up"
        onSend={onSend}
        onSteer={onSteer}
        onInterrupt={onInterrupt}
        queued={[{ id: "q-1", text: "pending one" }]}
      />,
    );

    expect(screen.getByLabelText("Queued messages")).toHaveTextContent("Queued (1)");
    expect(screen.getByText("pending one")).toBeInTheDocument();

    const box = screen.getByRole("textbox", { name: "Message" });
    box.focus();

    fireEvent.keyDown(box, { key: "Enter" });
    expect(onSend).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(box, { key: "Enter", ctrlKey: true, shiftKey: true });
    expect(onSteer).toHaveBeenCalledTimes(1);

    fireEvent.keyDown(box, { key: "Enter", metaKey: true, shiftKey: true });
    expect(onSteer).toHaveBeenCalledTimes(2);

    await user.click(screen.getByRole("button", { name: "Steer" }));
    expect(onSteer).toHaveBeenCalledTimes(3);

    fireEvent.keyDown(box, { key: "Escape" });
    expect(onInterrupt).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: "Interrupt turn" }));
    expect(onInterrupt).toHaveBeenCalledTimes(2);
  });

  it("defaults to 3 rows with no inline height", () => {
    render(<Harness />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    expect(box.rows).toBe(COMPOSER_DEFAULT_ROWS);
    expect(box.style.height).toBe("");
  });

  it("resizes via separator keyboard shortcuts and resets on Enter", () => {
    render(<Harness />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    const handle = screen.getByRole("separator", { name: "Resize message input" });
    const expectedMax = Math.min(COMPOSER_MAX_HEIGHT, Math.max(COMPOSER_MIN_HEIGHT, Math.round(window.innerHeight * 0.5)));

    fireEvent.keyDown(handle, { key: "ArrowUp" });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT + COMPOSER_RESIZE_STEP}px`);

    fireEvent.keyDown(handle, { key: "ArrowUp", shiftKey: true });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT + COMPOSER_RESIZE_STEP + COMPOSER_RESIZE_STEP_LARGE}px`);

    fireEvent.keyDown(handle, { key: "ArrowDown" });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT + COMPOSER_RESIZE_STEP_LARGE}px`);

    fireEvent.keyDown(handle, { key: "Home" });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT}px`);

    fireEvent.keyDown(handle, { key: "End" });
    expect(box.style.height).toBe(`${expectedMax}px`);

    fireEvent.keyDown(handle, { key: "Enter" });
    expect(box.style.height).toBe("");
  });

  it("resizes via pointer drag and resets on double-click", () => {
    render(<Harness />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    const handle = screen.getByRole("separator", { name: "Resize message input" });

    fireEvent.pointerDown(handle, { button: 0, clientY: 300, pointerId: 1 });
    fireEvent.pointerMove(handle, { clientY: 200, pointerId: 1 });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT + 100}px`);

    fireEvent.pointerMove(handle, { clientY: 260, pointerId: 1 });
    expect(box.style.height).toBe(`${COMPOSER_MIN_HEIGHT + 40}px`);

    fireEvent.pointerUp(handle, { pointerId: 1 });
    fireEvent.doubleClick(handle);
    expect(box.style.height).toBe("");
  });

  it("moves focus into the box with the caret at the end when the focus token changes", () => {
    const draft = "About your approval card: ";
    const { rerender } = render(<Harness initial={draft} />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    expect(box).not.toHaveFocus();

    rerender(<Harness initial={draft} focusToken="proposal-1" />);

    expect(box).toHaveFocus();
    expect(box.selectionStart).toBe(draft.length);
    expect(box.selectionEnd).toBe(draft.length);
  });

  it("keeps the caret where the person left it when a render repeats the same focus token", () => {
    const { rerender } = render(<Harness initial="draft text" focusToken="proposal-1" />);
    const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
    box.setSelectionRange(2, 2);

    rerender(<Harness initial="draft text" focusToken="proposal-1" />);

    expect(box.selectionStart).toBe(2);
  });
});
