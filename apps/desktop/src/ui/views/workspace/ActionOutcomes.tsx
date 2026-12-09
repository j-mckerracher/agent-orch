import type { ActionOutcome } from "../../../sources/surfaces/types";

/** The words for each disposition. A disposition this build does not know is shown as the daemon wrote it. */
const LABELS: Record<string, string> = {
  executed: "Done",
  pending_approval: "Waiting for your approval",
  approved: "Approved, not run yet",
  refused: "Refused",
  failed: "Failed",
  parse_failed: "Not read",
};

/**
 * What the daemon recorded for each action of one reply (DPES-1359). These lines come from the daemon's
 * record. The reply's own account of its actions does not change them.
 */
export function ActionOutcomes({ outcomes }: { outcomes: readonly ActionOutcome[] }) {
  return (
    <section className="ws-action-group ws-action-outcomes" aria-label="What the daemon recorded for this reply">
      <ul>
        {outcomes.map((outcome, index) => (
          <li key={index}>
            <strong>{LABELS[outcome.disposition] ?? outcome.disposition}</strong>: {outcome.kind ?? "the action block"}
            {outcome.reason !== undefined && (
              <>
                {" — "}
                <span style={{ whiteSpace: "pre-wrap" }}>{outcome.reason}</span>
              </>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}
