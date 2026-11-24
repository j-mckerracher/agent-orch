/** The composer shared by the workspace and the task window: pinned input, round send button, Enter to send. */
import { useId, useRef, type KeyboardEvent, type ReactNode } from "react";
import { Button } from "../theme";
import "./chat.css";

export interface ChatComposerProps {
  /** Accessible name of the form and the text box. */
  label: string;
  sendLabel: string;
  value: string;
  onChange: (value: string) => void;
  /** Runs from the send button and from Enter, and only while `canSend`. */
  onSend: () => void;
  canSend: boolean;
  busy?: boolean;
  placeholder?: string;
  /** Turns the text box off too. The workspace leaves it on, so a draft can be typed while sending is blocked. */
  disabled?: boolean;
  /** Why sending is off. Shown under the box and read as its description. */
  blocked: string | null;
  /** Controls left of the send button. */
  controls?: ReactNode;
  /** Notes between the control row and the blocked reason. */
  notes?: ReactNode;
  /** Per-target sent message history, oldest-to-newest (DPES-1133). */
  history?: readonly string[];
  /** Agent is mid-turn: Enter queues, Esc interrupts, Steer/Stop controls appear. */
  running?: boolean;
  /** Explicit mid-turn steer (Steer button or Ctrl/Cmd+Shift+Enter). */
  onSteer?: () => void;
  /** Graceful mid-turn interrupt (Stop button or Esc). */
  onInterrupt?: () => void;
  interrupting?: boolean;
  /** Messages queued behind the active turn, oldest-to-newest. */
  queued?: ReadonlyArray<{ id: string; text: string }>;
}

export function ChatComposer({
  label,
  sendLabel,
  value,
  onChange,
  onSend,
  canSend,
  busy = false,
  placeholder,
  disabled,
  blocked,
  controls,
  notes,
  history,
  running = false,
  onSteer,
  onInterrupt,
  interrupting = false,
  queued,
}: ChatComposerProps) {
  const blockedId = useId();
  const cursorIndex = useRef<number | null>(null);
  const savedDraft = useRef("");
  const describedBy = blocked ? blockedId : undefined;
  // Enter sends (or queues while running). Shift+Enter keeps the default newline; Ctrl/Cmd+Enter also sends; Ctrl/Cmd+Shift+Enter
  // steers while running. Up/Down cycles sent history when the caret is on the first/last line, restoring the live draft on return.
  // Esc interrupts a running turn. Enter that confirms an IME composition is left to the IME. A send that is not allowed does nothing,
  // and the newline is still suppressed, so Enter never adds a line the user did not ask for.
  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;

    if (event.key === "Escape") {
      if (running && onInterrupt) {
        event.preventDefault();
        onInterrupt();
      }
      return;
    }

    if (event.key === "ArrowUp" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
      if (!history || history.length === 0) return;
      const el = event.currentTarget;
      if (el.selectionStart !== el.selectionEnd || value.slice(0, el.selectionStart).includes("\n")) return;
      event.preventDefault();
      if (cursorIndex.current === null) {
        savedDraft.current = value;
        cursorIndex.current = history.length - 1;
      } else if (cursorIndex.current > 0) {
        cursorIndex.current -= 1;
      }
      onChange(history[cursorIndex.current]);
      return;
    }

    if (event.key === "ArrowDown" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
      if (cursorIndex.current === null || !history) return;
      const el = event.currentTarget;
      if (el.selectionStart !== el.selectionEnd || value.slice(el.selectionEnd).includes("\n")) return;
      event.preventDefault();
      if (cursorIndex.current < history.length - 1) {
        cursorIndex.current += 1;
        onChange(history[cursorIndex.current]);
      } else {
        cursorIndex.current = null;
        onChange(savedDraft.current);
      }
      return;
    }

    if (event.key !== "Enter") return;
    if (event.shiftKey && (event.ctrlKey || event.metaKey)) {
      if (running && onSteer) {
        event.preventDefault();
        if (canSend) {
          cursorIndex.current = null;
          onSteer();
        }
      }
      return;
    }
    if (event.shiftKey && !event.ctrlKey && !event.metaKey) return;
    event.preventDefault();
    if (canSend) {
      cursorIndex.current = null;
      onSend();
    }
  };

  return (
    <form
      className="ws-composer"
      aria-label={label}
      onSubmit={(event) => {
        event.preventDefault();
        if (canSend) {
          cursorIndex.current = null;
          onSend();
        }
      }}
    >
      {queued && queued.length > 0 && (
        <div className="ws-queued-list" aria-label="Queued messages">
          <span className="ws-queued-label">Queued ({queued.length})</span>
          <ul className="ws-queued-items">
            {queued.map((item) => (
              <li key={item.id} className="ws-queued-item">
                {item.text}
              </li>
            ))}
          </ul>
        </div>
      )}
      <textarea
        aria-label={label}
        rows={1}
        value={value}
        placeholder={placeholder}
        disabled={disabled}
        aria-describedby={describedBy}
        onChange={(event) => {
          cursorIndex.current = null;
          onChange(event.target.value);
        }}
        onKeyDown={onKeyDown}
      />
      <div className="ws-composer-row">
        {controls}
        <div className="ws-composer-actions">
          {running && onInterrupt && (
            <Button
              type="button"
              variant="quiet"
              className="ws-stop"
              aria-label="Interrupt turn"
              title="Interrupt turn (Esc)"
              pending={interrupting}
              onClick={onInterrupt}
            >
              Stop
            </Button>
          )}
          {running && onSteer && (
            <Button
              type="button"
              variant="quiet"
              className="ws-steer"
              disabled={!canSend}
              title="Steer active turn (Ctrl/Cmd+Shift+Enter)"
              onClick={() => {
                cursorIndex.current = null;
                onSteer();
              }}
            >
              Steer
            </Button>
          )}
          <Button
            type="submit"
            variant="primary"
            className="ws-send"
            disabled={!canSend}
            aria-label={sendLabel}
            title={running ? "Queue message (Enter)" : undefined}
            aria-describedby={describedBy}
          >
            {busy ? "…" : "↑"}
          </Button>
        </div>
      </div>
      {notes}
      {blocked && (
        <p id={blockedId} className="ws-small ws-blocked">
          Sending is disabled. {blocked}
        </p>
      )}
    </form>
  );
}
