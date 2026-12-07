/** The composer shared by the workspace and the task window: pinned input, round send button, Enter to send. */
import {
  useEffect,
  useId,
  useRef,
  useState,
  type ClipboardEvent,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
} from "react";
import type { SkillSummary } from "../../daemon/types";
import { Button } from "../theme";
import { attachmentFilesFrom, formatBytes, type PendingAttachment } from "./pendingAttachments";
import "./chat.css";

export const COMPOSER_DEFAULT_ROWS = 3;
export const COMPOSER_MIN_HEIGHT = 60;
export const COMPOSER_MAX_HEIGHT = 400;
export const COMPOSER_RESIZE_STEP = 20;
export const COMPOSER_RESIZE_STEP_LARGE = 60;

type ComposerHeight = number | null;

const MAX_SKILL_SUGGESTIONS = 8;

/** The skills whose names start with what follows a leading `/`, while the draft is only that one word. */
function skillSuggestions(draft: string, skills: readonly SkillSummary[] | undefined): readonly SkillSummary[] {
  const typed = /^\/(\S*)$/.exec(draft)?.[1].toLowerCase();
  if (typed === undefined || !skills) return [];
  return skills.filter((skill) => skill.name.toLowerCase().startsWith(typed)).slice(0, MAX_SKILL_SUGGESTIONS);
}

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
  /** A steer is in flight: its button shows pending. */
  steering?: boolean;
  /** A picked file is still being read: the attach button shows pending. */
  attaching?: boolean;
  /** Messages queued behind the active turn, oldest-to-newest. */
  queued?: ReadonlyArray<{ id: string; text: string }>;
  /** A new non-null value moves focus into the box with the caret at the end. Ordinary renders never move focus. */
  focusToken?: string | null;
  /** Skills a draft that starts with `/` is completed from: Tab takes the highlighted one, Up/Down move, Esc closes. */
  skills?: readonly SkillSummary[];
  /** Attachments staged for the next message: image thumbnails, and a chip with the name and size for each file. Shown whenever any are staged, so a draft keeps its Remove buttons when adding is no longer offered. */
  attachments?: readonly PendingAttachment[];
  /** Gets files of any type from the attach button or a paste. Without it there is no attachment UI and paste is untouched. */
  onAddAttachments?: (files: File[]) => void;
  onRemoveAttachment?: (id: string) => void;
  /** Whether the staged attachments are locked: their removal waits until the send that carries them settles. */
  attachmentsLocked?: boolean;
  /** Outcome of the last add or send, such as a refused file. Announced politely. */
  attachmentNotice?: string | null;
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
  steering = false,
  attaching = false,
  queued,
  focusToken,
  skills,
  attachments,
  onAddAttachments,
  onRemoveAttachment,
  attachmentsLocked = false,
  attachmentNotice,
}: ChatComposerProps) {
  const blockedId = useId();
  const textareaId = useId();
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const attachInput = useRef<HTMLInputElement | null>(null);
  const [height, setHeight] = useState<ComposerHeight>(null);
  const drag = useRef<{ startY: number; startHeight: number } | null>(null);
  const cursorIndex = useRef<number | null>(null);
  const savedDraft = useRef("");
  const describedBy = blocked ? blockedId : undefined;
  const skillListId = useId();
  // The highlight belongs to the draft it was moved on, so any other draft starts at the first skill.
  const [skillPick, setSkillPick] = useState({ draft: "", index: 0 });
  // The draft Esc closed the suggestions at, or a recalled message. Typing opens them again.
  const [skillsClosedAt, setSkillsClosedAt] = useState<string | null>(null);
  // A disabled box takes no input, so nothing may change its text through a suggestion either.
  const suggestions = disabled || skillsClosedAt === value ? [] : skillSuggestions(value, skills);
  const pickedIndex = skillPick.draft === value ? Math.min(skillPick.index, suggestions.length - 1) : 0;
  const picked = suggestions[pickedIndex];
  const completeSkill = (name: string) => {
    cursorIndex.current = null;
    onChange(`/${name} `);
  };
  // A recalled message is not being typed, so Up and Down keep walking history through it.
  const recall = (text: string) => {
    setSkillsClosedAt(text);
    onChange(text);
  };

  // Keyed on the token alone, so a re-render with the same token keeps the caret where the person left it.
  useEffect(() => {
    const box = textareaRef.current;
    if (!box || !focusToken) return;
    box.focus();
    box.setSelectionRange(box.value.length, box.value.length);
  }, [focusToken]);

  const maxComposerHeight = () =>
    Math.min(COMPOSER_MAX_HEIGHT, Math.max(COMPOSER_MIN_HEIGHT, Math.round(window.innerHeight * 0.5)));
  const clampHeight = (next: number) => Math.max(COMPOSER_MIN_HEIGHT, Math.min(maxComposerHeight(), Math.round(next)));
  // Measure the rendered height so the first drag or key nudge starts from the CSS default 3-row box.
  const measureHeight = () => {
    const rendered = textareaRef.current?.getBoundingClientRect().height ?? 0;
    return rendered > 0 ? rendered : (height ?? COMPOSER_MIN_HEIGHT);
  };

  const onResizePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    drag.current = { startY: event.clientY, startHeight: measureHeight() };
    event.currentTarget.setPointerCapture?.(event.pointerId);
    event.preventDefault();
  };

  const onResizePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return;
    setHeight(clampHeight(drag.current.startHeight - (event.clientY - drag.current.startY)));
  };

  const endResizeDrag = (event: PointerEvent<HTMLDivElement>) => {
    drag.current = null;
    if (event.currentTarget.hasPointerCapture?.(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
  };

  const onResizeKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? COMPOSER_RESIZE_STEP_LARGE : COMPOSER_RESIZE_STEP;
    switch (event.key) {
      case "ArrowUp":
        setHeight(clampHeight(measureHeight() + step));
        break;
      case "ArrowDown":
        setHeight(clampHeight(measureHeight() - step));
        break;
      case "Home":
        setHeight(COMPOSER_MIN_HEIGHT);
        break;
      case "End":
        setHeight(maxComposerHeight());
        break;
      case "Enter":
        setHeight(null);
        break;
      default:
        return;
    }
    event.preventDefault();
  };
  // Enter sends (or queues while running). Shift+Enter keeps the default newline; Ctrl/Cmd+Enter also sends; Ctrl/Cmd+Shift+Enter
  // steers while running. Up/Down cycles sent history when the caret is on the first/last line, restoring the live draft on return.
  // Esc interrupts a running turn. Enter that confirms an IME composition is left to the IME. A send that is not allowed does nothing,
  // and the newline is still suppressed, so Enter never adds a line the user did not ask for.
  const onKeyDown = (event: KeyboardEvent<HTMLTextAreaElement>) => {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;

    if (picked && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
      switch (event.key) {
        case "Tab":
          event.preventDefault();
          completeSkill(picked.name);
          return;
        case "ArrowDown":
        case "ArrowUp":
          event.preventDefault();
          setSkillPick({ draft: value, index: (pickedIndex + (event.key === "ArrowDown" ? 1 : -1) + suggestions.length) % suggestions.length });
          return;
        case "Escape":
          event.preventDefault();
          setSkillsClosedAt(value);
          return;
      }
    }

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
      recall(history[cursorIndex.current]);
      return;
    }

    if (event.key === "ArrowDown" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
      if (cursorIndex.current === null || !history) return;
      const el = event.currentTarget;
      if (el.selectionStart !== el.selectionEnd || value.slice(el.selectionEnd).includes("\n")) return;
      event.preventDefault();
      if (cursorIndex.current < history.length - 1) {
        cursorIndex.current += 1;
        recall(history[cursorIndex.current]);
      } else {
        cursorIndex.current = null;
        recall(savedDraft.current);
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

  // WebKit submits the composer form on Enter from a focused select, and that submit sends the draft. Cancelling the
  // keydown keeps Enter with the control; buttons keep their own Enter, which is a click.
  const onControlsKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "Enter") return;
    if (event.target instanceof HTMLSelectElement || event.target instanceof HTMLInputElement) event.preventDefault();
  };

  // Files are staged here, of any type. Text on the same clipboard still pastes, so nothing copied is dropped.
  const onPaste = (event: ClipboardEvent<HTMLTextAreaElement>) => {
    if (!onAddAttachments) return;
    const files = attachmentFilesFrom(event.clipboardData);
    if (files.length === 0) return;
    onAddAttachments(files);
    if (event.clipboardData.getData("text/plain") === "") event.preventDefault();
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
      <div
        className="ws-composer-resize"
        role="separator"
        aria-orientation="horizontal"
        aria-label="Resize message input"
        aria-controls={textareaId}
        aria-valuemin={COMPOSER_MIN_HEIGHT}
        aria-valuemax={COMPOSER_MAX_HEIGHT}
        aria-valuenow={height ?? COMPOSER_MIN_HEIGHT}
        tabIndex={0}
        onPointerDown={onResizePointerDown}
        onPointerMove={onResizePointerMove}
        onPointerUp={endResizeDrag}
        onPointerCancel={endResizeDrag}
        onKeyDown={onResizeKeyDown}
        onDoubleClick={() => setHeight(null)}
      />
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
      {attachments && attachments.length > 0 && (
        <ul className="ws-composer-attachments" aria-label="Attached files and images">
          {attachments.map((attachment) =>
            attachment.previewUrl === undefined ? (
              <li key={attachment.id} className="ws-composer-file">
                <span className="ws-composer-file-name">{attachment.name}</span>
                <span className="ws-small">{formatBytes(attachment.byteSize)}</span>
                <button
                  type="button"
                  className="ws-composer-file-remove"
                  aria-label={`Remove ${attachment.name}`}
                  disabled={attachmentsLocked}
                  onClick={() => onRemoveAttachment?.(attachment.id)}
                >
                  ×
                </button>
              </li>
            ) : (
              <li key={attachment.id} className="ws-composer-image">
                <img src={attachment.previewUrl} alt={attachment.name} />
                <button
                  type="button"
                  className="ws-composer-image-remove"
                  aria-label={`Remove ${attachment.name}`}
                  disabled={attachmentsLocked}
                  onClick={() => onRemoveAttachment?.(attachment.id)}
                >
                  ×
                </button>
              </li>
            ),
          )}
        </ul>
      )}
      {onAddAttachments && (
        <p className="ws-small" aria-live="polite">
          {attachmentNotice}
        </p>
      )}
      {picked && (
        <ul id={skillListId} className="ws-skill-list" role="listbox" aria-label="Skills">
          {suggestions.map((skill, index) => (
            <li
              key={skill.name}
              id={`${skillListId}-${index}`}
              role="option"
              aria-selected={index === pickedIndex}
              className="ws-skill-option"
              // The press is kept from taking focus off the text box; the click completes, so assistive tools can too.
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => completeSkill(skill.name)}
            >
              <span className="ws-skill-name">/{skill.name}</span>
              {skill.description && <span className="ws-skill-description">{skill.description}</span>}
            </li>
          ))}
        </ul>
      )}
      <textarea
        id={textareaId}
        ref={textareaRef}
        aria-label={label}
        rows={COMPOSER_DEFAULT_ROWS}
        style={height !== null ? { height: `${height}px` } : undefined}
        value={value}
        placeholder={placeholder}
        disabled={disabled}
        aria-describedby={describedBy}
        aria-autocomplete={skills ? "list" : undefined}
        aria-controls={picked ? skillListId : undefined}
        aria-activedescendant={picked ? `${skillListId}-${pickedIndex}` : undefined}
        onChange={(event) => {
          cursorIndex.current = null;
          setSkillsClosedAt(null);
          onChange(event.target.value);
        }}
        onKeyDown={onKeyDown}
        onPaste={onPaste}
      />
      <div className="ws-composer-row" onKeyDown={onControlsKeyDown}>
        {controls}
        <div className="ws-composer-actions">
          {onAddAttachments && (
            <Button
              type="button"
              variant="quiet"
              className="ws-attach"
              aria-label="Attach files"
              title="Attach files or images"
              disabled={disabled}
              pending={attaching}
              onClick={() => attachInput.current?.click()}
            >
              Attach
            </Button>
          )}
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
              pending={steering}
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
            pending={busy}
            disabled={!canSend}
            aria-label={sendLabel}
            title={running ? "Queue message (Enter)" : undefined}
            aria-describedby={describedBy}
          >
            ↑
          </Button>
        </div>
      </div>
      {onAddAttachments && (
        <input
          ref={attachInput}
          type="file"
          hidden
          multiple
          disabled={disabled}
          onChange={(event) => {
            const picked = event.target.files ? Array.from(event.target.files) : [];
            // Clearing the value lets the same file be picked again.
            event.target.value = "";
            if (picked.length > 0) onAddAttachments?.(picked);
          }}
        />
      )}
      {notes}
      {blocked && (
        <p id={blockedId} className="ws-small ws-blocked">
          Sending is disabled. {blocked}
        </p>
      )}
    </form>
  );
}
