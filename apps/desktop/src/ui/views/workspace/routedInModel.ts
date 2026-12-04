/** Pure parts of the routed-in strip (DPES-1105 Phase 6a). Titles and state words only: no path, token or session output. */
import type { RoutedIn } from "../../../sources/surfaces/types";
import { formatAt } from "./time";

export const ROUTED_IN_HEADING = "Routed here by the global orchestrator";

/** A sub-workstream is routed to by its parent, so its heading names the parent. `null` is a top-level workstream. */
export const routedInHeading = (parent: { title: string | null } | null): string =>
  parent === null ? ROUTED_IN_HEADING : `Routed here by ${parent.title ?? "the parent workstream"}`;
export const ROUTED_IN_HELP =
  "Active tasks routed from approved global proposals. Finished tasks leave automatically, or dismiss them here.";
export const ROUTED_IN_MAX_ROWS = 3;
export const ROUTED_IN_DISMISSED_KEY = "mcao.routedIn.dismissed";

const TERMINAL_STATES: Record<string, true> = {
  succeeded: true,
  cancelled: true,
};

export const rowKey = (row: RoutedIn): string => `${row.taskId}:${row.routedAt}`;

/** Active, non-dismissed rows: the newest few, in the daemon's order. An absent or empty field shows nothing. */
export const rowsFrom = (
  snapshot: { routedIn?: RoutedIn[] } | null | undefined,
  dismissed?: ReadonlySet<string>,
): RoutedIn[] =>
  (snapshot?.routedIn ?? [])
    .filter((row) => !TERMINAL_STATES[row.state] && !dismissed?.has(rowKey(row)))
    .slice(0, ROUTED_IN_MAX_ROWS);

export function readDismissed(storage: Pick<Storage, "getItem"> | null = safeStorage()): Set<string> {
  try {
    const raw = storage?.getItem(ROUTED_IN_DISMISSED_KEY);
    if (!raw) return new Set();
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return new Set();
    return new Set(parsed.filter((item): item is string => typeof item === "string"));
  } catch {
    return new Set();
  }
}

export function saveDismissed(keys: ReadonlySet<string>, storage: Pick<Storage, "setItem"> | null = safeStorage()): void {
  try {
    // Bound stored keys so localStorage does not grow without limit.
    storage?.setItem(ROUTED_IN_DISMISSED_KEY, JSON.stringify([...keys].slice(-200)));
  } catch {
    // Private/restricted storage is non-fatal; in-memory dismissal still works.
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof window !== "undefined" ? (window.localStorage ?? null) : null;
  } catch {
    return null;
  }
}

/** `t-12ab (Fix the login bug), queued, 10:04 PM EST`. The state is text, never only a colour. */
export const labelFor = (row: RoutedIn): string => `${row.taskId} (${row.title}), ${row.state}, ${formatAt(row.routedAt)}`;

/**
 * What to say when a row arrives. The first read (`prev` null) says nothing, so opening a workstream does not
 * announce its existing rows. Only the newest arrival is spoken; the rest stay visible.
 */
export function announcement(prev: RoutedIn[] | null, next: RoutedIn[]): string | null {
  if (prev === null) return null;
  const seen = new Set(prev.map((row) => row.taskId));
  const arrived = next.find((row) => !seen.has(row.taskId));
  return arrived ? `Routed here: ${labelFor(arrived)}` : null;
}
