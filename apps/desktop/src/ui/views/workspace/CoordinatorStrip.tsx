import type { CoordinatorState } from "../../../sources/surfaces/types";
import {
  COORDINATOR_HEADING,
  NO_SCOPE_TEXT,
  REPORTS_HEADING,
  REQUESTS_HEADING,
  countsText,
  noteText,
  openRequestsOf,
  reportLabel,
  reportsOf,
  requestLabel,
  stateFrom,
} from "./coordinatorModel";

/**
 * A workstream coordinator's scope, the work it owns and its newest reports, above the composer (DPES-1108). Nothing
 * when the daemon sends no coordinator state. Notes are agent text: rendered as text, never as markdown.
 */
export function CoordinatorStrip({ snapshot }: { snapshot: { coordinator?: CoordinatorState } | null }) {
  const state = stateFrom(snapshot);
  if (state === null) return null;

  const requests = openRequestsOf(state);
  const reports = reportsOf(state);

  return (
    <section aria-label={COORDINATOR_HEADING} className="ws-coordinator">
      <h3>{COORDINATOR_HEADING}</h3>
      <p>Scope: {state.scopeSentence ?? NO_SCOPE_TEXT}</p>
      <p className="ws-small">{countsText(state)}</p>
      {requests.length > 0 && (
        <>
          <h4>{REQUESTS_HEADING}</h4>
          <ul aria-label={REQUESTS_HEADING}>
            {requests.map((request) => (
              <li key={request.id}>{requestLabel(request)}</li>
            ))}
          </ul>
        </>
      )}
      {reports.length > 0 && (
        <>
          <h4>{REPORTS_HEADING}</h4>
          <ul aria-label={REPORTS_HEADING}>
            {reports.map((report) => {
              const note = noteText(report);
              return (
                <li key={report.id}>
                  {reportLabel(report)}
                  {note !== null && <span className="ws-coordinator-note">{note}</span>}
                </li>
              );
            })}
          </ul>
        </>
      )}
    </section>
  );
}
