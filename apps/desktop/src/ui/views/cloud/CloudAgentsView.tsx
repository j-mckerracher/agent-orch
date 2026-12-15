import { useEffect, useMemo, useState, type FormEvent } from "react";
import { ActionStatus, useAction } from "../../action";
import { useGate, useServices, useStore } from "../../services";
import { Button, Disclosure } from "../../theme";
import { formatAge } from "../../shell/ResourceStrip";
import { CloudRunDetail } from "./CloudRunDetail";
import { CloudRunLogs } from "./CloudRunLogs";
import { CloudSubmitForm } from "./CloudSubmitForm";
import { CloudWorkPanel } from "./CloudWorkPanel";
import { cloudFailureText } from "./cloudFailure";
import { cloudInventory, cloudRows, cloudStateText, taskLabels, type CloudGroup, type VisibleCloudRow } from "./model";
import { useCloudStatus, type ReadCloudStatus } from "./useCloudStatus";
import "../workstreams/workstreams.css";
import "./cloud.css";

const GROUPS: { id: CloudGroup; label: string }[] = [
  { id: "flight", label: "In flight" },
  { id: "inbox", label: "In Inbox" },
  { id: "recent", label: "Recent" },
];
const SEARCH_LABEL = "Search task, repository, or run ID";
const UNAVAILABLE = "Unavailable";

