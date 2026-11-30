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
  const [overridePaused, setOverridePaused] = useState<boolean | null>(null);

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
  const serverPaused = supported && result.status === "ok" ? result.data.workPaused : undefined;

  useEffect(() => {
    if (overridePaused !== null && serverPaused === overridePaused) setOverridePaused(null);
  }, [overridePaused, serverPaused]);

  const effectivePaused = overridePaused ?? serverPaused;
  const state = workAssignmentStateOf(effectivePaused);

  const toggle = useCallback(async () => {
    if (pending || !canChange || state === "unknown") return;
    const nextPaused = state !== "paused";
    setPending(true);
    setError(null);
    try {
      const receipt = await source.setGroups({ workPaused: nextPaused });
      if (typeof receipt.snapshot.workPaused === "boolean") setOverridePaused(receipt.snapshot.workPaused);
      else setOverridePaused(nextPaused);
      setNonce((value) => value + 1);
    } catch (thrown) {
      setError(asDaemonError(thrown));
    } finally {
      setPending(false);
    }
  }, [pending, canChange, state, source]);

  if (!supported || state === "unknown") return null;

  const paused = state === "paused";
  const label = paused ? "Resume Work" : "Pause Work";
  const statusText = paused ? "Work paused" : "Work running";

  return (
    <div className="ws-work-pause" data-work-state={state}>
      <Pill
        tone={paused ? "warn" : "ok"}
        role="status"
        aria-live="polite"
        aria-label={paused ? "Work status: paused" : "Work status: running"}
      >
        {statusText}
      </Pill>
      <Button
        variant={paused ? "primary" : "secondary"}
        className="ws-work-pause-btn"
        pending={pending}
        disabled={!canChange}
        aria-pressed={paused}
        title={canChange ? undefined : "Only an approver session connected to the daemon can change this."}
        onClick={() => void toggle()}
      >
        {label}
      </Button>
      {error && <ErrorNotice error={error} action={paused ? "Resuming work" : "Pausing work"} />}
    </div>
  );
}
