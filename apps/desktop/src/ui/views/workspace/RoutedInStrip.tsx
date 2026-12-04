import { useEffect, useRef, useState } from "react";
import type { RoutedIn } from "../../../sources/surfaces/types";
import { Button, Disclosure } from "../../theme";
import {
  ROUTED_IN_HELP,
  announcement,
  labelFor,
  readDismissed,
  rowKey,
  rowsFrom,
  routedInHeading,
  saveDismissed,
} from "./routedInModel";

/** Tasks the global conversation routed to this workstream, above the composer. Nothing for the global conversation. */
export function RoutedInStrip({
  snapshot,
  workstream,
  parent = null,
}: {
  snapshot: { routedIn?: RoutedIn[] } | null;
  workstream: boolean;
  /** The parent of a sub-workstream, named by title when known; null for a top-level workstream and for Global. */
  parent?: { title: string | null } | null;
}) {
  const [dismissed, setDismissed] = useState<Set<string>>(() => readDismissed());
  const rows = rowsFrom(snapshot, dismissed);
  const previous = useRef<RoutedIn[] | null>(null);
  const [said, setSaid] = useState("");

  // The live text is always mounted, so a row that arrives later is spoken.
  // Track the full snapshot history so dismissing or finishing a row does not announce an older exposed row.
  useEffect(() => {
    const visible = rowsFrom(snapshot, dismissed);
    const text = announcement(previous.current, visible);
    previous.current = snapshot?.routedIn ?? [];
    if (text) setSaid(text);
  }, [snapshot, dismissed]);

  if (!workstream) return null;

  const heading = routedInHeading(parent);
  const dismissAll = () => {
    setDismissed((current) => {
      const next = new Set(current);
      for (const row of rows) next.add(rowKey(row));
      saveDismissed(next);
      return next;
    });
  };

  return (
    <>
      <p aria-live="polite" className="ws-visually-hidden">
        {said}
      </p>
      {rows.length > 0 && (
        <section aria-label={heading} className="ws-routed-in">
          <div className="ws-routed-in-head">
            <h3>{heading}</h3>
            <Button variant="quiet" onClick={dismissAll}>
              Dismiss
            </Button>
          </div>
          <ul>
            {rows.map((row) => (
              <li key={rowKey(row)}>{labelFor(row)}</li>
            ))}
          </ul>
          <Disclosure summary="Technical details">
            <p className="ws-small">{ROUTED_IN_HELP}</p>
          </Disclosure>
        </section>
      )}
    </>
  );
}