export function CloudAgentsView() {
  const { data, cloudRuns } = useServices();
  const { tasks, approvals } = useStore(data);
  const { runs } = useStore(cloudRuns);
  const gate = useGate();
  const canReadCloud = gate.can("cloud");
  const [query, setQuery] = useState("");
  const [group, setGroup] = useState<CloudGroup | null>(null);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 5_000);
    return () => clearInterval(timer);
  }, []);

  const rows = useMemo(() => cloudRows(tasks.data ?? [], runs, approvals.data ?? []), [tasks.data, runs, approvals.data]);
  const { observations, readStatus, acceptStatus } = useCloudStatus(rows, canReadCloud);
  const inventory = useMemo(() => cloudInventory(rows, observations, canReadCloud), [rows, observations, canReadCloud]);
  const { groups } = inventory;
  const isSelected = (row: VisibleCloudRow) => row.key === selectedKey || (row.runId !== null && `run:${row.runId}` === selectedKey);
  const selectionGroup = groups.flight.some(isSelected) ? "flight" : groups.recent.some(isSelected) ? "recent" : null;
  const activeGroup = group !== null && (selectionGroup === null || groups[group].some(isSelected))
    ? group : selectionGroup ?? (groups.flight.length > 0 || groups.recent.length === 0 ? "flight" : "recent");
  const filter = query.trim().toLowerCase();
  const visible = filter === "" ? groups[activeGroup] : groups[activeGroup].filter((row) =>
    [row.title, row.repository, row.task?.contract.project_id, row.task?.contract.id, row.runId]
      .some((value) => value?.toLowerCase().includes(filter)),
  );
  const selected = visible.find(isSelected) ?? visible[0] ?? null;
  const displayedKey = selected?.key;
  useEffect(() => {
    if (displayedKey !== undefined && displayedKey !== selectedKey) setSelectedKey(displayedKey);
  }, [displayedKey, selectedKey]);
  let lastCheck = 0;
  for (const observation of observations.values()) lastCheck = Math.max(lastCheck, observation.checkedAt);

  const selectOpened = (runId: string) => {
    setQuery("");
    setGroup(null);
    setSelectedKey(`run:${runId}`);
  };

  return (
    <section className="cloud-dashboard" aria-label="Cloud Agents">
      <header className="cloud-dashboard-head">
        <div>
          <h1>Cloud Agents</h1>
          <p>{tasks.data === null && rows.length === 0 ? "Cloud task counts unavailable" : <>
            {inventory.running} running · {inventory.queued} queued · {approvals.data === null
              ? "Approval count unavailable" : `${groups.inbox.length} awaiting approval`} · {inventory.unknown} status unknown
          </>}</p>
        </div>
        <section className="cloud-budget" aria-label="Fleet token budget">
          <h2>Fleet token budget</h2>
          <p>{UNAVAILABLE}</p>
        </section>
      </header>
      <div className="cloud-sync">
        {!canReadCloud ? "Cloud sync unavailable" : lastCheck > 0 ? (
          <>Cloud sync checked <Age at={new Date(lastCheck).toISOString()} now={now} /></>
        ) : "Cloud sync not checked yet"}
        {inventory.delayed > 0 && ` · Status delayed for ${inventory.delayed} ${inventory.delayed === 1 ? "run" : "runs"}`}
        {tasks.status === "error" && (tasks.data === null ? " · Task inventory unavailable" : " · Task inventory may be stale")}
        {approvals.status === "error" && " · Approval status may be stale"}
      </div>
      <div className="cloud-columns">
        <div className="cloud-list">
          <div className="cloud-filters">
            <div className="cloud-group-buttons" role="group" aria-label="Filter cloud runs">
              {GROUPS.map(({ id, label }) => (
                <Button key={id} aria-pressed={activeGroup === id} onClick={() => { setGroup(id); setSelectedKey(null); }}>
                  {label} · {groups[id].length}
                </Button>
              ))}
            </div>
            <input
              aria-label={SEARCH_LABEL}
              placeholder={SEARCH_LABEL}
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </div>
          <div className="cloud-table-scroll">
            <table className="cloud-table" aria-label="Cloud runs">
              <thead>
                <tr>
                  <th scope="col">Task / repository</th>
                  <th scope="col">Cloud run</th>
                  <th scope="col">Task / verification</th>
                  <th scope="col">Last seen</th>
                </tr>
              </thead>
              <tbody>
                {visible.map((row) => {
                  const labels = taskLabels(row);
                  const active = row.key === selected?.key;
                  const view = row.observation?.view;
                  const select = () => setSelectedKey(row.key);
                  return (
                    <tr key={row.key} data-selected={active} onClick={select}>
                      <th scope="row">
                        <button type="button" aria-pressed={active} onClick={(event) => { event.stopPropagation(); select(); }}>
                          {row.title}
                        </button>
                        <span>{row.repository ?? "Repository unavailable"}</span>
                      </th>
                      <td><span className="cloud-state" data-state={row.state ?? (row.queuedTask ? "not_started" : "unknown")}>
                        {cloudStateText(row.state, row.queuedTask)}
                      </span></td>
                      <td>{labels.task}<span>{labels.verification}</span></td>
                      <td><Age at={view?.freshness === "clock_anomaly" ? null : (view?.lastSeenAt ?? null)} now={now} /></td>
                    </tr>
                  );
                })}
                {visible.length === 0 && (
                  <tr><td colSpan={4}>{filter ? "No cloud runs match your search." : "No cloud runs to show."}</td></tr>
                )}
              </tbody>
            </table>
          </div>
          <footer className="cloud-list-foot">{visible.length} {visible.length === 1 ? "run" : "runs"} shown</footer>
        </div>
        {selected ? (
          <CloudRunDetail key={`${selected.key}:${selected.runId ?? ""}`} row={selected} now={now} readStatus={readStatus} acceptStatus={acceptStatus} />
        ) : (
          <section className="cloud-detail" aria-label="Run details"><p>Select a cloud run to see its details.</p></section>
        )}
      </div>
      {selected && <CloudRunLogs key={`${selected.key}:${selected.runId ?? ""}`} row={selected} enabled={canReadCloud} />}
      <div className="cloud-tools" aria-label="Cloud run controls">
        <Disclosure summary="Submit a cloud run">
          <CloudSubmitForm onSubmitted={(runId) => {
            selectOpened(runId);
            void readStatus(runId);
            void data.refreshAll();
          }} />
        </Disclosure>
        <OpenRunById readStatus={readStatus} onOpen={selectOpened} />
        <Disclosure summary="Run without a repository">
          <CloudWorkPanel available={canReadCloud && gate.connection.approver} />
        </Disclosure>
      </div>
    </section>
  );
}

function Age({ at, now }: { at: string | null; now: number }) {
  return at === null ? UNAVAILABLE : <time dateTime={at} title={new Date(at).toLocaleString()}>{formatAge(at, 0, now)}</time>;
}

function OpenRunById({ readStatus, onOpen }: { readStatus: ReadCloudStatus; onOpen: (id: string) => void }) {
  const { cloudRuns } = useServices();
  const open = useAction();
  const [value, setValue] = useState("");
  const submit = (event: FormEvent) => {
    event.preventDefault();
    const runId = value.trim();
    void open.run("Opening run…", async () => {
      const result = await readStatus(runId);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Read status", result.error) };
      cloudRuns.record(runId, result.value.freshness === "stale" || result.value.freshness === "clock_anomaly" ? null : result.value.state);
      onOpen(runId);
      return { kind: "saved", text: `Opened ${runId}.` };
    });
  };
  return (
    <form className="cloud-open" aria-label="Open a run by id" onSubmit={submit}>
      <label className="cloud-field">
        <span>Run id</span>
        <input value={value} disabled={open.pending} onChange={(event) => { setValue(event.target.value); open.clear(); }} />
      </label>
      <Button type="submit" pending={open.pending}>Open run</Button>
      <ActionStatus action={open} />
    </form>
  );
}
