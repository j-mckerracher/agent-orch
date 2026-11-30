/**
 * Work-assignment pause control for the Workspace header (DPES-1220).
 * Reads `settings.get` (capability `settings`) and toggles `work_paused` via `settings.set`.
 */
import { useCallback, useEffect, useState } from "react";
import { asDaemonError, type DaemonError } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { SettingsSnapshot } from "../../../sources/surfaces/types";
import { useGate, useServices, useSurface } from "../../services";
import { Button, Pill } from "../../theme";
import { ErrorNotice } from "../../widgets";
import { useRetained } from "./useRetained";

/** Polls settings so a pause change from another client or restart stays reflected in the header. */
const WORK_PAUSE_POLL_MS = 5_000;

export type WorkAssignmentState = "running" | "paused" | "unknown";

export function workAssignmentStateOf(workPaused: boolean | undefined): WorkAssignmentState {
  if (workPaused === true) return "paused";
  if (workPaused === false) return "running";
  return "unknown";
}

export function WorkPauseControl() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.settings;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.can("settings");
  const canChange = !live || (gate.connected && gate.can("settings") && gate.connection.approver);
  const [nonce, setNonce] = useState(0);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<DaemonError | null>(null);
  const [overrideState, setOverrideState] = useState<{ paused: boolean; nonce: number } | null>(null);

  const loaded = useSurface(
    () =>
      supported
        ? source.get()
        : Promise.resolve(notOk<SettingsSnapshot>(source.provenance, "unsupported", "This daemon has no settings.", observation(Date.now()))),
    `workspace-work-pause#${nonce}`,
    source.provenance,
    supported ? { pollMs: WORK_PAUSE_POLL_MS } : undefined,
  );
  const result = useRetained(loaded, "workspace-work-pause");

  // Clear the optimistic override as soon as a fresh (non-retained) read settles for or after the mutation's refresh,
  // even if another client changed the value back or the read failed.
  useEffect(() => {
    if (overrideState !== null && loaded.status !== "loading" && nonce >= overrideState.nonce) {
      setOverrideState(null);
    }
  }, [overrideState, loaded, nonce]);

  const readFailed = supported && loaded.status !== "loading" && loaded.status !== "ok";
  const unsupportedByDaemon = supported && !readFailed && result.status === "ok" && result.data.workPaused === undefined;
  const serverPaused = supported && !readFailed && result.status === "ok" ? result.data.workPaused : undefined;
  const effectivePaused = readFailed ? undefined : (overrideState?.paused ?? serverPaused);
  const state = workAssignmentStateOf(effectivePaused);

  const toggle = useCallback(async () => {
    if (pending || !canChange || state === "unknown") return;
    const nextPaused = state !== "paused";
    setPending(true);
    setError(null);
    try {
      const receipt = await source.setGroups({ workPaused: nextPaused });
      const nextNonce = nonce + 1;
      setOverrideState({
        paused: typeof receipt.snapshot.workPaused === "boolean" ? receipt.snapshot.workPaused : nextPaused,
        nonce: nextNonce,
      });
      setNonce(nextNonce);
    } catch (thrown) {
      setError(asDaemonError(thrown));
    } finally {
      setPending(false);
    }
  }, [pending, canChange, state, source, nonce]);

  if (!supported || unsupportedByDaemon || (!readFailed && result.status === "loading" && overrideState === null)) {
    return null;
  }

  const paused = state === "paused";
  const unknown = state === "unknown";
  const label = paused ? "Resume Work" : "Pause Work";
  const statusText = unknown ? "Work status unknown" : paused ? "Work paused" : "Work running";
  const statusLabel = unknown ? "Work status: unknown" : paused ? "Work status: paused" : "Work status: running";
  const statusTone = unknown ? "neutral" : paused ? "warn" : "ok";
  const buttonDisabled = !canChange || unknown;
  const disabledTitle = unknown
    ? "Work status could not be read from the daemon."
    : canChange
      ? undefined
      : "Only an approver session connected to the daemon can change this.";

  return (
    <div className="ws-work-pause" data-work-state={state}>
      <Pill tone={statusTone} role="status" aria-live="polite" aria-label={statusLabel}>
        {statusText}
      </Pill>
      <Button
        variant={paused ? "primary" : "secondary"}
        className="ws-work-pause-btn"
        pending={pending}
        disabled={buttonDisabled}
        title={disabledTitle}
        onClick={() => void toggle()}
      >
        {label}
      </Button>
      {error && <ErrorNotice error={error} action={paused ? "Resuming work" : "Pausing work"} />}
    </div>
  );
}
