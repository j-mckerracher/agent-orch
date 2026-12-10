/**
 * The Workstreams list's select-mode bar: the shared SelectionBar with the tab's changes, and the one dialog Archive
 * asks before anything is sent.
 */
import { useState } from "react";
import type { Action, Outcome } from "../../action";
import { Dialog } from "../../Dialog";
import { SelectionBar } from "../../SelectionBar";
import { Button } from "../../theme";
import { archiveRefusal, writeFailureText } from "./Manage";
import { eligibleFor, workstreamCount, workstreamNoun, type BulkOp, type BulkRun } from "./bulk";
import type { WsGroup } from "./model";

const NOTHING_CHOSEN = "Disabled: select at least one workstream.";

/**
 * What a run tells the person. A failed run names how many changed and each refused row with the daemon's words; the
 * failed rows stay selected, so Retry covers only them.
 */
export function bulkOutcome(op: BulkOp, run: BulkRun): Outcome {
  const settled = run.settled.length;
  const skipped =
    run.skipped.length === 0
      ? ""
      : ` Skipped ${workstreamCount(run.skipped.length)} that can no longer be changed here.`;
  if (run.failed.length === 0) return { kind: "saved", text: `${op.past} ${workstreamCount(settled)}.${skipped}` };
  const refusals = run.failed.map(({ title, failure }) => {
    const plain = op.target === "archived" ? archiveRefusal(failure) : null;
    return `${title}: ${plain ?? writeFailureText(op.label, failure, false)}`;
  });
  return {
    kind: "failed",
    text: `${op.past} ${settled} of ${workstreamCount(settled + run.failed.length)}. ${refusals.join(" ")}${skipped}`,
  };
}

export function BulkBar({
  ops,
  shown,
  chosen,
  lock,
  action,
  onSelectAll,
  onRun,
  onDone,
}: {
  ops: readonly BulkOp[];
  /** The rows the tab shows that take part in bulk changes. "Select all shown" acts on these. */
  shown: readonly WsGroup[];
  /** The effective selection: the selected rows the tab shows. */
  chosen: readonly WsGroup[];
  /** Why no change can run now, or null. */
  lock: string | null;
  action: Action;
  onSelectAll: (on: boolean) => void;
  onRun: (op: BulkOp, rows: readonly WsGroup[]) => void;
  onDone: () => void;
}) {
  const [confirming, setConfirming] = useState<BulkOp | null>(null);
  const confirmRows = confirming === null ? [] : eligibleFor(confirming, chosen);

  return (
    <>
      <SelectionBar
        shown={shown.length}
        chosen={chosen.length}
        reason={lock ?? (chosen.length === 0 ? NOTHING_CHOSEN : null)}
        action={action}
        onSelectAll={onSelectAll}
        onDone={onDone}
        ops={ops.map((op) => {
          const rows = eligibleFor(op, chosen);
          return {
            label: op.label,
            count: rows.length,
            danger: op.confirm,
            onSelect: () => (op.confirm ? setConfirming(op) : onRun(op, rows)),
          };
        })}
      />
      {confirming !== null && (
        <Dialog
          title={`Archive ${workstreamCount(confirmRows.length)}?`}
          onClose={() => setConfirming(null)}
          footer={
            <>
              <Button onClick={() => setConfirming(null)}>Keep {workstreamNoun(confirmRows.length)}</Button>
              <Button
                variant="danger"
                onClick={() => {
                  setConfirming(null);
                  onRun(confirming, confirmRows);
                }}
              >
                Confirm archive (cannot be undone)
              </Button>
            </>
          }
        >
          <ul>
            {confirmRows.map((group) => (
              <li key={group.id}>{group.title}</li>
            ))}
          </ul>
          <p>It becomes read-only, and this cannot be undone.</p>
          <p>Unanswered requests stay in the history, but the coordinator will no longer act on them.</p>
        </Dialog>
      )}
    </>
  );
}
