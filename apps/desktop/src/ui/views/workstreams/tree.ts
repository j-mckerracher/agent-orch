/**
 * Sub-workstreams in the views: the two-level tree, what a parent shows about each child, and the names the cards use.
 * The tree has two levels because the daemon caps depth at 3 with Global as the root, so a row has no grandchildren.
 */
import type { CoordinatorReport, Measured, Workstream, WorkstreamLifecycle } from "../../../sources/surfaces/types";
import type { TaskState } from "../../../daemon/types";
import { TASK_STATES, TERMINAL_STATES, basename } from "../../format";
import type { WsGroup } from "./model";

/** The most sub-workstreams one workstream keeps active: `MAX_CHILD_WORKSTREAMS` in the daemon's core crate. */
export const MAX_CHILD_WORKSTREAMS = 8;

/** "1 sub-workstream", "3 sub-workstreams". */
export function subWorkstreamCount(count: number): string {
  return `${count} ${count === 1 ? "sub-workstream" : "sub-workstreams"}`;
}

export interface TreeRow<T> {
  item: T;
  /** True for a sub-workstream listed under its parent. */
  nested: boolean;
}

/**
 * Lists each parent with its sub-workstreams directly under it, keeping the order of `items` among parents and among
 * the children of one parent. A sub-workstream whose parent is not in `items` (another state's list, or gone) stays
 * where it is, as a row of its own.
 */
export function nestUnderParents<T>(
  items: readonly T[],
  idOf: (item: T) => string,
  parentIdOf: (item: T) => string | null,
): Array<TreeRow<T>> {
  const topLevel = new Set(items.filter((item) => parentIdOf(item) === null).map(idOf));
  const nestedUnder = (item: T): string | null => {
    const parent = parentIdOf(item);
    return parent !== null && topLevel.has(parent) ? parent : null;
  };
  const children = new Map<string, T[]>();
  for (const item of items) {
    const parent = nestedUnder(item);
    if (parent !== null) children.set(parent, [...(children.get(parent) ?? []), item]);
  }
  return items.flatMap((item) =>
    nestedUnder(item) !== null
      ? []
      : [{ item, nested: false }, ...(children.get(idOf(item)) ?? []).map((child) => ({ item: child, nested: true }))],
  );
}

const textOf = (group: Pick<WsGroup, "title" | "projectIds">): string =>
  `${group.title} ${group.projectIds.map(basename).join(" ")}`.toLowerCase();

/**
 * The rows of one state's tab. A search keeps the matching rows; a matching sub-workstream keeps its parent in view,
 * and a matching parent keeps all its sub-workstreams as context.
 */
export function visibleGroups(groups: readonly WsGroup[], state: WorkstreamLifecycle, search: string): Array<TreeRow<WsGroup>> {
  const inState = groups.filter((group) => group.state === state);
  const needle = search.trim().toLowerCase();
  const keep =
    needle === ""
      ? null
      : (() => {
          const matched = new Set(inState.filter((group) => textOf(group).includes(needle)).map((group) => group.id));
          const kept = new Set(matched);
          for (const group of inState) {
            if (group.parentId === null) continue;
            if (matched.has(group.id)) kept.add(group.parentId);
            if (matched.has(group.parentId)) kept.add(group.id);
          }
          return kept;
        })();
  return nestUnderParents(
    keep === null ? inState : inState.filter((group) => keep.has(group.id)),
    (group) => group.id,
    (group) => group.parentId,
  );
}

/** The parent group of a sub-workstream and the non-archived sub-workstreams of a parent, in list order. */
export function relativesOf(groups: readonly WsGroup[], group: WsGroup): { parent: WsGroup | null; children: WsGroup[] } {
  return {
    parent: group.parentId === null ? null : (groups.find((other) => other.id === group.parentId) ?? null),
    children: groups.filter((other) => other.parentId === group.id && other.state !== "archived"),
  };
}

const OPEN_STATES: readonly TaskState[] = TASK_STATES.filter((state) => !TERMINAL_STATES.has(state));

/** Tasks not yet finished, or null while the counts are unknown. */
export function openTasksOf(group: Pick<WsGroup, "counts">): number | null {
  if (group.counts.status !== "ok") return null;
  const counts = group.counts.value;
  return OPEN_STATES.reduce((sum, state) => sum + counts[state], 0);
}

/** One row of a parent's Sub-workstreams panel. A value the daemon did not give is `null`, never zero. */
export interface ChildSummary {
  group: WsGroup;
  openTasks: number | null;
  openRequests: number | null;
  /** `none` is a real answer (no report yet); `unknown` carries why the reports could not be read. */
  newestReport: { kind: "report"; report: CoordinatorReport } | { kind: "none" } | { kind: "unknown"; reason: string };
}

export function childSummaryOf(child: WsGroup): ChildSummary {
  const coordination = child.coordination;
  if (coordination?.status !== "ok") {
    return {
      group: child,
      openTasks: openTasksOf(child),
      openRequests: null,
      newestReport: { kind: "unknown", reason: coordination === null ? "Not read." : coordination.reason },
    };
  }
  const [newest] = coordination.value.reports;
  return {
    group: child,
    openTasks: openTasksOf(child),
    openRequests: coordination.value.openRequests,
    newestReport: newest === undefined ? { kind: "none" } : { kind: "report", report: newest },
  };
}

/** What a card or a Review row calls a workstream, objective or repository by its daemon id. */
export interface NameDirectory {
  /** Titles by daemon id: workstreams and their objectives. */
  names: ReadonlyMap<string, string>;
  /** The parent's id by the id of each sub-workstream. */
  parents: ReadonlyMap<string, string>;
}

export function nameDirectoryOf(workstreams: readonly Workstream[]): NameDirectory {
  const names = new Map<string, string>();
  const parents = new Map<string, string>();
  for (const ws of workstreams) {
    const id = ws.workstreamId ?? ws.id;
    names.set(id, ws.title);
    if (ws.parentId !== null) parents.set(id, ws.parentId);
    if (ws.objectives.status === "ok") for (const objective of ws.objectives.value) names.set(objective.id, objective.title);
  }
  return { names, parents };
}

/**
 * Where a workstream sits, named for the person: its title, or `parent › child` for a sub-workstream. A title that is
 * not loaded reads as a gap, never as the id.
 */
export function workstreamPath(id: string, { names, parents }: NameDirectory): string {
  const parentId = parents.get(id);
  const title = names.get(id) ?? (parentId === undefined ? "Workstream (name not available)" : "Sub-workstream (name not available)");
  if (parentId === undefined) return title;
  return `${names.get(parentId) ?? "Parent workstream (name not available)"} › ${title}`;
}

/** Narrows a measured value to its value, or null when it was not read. */
export function valueOf<T>(measured: Measured<T> | null): T | null {
  return measured !== null && measured.status === "ok" ? measured.value : null;
}
