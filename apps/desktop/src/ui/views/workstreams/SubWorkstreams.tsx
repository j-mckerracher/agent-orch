/** What a workstream's detail shows about its place in the tree: its parent, its sub-workstreams and its reporting chain. */
import { Panel, Pill } from "../../theme";
import { authorText, noteText, verbText } from "../workspace/coordinatorModel";
import { plainRemote } from "../review/pullsModel";
import { formatAt } from "../workspace/time";
import { workstreamStatus, type WsGroup } from "./model";
import { MAX_CHILD_WORKSTREAMS, childSummaryOf, valueOf, type ChildSummary } from "./tree";

const WORK_CHARS = 160;

/** A count the daemon did not give reads "Unknown", never 0. */
const countText = (count: number | null): string => (count === null ? "Unknown" : String(count));

function NewestReport({ summary }: { summary: ChildSummary["newestReport"] }) {
  if (summary.kind === "unknown") return <>Unknown: {summary.reason}</>;
  if (summary.kind === "none") return <>No report yet</>;
  const note = noteText(summary.report);
  return (
    <>
      {verbText(summary.report.verb)}
      {note !== null && `: ${note}`} <small>({formatAt(summary.report.createdAt)})</small>
    </>
  );
}

/** The parent's Overview panel: how many of the 8 sub-workstream slots are used, and one row per sub-workstream. */
export function SubWorkstreamsPanel({
  group,
  subWorkstreams,
  onOpen,
}: {
  group: WsGroup;
  subWorkstreams: readonly WsGroup[];
  onOpen: (id: string) => void;
}) {
  // An unknown count keeps the panel: nothing is known to be absent, so nothing is hidden.
  if (group.parentId !== null || (subWorkstreams.length === 0 && group.activeChildren === 0)) return null;
  return (
    <Panel title="Sub-workstreams" headingLevel={2} className="ws-subs" data-testid="ws-subs">
      <p className="ws-subtle" data-testid="ws-subs-count">
        {group.activeChildren ?? "Unknown"} / {MAX_CHILD_WORKSTREAMS} active
      </p>
      <div className="ws-table-scroll" role="region" aria-label={`Sub-workstreams of ${group.title}`} tabIndex={0}>
        <table className="ws-table">
          <caption className="ws-sr">Sub-workstreams of {group.title}</caption>
          <thead>
            <tr>
              <th scope="col">Sub-workstream</th>
              <th scope="col">Status</th>
              <th scope="col">Open tasks</th>
              <th scope="col">Open requests</th>
              <th scope="col">Newest report</th>
            </tr>
          </thead>
          <tbody>
            {subWorkstreams.map(childSummaryOf).map((summary) => {
              const status = workstreamStatus(summary.group);
              return (
                <tr key={summary.group.id} data-testid="ws-sub-row">
                  <th scope="row">
                    <button type="button" className="ws-parent-link" onClick={() => onOpen(summary.group.id)}>
                      {summary.group.title}
                    </button>
                  </th>
                  <td>
                    <Pill tone={status.tone}>{status.label}</Pill>
                  </td>
                  <td data-testid="ws-sub-open-tasks">{countText(summary.openTasks)}</td>
                  <td data-testid="ws-sub-open-requests">{countText(summary.openRequests)}</td>
                  <td data-testid="ws-sub-report">
                    <NewestReport summary={summary.newestReport} />
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </Panel>
  );
}

/** The sub-workstream's breadcrumb: a button to the parent, or the plain fact that the parent was not found. */
export function ParentLink({ group, parent, onOpen }: { group: WsGroup; parent: WsGroup | null; onOpen: (id: string) => void }) {
  if (group.parentId === null) return null;
  return parent === null ? (
    <p className="ws-subtle" data-testid="ws-parent">
      Parent: not found
    </p>
  ) : (
    <p data-testid="ws-parent">
      <button type="button" className="ws-parent-link" onClick={() => onOpen(parent.id)}>
        Parent: {parent.title}
      </button>
    </p>
  );
}

export function WorkstreamReporting({ group, parent }: { group: WsGroup; parent: WsGroup | null }) {
  const child = group.parentId !== null;
  if (!child && group.state !== "archived") return null;
  const parentName = parent?.title ?? "the parent workstream";
  const coordination = group.coordination;
  const state = valueOf(coordination);
  const unansweredStatus = group.state === "archived" ? "Archived unanswered" : "Open";
  return (
    <Panel
      title={child ? "Parent reporting" : "Coordinator history"}
      headingLevel={2}
      className="ws-parent-reporting"
      data-testid={child ? "ws-parent-reporting" : "ws-coordinator-history"}
    >
      {state === null ? (
        <p role="status">Unknown: {coordination === null || coordination.status === "ok" ? "Not read." : coordination.reason}</p>
      ) : (
        <>
          <h3 className="ws-subhead">{child ? `Requests from ${parentName}` : "Routed requests"}</h3>
          {state.routedRequests.length === 0 ? (
            <p className="ws-subtle">No work has been routed here yet.</p>
          ) : (
            <ul data-testid="ws-routed-requests">
              {state.routedRequests.map((request) => (
                <li key={request.id}>
                  {plainRemote(request.work, WORK_CHARS)} <small>({request.answered ? "Answered" : unansweredStatus}, {formatAt(request.createdAt)})</small>
                </li>
              ))}
            </ul>
          )}
          <h3 className="ws-subhead">{child ? `Reports to ${parentName}` : "Coordinator reports"}</h3>
          {state.reports.length === 0 ? (
            <p className="ws-subtle">Nothing has been reported yet.</p>
          ) : (
            <ul data-testid="ws-parent-reports">
              {state.reports.map((report) => {
                const note = noteText(report);
                return (
                  <li key={report.id}>
                    {authorText(report.author)}: {verbText(report.verb)}
                    {note !== null && ` · ${note}`} <small>({formatAt(report.createdAt)})</small>
                  </li>
                );
              })}
            </ul>
          )}
        </>
      )}
    </Panel>
  );
}

/** The Overview's quiet note, shown only once a cap has refused this workstream a sub-workstream. */
export function CapHitNote({ group }: { group: WsGroup }) {
  const hits = valueOf(group.capHits);
  if (hits === null || hits.depth + hits.breadth === 0) return null;
  const parts = [
    hits.breadth > 0 ? `${hits.breadth} at the limit of ${MAX_CHILD_WORKSTREAMS} active sub-workstreams` : null,
    hits.depth > 0 ? `${hits.depth} because a sub-workstream cannot have its own` : null,
  ].filter((part): part is string => part !== null);
  return (
    <p className="ws-subtle" data-testid="ws-cap-hit-note">
      This workstream was refused a sub-workstream {hits.breadth + hits.depth} {hits.breadth + hits.depth === 1 ? "time" : "times"} ({parts.join(", ")}).
    </p>
  );
}

/** The Technical details line: the counts and the last time, or why they are not known. */
export function CapHitsDetail({ group }: { group: WsGroup }) {
  const capHits = group.capHits;
  if (capHits.status !== "ok") {
    return <li data-testid="ws-cap-hits">Sub-workstream cap hits {capHits.status}: {capHits.reason}</li>;
  }
  const { depth, breadth, lastHitAtMs } = capHits.value;
  return (
    <li data-testid="ws-cap-hits">
      Sub-workstream cap hits: depth {depth}, breadth {breadth}
      {lastHitAtMs !== null && <>, last <time dateTime={new Date(lastHitAtMs).toISOString()}>{formatAt(new Date(lastHitAtMs).toISOString())}</time></>}.
    </li>
  );
}
