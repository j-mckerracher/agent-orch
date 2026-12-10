/**
 * The bar a list shows in select mode: "Select all shown", the count, one button per bulk change, and Done. A list
 * owns its selection, runs the changes and asks for any confirmation itself; the bar only lays them out and shows the
 * run's result through ActionStatus.
 */
import { useId } from "react";
import { ActionStatus, type Action } from "./action";
import { Button } from "./theme";
import "./SelectionBar.css";

export interface SelectionOp {
  label: string;
  /** How many chosen rows the change would act on, shown on its button. */
  count: number;
  danger?: boolean;
  onSelect: () => void;
}

/** The selection with `ids` added or removed. Select mode off (null) stays off. */
export function setIds(selection: ReadonlySet<string> | null, ids: readonly string[], on: boolean): Set<string> | null {
  if (selection === null) return null;
  const next = new Set(selection);
  for (const id of ids) {
    if (on) next.add(id);
    else next.delete(id);
  }
  return next;
}

export function SelectionBar({
  shown,
  chosen,
  ops,
  reason,
  action,
  onSelectAll,
  onDone,
}: {
  /** How many rows the list shows that can be chosen. */
  shown: number;
  /** How many of those are chosen. */
  chosen: number;
  ops: readonly SelectionOp[];
  /** Why no change can run now, or null. Shown once, beneath the buttons it disables. */
  reason: string | null;
  action: Action;
  onSelectAll: (on: boolean) => void;
  onDone: () => void;
}) {
  const reasonId = useId();
  const allOn = shown > 0 && chosen === shown;
  return (
    <div className="selection-bar" role="group" aria-label="Bulk actions">
      <label className="selection-bar-all">
        <input
          type="checkbox"
          checked={allOn}
          disabled={shown === 0 || action.pending}
          ref={(node) => {
            if (node) node.indeterminate = chosen > 0 && !allOn;
          }}
          onChange={() => onSelectAll(!allOn)}
        />
        Select all shown
      </label>
      <span className="selection-bar-count">{chosen} selected</span>
      {ops.map((op) => (
        <Button
          key={op.label}
          variant={op.danger ? "danger" : "secondary"}
          disabled={reason !== null}
          aria-describedby={reason === null ? undefined : reasonId}
          onClick={op.onSelect}
        >
          {op.label} {op.count}
        </Button>
      ))}
      <Button variant="quiet" disabled={action.pending} onClick={onDone}>
        Done
      </Button>
      {reason !== null && (
        <span className="selection-bar-reason" id={reasonId}>
          {reason}
        </span>
      )}
      <ActionStatus action={action} />
    </div>
  );
}
