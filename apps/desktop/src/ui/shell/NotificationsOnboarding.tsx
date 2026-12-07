import { useEffect, useRef, useState } from "react";
import type { DecisionNotificationSnapshot } from "../../native/decisionNotifications";
import type { Outcome } from "../action";
import { Dialog } from "../Dialog";
import { useServices } from "../services";
import { Button } from "../theme";
import { Notice } from "../widgets";
import { enableOutcome } from "../views/settings/NotificationsSection";

/**
 * `ask` while the host still owes the step. A turn-on keeps the dialog up while its request is pending, then shows its
 * outcome until Close. A Not now keeps it up while its save is pending, and hides once the save succeeds. `hidden` is
 * this session's close: Not now, Close, or Escape, at any step. A dismissal does not cancel a request already sent; its
 * answer is simply not shown. The next launch shows the card again while the host still owes the step.
 */
type Step =
  | { kind: "ask" }
  | { kind: "turningOn" }
  | { kind: "dismissing" }
  | { kind: "answered"; outcome: Outcome; retry: "turnOn" | "notNow" | null }
  | { kind: "hidden" };

function failure(error: unknown): Outcome {
  return { kind: "failed", text: error instanceof Error && error.message ? error.message : "That did not work. Try again." };
}

/** The card is the only place a first-run person reads a blocked answer, so it names the way out. */
function cardOutcome(next: DecisionNotificationSnapshot): Outcome {
  if (next.enabled && next.permission === "denied") {
    return { kind: "failed", text: "Notifications are blocked for MCAO. Allow them in System Settings → Notifications → MCAO, then choose Retry permission in Settings." };
  }
  return enableOutcome(next);
}

/**
 * The first-run step that asks for notifications, as a modal dialog. The host owes it only where macOS asks for
 * permission, so the browser preview and the other platforms show nothing. The shell mounts it at its root, outside the
 * page's `<main>`, so a route change never remounts it and a pending answer survives navigation.
 */
export function NotificationsOnboarding() {
  const { notifications: client } = useServices();
  const [snapshot, setSnapshot] = useState<DecisionNotificationSnapshot | null>(null);
  const [step, setStep] = useState<Step>({ kind: "ask" });
  const closeSlot = useRef<HTMLSpanElement>(null);
  const notNowSlot = useRef<HTMLSpanElement>(null);
  const turnOnSlot = useRef<HTMLSpanElement>(null);

  useEffect(() => {
    let active = true;
    let fromEvent = false;
    let stopListening: (() => void) | undefined;
    // Subscribe first, then read. A change made between the two arrives as an event, and an event that lands during the
    // read is newer than it, so the read never replaces an event.
    void client
      .listen(
        (next) => {
          if (!active) return;
          fromEvent = true;
          setSnapshot(next);
        },
        () => undefined,
      )
      .then(
        (stop) => {
          if (active) stopListening = stop;
          else stop();
        },
        // Without live updates the card still reads the host's state once.
        () => undefined,
      )
      .then(() => {
        if (!active) return;
        return client.get().then(
          (initial) => {
            if (active && !fromEvent) setSnapshot(initial);
          },
          // A state that cannot be read leaves the card hidden; the Settings page reports the failure.
          () => undefined,
        );
      });
    return () => {
      active = false;
      stopListening?.();
    };
  }, [client]);

  // A step change can replace the button that held focus, and focus left on the page would stop Escape reaching the
  // dialog. Focus goes to what now answers the person: Close after an answer (Retry comes before it), else the pending
  // button.
  useEffect(() => {
    if (step.kind === "answered") closeSlot.current?.querySelector<HTMLButtonElement>("button:last-child")?.focus();
    if (step.kind === "turningOn") turnOnSlot.current?.querySelector<HTMLButtonElement>("button")?.focus();
    if (step.kind === "dismissing") notNowSlot.current?.querySelector<HTMLButtonElement>("button")?.focus();
  }, [step.kind]);

  async function turnOn() {
    setStep({ kind: "turningOn" });
    const result = await client.set({ enabled: true, request_permission: true }).then(cardOutcome, failure);
    // An Escape while the request was pending has hidden the dialog. The answer is then not shown, and the card stays hidden.
    setStep((current) =>
      current.kind === "hidden"
        ? current
        : { kind: "answered", outcome: result, retry: result.kind === "failed" ? "turnOn" : null },
    );
  }

  async function notNow() {
    // The card stays up while the save runs. The host answers the first-run question and keeps its saved on or off state,
    // so this cannot overwrite a choice made in Settings. A failed save brings the card back, with its reason and Retry.
    setStep({ kind: "dismissing" });
    try {
      await client.set({ enabled: null, request_permission: false, answer_first_run: true });
      setStep({ kind: "hidden" });
    } catch (error) {
      // An Escape while the save was pending has hidden the card, and then its failure is not shown.
      setStep((current) =>
        current.kind === "hidden" ? current : { kind: "answered", outcome: failure(error), retry: "notNow" },
      );
    }
  }

  const visible =
    step.kind === "turningOn" ||
    step.kind === "dismissing" ||
    step.kind === "answered" ||
    (step.kind === "ask" && snapshot?.onboarding === true);
  if (!visible) return null;

  const outcome = step.kind === "answered" ? step.outcome : null;
  const retry = step.kind === "answered" ? step.retry : null;
  // The line keeps its height while idle, so the footer does not move when a request starts.
  const statusText = step.kind === "turningOn" ? "Turning on…" : step.kind === "dismissing" ? "Saving…" : "\u00a0";
  return (
    <Dialog
      title="Get alerts when a decision needs you?"
      onClose={() => setStep({ kind: "hidden" })}
      footer={
        outcome ? (
          <span ref={closeSlot}>
            {retry && <Button onClick={() => void (retry === "notNow" ? notNow() : turnOn())}>Retry</Button>}
            <Button onClick={() => setStep({ kind: "hidden" })}>Close</Button>
          </span>
        ) : (
          <>
            {(step.kind === "ask" || step.kind === "dismissing") && (
              <span ref={notNowSlot}>
                <Button pending={step.kind === "dismissing"} onClick={() => void notNow()}>
                  Not now
                </Button>
              </span>
            )}
            <span ref={turnOnSlot}>
              <Button
                variant="primary"
                disabled={step.kind === "dismissing"}
                pending={step.kind === "turningOn"}
                onClick={() => void turnOn()}
              >
                Turn on notifications
              </Button>
            </span>
          </>
        )
      }
    >
      {outcome ? (
        outcome.kind === "failed" ? (
          <Notice tone="bad" role="alert">
            {outcome.text}
          </Notice>
        ) : (
          <Notice tone="ok" role="status">
            {outcome.text}
          </Notice>
        )
      ) : (
        <>
          <p>
            Get a macOS notification when a decision is waiting for review, and reminders at your reminder interval (4 hours
            by default). Notifications stay off until you turn them on. Turning them on asks macOS for permission.
          </p>
          <p role="status">{statusText}</p>
        </>
      )}
    </Dialog>
  );
}
