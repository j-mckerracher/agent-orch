/**
 * Steer panel for one running session: attach as the single writer, send a steer, detach.
 * Pi only. The daemon decides every refusal; this panel shows them and never retries.
 */
import { useId, useRef, useState, type ReactNode } from "react";
import type { SessionClaim, SessionSteer } from "../../../daemon/api";
import { isMissingFeature, type DaemonError } from "../../../daemon/errors";
import { ErrorNotice } from "../../widgets";
import { Control, DisabledAction } from "./common";

export type SteerResult<T> = { ok: true; value: T } | { ok: false; error: DaemonError };

export interface SteerTarget {
  taskId: string;
  sessionId: string;
  adapter: string;
  running: boolean;
}

export interface SteerActions {
  attach(): Promise<SteerResult<SessionClaim>>;
  detach(): Promise<SteerResult<SessionClaim>>;
  steer(message: string): Promise<SteerResult<SessionSteer>>;
}

/** The daemon's steer message limit, in UTF-8 bytes. */
export const STEER_MAX_BYTES = 8192;

const encoder = new TextEncoder();

interface Failure {
  error: DaemonError;
  action: string;
}

export function SteerPanel({ target, actions }: { target: SteerTarget; actions: SteerActions | null }) {
  if (actions === null) {
    return (
      <SteerFrame>
        <p>Steering needs the live daemon.</p>
      </SteerFrame>
    );
  }
  return <SteerControls target={target} actions={actions} />;
}

function SteerFrame({ children }: { children: ReactNode }) {
  return (
    <section aria-label="Steer session" className="agents-controls">
      <h4>Steer session</h4>
      {children}
    </section>
  );
}

function SteerControls({ target, actions }: { target: SteerTarget; actions: SteerActions }) {
  const [writer, setWriter] = useState(false);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure | null>(null);
  const [outcome, setOutcome] = useState<SessionSteer["disposition"] | null>(null);
  const [heldElsewhere, setHeldElsewhere] = useState(false);
  // `busy` lags a render behind; this ref stops a second request starting before the first settles.
  const inFlight = useRef(false);
  const counterId = useId();

  if (!target.running) {
    return (
      <SteerFrame>
        <DisabledAction label="Steering unavailable" reason="The session is not running; there is nothing to steer." />
      </SteerFrame>
    );
  }
  if (target.adapter !== "pi") {
    return (
      <SteerFrame>
        <DisabledAction
          label="Steering unavailable"
          reason={`Steering is supported only for Pi sessions. This session runs ${target.adapter}.`}
        />
      </SteerFrame>
    );
  }

  async function run<T>(action: string, call: () => Promise<SteerResult<T>>): Promise<SteerResult<T> | null> {
    if (inFlight.current) return null;
    inFlight.current = true;
    setBusy(true);
    setFailure(null);
    setOutcome(null);
    try {
      const result = await call();
      if (!result.ok) setFailure({ error: result.error, action });
      return result;
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  const attach = async () => {
    const result = await run("Attaching to the session", () => actions.attach());
    // The daemon grants the claim only when it is free; otherwise this connection only observes.
    if (result?.ok) {
      setWriter(result.value.writer);
      setHeldElsewhere(!result.value.writer);
    }
  };

  const detach = async () => {
    const result = await run("Detaching from the session", () => actions.detach());
    if (result?.ok) {
      setWriter(false);
      setHeldElsewhere(false);
    }
  };

  const send = async () => {
    const result = await run("Sending the steer", () => actions.steer(text));
    if (result?.ok) {
      setText("");
      setOutcome(result.value.disposition);
    } else if (result?.error.kind === "steer-not-writer") {
      // The claim is gone; drop to the observer state and keep the error and the text.
      setWriter(false);
    }
  };

  const bytes = encoder.encode(text).length;
  const overLimit = bytes > STEER_MAX_BYTES;
  // The daemon reports an unconfirmed steer as its own kind: delivery may or may not have happened.
  const unknownOutcome = failure?.error.kind === "steer-unconfirmed";

  return (
    <SteerFrame>
      {writer ? (
        <>
          <textarea
            aria-label="Steer message"
            aria-describedby={counterId}
            rows={3}
            value={text}
            disabled={busy}
            onChange={(event) => setText(event.target.value)}
          />
          <p id={counterId} className="agents-reason">
            {`${bytes} of ${STEER_MAX_BYTES} bytes`}
            {overLimit && " Over the limit: shorten the message to send it."}
          </p>
          <p className="agents-reason">Pi delivers a steer after its current tool calls finish.</p>
          <Control
            label="Send steer"
            variant="primary"
            disabled={busy || text.trim() === "" || overLimit}
            reason={null}
            onClick={() => void send()}
          />
          <Control label="Detach" variant="secondary" disabled={busy} reason={null} onClick={() => void detach()} />
          {outcome === "queued" && (
            <p role="status">
              Pi queued the steer. It is delivered after the current tool calls; that is not a read receipt.
            </p>
          )}
          {outcome === "handled" && <p role="status">Pi handled the steer.</p>}
        </>
      ) : (
        <Control
          label="Attach to steer"
          variant="secondary"
          disabled={busy}
          reason="Viewing is read-only until you attach."
          onClick={() => void attach()}
        />
      )}
      {heldElsewhere && (
        <p role="status">Another connection holds the steer claim for this session. Viewing is read-only.</p>
      )}
      {failure && (
        <>
          <ErrorNotice error={failure.error} action={failure.action} />
          {isMissingFeature(failure.error) && <p role="status">This daemon does not support steering. Update the daemon.</p>}
          {unknownOutcome && (
            <p role="status">Delivery is unknown. Send again only if a duplicate is acceptable.</p>
          )}
        </>
      )}
    </SteerFrame>
  );
}
