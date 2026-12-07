import { useState } from "react";
import { fireEvent, render, screen, within } from "@testing-library/react";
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

  it("holds Send pending while a send is in flight, and keeps its glyph", () => {
    render(<Harness initial="hello" canSend={false} busy attachments={[]} />);
    const send = screen.getByRole("button", { name: "Send" });
    expect(send).toHaveAttribute("aria-busy", "true");
    expect(send).toHaveTextContent("↑");
  });

  it("holds Steer pending while a steer is in flight", () => {
    render(<Harness initial="hello" running onSteer={vi.fn()} steering attachments={[]} />);
    expect(screen.getByRole("button", { name: "Steer" })).toHaveAttribute("aria-busy", "true");
  });

  it("holds Attach pending while a picked file is read", () => {
    render(<Harness onAddAttachments={vi.fn()} attaching attachments={[]} />);
    expect(screen.getByRole("button", { name: "Attach files" })).toHaveAttribute("aria-busy", "true");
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

  it("hands pasted files to onAddAttachments and leaves text paste alone", () => {
    const onAddAttachments = vi.fn();
    render(<Harness onAddAttachments={onAddAttachments} />);
    const box = screen.getByRole("textbox", { name: "Message" });
    const image = new File(["abc"], "shot.png", { type: "image/png" });
    const board = new File(["{}"], "board.json", { type: "" });

    // fireEvent returns false when the paste handler called preventDefault.
    const filePaste = {
      clipboardData: {
        files: [image, board],
        items: [
          { kind: "file", getAsFile: () => image },
          { kind: "file", getAsFile: () => board },
        ],
        getData: () => "",
      },
    };
    expect(fireEvent.paste(box, filePaste)).toBe(false);
    expect(onAddAttachments).toHaveBeenCalledWith([image, board]);

    const textPaste = { clipboardData: { files: [], items: [{ kind: "string", getAsFile: () => null }] } };
    expect(fireEvent.paste(box, textPaste)).toBe(true);
    expect(onAddAttachments).toHaveBeenCalledTimes(1);
  });

  it("keeps the text of a paste that also carries a file", () => {
    const onAddAttachments = vi.fn();
    render(<Harness onAddAttachments={onAddAttachments} />);
    const box = screen.getByRole("textbox", { name: "Message" });
    const image = new File(["abc"], "shot.png", { type: "image/png" });
    const clipboardData = {
      files: [image],
      items: [{ kind: "file", getAsFile: () => image }],
      getData: (type: string) => (type === "text/plain" ? "caption" : ""),
    };

    // Text on the clipboard is left to the browser, so the paste is not prevented.
    expect(fireEvent.paste(box, { clipboardData })).toBe(true);
    expect(onAddAttachments).toHaveBeenCalledWith([image]);
  });

  it("opens the file picker from the attach button and passes any chosen file on", async () => {
    const user = userEvent.setup();
    const onAddAttachments = vi.fn();
    const { container } = render(<Harness onAddAttachments={onAddAttachments} />);
    const input = container.querySelector('input[type="file"]') as HTMLInputElement;
    // Any file type is accepted, so the picker carries no type filter.
    expect(input).not.toHaveAttribute("accept");
    expect(input).toHaveAttribute("multiple");
    const openPicker = vi.spyOn(input, "click").mockImplementation(() => {});

    await user.click(screen.getByRole("button", { name: "Attach files" }));
    expect(openPicker).toHaveBeenCalledTimes(1);

    const board = new File(["{}"], "board.json", { type: "" });
    fireEvent.change(input, { target: { files: [board] } });
    expect(onAddAttachments).toHaveBeenCalledWith([board]);
  });

  it("renders no attachment controls and leaves paste alone without onAddAttachments", () => {
    const { container } = render(<Harness />);
    const box = screen.getByRole("textbox", { name: "Message" });
    const image = new File(["abc"], "shot.png", { type: "image/png" });

    expect(screen.queryByRole("button", { name: "Attach files" })).not.toBeInTheDocument();
    expect(container.querySelector('input[type="file"]')).toBeNull();
    const imagePaste = { clipboardData: { files: [image], items: [{ kind: "file", getAsFile: () => image }] } };
    expect(fireEvent.paste(box, imagePaste)).toBe(true);
  });

  it("keeps staged attachments listed and removable when adding is not offered", async () => {
    const user = userEvent.setup();
    const onRemoveAttachment = vi.fn();
    render(
      <Harness
        attachments={[
          { id: "img-1", kind: "image", name: "shot.png", mimeType: "image/png", byteSize: 3, previewUrl: "data:image/png;base64,YWJj", base64: "YWJj" },
        ]}
        onRemoveAttachment={onRemoveAttachment}
      />,
    );

    expect(screen.queryByRole("button", { name: "Attach files" })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Remove shot.png" }));
    expect(onRemoveAttachment).toHaveBeenCalledWith("img-1");
  });

  it("lists attached images and files and removes one by its id", async () => {
    const user = userEvent.setup();
    const onRemoveAttachment = vi.fn();
    render(
      <Harness
        attachments={[
          {
            id: "img-1",
            kind: "image",
            name: "shot.png",
            mimeType: "image/png",
            byteSize: 3,
            previewUrl: "data:image/png;base64,YWJj",
            base64: "YWJj",
          },
          { id: "file-1", kind: "file", name: "board.json", mimeType: "", byteSize: 622 * 1024, base64: "e30=" },
        ]}
        onAddAttachments={vi.fn()}
        onRemoveAttachment={onRemoveAttachment}
      />,
    );

    const list = screen.getByRole("list", { name: "Attached files and images" });
    expect(within(list).getByRole("img", { name: "shot.png" })).toHaveAttribute("src", "data:image/png;base64,YWJj");
    expect(within(list).getByText("board.json")).toBeInTheDocument();
    expect(within(list).getByText("622 KB")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Remove shot.png" }));
    expect(onRemoveAttachment).toHaveBeenCalledWith("img-1");
    await user.click(screen.getByRole("button", { name: "Remove board.json" }));
    expect(onRemoveAttachment).toHaveBeenCalledWith("file-1");
  });

  it("announces the attachment notice in a polite live region", () => {
    const notice = '"big.png" was not added: it is over 4 MB.';
    render(<Harness onAddAttachments={vi.fn()} attachmentNotice={notice} />);

    expect(screen.getByText(notice)).toHaveAttribute("aria-live", "polite");
  });

  it("cancels Enter on a select in the controls row and leaves a button's Enter to its click", () => {
    render(
      <Harness
        initial="keep this"
        controls={
          <>
            <select aria-label="Model">
              <option>a</option>
              <option>b</option>
            </select>
            <button type="button">Chip</button>
          </>
        }
      />,
    );
    // WebKit submits the composer form on Enter from a focused select unless that keydown is cancelled.
    expect(fireEvent.keyDown(screen.getByRole("combobox", { name: "Model" }), { key: "Enter" })).toBe(false);
    expect(fireEvent.keyDown(screen.getByRole("button", { name: "Chip" }), { key: "Enter" })).toBe(true);
  });

  describe("skill completion", () => {
    const skills = [
      { name: "shell", description: "Run a shell step." },
      { name: "ship", description: "Ship it." },
      { name: "review", description: "" },
    ];
    const shown = () =>
      screen.queryByRole("listbox", { name: "Skills" })
        ? within(screen.getByRole("listbox", { name: "Skills" }))
            .getAllByRole("option")
            .map((option) => [option.querySelector(".ws-skill-name")?.textContent, option.getAttribute("aria-selected")])
        : [];

    it("offers matching skills for a leading slash word and completes the highlighted one with Tab", async () => {
      const user = userEvent.setup();
      render(<Harness skills={skills} history={["older message"]} />);
      const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;

      await user.type(box, "/SH");
      expect(shown()).toEqual([
        ["/shell", "true"],
        ["/ship", "false"],
      ]);

      await user.keyboard("{ArrowDown}");
      expect(shown()).toEqual([
        ["/shell", "false"],
        ["/ship", "true"],
      ]);
      await user.keyboard("{ArrowDown}");
      expect(shown()[0]).toEqual(["/shell", "true"]);
      await user.keyboard("{ArrowUp}");
      expect(shown()[1]).toEqual(["/ship", "true"]);

      await user.keyboard("{Tab}");
      expect(box.value).toBe("/ship ");
      expect(box).toHaveFocus();
      expect(shown()).toEqual([]);

      await user.type(box, "the fix");
      expect(box.value).toBe("/ship the fix");
    });

    it("offers no skills while the box is disabled", () => {
      render(<Harness skills={skills} initial="/sh" disabled />);
      expect(shown()).toEqual([]);
    });

    it("completes a skill picked with the mouse", async () => {
      const user = userEvent.setup();
      render(<Harness skills={skills} />);
      const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;

      await user.type(box, "/");
      expect(shown().map(([name]) => name)).toEqual(["/shell", "/ship", "/review"]);
      await user.click(screen.getByRole("option", { name: /\/review/ }));
      expect(box.value).toBe("/review ");
    });

    it("offers nothing past the first word or mid-message, and Esc closes the list until the draft changes", async () => {
      const user = userEvent.setup();
      const onInterrupt = vi.fn();
      render(<Harness skills={skills} running onInterrupt={onInterrupt} />);
      const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;

      await user.type(box, "see /sh");
      expect(shown()).toEqual([]);
      await user.clear(box);
      await user.type(box, "/zz");
      expect(shown()).toEqual([]);

      await user.clear(box);
      await user.type(box, "/sh");
      await user.keyboard("{Escape}");
      expect(shown()).toEqual([]);
      expect(onInterrupt).not.toHaveBeenCalled();
      await user.keyboard("{Tab}");
      expect(box.value).toBe("/sh");
      expect(box).not.toHaveFocus();

      box.focus();
      await user.type(box, "i");
      expect(shown()).toEqual([["/ship", "true"]]);
    });

    it("walks history through a recalled skill message without opening the list", async () => {
      const user = userEvent.setup();
      render(<Harness skills={skills} history={["first", "/ship"]} initial="draft" />);
      const box = screen.getByRole("textbox", { name: "Message" }) as HTMLTextAreaElement;
      box.focus();
      box.setSelectionRange(0, 0);

      await user.keyboard("{ArrowUp}");
      expect(box.value).toBe("/ship");
      expect(shown()).toEqual([]);
      await user.keyboard("{ArrowUp}");
      expect(box.value).toBe("first");
      box.setSelectionRange(box.value.length, box.value.length);
      await user.keyboard("{ArrowDown}{ArrowDown}");
      expect(box.value).toBe("draft");
    });
  });
});
