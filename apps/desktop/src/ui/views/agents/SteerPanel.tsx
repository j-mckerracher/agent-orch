/**
 * Steer panel for one running session: attach as the single writer, send a steer, detach.
 * Pi only. The daemon decides every refusal; this panel shows it and offers Retry for the same call.
 */
import { useId, useState, type ReactNode } from "react";
import type { SessionClaim, SessionSteer } from "../../../daemon/api";
import { isMissingFeature, presentError, type DaemonError } from "../../../daemon/errors";
import { ActionStatus, useAction, type Outcome } from "../../action";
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

/** The steer control a status line belongs to. */
type SteerControl = "attach" | "detach" | "send";

/** A refused call for the status line: its reason, next step and the daemon's own detail, as ErrorNotice shows them. */
function refused(label: string, error: DaemonError): Outcome {
  const { reason, nextStep } = presentError(error);
  const detail = `${error.kind}${error.code !== null ? ` ${error.code}` : ""}: ${error.message}`;
  return error.committed
    ? { kind: "committed", text: `${label}: ${reason} ${nextStep} (${detail})` }
    : { kind: "failed", text: `${label} failed. ${reason} ${nextStep} (${detail})` };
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
  const [control, setControl] = useState<SteerControl | null>(null);
  // The last refusal, so the notes below can name it. Cleared when the next call starts.
  const [refusal, setRefusal] = useState<DaemonError | null>(null);
  // One call runs at a time, so one status line serves all three controls. It sits below them and outside the writer
  // and observer branches, so a refused steer that drops the claim keeps its error on screen.
  const action = useAction();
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

  const start = (which: SteerControl, label: string, call: () => Promise<Outcome>) => {
    setControl(which);
    void action.run(label, async () => {
      setRefusal(null);
      return call();
    });
  };
  // Keeps a refusal for the notes below and returns it as the status line's Outcome.
  const refuse = (label: string, error: DaemonError): Outcome => {
    setRefusal(error);
    return refused(label, error);
  };

  const attach = () =>
    start("attach", "Attaching to the session…", async (): Promise<Outcome> => {
      const result = await actions.attach();
      if (!result.ok) return refuse("Attaching to the session", result.error);
      // The daemon grants the claim only when it is free; otherwise this connection only observes.
      setWriter(result.value.writer);
      return result.value.writer
        ? { kind: "saved", text: "Attached. You can steer this session." }
        : { kind: "committed", text: "Another connection holds the steer claim for this session. Viewing is read-only." };
    });

  const detach = () =>
    start("detach", "Detaching from the session…", async (): Promise<Outcome> => {
      const result = await actions.detach();
      if (!result.ok) return refuse("Detaching from the session", result.error);
      setWriter(false);
      return { kind: "saved", text: "Detached. Viewing is read-only." };
    });

  const send = () =>
    start("send", "Sending the steer…", async (): Promise<Outcome> => {
      const result = await actions.steer(text);
      if (!result.ok) {
        // A lost claim drops to the observer state; the error and the text stay on screen.
        if (result.error.kind === "steer-not-writer") setWriter(false);
        return refuse("Sending the steer", result.error);
      }
      setText("");
      return result.value.disposition === "queued"
        ? { kind: "saved", text: "Pi queued the steer. It is delivered after the current tool calls; that is not a read receipt." }
        : { kind: "saved", text: "Pi handled the steer." };
    });

  const busy = action.pending;
  const bytes = encoder.encode(text).length;
  const overLimit = bytes > STEER_MAX_BYTES;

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
            onChange={(event) => {
              setText(event.target.value);
              // Editing the draft ends a refusal, so its Retry never sends the text it replaced.
              action.clear();
            }}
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
            pending={busy && control === "send"}
            reason={null}
            onClick={() => void send()}
          />
          <Control
            label="Detach"
            variant="secondary"
            disabled={busy}
            pending={busy && control === "detach"}
            reason={null}
            onClick={() => void detach()}
          />
        </>
      ) : (
        <Control
          label="Attach to steer"
          variant="secondary"
          disabled={busy}
          pending={busy && control === "attach"}
          reason="Viewing is read-only until you attach."
          onClick={() => void attach()}
        />
      )}
      <ActionStatus action={action} />
      {refusal !== null && isMissingFeature(refusal) && (
        <p role="status">This daemon does not support steering. Update the daemon.</p>
      )}
      {refusal?.kind === "steer-unconfirmed" && (
        <p role="status">Delivery is unknown. Send again only if a duplicate is acceptable.</p>
      )}
    </SteerFrame>
  );
}
