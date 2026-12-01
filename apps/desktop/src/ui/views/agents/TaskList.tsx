/** The task list: five status tabs with counts and a local filter. A row opens the task's own view. */
import { useState } from "react";
import { agentDisplayName } from "../../../daemon/agentDisplayNames";
import { stallText, taskStateLabel } from "../../format";
import type { QueueWait } from "../../../sources/surfaces/types";
import { QueueWaitNote, useQueueWaits } from "../../QueueWaitNote";
import { TaskPermissionBadge, ToolsNotice } from "../../TaskPermission";
import { Button, EmptyState, Pill } from "../../theme";
import { WsTabs } from "../workstreams/WsTabs";
import { LoadRegion, stateTone } from "./common";
import { CLOUD_WORKER_PAGE_SIZE, type CloudWorkRow, LOCATION_LABEL, latestAttempt, tabRows, TABS, type TaskTab, type WorkRow } from "./model";
import type { Load } from "./useAgentsData";

const EMPTY_TEXT: Record<TaskTab, string> = {
  running: "No tasks are running.",
  waiting: "No tasks are waiting for a reply.",
  queued: "No tasks are queued.",
  failed: "No tasks have failed.",
  finished: "No tasks have finished.",
};

/** Local filter over task id, objective, project and agent. Nothing is sent to the daemon. */
function matchesQuery(row: WorkRow, query: string): boolean {
  const needle = query.trim().toLowerCase();
  if (needle === "") return true;
  return [row.id, row.title, row.objective, row.project ?? "", row.agent, agentDisplayName(row.agent)].some((text) =>
    text.toLowerCase().includes(needle),
  );
}

/** `project · agent · attempt N`: the second line of a row; the detail header adds `of M`. */
export function taskSubtitle(row: WorkRow, ofTotal = false): string {
  const attempt = latestAttempt(row);
  return [
    row.project,
    agentDisplayName(row.agent),
    attempt?.number != null ? `attempt ${attempt.number}${ofTotal ? ` of ${row.attempts.length}` : ""}` : null,
  ]
    .filter((part) => part !== null)
    .join(" · ");
}

function TaskRow({ row, wait, onOpen }: { row: WorkRow; wait?: QueueWait; onOpen: (id: string) => void }) {
  return (
    <li>
      <button type="button" className="ws-row-card" data-testid="agents-row" onClick={() => onOpen(row.id)}>
        <span className="ws-dot" data-tone={stateTone(row.state)} aria-hidden="true" />
        <span className="ws-row-main">
          <span className="ws-row-name" title={row.objective}>{row.title}</span>
          <small>{taskSubtitle(row)}</small>
          <QueueWaitNote state={row.state} wait={wait} />
          {row.state === "Waiting" && row.waitingOn && <small>{taskStateLabel(row.state, row.waitingOn)}</small>}
          {row.stalled && <small>{stallText(row.stalled)}</small>}
          <ToolsNotice notice={row.toolsNotice} />
        </span>
        {row.blocked && <Pill tone="warn">Blocked</Pill>}
        {row.stalled && <Pill tone="warn">Stalled</Pill>}
        <Pill tone="neutral">{LOCATION_LABEL[row.location]}</Pill>
        <TaskPermissionBadge level={row.permission} />
        <span aria-hidden="true">›</span>
      </button>
    </li>
  );
}

function TaskRows({ tab, rows, live, query, onOpen }: { tab: TaskTab; rows: WorkRow[]; live: boolean; query: string; onOpen: (id: string) => void }) {
  const all = tabRows(tab, rows);
  const list = all.filter((row) => matchesQuery(row, query));
  const waits = useQueueWaits(live && list.some((row) => row.origin === "real" && row.state === "Queued"));
  if (all.length === 0) return <EmptyState title={EMPTY_TEXT[tab]} />;
  if (list.length === 0) return <EmptyState title="No tasks match the filter." />;
  return (
    <ul className="ws-items" aria-label={`${tab} tasks`}>
      {list.map((row) => (
        <TaskRow key={row.id} row={row} wait={row.origin === "real" ? waits.get(row.id) : undefined} onOpen={onOpen} />
      ))}
    </ul>
  );
}

/** Local filter over a cloud worker's run id, state and location, like the task filter. */
function matchesCloudQuery(row: CloudWorkRow, query: string): boolean {
  const needle = query.trim().toLowerCase();
  if (needle === "") return true;
  return [row.runId, row.state ?? "", LOCATION_LABEL[row.location]].some((text) => text.toLowerCase().includes(needle));
}

function CloudWorkerRow({ row }: { row: CloudWorkRow }) {
  return (
    <div className="ws-row-card" data-testid="agents-cloud-row">
      <span className="ws-dot" data-tone="neutral" aria-hidden="true" />
      <span className="ws-row-main">
        <span className="ws-row-name">{row.runId}</span>
        <small>{row.state ?? "state not checked"}</small>
      </span>
      <Pill tone="neutral">{LOCATION_LABEL[row.location]}</Pill>
    </div>
  );
}

/** Cloud workers beneath the task tabs: one page at a time, read-only, since a run is opened under Cloud runs. */
function CloudWorkers({ rows, query }: { rows: CloudWorkRow[]; query: string }) {
  const [shown, setShown] = useState(CLOUD_WORKER_PAGE_SIZE);
  if (rows.length === 0) return null;
  const list = rows.filter((row) => matchesCloudQuery(row, query));
  return (
    <section className="agents-cloud" aria-label="Cloud workers">
      <h3>{`Cloud workers ${rows.length}`}</h3>
      {list.length === 0 ? (
        <EmptyState title="No cloud workers match the filter." />
      ) : (
        <ul className="ws-items" aria-label="Cloud worker list">
          {list.slice(0, shown).map((row) => (
            <li key={row.runId}>
              <CloudWorkerRow row={row} />
            </li>
          ))}
        </ul>
      )}
      {list.length > shown && (
        <Button onClick={() => setShown(shown + CLOUD_WORKER_PAGE_SIZE)}>
          {`Show ${Math.min(CLOUD_WORKER_PAGE_SIZE, list.length - shown)} more`}
        </Button>
      )}
    </section>
  );
}

export function TaskList({
  work,
  live,
  cloud,
  onOpen,
  onRetry,
}: {
  work: Load<WorkRow[]>;
  live: boolean;
  cloud: CloudWorkRow[];
  onOpen: (id: string) => void;
  onRetry: () => void;
}) {
  const [query, setQuery] = useState("");
  return (
    <>
      <LoadRegion what="Tasks" load={work} emptyTitle="No tasks" onRetry={live ? onRetry : undefined}>
        {(rows) =>
          rows.length === 0 ? (
            <EmptyState title="No tasks" />
          ) : (
            <WsTabs
              label="Task status"
              actions={
                <input
                  type="search"
                  className="ws-search"
                  aria-label="Filter tasks or agents"
                  placeholder="Filter tasks or agents"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
              }
              tabs={TABS.map(({ id, label }) => ({
                id,
                label: `${label} ${tabRows(id, rows).length}`,
                content: <TaskRows tab={id} rows={rows} live={live} query={query} onOpen={onOpen} />,
              }))}
            />
          )
        }
      </LoadRegion>
      {cloud.length > 0 && (work.status !== "ready" || work.data.length === 0) && (
        <input
          type="search"
          className="ws-search"
          aria-label="Filter tasks or agents"
          placeholder="Filter tasks or agents"
          value={query}
          onChange={(event) => setQuery(event.target.value)}
        />
      )}
      <CloudWorkers rows={cloud} query={query} />
    </>
  );
}
