/**
 * Settings > Agents: opt-in test of one installed harness (DPES-696). A press runs one short task in a scratch repository
 * and spends agent usage. The status read is free and runs on mount; it never starts a run. The daemon runs the check in
 * the background, so this control polls the status read while the record says `running`.
 */
import { useEffect, useRef, useState } from "react";
import { asDaemonError, type DaemonError } from "../../../daemon/errors";
import type { HarnessCheckRecord } from "../../../daemon/types";
import { Button } from "../../theme";
import { ErrorNotice } from "../../widgets";

/** The status read is free, so this only sets how quickly a result appears. */
const POLL_INTERVAL_MS = 2000;

const OPT_IN_NOTE =
  "Runs one short task with this harness in a temporary scratch repository. Uses one agent run. Never touches your repositories.";

function statusText(record: HarnessCheckRecord | null, busy: boolean): string | null {
  if (record === null) return null;
  if (busy) return "Testing…";
  switch (record.state) {
    case "idle":
      return "Not tested";
    case "running":
      return "Testing…";
    case "passed":
      return record.reason ?? "Passed: the harness committed in a scratch repository.";
    case "failed":
      return `Failed: ${record.reason ?? "the daemon gave no reason"}`;
  }
}

export function HarnessCheck({
  agent,
  check,
  status,
  pollIntervalMs = POLL_INTERVAL_MS,
}: {
  agent: string;
  check: () => Promise<HarnessCheckRecord>;
  status: () => Promise<HarnessCheckRecord>;
  pollIntervalMs?: number;
}) {
  const [record, setRecord] = useState<HarnessCheckRecord | null>(null);
  const [busy, setBusy] = useState(false);
  // A read or press that threw is shown here, so it never ends in silence.
  const [failure, setFailure] = useState<{ error: DaemonError; action: string } | null>(null);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const track = async (first: () => Promise<HarnessCheckRecord>, action: string) => {
    setBusy(true);
    setFailure(null);
    try {
      let current = await first();
      while (current.state === "running" && alive.current) {
        setRecord(current);
        await new Promise<void>((resolve) => setTimeout(resolve, pollIntervalMs));
        if (alive.current) current = await status();
      }
      if (alive.current) setRecord(current);
    } catch (error) {
      if (alive.current) setFailure({ error: asDaemonError(error), action });
    } finally {
      if (alive.current) setBusy(false);
    }
  };

  useEffect(() => {
    void track(status, "Reading harness status");
  }, []);

  const text = statusText(record, busy);
  return (
    <div className="settings-harness" role="group" aria-label={`${agent} harness test`}>
      <Button onClick={() => void track(check, "Starting the harness test")} pending={busy}>
        Test harness
      </Button>
      <small className="settings-hint">{OPT_IN_NOTE}</small>
      {text !== null && (
        <small className="settings-hint" aria-live="polite">
          {text}
        </small>
      )}
      {failure !== null && <ErrorNotice error={failure.error} action={failure.action} />}
    </div>
  );
}
