import { useEffect, useId, useRef, useState } from "react";
import {
  decisionNotificationsClient,
  type DecisionNoticeAction,
  type DecisionNotificationSnapshot,
  type DecisionNotificationsClient,
  type NotificationPermission,
} from "../../../native/decisionNotifications";
import { ActionStatus, useAction, type Action, type Outcome } from "../../action";
import { Button } from "../../theme";

const INTERVALS = [60, 120, 240] as const;
/** Reminders for an unanswered decision start at 4 hours and repeat every 4 hours (owner decision 72334). */
const DEFAULT_INTERVAL = 240;
/** How long "Defer reminders" postpones them. */
const DEFER_MINUTES = 60;
type IntervalChoice = "off" | "60" | "120" | "240" | "custom";

function choiceFor(interval: number | null): IntervalChoice {
  if (interval === null) return "off";
  if (interval === 60) return "60";
  if (interval === 120) return "120";
  if (interval === 240) return "240";
  return "custom";
}

const RANGE_TEXT = "Enter a whole number from 5 to 1440 minutes.";
/** The Enable outcome when macOS blocks notifications. The explanation is given once, in the section, not here. */
const BLOCKED_TEXT = "Notifications are blocked for MCAO.";

/** The OS permission, worded as the section shows it. */
const PERMISSION_LABEL: Record<NotificationPermission, string> = {
  granted: "granted",
  denied: "denied",
  prompt: "not asked yet",
  unknown: "not reported by this computer",
  unavailable: "unavailable",
};

/** The first part of the status line. Enabled alone is not enough: macOS may block alerts, or may not have allowed them yet. */
function stateText(snapshot: DecisionNotificationSnapshot): string {
  if (snapshot.permission === "unavailable") return "Notifications: unavailable";
  if (!snapshot.enabled) return "Notifications: disabled";
  if (snapshot.permission === "denied") return "Notifications: enabled, but blocked by macOS";
  if (snapshot.permission === "prompt") return "Notifications: enabled, but macOS has not allowed them yet";
  return "Notifications: enabled";
}

function every(minutes: number): string {
  if (minutes % 60 !== 0) return `every ${minutes} minutes`;
  const hours = minutes / 60;
  return hours === 1 ? "every hour" : `every ${hours} hours`;
}
const describe = (minutes: number | null) => (minutes === null ? "off" : every(minutes));

/** The interval the form holds, null for Off, or undefined when the custom value is not 5–1440 whole minutes. */
function draftOf(choice: IntervalChoice, custom: string): number | null | undefined {
  if (choice === "off") return null;
  if (choice !== "custom") return Number(choice);
  const minutes = Number(custom);
  return Number.isInteger(minutes) && minutes >= 5 && minutes <= 1440 ? minutes : undefined;
}

/** What a finished Enable says. The host answers with the permission it actually got. The main window's card uses the same words. */
export function enableOutcome(next: DecisionNotificationSnapshot): Outcome {
  // Turned off while the system was answering: the Enable that started it ends without enabling anything.
  if (!next.enabled) return { kind: "saved", text: "Turning on was cancelled. Notifications stay off." };
  if (next.enabled && (next.permission === "granted" || next.permission === "unknown")) return { kind: "saved", text: "Notifications enabled." };
  if (next.permission === "denied") return { kind: "failed", text: BLOCKED_TEXT };
  if (next.permission === "unavailable") return { kind: "failed", text: "Notifications are not available on this computer." };
  return { kind: "failed", text: "The system has not allowed notifications yet. Answer its prompt, then try again." };
}

/** What a finished Disable says. A later choice to turn notifications on can overtake it, and then the setting is on. */
function disableOutcome(next: DecisionNotificationSnapshot): Outcome {
  if (next.enabled) return { kind: "saved", text: "Notifications stay on. A later choice to turn them on took effect." };
  return { kind: "saved", text: "Notifications disabled. Your reminder interval is kept." };
}

