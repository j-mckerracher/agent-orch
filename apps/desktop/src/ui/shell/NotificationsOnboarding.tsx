import { useEffect, useId, useState } from "react";
import type { DecisionNotificationSnapshot } from "../../native/decisionNotifications";
import type { Outcome } from "../action";
import { useServices } from "../services";
import { Button } from "../theme";
import { Notice } from "../widgets";
import { enableOutcome } from "../views/settings/NotificationsSection";
import "./NotificationsOnboarding.css";

/**
 * Where the card stands. Until the person answers, it shows while the host still owes the step. The host answers the
 * step as soon as it saves a turn-on or a turn-off, so after an answer the card keeps its own step: the outcome, until Close.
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
 * The first-run step that asks for notifications, above the page content. The host owes it only where macOS asks for
 * permission, so it renders nothing in the browser preview and on the other platforms.
 */
export function NotificationsOnboarding() {
  const { notifications: client } = useServices();
  const [snapshot, setSnapshot] = useState<DecisionNotificationSnapshot | null>(null);
  const [step, setStep] = useState<Step>({ kind: "ask" });
  const headingId = useId();

  useEffect(() => {
    let active = true;
    let fromEvent = false;
    let stopListening: (() => void) | undefined;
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
      );
    // An event that lands while this read is in flight is newer than the read, so the read must not replace it.
    void client.get().then(
      (initial) => {
        if (active && !fromEvent) setSnapshot(initial);
      },
      // A state that cannot be read leaves the card hidden; the Settings page reports the failure.
      () => undefined,
    );
    return () => {
      active = false;
      stopListening?.();
    };
  }, [client]);

  async function turnOn() {
    setStep({ kind: "turningOn" });
    try {
      setStep({ kind: "answered", outcome: cardOutcome(await client.set({ enabled: true, request_permission: true })) });
    } catch (error) {
      setStep({ kind: "answered", outcome: failure(error) });
    }
  }

  async function notNow() {
    // Hidden at once. Only a save that fails brings the card back, with its reason.
    setStep({ kind: "hidden" });
    try {
      await client.set({ enabled: false, request_permission: false });
    } catch (error) {
      setStep({ kind: "answered", outcome: failure(error) });
    }
  }

  const visible = step.kind === "turningOn" || step.kind === "answered" || (step.kind === "ask" && snapshot?.onboarding === true);
  if (!visible) return null;

  return (
    <section className="notifications-onboarding" aria-labelledby={headingId}>
      <h2 id={headingId}>Get alerts when a decision needs you?</h2>
      {step.kind === "answered" ? (
        <>
          {step.outcome.kind === "failed" ? (
            <Notice tone="bad" role="alert">
              {step.outcome.text}
            </Notice>
          ) : (
            <Notice tone="ok" role="status">
              {step.outcome.text}
            </Notice>
          )}
          <Button onClick={() => setStep({ kind: "hidden" })}>Close</Button>
        </>
      ) : (
        <>
          <p>
            Get a macOS notification when a decision is waiting for review, and reminders at your reminder interval (4 hours
            by default). Notifications stay off until you turn them on. Turning them on asks macOS for permission.
          </p>
          {step.kind === "turningOn" && <p role="status">Turning on…</p>}
          <div className="notifications-onboarding-actions">
            <Button variant="primary" pending={step.kind === "turningOn"} onClick={() => void turnOn()}>
              Turn on notifications
            </Button>
            {step.kind === "ask" && <Button onClick={() => void notNow()}>Not now</Button>}
          </div>
        </>
      )}
    </section>
  );
}
