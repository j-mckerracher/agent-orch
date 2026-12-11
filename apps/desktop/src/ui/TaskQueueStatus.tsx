import { useState } from "react";
import { agentDisplayName } from "../daemon/agentDisplayNames";
import type { Placement, PlacementTarget } from "../daemon/placement";
import { cloudAgentLine } from "./cloudOverflowCopy";
import { QUEUE_RECHECK_MS, useQueueActivity } from "./QueueWaitNote";
import { useGate, useServices } from "./services";
import { Button } from "./theme";
import { Notice } from "./widgets";

/** The runner a placed task has: the queue snapshot's target when it has one, else the task record's. */
function runnerOf(queued: Placement | undefined, record: Placement): PlacementTarget | null {
  if (queued?.kind === "cloud" && queued.target !== null) return queued.target;
  return record.kind === "cloud" ? record.target : null;
}

/** Queue diagnostics are observations, not proof of an agent launch or provider quota. */
export function TaskQueueStatus({
  taskId,
  agent,
  recordPlacement,
  executionTarget,
}: {
  taskId: string;
  agent: string;
  recordPlacement: Placement;
  executionTarget?: "local" | "cloud";
}) {
  const { data } = useServices();
  const gate = useGate();
  const [revision, setRevision] = useState(0);
  // A manual refresh changes the key and shows "Checking"; automatic re-reads keep the last answer on screen.
  const activity = useQueueActivity(`task-queue:${taskId}:${revision}`);
  const live = activity.status !== "loading" && activity.provenance.kind === "daemon";
  const entry = activity.status === "ok" && live ? activity.data.queued.find((queued) => queued.taskId === taskId) : undefined;
  const waiting = entry?.waiting;
  const runner = runnerOf(entry?.placement, recordPlacement);
  let detail: string;
  let nextStep: string | undefined;
  // A failed read is an error, not a status line: it must be announced as an alert.
  const failed = !gate.connected || (live && activity.status !== "ok");
  if (!gate.connected) {
    detail = "Queue status unavailable while disconnected. The task's current launch status is unknown.";
    nextStep = "Reconnect to the daemon to check why this task is waiting.";
  } else if (activity.status === "loading") {
    detail = "Checking why this task is queued...";
  } else if (!live) {
    detail = "Live queue diagnostics are unavailable for this task.";
  } else if (activity.status !== "ok") {
    detail = `Queue status unavailable: ${activity.reason}`;
    nextStep = "Refresh queue status to try again. If it remains unavailable, check the daemon connection and log.";
  } else if ((runner !== null || executionTarget === "cloud") && activity.data.cloud?.waitReason === "cloud_sign_in_required") {
    detail = "Cloud dispatch is waiting for Google Cloud sign-in on this machine.";
    nextStep = "Run gcloud auth login in a terminal. The daemon retries automatically once credentials are valid.";
  } else if ((runner !== null || executionTarget === "cloud") && activity.data.cloud?.waitReason === "github_unreachable") {
    detail = "Cloud dispatch could not reach the cloud controller or GitHub.";
    nextStep = "Check your network connection and the daemon log. The daemon retries automatically.";
  } else if (!waiting && (runner !== null || executionTarget === "cloud")) {
    detail = "Queued for cloud dispatch. No blocker reported by the daemon.";
    nextStep = "The daemon dispatches queued cloud tasks automatically. Refresh queue status or check the daemon log if it remains queued.";
  } else if (!waiting) {
    detail = "This task is not in the latest queue snapshot. Its task status may have changed.";
    nextStep = "Refresh queue status to reload the task. This is not confirmation that an agent launched.";
  } else {
    detail = waiting.detail;
    nextStep = waiting.nextStep;
  }

  return (
    <section aria-label="Queue status" className="ps-section">
      <h2>Waiting to start</h2>
      {/* Keyed by role: a status turned into an alert must be inserted fresh for screen readers to announce it. */}
      <Notice key={failed ? "alert" : "status"} tone={activity.status === "loading" && gate.connected ? "info" : "warn"} role={failed ? "alert" : "status"}>
        {detail}
      </Notice>
      {runner !== null && <p className="muted">{cloudAgentLine(runner)}</p>}
      {nextStep && <p><strong>Next step:</strong> {nextStep}</p>}
      <p className="muted">
        {runner === null ? `Selected agent: ${agentDisplayName(agent)}. ` : ""}No provider quota check is available from queue status.
      </p>
      <div className="ps-actions">
        {/* Pending while the read runs; the Last checked time below confirms when it finished. */}
        <Button
          disabled={!gate.connected}
          pending={activity.status === "loading"}
          onClick={() => {
            setRevision((value) => value + 1);
            void data.reloadTask(taskId);
          }}
        >
          Refresh queue status
        </Button>
        {activity.status === "ok" && live && gate.connected && (
          <span className="muted">
            Last checked: <time dateTime={activity.observedAt}>{new Date(activity.observedAt).toLocaleTimeString()}</time>.
            {" "}Checks again every {QUEUE_RECHECK_MS / 1000} seconds.
          </span>
        )}
      </div>
    </section>
  );
}
