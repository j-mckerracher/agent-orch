import { useEffect, useRef, useState } from "react";
import type { DecisionNotificationSnapshot } from "../../native/decisionNotifications";
import type { Outcome } from "../action";
import { Dialog } from "../Dialog";
import { useServices } from "../services";
import { Button } from "../theme";
import { Notice } from "../widgets";
import { enableOutcome } from "../views/settings/NotificationsSection";

/**
 * `ask` while the host still owes the step. A turn-on keeps the dialog up while its request is pending, then shows the
 * outcome until Close. `hidden` is this session's close (Not now, Close, or Escape); the host still owes the step, so
 * the next launch shows the card again.
 */
type Step = { kind: "ask" } | { kind: "turningOn" } | { kind: "answered"; outcome: Outcome } | { kind: "hidden" };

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

  // After an answer, focus moves to Close: the Turn on button that held focus has just been replaced.
  useEffect(() => {
    if (step.kind === "answered") closeSlot.current?.querySelector("button")?.focus();
  }, [step.kind]);

  async function turnOn() {
    setStep({ kind: "turningOn" });
    try {
      setStep({ kind: "answered", outcome: cardOutcome(await client.set({ enabled: true, request_permission: true })) });
    } catch (error) {
      setStep({ kind: "answered", outcome: failure(error) });
    }
  }

  async function notNow() {
    // Hidden at once. The host's state is read before anything is written: this card can hold a stale snapshot (its
    // subscription may have failed), and a stale snapshot must not switch off a turn-on made in Settings. A read or a
    // write that fails brings the card back with its reason.
    setStep({ kind: "hidden" });
    try {
      const current = await client.get();
      if (current.enabled || !current.onboarding) return;
      await client.set({ enabled: false, request_permission: false });
    } catch (error) {
      setStep({ kind: "answered", outcome: failure(error) });
    }
  }

  const visible = step.kind === "turningOn" || step.kind === "answered" || (step.kind === "ask" && snapshot?.onboarding === true);
  if (!visible) return null;

  const outcome = step.kind === "answered" ? step.outcome : null;
  // The dialog's close path (Escape). A turn-on still in flight keeps the card up until its answer.
  return (
    <Dialog
      title="Get alerts when a decision needs you?"
      onClose={() => setStep((current) => (current.kind === "turningOn" ? current : { kind: "hidden" }))}
      footer={
        outcome ? (
          <span ref={closeSlot}>
            <Button onClick={() => setStep({ kind: "hidden" })}>Close</Button>
          </span>
        ) : (
          <>
            {step.kind === "ask" && <Button onClick={() => void notNow()}>Not now</Button>}
            <Button variant="primary" pending={step.kind === "turningOn"} onClick={() => void turnOn()}>
              Turn on notifications
            </Button>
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
          {step.kind === "turningOn" && <p role="status">Turning on…</p>}
        </>
      )}
    </Dialog>
  );
}
