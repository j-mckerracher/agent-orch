/**
 * Bulk lifecycle changes on the Workstreams list: which change each tab offers, and the pure rules that decide what a
 * run sends. The bar is in `BulkBar.tsx`; the list and the selection state are in `WorkstreamsView.tsx`.
 */
import { asDaemonError, type DaemonError } from "../../../daemon/errors";
import type { WorkstreamLifecycle } from "../../../sources/surfaces/types";
import { reloadWorkstreams, type WsGroup } from "./model";
import { visibleGroups } from "./tree";

export interface BulkOp {
  /** The button's word, and the word a failure names. */
  label: string;
  /** The pending text while a run goes on. */
  doing: string;
  /** The saved text, e.g. "Suspended 2 workstreams.". */
  past: string;
  /** The lifecycle state every chosen row is moved to. */
  target: WorkstreamLifecycle;
  /** Archive is terminal: a dialog lists the rows and says so before anything is sent. */
  confirm: boolean;
}

/** The changes each list tab offers. Archived rows are read-only, so that tab offers none. */
export const BULK_OPS: Record<WorkstreamLifecycle, readonly BulkOp[]> = {
  active: [
    { label: "Suspend", doing: "Suspending", past: "Suspended", target: "suspended", confirm: false },
    { label: "Archive", doing: "Archiving", past: "Archived", target: "archived", confirm: true },
  ],
  suspended: [
    { label: "Resume", doing: "Resuming", past: "Resumed", target: "active", confirm: false },
    { label: "Archive", doing: "Archiving", past: "Archived", target: "archived", confirm: true },
  ],
  archived: [],
};

export const workstreamNoun = (count: number): string => (count === 1 ? "workstream" : "workstreams");
export const workstreamCount = (count: number): string => `${count} ${workstreamNoun(count)}`;

/** A row takes part in bulk changes when it is not archived and its details were read. */
export function selectable(group: Pick<WsGroup, "state" | "unreadReason">): boolean {
  return group.state !== "archived" && group.unreadReason === null;
}

/** The rows the tab shows that take part in bulk changes, in list order. "Select all shown" covers these. */
export function shownRows(groups: readonly WsGroup[], tab: WorkstreamLifecycle, search: string): WsGroup[] {
  return visibleGroups(groups, tab, search)
    .map((row) => row.item)
    .filter(selectable);
}

/** The effective selection: the selected rows the tab shows. Nothing stores a copy of it. */
export function chosenRows(shown: readonly WsGroup[], selection: ReadonlySet<string> | null): WsGroup[] {
  return selection === null ? [] : shown.filter((group) => selection.has(group.id));
}

/** The chosen rows an op would change: the ones not already in its target state. */
export function eligibleFor(op: BulkOp, chosen: readonly WsGroup[]): WsGroup[] {
  return chosen.filter((group) => group.state !== op.target);
}

export interface BulkRun {
  /** Ids now in the target state: changed by this run, or already there. */
  settled: string[];
  /** Ids no longer listed, or no longer selectable. Nothing was sent for them. */
  skipped: string[];
  /** Ids the daemon refused, with its refusal. */
  failed: Array<{ id: string; title: string; failure: DaemonError }>;
}

type Update = (target: { id: string; revision: number }, change: { state: WorkstreamLifecycle }) => Promise<unknown>;

/** The daemon refuses to archive a workstream that has a non-archived child, so archive sends the deepest rows first. */
function deepestFirst(ids: readonly string[], groups: readonly WsGroup[]): string[] {
  const parentOf = new Map(groups.map((group) => [group.id, group.parentId]));
  const depth = (id: string): number => {
    let levels = 0;
    for (let parent = parentOf.get(id) ?? null; parent !== null && levels < groups.length; parent = parentOf.get(parent) ?? null) levels++;
    return levels;
  };
  return [...ids].sort((a, b) => depth(b) - depth(a));
}

/**
 * Moves each workstream to the op's target, one update at a time in the order given. It holds ids only: each row's
 * revision and state are read from `latest` when its turn comes. So a retry after a partial failure skips the rows that
 * already changed and sends only the ones that failed.
 */
export async function runBulk(op: BulkOp, ids: readonly string[], latest: () => readonly WsGroup[], update: Update): Promise<BulkRun> {
  const run: BulkRun = { settled: [], skipped: [], failed: [] };
  for (const id of op.target === "archived" ? deepestFirst(ids, latest()) : ids) {
    const group = latest().find((item) => item.id === id);
    if (group?.state === op.target) run.settled.push(id);
    else if (!group || !selectable(group)) run.skipped.push(id);
    else {
      try {
        await update({ id, revision: group.revision }, { state: op.target });
        run.settled.push(id);
      } catch (error) {
        run.failed.push({ id, title: group.title, failure: asDaemonError(error) });
      }
    }
  }
  reloadWorkstreams();
  return run;
}
