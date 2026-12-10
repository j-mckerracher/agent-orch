import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";
import { Button } from "../../theme";
import { Dialog } from "../../Dialog";
import { usePopover } from "../../usePopover";
import { ActionStatus } from "../../action";
import { useLastingAction } from "../../lastingAction";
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
  /** Resolves with the result's words once the clear ends; the dialog stays open until then. */
  onClear: () => Promise<string>;
  /** Only Global has a history to clear; a workstream conversation has no history actions. */
  history?: boolean;
  /** Scope and monitoring controls, shown above the actions in the menu. */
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
 * The conversation header's "⋯" menu (DPES-1105): the conversation's scope and monitoring controls (`children`) and
 * "Clear history…" for Global. The action opens a confirmation dialog that names the conversation. Escape closes the
 * menu and returns focus to its button; arrow keys move between the actions.
 */
export function ConversationActions({
  option,
  live,
  connected,
  supported,
  running,
  busy,
  onClear,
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
  const [clearing, setClearing] = useState(false);
  // A clear is destructive, so its result stays beside the menu after the dialog closes (lasting, not timed).
  const clearAction = useLastingAction();
  const reason = historyActionReason({ live, connected, supported, running, busy });
  const confirm = async () => {
    await clearAction.run("Clearing…", async () => ({ kind: "saved", text: await onClear() }));
    setClearing(false);
  };

  const chooseClear = () => {
    if (reason !== null) return;
    // Focus the trigger before the dialog opens, so the dialog returns focus to it on close.
    popover.setOpen(false);
    popover.buttonRef.current?.focus();
    setClearing(true);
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
                onClick={chooseClear}
              >
                Clear history…
              </button>
              {reason !== null && (
                <p id={reasonId} className="ws-actions-reason">
                  {reason}
                </p>
              )}
            </div>
          )}
        </div>
        {history && clearAction.state.phase !== "idle" && <ActionStatus action={clearAction} />}
      </div>

      {clearing && (
        <Dialog
          title={`Clear history for ${option.label}?`}
          onClose={() => {
            if (!clearAction.pending) setClearing(false);
          }}
          footer={
            <>
              <Button variant="secondary" disabled={clearAction.pending} onClick={() => setClearing(false)}>
                Cancel
              </Button>
              <Button variant="danger" data-dialog-default pending={clearAction.pending} onClick={() => void confirm()}>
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
    </>
  );
}
