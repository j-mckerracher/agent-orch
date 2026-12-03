import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Button } from "../../theme";
import { Dialog } from "../../Dialog";
import { usePopover } from "../../usePopover";
import type { TargetOption } from "./targets";
import "./ConversationActions.css";

export interface ConversationActionsProps {
  option: TargetOption;
  /** Live daemon. Fixture mode simulates the actions and labels them as placeholder data. */
  live: boolean;
  connected: boolean;
  /** The daemon negotiated `conversation_history`; an older daemon does not. */
  supported: boolean;
  /** A reply to this conversation is running; clearing is refused until it ends. */
  running: boolean;
  /** Another action on this conversation is in flight. */
  busy: boolean;
  /** Resolves when the clear ends; the dialog's confirm button shows pending until then. */
  onClear: () => Promise<void>;
  /** Present for project coordinators only. Resolves when the removal ends. */
  onRemove?: () => Promise<void>;
  /** A workstream conversation has no history actions: its menu holds only `children`. */
  history?: boolean;
  /** Scope, monitoring and coordinator controls, shown above the actions in the menu. */
  children?: ReactNode;
}

/**
 * Why a history action cannot run now, or null when it can. The menu shows the reason next to
 * the action, so a disabled control always says what would enable it.
 */
export function historyActionReason(
  state: Pick<ConversationActionsProps, "live" | "connected" | "supported" | "running" | "busy">,
): string | null {
  if (!state.live) return null;
  if (!state.connected) return "Offline: reconnect to the daemon to change history.";
  if (!state.supported) return "This daemon is older and cannot change history. Update the daemon to use this action.";
  if (state.running) return "A reply is still running. Wait for it to finish or cancel it first.";
  if (state.busy) return "Another action on this conversation is still running.";
  return null;
}

/**
 * The conversation header's "⋯" menu (DPES-1105): the conversation's scope, monitoring and coordinator controls
 * (`children`), "Clear history…" for every Global or project conversation, and "Remove coordinator…" for a project
 * coordinator. Each action opens a confirmation dialog that names the conversation. Escape closes the menu and
 * returns focus to its button; arrow keys move between the actions.
 */
export function ConversationActions({
  option,
  live,
  connected,
  supported,
  running,
  busy,
  onClear,
  onRemove,
  history = true,
  children,
}: ConversationActionsProps) {
  const ids = useId();
  const menuId = `${ids}-menu`;
  const reasonId = `${ids}-reason`;
  const panelRef = useRef<HTMLDivElement>(null);
  const popover = usePopover(() =>
    panelRef.current?.querySelector<HTMLElement>('[role="menuitem"], button, input, a[href]')?.focus(),
  );
  const [dialog, setDialog] = useState<"clear" | "remove" | null>(null);
  // The confirm button runs its action and keeps the dialog open, with its own spinner, until the action ends.
  const [confirming, setConfirming] = useState(false);
  const reason = historyActionReason({ live, connected, supported, running, busy });
  const confirm = async (action: () => Promise<void>) => {
    setConfirming(true);
    try {
      await action();
    } finally {
      setConfirming(false);
      setDialog(null);
    }
  };

  const choose = (action: "clear" | "remove") => {
    if (reason !== null) return;
    // Focus the trigger before the dialog opens, so the dialog returns focus to it on close.
    popover.setOpen(false);
    popover.buttonRef.current?.focus();
    setDialog(action);
  };

  const moveFocus = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
    const items = Array.from(event.currentTarget.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
    if (items.length === 0) return;
    event.preventDefault();
    const index = items.indexOf(document.activeElement as HTMLButtonElement);
    const next =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? items.length - 1
          : event.key === "ArrowDown"
            ? (index + 1) % items.length
            : (index - 1 + items.length) % items.length;
    items[next].focus();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    popover.onKeyDown(event);
    moveFocus(event);
  };

  const fixtureNote = live ? null : (
    <p>
      <strong>PLACEHOLDER DATA.</strong> Nothing is deleted. The placeholder transcript is hidden for this session only.
    </p>
  );

  return (
    <>
      <div ref={popover.rootRef} className="ws-actions" onKeyDown={onKeyDown} onBlur={popover.onBlur}>
        <button
          ref={popover.buttonRef}
          type="button"
          className="ws-actions-trigger"
          aria-haspopup="menu"
          aria-expanded={popover.open}
          aria-controls={menuId}
          aria-label={`Conversation actions for ${option.label}`}
          onClick={() => popover.setOpen((value) => !value)}
        >
          <span aria-hidden="true">⋯</span>
        </button>
        <div ref={panelRef} id={menuId} className="ws-actions-menu ws-actions-panel" hidden={!popover.open}>
          {children}
          {history && (
            <div role="menu" aria-label={`Actions for ${option.label}`} className="ws-actions-list">
              <button
                type="button"
                role="menuitem"
                className="ws-actions-item"
                aria-disabled={reason !== null || undefined}
                aria-describedby={reason !== null ? reasonId : undefined}
                onClick={() => choose("clear")}
              >
                Clear history…
              </button>
              {option.target.kind === "project" && onRemove && (
                <button
                  type="button"
                  role="menuitem"
                  className="ws-actions-item"
                  aria-disabled={reason !== null || undefined}
                  aria-describedby={reason !== null ? reasonId : undefined}
                  onClick={() => choose("remove")}
                >
                  Remove coordinator…
                </button>
              )}
              {reason !== null && (
                <p id={reasonId} className="ws-actions-reason">
                  {reason}
                </p>
              )}
            </div>
          )}
        </div>
      </div>

      {dialog === "clear" && (
        <Dialog
          title={`Clear history for ${option.label}?`}
          onClose={() => {
            if (!confirming) setDialog(null);
          }}
          footer={
            <>
              <Button variant="secondary" disabled={confirming} onClick={() => setDialog(null)}>
                Cancel
              </Button>
              <Button variant="danger" pending={confirming} onClick={() => void confirm(onClear)}>
                Clear history permanently
              </Button>
            </>
          }
        >
          <p>
            This permanently deletes every message and reply in this conversation. It cannot be undone.
          </p>
          <p>Other conversations, the repository and its tasks are not changed. Drafts you have not sent are kept.</p>
          {fixtureNote}
        </Dialog>
      )}

      {dialog === "remove" && onRemove && (
        <Dialog
          title={`Remove ${option.label}?`}
          onClose={() => {
            if (!confirming) setDialog(null);
          }}
          footer={
            <>
              <Button variant="secondary" disabled={confirming} onClick={() => setDialog(null)}>
                Cancel
              </Button>
              <Button variant="danger" pending={confirming} onClick={() => void confirm(onRemove)}>
                Remove coordinator permanently
              </Button>
            </>
          }
        >
          <p>
            This permanently deletes every message and reply in its conversation. It cannot be undone. The coordinator
            leaves the conversation targets.
          </p>
          <p>
            The repository, its tasks, the coordinator&apos;s scope sentence and the repository&apos;s preferences and learnings are
            kept. A removed coordinator cannot be added back.
          </p>
          {fixtureNote}
        </Dialog>
      )}
    </>
  );
}