export function NotificationsSection({ client = decisionNotificationsClient }: { client?: DecisionNotificationsClient }) {
  const [snapshot, setSnapshot] = useState<DecisionNotificationSnapshot | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [tried, setTried] = useState(false);
  const [reminder, setReminder] = useState<"acknowledge" | "defer">("acknowledge");
  const [switching, setSwitching] = useState<"enable" | "disable">("enable");
  const [liveUpdatesUnavailable, setLiveUpdatesUnavailable] = useState(false);
  const [reading, setReading] = useState(false);
  const interval = useAction();
  const permission = useAction();
  const disabling = useAction();
  const reminders = useAction();
  // An Enable waiting for the system prompt does not lock the rest of the section: the person may take as long as
  // they like to answer, and Disable, the interval and the reminder actions stay usable meanwhile.
  const busy = interval.pending || disabling.pending || reminders.pending;
  const customRef = useRef<HTMLInputElement>(null);
  const hintId = useId();
  const [choice, setChoice] = useState<IntervalChoice>(String(DEFAULT_INTERVAL) as IntervalChoice);
  const [customInterval, setCustomInterval] = useState(String(DEFAULT_INTERVAL));
  const revision = useRef(0);
  /** Orders the reads of the host's state, so a read that a newer read overtakes does not apply. */
  const reads = useRef(0);
  const lifecycle = useRef(0);
  const draftInterval = useRef<number | null | undefined>(undefined);
  /** The toggle the person pressed, until its request completes and focus has settled. */
  const pressedToggle = useRef<"enable" | "disable" | null>(null);
  const controlsRef = useRef<HTMLDivElement>(null);
  /** Counts the toggle presses, so a toggle that a later press superseded can clear its own outcome. */
  const pressCount = useRef(0);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    lifecycle.current += 1;
    setSnapshot(null);
    setReading(true);
    setLiveUpdatesUnavailable(false);
    const onSnapshot = (next: DecisionNotificationSnapshot) => {
      if (!active) return;
      revision.current += 1;
      setSnapshot(next);
      setLoadError(null);
    };
    const onListenError = () => {
      if (!active) return;
      revision.current += 1;
      setSnapshot(null);
      setLoadError("Notification status updates are unavailable.");
    };

    // A failed subscription only costs live updates; the controls still work from get().
    void client
      .listen(onSnapshot, onListenError)
      .then(
        (stop) => {
          if (active) unlisten = stop;
          else stop();
        },
        () => {
          if (active) setLiveUpdatesUnavailable(true);
        },
      )
      .then(() => {
        if (!active) return;
        const requestRevision = ++revision.current;
        return client
          .get()
          .then((initial) => {
            if (active && revision.current === requestRevision) {
              setSnapshot(initial);
              setLoadError(null);
            }
          })
          .catch(() => {
            if (active && revision.current === requestRevision) {
              setSnapshot(null);
              setLoadError("Notification state could not be loaded.");
            }
          })
          .finally(() => {
            if (active) setReading(false);
          });
      });

    return () => {
      active = false;
      revision.current += 1;
      lifecycle.current += 1;
      unlisten?.();
    };
  }, [client, attempt]);

  useEffect(() => {
    if (!snapshot || draftInterval.current === snapshot.reminder_interval_minutes) return;
    draftInterval.current = snapshot.reminder_interval_minutes;
    setChoice(choiceFor(snapshot.reminder_interval_minutes));
    if (snapshot.reminder_interval_minutes !== null) setCustomInterval(String(snapshot.reminder_interval_minutes));
  }, [snapshot]);

  /** Shows the host's state, unless an answer or an event has landed, or a newer read has begun, since this read began. */
  async function readBack(operationLifecycle: number) {
    const read = ++reads.current;
    const seen = revision.current;
    const current = await client.get().catch(() => null);
    if (current && lifecycle.current === operationLifecycle && reads.current === read && revision.current === seen) {
      setSnapshot(current);
      setLoadError(null);
    }
  }

  /** Sends one command and keeps its snapshot unless a newer one arrived or the section was reset meanwhile. */
  async function send(command: () => Promise<DecisionNotificationSnapshot>) {
    const requestRevision = ++revision.current;
    const operationLifecycle = lifecycle.current;
    let next: DecisionNotificationSnapshot;
    try {
      next = await command();
    } catch (error) {
      // A failed command can still have saved its change, as an Enable does before its OS prompt fails.
      if (lifecycle.current === operationLifecycle) await readBack(operationLifecycle);
      throw error;
    }
    if (lifecycle.current === operationLifecycle && revision.current === requestRevision) {
      // Reads that began before this answer must not replace it.
      revision.current += 1;
      setSnapshot(next);
      setLoadError(null);
    } else if (lifecycle.current === operationLifecycle) {
      // A newer answer has come since, so this one is not shown. The host's state is read instead, so a change this
      // answer carried is not lost when live updates are unavailable. Nothing newer may have arrived meanwhile.
      await readBack(operationLifecycle);
    }
    return next;
  }

  const draft = draftOf(choice, customInterval);
  const invalid = draft === undefined;
  const saved = snapshot?.reminder_interval_minutes ?? null;

  function saveInterval() {
    if (!snapshot || busy) return;
    setTried(true);
    if (draft === undefined) {
      customRef.current?.focus();
      return;
    }
    void interval.run("Saving…", async () => {
      if (draft === saved) return { kind: "saved", text: `Already set to ${describe(draft)}.` };
      await send(() => client.set({ enabled: null, reminder_interval_minutes: draft, request_permission: false }));
      return { kind: "saved", text: draft === null ? "Saved. Reminders are off." : `Saved. Reminders repeat ${every(draft)}.` };
    });
  }

  /** One turn-on or turn-off. Retry runs it again, so a retried Enable or Disable is a fresh request with fresh intent. */
  async function runToggle(enable: boolean): Promise<Outcome> {
    pressedToggle.current = enable ? "enable" : "disable";
    // Only the chosen toggle's confirmation stands: the other one's, and any Retry it offered, go away now.
    (enable ? disabling : permission).clear();
    if (enable) setSwitching("enable");
    const next = await send(() =>
      client.set({ enabled: enable, request_permission: enable }),
    );
    if (!enable) setSwitching("disable");
    return enable ? enableOutcome(next) : disableOutcome(next);
  }

  function toggle(enable: boolean) {
    if (!snapshot || busy) return;
    startToggle(enable);
  }

  /** A press, or the Retry of one, starts a turn-on or turn-off. */
  function startToggle(enable: boolean) {
    const press = ++pressCount.current;
    const action = enable ? permission : disabling;
    void action.run(enable ? "Enabling…" : "Disabling…", () => runToggle(enable)).then(() => {
      // A toggle that a later press superseded must not leave its outcome or its Retry beside the newer result.
      if (press !== pressCount.current) action.clear();
    });
  }

  // Retry starts its toggle the same way a press does, so a retried toggle that a later press supersedes is cleared too.
  const enableStatus = { ...permission, retry: () => startToggle(true) };
  const disableStatus = { ...disabling, retry: () => startToggle(false) };

  // A toggle that completes can unmount the button that was pressed, since the other toggle takes its place. Focus
  // then falls to the body, so it moves to the remaining toggle. Focus that moved elsewhere is left alone.
  useEffect(() => {
    const pressed = pressedToggle.current;
    if (pressed === null || (pressed === "enable" ? permission.pending : disabling.pending)) return;
    pressedToggle.current = null;
    const controls = controlsRef.current;
    const focus = document.activeElement;
    const focusLost = !focus || focus === document.body || !focus.isConnected;
    if (!controls || !focusLost || controls.querySelector(`[data-toggle="${pressed}"]`)) return;
    controls.querySelector<HTMLButtonElement>(`[data-toggle="${pressed === "enable" ? "disable" : "enable"}"]`)?.focus();
  }, [permission.pending, disabling.pending, snapshot]);

  function notice(action: DecisionNoticeAction) {
    if (!snapshot || busy) return;
    setReminder(action.action);
    const defer = action.action === "defer";
    void reminders.run(defer ? "Deferring…" : "Acknowledging…", async () => {
      await send(() => client.notice(action));
      return { kind: "saved", text: defer ? `Reminders deferred for ${DEFER_MINUTES} minutes.` : "Reminders silenced for the decisions pending now." };
    });
  }

  /** Every button but the one that is running is disabled; the running one shows its own spinner. */
  const locked = (own: Action, active = true) => busy && !(own.pending && active);

  const unavailable = snapshot?.permission === "unavailable";
  const retryPermission = snapshot?.permission === "denied";
  const permitted = snapshot?.permission === "granted" || snapshot?.permission === "unknown";

  const enableButton = (
    <Button
      onClick={() => toggle(true)}
      data-toggle="enable"
      pending={permission.pending}
      disabled={locked(permission)}
    >
      {retryPermission ? "Retry permission" : "Enable notifications"}
    </Button>
  );
  const disableButton = (
    <Button
      onClick={() => toggle(false)}
      data-toggle="disable"
      pending={disabling.pending}
      disabled={locked(disabling)}
    >
      Disable notifications
    </Button>
  );

  // Both toggles sit in one container, so a running toggle keeps its element while permission changes mid-request.
  const enableShown = permission.pending || (!unavailable && (!snapshot?.enabled || !permitted));
  // While an Enable waits, Disable is offered whatever the last status says, so it can end that wait.
  const disableShown = disabling.pending || snapshot?.enabled === true || (permission.pending && switching === "enable");

  return (
    <section className="settings-section settings-notifications" aria-label="Decision notifications">
      <h3>Decision notifications</h3>
      {loadError && (
        <>
          <p role="alert">Notifications: unknown · Permission: unknown · Decisions needing attention: unknown. {loadError}</p>
          <Button pending={reading} onClick={() => setAttempt((count) => count + 1)}>Retry</Button>
        </>
      )}
      {!snapshot && !loadError && <p role="status">Loading notification status… Decisions needing attention: unknown.</p>}
      {snapshot && (
        <>
          <p role="status">
            {stateText(snapshot)} · Permission: {PERMISSION_LABEL[snapshot.permission]} · Decisions needing attention: {snapshot.pending_count ?? "unknown"}
          </p>
          {liveUpdatesUnavailable && <p>Live status updates are unavailable; reopen Settings to refresh.</p>}
          {snapshot.error &&<p role={unavailable ? undefined : "alert"}>{snapshot.error}</p>}
          {snapshot.reminder_paused_reason && <p role="alert">{snapshot.reminder_paused_reason}</p>}
          {unavailable && <p>Reminders cannot be changed while notifications are unavailable. Reopen Settings to check again.</p>}
          {retryPermission && !permission.pending && <p>No alerts or reminders appear while macOS blocks them. Allow them in System Settings → Notifications → MCAO, then choose Retry permission.</p>}
          {snapshot.enabled && snapshot.permission === "prompt" && !permission.pending && <p>No alert appears until macOS allows notifications. Choose Enable notifications to ask macOS again.</p>}
          <div ref={controlsRef} className="settings-notification-controls">
            {!unavailable && (
              <>
              <label>
                Reminder interval
                <select
                  value={choice}
                  disabled={busy}
                  onChange={(event) => {
                    const value = event.currentTarget.value;
                    if (value === "off" || value === "60" || value === "120" || value === "240" || value === "custom") {
                      setChoice(value);
                      interval.clear();
                    }
                  }}
                >
                  <option value="off">Off</option>
                  {INTERVALS.map((minutes) => <option key={minutes} value={minutes}>{minutes} minutes</option>)}
                  <option value="custom">Custom</option>
                </select>
              </label>
              {choice === "custom" && (
                <div className="settings-notification-field">
                  <label>
                    Custom reminder interval (5–1440 minutes)
                    <input
                      ref={customRef}
                      type="number"
                      min={5}
                      max={1440}
                      step={1}
                      value={customInterval}
                      disabled={busy}
                      aria-invalid={invalid}
                      aria-describedby={hintId}
                      onChange={(event) => {
                        setCustomInterval(event.target.value);
                        setTried(false);
                        interval.clear();
                      }}
                    />
                  </label>
                  {/* Outside the label, so the field's name stays "Custom reminder interval (5–1440 minutes)". */}
                  <small id={hintId} role={invalid && tried ? "alert" : undefined} className={invalid ? "settings-error" : "settings-hint"}>
                    {RANGE_TEXT}
                  </small>
                </div>
              )}
              <Button onClick={saveInterval} pending={interval.pending} disabled={locked(interval)}>
                Save reminder interval
              </Button>
              </>
            )}
            {enableShown && enableButton}
            {disableShown && disableButton}
          </div>
          {!unavailable && (
            <p className="settings-hint">{invalid || draft !== saved ? `Not saved yet. Saved: ${describe(saved)}.` : `Saved: ${describe(saved)}.`}</p>
          )}
          {/* Outside the conditionals above: a live snapshot that hides a control must not take its result with it. */}
          <ActionStatus action={interval} />
          <ActionStatus action={enableStatus} />
          <ActionStatus action={disableStatus} />
          {!unavailable && snapshot.pending_count !== null && snapshot.pending_count > 0 && (
            <div className="settings-notification-controls" role="group" aria-label="Local reminder actions">
              <Button onClick={() => notice({ action: "acknowledge" })} pending={reminders.pending && reminder === "acknowledge"} disabled={locked(reminders, reminder === "acknowledge")}>
                Acknowledge reminders
              </Button>
              <Button onClick={() => notice({ action: "defer", minutes: DEFER_MINUTES })} pending={reminders.pending && reminder === "defer"} disabled={locked(reminders, reminder === "defer")}>
                Defer reminders {DEFER_MINUTES} minutes
              </Button>
              <span>Local only: decisions stay pending and nothing is approved or rejected.</span>
            </div>
          )}
          <ActionStatus action={reminders} />
        </>
      )}
    </section>
  );
}
