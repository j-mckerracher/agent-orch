/**
 * DPES-881: one cloud run's status, its log read a page at a time, and cancel behind a confirm. Each control reports
 * through the shared action pattern, so a refused call shows its reason.
 */
import { useCallback, useEffect, useState } from "react";
import type { CloudRunViewWire } from "../../../daemon/types";
import { EMPTY_LOG_WINDOW, LOG_PAGE_LIMIT, appendLogPage, type LogWindow } from "../../cloudRuns";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useLastingAction } from "../../lastingAction";
import { Dialog } from "../../Dialog";
import { useServices } from "../../services";
import { Button } from "../../theme";
import { cloudFailureText } from "./cloudFailure";

export function CloudRunDetail({ runId }: { runId: string }) {
  const { data, cloudRuns } = useServices();
  const status = useAction();
  const logs = useAction();
  const cancel = useLastingAction();
  const [view, setView] = useState<CloudRunViewWire | null>(null);
  const [log, setLog] = useState<LogWindow>(EMPTY_LOG_WINDOW);
  const [cancelAsked, setCancelAsked] = useState(false);

  const { run: runStatus } = status;
  const readStatus = useCallback(
    () =>
      runStatus("Reading status…", async (): Promise<Outcome> => {
        const result = await data.cloudRunStatus(runId);
        if (!result.ok) return { kind: "failed", text: cloudFailureText("Read status", result.error) };
        setView(result.value);
        cloudRuns.record(runId, result.value.state);
        return { kind: "saved", text: `State: ${result.value.state}.` };
      }),
    [cloudRuns, data, runId, runStatus],
  );
  useEffect(() => void readStatus(), [readStatus]);

  const readLog = () =>
    void logs.run("Reading log…", async (): Promise<Outcome> => {
      const result = await data.cloudRunLogs(runId, log.cursor ?? undefined, LOG_PAGE_LIMIT);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Read log", result.error) };
      setLog((current) => appendLogPage(current, result.value));
      return { kind: "saved", text: `Read ${result.value.entries.length} log entries.` };
    });

  const cancelRun = async () => {
    // The dialog stays open until the cancel settles, so Confirm shows its pending state.
    await cancel.run("Cancelling…", async (): Promise<Outcome> => {
      const result = await data.cancelCloudRun(runId);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Cancel run", result.error) };
      setView(result.value);
      cloudRuns.record(runId, result.value.state);
      return { kind: "saved", text: `Cancel sent. State: ${result.value.state}.` };
    });
    setCancelAsked(false);
  };

  const logButton = log.cursor === null ? "Read log" : log.caughtUp ? "Check for new lines" : "Load more log";
  return (
    <section className="cloud-run" aria-label={`Cloud run ${runId}`}>
      <h4>{runId}</h4>
      <dl className="cloud-facts">
        <dt>State</dt>
        <dd>{view?.state ?? (status.pending ? "Reading…" : "Not read")}</dd>
        {view?.failure != null && (
          <>
            <dt>Failure</dt>
            <dd>{JSON.stringify(view.failure)}</dd>
          </>
        )}
      </dl>
      <div className="cloud-actions">
        <Button pending={status.pending} onClick={() => void readStatus()}>
          Refresh status
        </Button>
        <Button pending={logs.pending} onClick={readLog}>
          {logButton}
        </Button>
        <Button variant="danger" disabled={cancel.pending} onClick={() => setCancelAsked(true)}>
          Cancel run
        </Button>
      </div>
      <ActionStatus action={status} />
      <ActionStatus action={logs} />
      <ActionStatus action={cancel} />
      {log.dropped > 0 && <p className="muted">{log.dropped} earlier lines are not kept in this window.</p>}
      {log.gaps > 0 && <p className="muted">The service reports {log.gaps} gap(s) in this log.</p>}
      {log.cursor !== null && log.caughtUp && <p className="muted">Caught up with the log.</p>}
      <pre className="cloud-log" aria-label="Run log" tabIndex={0}>
        {log.lines.join("\n")}
      </pre>
      {cancelAsked && (
        <Dialog
          title="Cancel this cloud run?"
          onClose={() => {
            if (!cancel.pending) setCancelAsked(false);
          }}
          footer={
            <>
              <Button disabled={cancel.pending} onClick={() => setCancelAsked(false)}>Keep running</Button>
              <Button variant="danger" data-dialog-default pending={cancel.pending} onClick={() => void cancelRun()}>
                Confirm cancel
              </Button>
            </>
          }
        >
          <p>Cancelling asks the cloud service to stop {runId}. The run may finish before the stop takes effect.</p>
        </Dialog>
      )}
    </section>
  );
}
