import { useEffect, useState } from "react";
import { asDaemonError, isMissingFeature } from "../../../daemon/errors";
import type { RecentTaskEventWire, ReviewEvidenceWire } from "../../../daemon/types";
import { EMPTY_LOG_WINDOW, LOG_PAGE_LIMIT, appendLogPage } from "../../cloudRuns";
import { ActionStatus, useAction } from "../../action";
import { useLastingAction } from "../../lastingAction";
import { Dialog } from "../../Dialog";
import { latestSession } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Button } from "../../theme";
import { WsTabs } from "../workstreams/WsTabs";
import { cloudFailureText } from "./cloudFailure";
import { cloudStateText, type VisibleCloudRow } from "./model";
import { isTerminalRunState, readCloudView, type ReadCloudStatus, type RemoteCloudRun } from "./useCloudStatus";

const UNAVAILABLE = "Unavailable";

export function CloudRunDetail({ row, now, readStatus, acceptStatus }: {
  row: VisibleCloudRow;
  now: number;
  readStatus: ReadCloudStatus;
  acceptStatus: (runId: string, view: RemoteCloudRun) => void;
}) {
  const { data, connection, router } = useServices();
  const snapshot = useStore(data);
  const gate = useGate();
  const canReadActivity = gate.can("tasks");
  const canReadEvidence = gate.can("review");
  const status = useAction();
  const logs = useAction();
  const cancel = useLastingAction();
  const [log, setLog] = useState(EMPTY_LOG_WINDOW);
  const [logAttempt, setLogAttempt] = useState<number | null>(null);
  const [cancelAsked, setCancelAsked] = useState(false);
  const [activity, setActivity] = useState<{ key: string; events: RecentTaskEventWire[] } | null>(null);
  const [evidence, setEvidence] = useState<{ key: string; value: ReviewEvidenceWire | null } | null>(null);
  const { task, runId, approval, observation } = row;
  const taskId = task?.contract.id;
  const approvalId = approval?.id;
  const session = task ? latestSession(task, snapshot.taskSessions[task.contract.id]?.data ?? null) : null;
  const sessionId = session?.id;
  const activityKey = canReadActivity && taskId ? `${gate.connection.generation}:${taskId}` : null;
  const taskEvents = activity?.key === activityKey ? activity.events : null;
  const key = task ? `${gate.connection.generation}:${task.version}:${approvalId ?? ""}` : "";
  const view = observation?.view;
  const started = task?.cloud_run?.started_at ?? null;
  const startedAt = started !== null && Number.isFinite(Date.parse(started)) ? started : null;
  const remoteAttempt = view?.attempt ?? logAttempt;
  let taskAttempt = 0;
  for (const attempt of task?.attempts ?? []) taskAttempt = Math.max(taskAttempt, attempt.attempt_number);
  const evidenceWire = canReadEvidence && evidence?.key === key ? evidence.value : null;
  const receipt = evidenceWire?.attempts?.find((attempt) => attempt.session_id === sessionId);
  const inputTokens = receipt?.usage.input_tokens ?? null;
  const outputTokens = receipt?.usage.output_tokens ?? null;
  const evidencePending = taskId !== undefined && canReadEvidence && evidence?.key !== key;

  useEffect(() => {
    if (activityKey === null || !taskId) return;
    let active = true;
    let reading = false;
    let dirty = false;
    let supported = true;
    const refreshActivity = async () => {
      if (!supported) return;
      dirty = true;
      if (reading) return;
      reading = true;
      while (active && dirty && supported) {
        dirty = false;
        try {
          const events = await connection.api().tasksRecentEvents(taskId);
          if (active) setActivity({ key: activityKey, events });
        } catch (error) {
          supported = !isMissingFeature(asDaemonError(error));
          if (active) setActivity({ key: activityKey, events: [] });
        }
      }
      reading = false;
    };
    const unsubscribe = connection.onEvent((event) => {
      if (event.task_id === taskId) void refreshActivity();
    });
    void refreshActivity();
    return () => {
      active = false;
      unsubscribe();
    };
  }, [activityKey, taskId, connection]);

  useEffect(() => {
    if (!canReadEvidence || !taskId) return;
    let active = true;
    void connection.onSeparateConnection((api) => api.reviewEvidence(taskId, approvalId)).then(
      (value) => { if (active) setEvidence({ key, value }); },
      () => { if (active) setEvidence({ key, value: null }); },
    );
    return () => { active = false; };
  }, [canReadEvidence, taskId, approvalId, key, connection]);

  const refresh = () => {
    if (runId === null) return;
    void status.run("Reading status…", async () => {
      const result = await readStatus(runId);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Read status", result.error) };
      const { freshness, state } = result.value;
      return { kind: "saved", text: freshness === "stale" || freshness === "clock_anomaly"
        ? "The cloud service could not confirm a current state." : `State: ${state}.` };
    });
  };

  const readLog = () => {
    if (runId === null) return;
    void logs.run("Reading log…", async () => {
      const result = await data.cloudRunLogs(runId, log.cursor ?? undefined, LOG_PAGE_LIMIT);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Read log", result.error) };
      const { attempt, entries } = result.value;
      const base = logAttempt !== null && logAttempt !== attempt ? EMPTY_LOG_WINDOW : log;
      setLog(appendLogPage(base, result.value));
      setLogAttempt(attempt > 0 ? attempt : null);
      return { kind: "saved", text: `Read ${entries.length} log ${entries.length === 1 ? "entry" : "entries"}.` };
    });
  };

  const cancelRun = async () => {
    if (runId === null) return;
    await cancel.run("Cancelling…", async () => {
      const result = await data.cancelCloudRun(runId);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Cancel run", result.error) };
      const cancelled = readCloudView(result.value, runId);
      if (!cancelled) return { kind: "saved", text: "Cancel sent. Cloud state unavailable." };
      acceptStatus(runId, cancelled);
      return { kind: "saved", text: `Cancel sent. State: ${cancelled.state}.` };
    });
    setCancelAsked(false);
  };

  const cloudActivity: { at: string; label: string }[] = [];
  if (!taskEvents?.length) {
    if (view?.lastSeenAt && view.freshness !== "clock_anomaly") {
      cloudActivity.push({ at: view.lastSeenAt, label: "Cloud worker last seen" });
    }
    if (startedAt) cloudActivity.push({ at: startedAt, label: "Daemon recorded the cloud start" });
    cloudActivity.sort((a, b) => Date.parse(b.at) - Date.parse(a.at));
  }
  const elapsedMs = row.state === "running" && startedAt !== null ? now - Date.parse(startedAt) : null;
  const ageSeconds = elapsedMs === null || elapsedMs < 0 ? null : Math.floor(elapsedMs / 1_000);
  const logButton = log.cursor === null ? "Read log" : log.caughtUp ? "Check for new lines" : "Load more log";
  const showCancel = runId !== null && (row.state === null || !isTerminalRunState(row.state));

  return (
    <section className="cloud-detail" aria-label="Run details">
      <header>
        <p className="cloud-eyebrow">Run details</p>
        <h2>{row.title}</h2>
        <p>{row.repository ?? "Repository unavailable"} · {cloudStateText(row.state, row.queuedTask)}</p>
      </header>
      <WsTabs label="Cloud run details" tabs={[
        {
          id: "activity", label: "Activity", content: <>
            <dl className="cloud-facts">
              <dt>Orchestrator</dt>
              <dd>{task?.cloud_run?.orchestrator ?? UNAVAILABLE}</dd>
              <dt>{remoteAttempt !== null || taskAttempt === 0 ? "Attempt" : "Task attempt"}</dt>
              <dd>{remoteAttempt ?? (taskAttempt || UNAVAILABLE)}</dd>
              <dt>Started</dt>
              <dd>{startedAt === null ? UNAVAILABLE : <time dateTime={startedAt} title="Start recorded by the daemon">{new Date(startedAt).toLocaleString()}</time>}</dd>
              <dt>Elapsed</dt>
              <dd>{ageSeconds === null ? UNAVAILABLE : <span title="Since the start recorded by the daemon">{Math.floor(ageSeconds / 60)}m {ageSeconds % 60}s</span>}</dd>
              <dt>{inputTokens !== null || outputTokens !== null ? "Session token usage" : "Token usage"}</dt>
              <dd>{inputTokens === null && outputTokens === null ? UNAVAILABLE
                : `${inputTokens?.toLocaleString() ?? "Unknown"} input · ${outputTokens?.toLocaleString() ?? "unknown"} output`}</dd>
              <dt>Run ID</dt>
              <dd>{runId === null ? UNAVAILABLE : <code>{runId}</code>}</dd>
              {view?.failure && <><dt>Failure</dt><dd>{view.failure}</dd></>}
            </dl>
            <h3>Recent activity</h3>
            {!taskEvents?.length && cloudActivity.length === 0 ? (
              <p className="cloud-muted">{activityKey !== null && taskEvents === null ? "Reading events…" : "Activity unavailable."}</p>
            ) : (
              <ul className="cloud-events">
                {taskEvents?.map((event) => <li key={event.sequence}>
                  <time dateTime={event.created_at}>{new Date(event.created_at).toLocaleTimeString()}</time>
                  {eventText(event.audit ?? event.kind)}
                </li>)}
                {cloudActivity.map(({ at, label }) => <li key={label}>
                  <time dateTime={at}>{new Date(at).toLocaleTimeString()}</time>
                  {label}
                </li>)}
              </ul>
            )}
            <div className="cloud-actions">
              {runId !== null && <Button pending={status.pending} onClick={refresh}>Refresh status</Button>}
              {showCancel && <Button variant="danger" disabled={cancel.pending} onClick={() => setCancelAsked(true)}>Cancel run</Button>}
            </div>
            <ActionStatus action={status} />
            <ActionStatus action={cancel} />
          </>,
        },
        {
          id: "logs", label: "Logs", content: runId === null ? <p className="cloud-muted">Logs unavailable without a run ID.</p> : <>
            <Button pending={logs.pending} onClick={readLog}>{logButton}</Button>
            <ActionStatus action={logs} />
            {log.dropped > 0 && <p className="cloud-muted">{log.dropped} earlier lines are not kept in this window.</p>}
            {log.gaps > 0 && <p className="cloud-muted">The service reports {log.gaps} gap(s) in this log.</p>}
            {log.cursor !== null && log.caughtUp && <p className="cloud-muted">Caught up with the log.</p>}
            {log.lines.length === 0 ? <p className="cloud-muted">No log lines available.</p> : (
              <pre className="cloud-log" aria-label="Run log" tabIndex={0}>{log.lines.join("\n")}</pre>
            )}
          </>,
        },
        {
          id: "evidence", label: "Evidence", content: <>
            {view?.resultAvailable === true && <p>The cloud service reports a result. This does not verify it.</p>}
            {view?.verification === "unverified_dev_waiver" && <p>The cloud service did not require verification evidence for this run.</p>}
            {evidencePending ? <p className="cloud-muted">Reading verification evidence…</p> : <Evidence wire={evidenceWire} />}
            {taskId && <div className="cloud-actions">
              {approval && <Button onClick={() => router.navigate({ name: "global", view: "review", taskId })}>Open in Inbox</Button>}
              <Button onClick={() => router.navigate({ name: "global", view: "agents", taskId })}>Open task</Button>
            </div>}
          </>,
        },
      ]} />
      {cancelAsked && (
        <Dialog
          title="Cancel this cloud run?"
          onClose={() => { if (!cancel.pending) setCancelAsked(false); }}
          footer={<>
            <Button disabled={cancel.pending} onClick={() => setCancelAsked(false)}>Keep running</Button>
            <Button variant="danger" data-dialog-default pending={cancel.pending} onClick={() => void cancelRun()}>Confirm cancel</Button>
          </>}
        >
          <p>Cancelling asks the cloud service to stop {runId}. The run may finish before the stop takes effect.</p>
        </Dialog>
      )}
    </section>
  );
}

function eventText(kind: string): string {
  const words = kind.replace(/([a-z0-9])([A-Z])/g, "$1 $2").replace(/[_.]/g, " ").toLowerCase();
  return words.charAt(0).toUpperCase() + words.slice(1);
}

function Evidence({ wire }: { wire: ReviewEvidenceWire | null }) {
  if (wire === null || wire.state === "missing") return <p className="cloud-muted">Verification evidence unavailable.</p>;
  const checks = wire.verification.filter((run) => run.matches_candidate);
  return (
    <>
      {wire.state === "stale" && <p>Verification evidence is stale.</p>}
      <dl className="cloud-facts">
        <dt>Candidate commit</dt>
        <dd>{wire.candidate.commit === null ? UNAVAILABLE : <code>{wire.candidate.commit}</code>}</dd>
        <dt>Verification</dt>
        <dd>{checks.length === 0 ? UNAVAILABLE : checks.map(({ id, status }) => (
          <div key={id}>
            {wire.test_evidence?.run_id === id && wire.test_evidence.ran.length === 0
              ? "No tests ran" : `Recorded status: ${status}`} · <code>{id}</code>
          </div>
        ))}</dd>
      </dl>
    </>
  );
}
