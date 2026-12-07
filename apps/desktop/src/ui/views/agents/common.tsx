/** Small shared pieces of the Agents view and Settings > Agents. Tokens only; no color is the sole cue. */
import { useId, type ReactNode } from "react";
import { taskStateLabel } from "../../format";
import { Button, EmptyState, Pill, type Tone } from "../../theme";
import type { WaitingOnWire } from "../../../daemon/types";
import type { Load } from "./useAgentsData";

const STATE_TONE: Record<string, Tone> = {
  Created: "neutral",
  Queued: "neutral",
  Pending: "neutral",
  Spawning: "info",
  Running: "info",
  Waiting: "warn",
  Verifying: "info",
  CandidateReady: "info",
  Succeeded: "ok",
  Exited: "neutral",
  Cancelled: "warn",
  Aborted: "bad",
  Failed: "bad",
  VerificationFailed: "bad",
};

export const stateTone = (state: string): Tone => STATE_TONE[state] ?? "neutral";

const SPACED: Record<string, string> = { VerificationFailed: "Verification failed", CandidateReady: "Candidate ready" };

export function StatePill({ state, waitingOn }: { state: string; waitingOn?: WaitingOnWire | null }) {
  return <Pill tone={stateTone(state)}>{SPACED[state] ?? taskStateLabel(state, waitingOn)}</Pill>;
}

/** A live or simulated action. Its reason sits beside it whenever it explains something: always when disabled. */
export function Control({
  label,
  disabled,
  pending,
  reason,
  variant,
  onClick,
}: {
  label: string;
  disabled: boolean;
  /** The action this control starts is running: a spinner at the same width, and clicks are ignored. */
  pending?: boolean;
  reason: string | null;
  variant?: "danger" | "primary" | "secondary";
  onClick: () => void;
}) {
  const id = useId();
  return (
    <div className="agents-action">
      <Button variant={variant} disabled={disabled} pending={pending} aria-describedby={reason ? id : undefined} onClick={onClick}>
        {label}
      </Button>
      {reason && (
        <span id={id} className="agents-reason">
          {reason}
        </span>
      )}
    </div>
  );
}

/** A control the daemon cannot honor: disabled, with the reason always visible and linked. */
export function DisabledAction({ label, reason }: { label: string; reason: string }) {
  const id = useId();
  return (
    <div className="agents-action">
      <Button disabled aria-describedby={id}>
        {label}
      </Button>
      <span id={id} className="agents-reason">
        {reason}
      </span>
    </div>
  );
}

export function LoadRegion<T>({
  what,
  load,
  emptyTitle,
  emptyDescription,
  onRetry,
  children,
}: {
  what: string;
  load: Load<T>;
  emptyTitle: string;
  emptyDescription?: string;
  onRetry?: () => void;
  children: (data: T) => ReactNode;
}) {
  const retry = onRetry && <Button onClick={onRetry}>Retry</Button>;
  switch (load.status) {
    case "loading":
      return <p role="status">Loading {what}…</p>;
    case "empty":
      return <EmptyState title={emptyTitle} description={emptyDescription} />;
    case "unavailable":
      return <EmptyState role="status" title={`${what} unavailable`} description={load.reason} action={retry} />;
    case "error":
      return <EmptyState role="alert" title={`${what} could not be loaded`} description={load.message} action={retry} />;
    case "ready":
      return (
        <>
          {load.stale && <p role="status">{load.stale}</p>}
          {children(load.data)}
        </>
      );
  }
}
