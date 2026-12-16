import { invoke } from "@tauri-apps/api/core";
import { useId, useRef, useState } from "react";
import { insideTauri } from "../../../native/tauriConnector";
import { useServices } from "../../services";
import { Button } from "../../theme";
import { Notice } from "../../widgets";
import { PENDING_CLOUD_WORK_APPROVAL } from "../cloud/cloudWorkStorage";

type ResetState = { kind: "idle" } | { kind: "pending" } | { kind: "failed"; message: string };

export function FactoryResetSection() {
  const { bridgeBound, connection } = useServices();
  const headingId = useId();
  const detailsId = useId();
  const [state, setState] = useState<ResetState>({ kind: "idle" });
  const inFlight = useRef(false);

  if (!insideTauri()) return null;

  async function reset() {
    if (inFlight.current) return;
    inFlight.current = true;
    setState({ kind: "pending" });
    try {
      if (window.localStorage.getItem(PENDING_CLOUD_WORK_APPROVAL) !== null) {
        setState({
          kind: "failed",
          message: "Check your unconfirmed submission in Cloud Work before resetting. Reset would erase the information needed to retry it safely.",
        });
        return;
      }
      await invoke("desktop_factory_reset");
      setState({ kind: "idle" });
    } catch (error) {
      const nativeFailure =
        typeof error === "object" && error !== null &&
        "kind" in error && (error.kind === "uncommitted" || error.kind === "failed") &&
        "message" in error && typeof error.message === "string";
      const message = nativeFailure ? error.message : error;
      setState({
        kind: "failed",
        message: typeof message === "string" && message.trim()
          ? message
          : "Could not reset MCAO. Reopen the desktop app and try again.",
      });
      if (nativeFailure && error.kind === "uncommitted" && bridgeBound && connection.getSnapshot().status !== "connected") {
        connection.reconnect();
      }
    } finally {
      inFlight.current = false;
    }
  }

  const pending = state.kind === "pending";
  return (
    <section aria-labelledby={headingId} className="settings-section">
      <h3 id={headingId}>Factory reset</h3>
      <div id={detailsId}>
        <p>
          Factory reset deletes local MCAO settings, preferences, history, repository registrations, and task data.
          MCAO keeps a separate audit-only archive. It cannot restore your profile.
        </p>
        <p>
          MCAO removes only clean, merged worktrees it manages. It refuses to reset if it cannot remove one safely.
          Your repositories, external agent sign-ins and history, and cloud data stay unchanged.
          If you confirm, MCAO restarts with a fresh profile.
        </p>
        <p>
          Before resetting, check the status of any unconfirmed Cloud Work submission and copy the run references
          you still need. Resetting removes the local information needed to retry the same request.
        </p>
      </div>
      <Button variant="danger" pending={pending} aria-describedby={detailsId} onClick={() => void reset()}>
        Reset MCAO
      </Button>
      <p role="status" className="settings-hint">{pending && "Reset request in progress…"}</p>
      {state.kind === "failed" && <Notice tone="bad" role="alert">{state.message}</Notice>}
    </section>
  );
}
