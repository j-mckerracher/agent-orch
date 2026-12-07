/**
 * Layout and station states for the workstream Progress Map (DPES-1290, DPES-1291). Pure and DOM-free so
 * it can be tested. Every task of a workstream gets a station. Depth is the longest chain of predecessors
 * across the lanes, so independent tasks sit at depth 0. A lane is the workstream itself or one of its
 * sub-workstreams; lanes share depth columns. A depth wraps into sub-columns of MAX_STACK_ROWS stations,
 * and every dependency is a cubic Bezier. The completion grid draws every task as one square. The text list
 * stays the complete accessible equivalent and is the only view on narrow layouts.
 */
import type { WsGroup, WsTask } from "./model";

/** More stations than this make the drawing unreadable; the Tasks list still names every task. */
export const MAX_GRAPH_NODES = 80;
/** Stations stacked in one sub-column before a depth wraps into the next sub-column. */
export const MAX_STACK_ROWS = 4;
export const SUB_COL_W = 104;
export const DEPTH_GAP = 40;
export const ROW_H = 54;
export const LEFT_RAIL_W = 176;
export const LANE_PAD_TOP = 30;
export const LANE_PAD_BOT = 28;
export const STATION_R = 10;
export const CRITICAL_R = 11;
/** Space between two lane bands, and between two grid sections. */
export const LANE_GAP = 10;
export const TILE_SIZE = 18;
export const TILE_GAP = 4;
export const GRID_DEFAULT_WIDTH = 920;

const FIRST_DEPTH_X = LEFT_RAIL_W + 44;
const MIN_WIDTH = 680;
/** A lane with no drawn station, and a lane that could not be read, are this tall. */
const EMPTY_LANE_HEIGHT = 72;
/** Outer margin of the completion grid; each section's header sits above its tiles. */
const GRID_MARGIN = 16;
const GRID_HEADER_H = 26;
const GRID_BOTTOM_PAD = 12;
/** A grid section with no tiles, which is every unreadable one. */
const GRID_EMPTY_HEIGHT = 48;
/** The grid body is never narrower than this, so it always has a usable number of columns. */
const GRID_MIN_BODY_W = 240;
/** Six `--ws-agent-N` colors; "Color by Agent" picks one per agent key. */
const AGENT_PALETTE_SIZE = 6;

/** One state per station. Each task state maps to exactly one of these, so no state folds into another. */
export type StationVisualState =
  | "succeeded"
  | "running"
  | "stalled"
  | "verifying"
  | "waiting"
  | "verification_failed"
  | "failed"
  | "cancelled"
  | "ready"
  | "queued";

/** States that still need work. The longest chain of them is the open critical path. */
const OPEN: Record<StationVisualState, boolean> = {
  succeeded: false,
  running: true,
  stalled: true,
  verifying: true,
  waiting: true,
  verification_failed: true,
  failed: true,
  cancelled: false,
  ready: true,
  queued: true,
};

export function stationVisualStateOf(task: WsTask, byId: ReadonlyMap<string, WsTask>): StationVisualState {
  if (task.state === "Succeeded") return "succeeded";
  if (task.state === "Cancelled") return "cancelled";
  if (task.state === "VerificationFailed") return "verification_failed";
  if (task.state === "Failed") return "failed";
  if (task.pendingDecision || task.state === "Waiting") return "waiting";
  if (task.state === "Verifying") return "verifying";
  if (task.state === "Running") return task.stalled ? "stalled" : "running";
  // Created or Queued. A predecessor outside the workstream is unknown, so the task is not ready.
  const predecessorsDone = task.dependencies.every((id) => byId.get(id)?.state === "Succeeded");
  return predecessorsDone ? "ready" : "queued";
}

/** The adapter that last ran the task, else the agent its contract asks for, else "unassigned". */
export function agentKeyOf(task: WsTask): string {
  const adapter = task.workers.at(-1)?.adapter.trim() ?? "";
  return adapter || task.agent.trim() || "unassigned";
}

/** FNV-1a over the key, so an agent keeps its palette slot from one render to the next. */
export function agentColorIndex(agentKey: string): number {
  let hash = 0x811c9dc5;
  for (let i = 0; i < agentKey.length; i += 1) {
    hash = Math.imul(hash ^ agentKey.charCodeAt(i), 0x01000193);
  }
  return (hash >>> 0) % AGENT_PALETTE_SIZE;
}

/** A lane to draw: the workstream itself, or one of its sub-workstreams. */
export interface SubwayLaneInput {
  id: string;
  title: string;
  tasks: readonly WsTask[];
  /** Set when the lane's tasks could not be read. Drawn as "Tasks unknown" with no stations. */
  unreadReason: string | null;
  isChild: boolean;
}

export interface PlacedLane {
  id: string;
  title: string;
  isChild: boolean;
  unreadReason: string | null;
  /** Top of the lane band. The first lane starts at 0. */
  topY: number;
  height: number;
  /** Lane index in input order. Drives the accent color and the alternating band shade. */
  accentIndex: number;
  /** Null when the lane is unreadable: unknown must not read as zero. */
  done: number | null;
  total: number | null;
  /** Rounded percent. 0 when the lane has no tasks. Null when unreadable. */
  pct: number | null;
}

export interface GraphNode {
  task: WsTask;
  /** The lane the station is drawn in. */
  laneId: string;
  /** Depth: the longest chain of predecessors above this task, across lanes. */
  layer: number;
  subCol: number;
  subRow: number;
  /** Station center, in drawing units. */
  x: number;
  y: number;
  visualState: StationVisualState;
  criticalPath: boolean;
  /** The task waits on a predecessor that no readable lane carries. */
  hasExternalDeps: boolean;
  agentKey: string;
}

export interface GraphEdge {
  from: string;
  to: string;
  path: string;
  criticalPath: boolean;
  /** The two tasks sit in different lanes. Such an edge is never critical. */
  crossLane: boolean;
}

export interface MultiLaneGraphLayout {
  lanes: PlacedLane[];
  nodes: GraphNode[];
  edges: GraphEdge[];
  width: number;
  height: number;
  /** Tasks that depend on, or are depended on by, another readable task. */
  connected: number;
  /** Readable tasks left out of the drawing because of `MAX_GRAPH_NODES`. */
  omitted: number;
  /** A dependency cycle was found; the layers are a best effort. */
  cyclic: boolean;
  /** Succeeded tasks, and all readable tasks, drawn or not. */
  done: number;
  total: number;
  /** Drawn stations on any lane's open critical chain. */
  criticalCount: number;
  /** Every readable task, drawn or not, by station state. */
  stateCounts: Record<StationVisualState, number>;
  /** Every readable task, drawn or not, by agent key; most tasks first. */
  agents: { key: string; count: number }[];
}

export type GraphLayout = Omit<MultiLaneGraphLayout, "lanes">;

export interface TextDependency {
  task: WsTask;
  /** Predecessors recorded in this workstream. */
  predecessors: WsTask[];
  /** Predecessor ids that no task of this workstream carries (other project, or unknown). */
  external: string[];
  /** Tasks of this workstream that wait on this one. */
  consumers: WsTask[];
}

export function textDependencies(tasks: readonly WsTask[]): TextDependency[] {
  const byId = new Map(tasks.map((task) => [task.id, task]));
  return tasks.map((task) => ({
    task,
    predecessors: task.dependencies.flatMap((id) => byId.get(id) ?? []),
    external: task.dependencies.filter((id) => !byId.has(id)),
    consumers: tasks.filter((other) => other.dependencies.includes(task.id)),
  }));
}

/** A cubic Bezier from a predecessor to the task that waits on it. A cycle can point backwards; that curve loops over the top. */
function curve(from: GraphNode, to: GraphNode): string {
  if (to.x > from.x + 8) {
    const mid = Math.round((from.x + to.x) / 2);
    return `M ${from.x} ${from.y} C ${mid} ${from.y}, ${mid} ${to.y}, ${to.x} ${to.y}`;
  }
  const lift = Math.min(36, Math.max(18, Math.abs(to.y - from.y) * 0.4 + 16));
  return `M ${from.x} ${from.y} C ${from.x + lift} ${from.y - lift}, ${to.x - lift} ${to.y + lift}, ${to.x} ${to.y}`;
}

/**
 * Each lane's readable tasks, in lane order. An unreadable lane has none, and a task id that an earlier lane
 * already names is dropped, so it is laid out once, in the first lane (D9).
 */
function readableTasksByLane(lanes: readonly SubwayLaneInput[]): WsTask[][] {
  const seen = new Set<string>();
  return lanes.map((lane) => {
    if (lane.unreadReason !== null) return [];
    return lane.tasks.filter((task) => {
      if (seen.has(task.id)) return false;
      seen.add(task.id);
      return true;
    });
  });
}

/** A lane's done, total and percent. An unreadable lane has none: unknown must not read as zero. */
function countsOf(lane: SubwayLaneInput, tasks: readonly WsTask[]): Pick<PlacedLane, "done" | "total" | "pct"> {
  if (lane.unreadReason !== null) return { done: null, total: null, pct: null };
  const done = tasks.filter((task) => task.state === "Succeeded").length;
  return { done, total: tasks.length, pct: tasks.length === 0 ? 0 : Math.round((done * 100) / tasks.length) };
}

function layoutSubway(lanes: readonly SubwayLaneInput[]): { placed: PlacedLane[]; graph: GraphLayout } {
  const readable = readableTasksByLane(lanes);
  const tasks = readable.flat();
  const byId = new Map(tasks.map((task) => [task.id, task]));
  const knownDeps = (task: WsTask) => task.dependencies.filter((id) => byId.has(id) && id !== task.id);
  const visualById = new Map(tasks.map((task) => [task.id, stationVisualStateOf(task, byId)]));
  const hasConsumer = new Set(tasks.flatMap(knownDeps));
  const connected = tasks.filter((task) => knownDeps(task).length > 0 || hasConsumer.has(task.id)).length;

  // A cycle is cut where it closes, so the walk cannot recurse forever.
  const depthOf = new Map<string, number>();
  const visiting = new Set<string>();
  let cyclic = false;
  const depth = (task: WsTask): number => {
    const known = depthOf.get(task.id);
    if (known !== undefined) return known;
    if (visiting.has(task.id)) {
      cyclic = true;
      return 0;
    }
    visiting.add(task.id);
    const value = knownDeps(task).reduce((max, id) => Math.max(max, depth(byId.get(id)!) + 1), 0);
    visiting.delete(task.id);
    depthOf.set(task.id, value);
    return value;
  };
  for (const task of tasks) depth(task);

  // Shallow tasks come first, so the cap drops the deepest tail. Lanes draw in input order until the cap is reached.
  let budget = MAX_GRAPH_NODES;
  const drawnByLane = readable.map((laneTasks) => {
    const drawn = [...laneTasks]
      .sort((a, b) => depthOf.get(a.id)! - depthOf.get(b.id)! || a.id.localeCompare(b.id))
      .slice(0, budget);
    budget -= drawn.length;
    return drawn;
  });
  const drawnCount = MAX_GRAPH_NODES - budget;

  // Within a lane, one column per depth; a column wraps into sub-columns of MAX_STACK_ROWS stations.
  const columnsByLane = drawnByLane.map((drawn) => {
    const columns = new Map<number, WsTask[]>();
    for (const task of drawn) {
      const d = depthOf.get(task.id)!;
      const column = columns.get(d) ?? [];
      column.push(task);
      columns.set(d, column);
    }
    return columns;
  });
  const maxDepth = Math.max(-1, ...drawnByLane.flat().map((task) => depthOf.get(task.id)!));
  // Every lane shares one set of depth columns, so a station lines up with its dependents in other lanes.
  const depthX = new Map<number, number>();
  let cursor = FIRST_DEPTH_X;
  for (let d = 0; d <= maxDepth; d += 1) {
    depthX.set(d, cursor);
    const subCols = Math.max(
      1,
      ...columnsByLane.map((columns) => Math.ceil((columns.get(d)?.length ?? 0) / MAX_STACK_ROWS)),
    );
    cursor += subCols * SUB_COL_W + DEPTH_GAP;
  }

  // The longest open chain of each lane, found inside that lane. Only same-lane tasks join it, so an edge
  // that crosses lanes is never on a chain.
  const criticalIds = new Set<string>();
  const criticalEdges = new Set<string>();
  for (const drawn of drawnByLane) {
    const openIds = new Set(drawn.filter((task) => OPEN[visualById.get(task.id)!]).map((task) => task.id));
    const longest = new Map<string, number>();
    const previous = new Map<string, string>();
    // `drawn` is in depth order, so a predecessor is settled first.
    for (const task of drawn) {
      if (!openIds.has(task.id)) continue;
      let best: string | undefined;
      for (const id of knownDeps(task)) {
        if (openIds.has(id) && (best === undefined || (longest.get(id) ?? 0) > (longest.get(best) ?? 0))) best = id;
      }
      longest.set(task.id, best === undefined ? 1 : (longest.get(best) ?? 0) + 1);
      if (best !== undefined) previous.set(task.id, best);
    }
    let end: string | undefined;
    for (const id of openIds) {
      if (end === undefined || (longest.get(id) ?? 0) > (longest.get(end) ?? 0)) end = id;
    }
    if (end !== undefined && ((longest.get(end) ?? 0) >= 2 || openIds.size === 1)) {
      for (let cur: string | undefined = end; cur !== undefined && !criticalIds.has(cur); cur = previous.get(cur)) {
        criticalIds.add(cur);
        const prev = previous.get(cur);
        if (prev !== undefined) criticalEdges.add(`${prev}>${cur}`);
      }
    }
  }

  const placed: PlacedLane[] = [];
  const nodes: GraphNode[] = [];
  let topY = 0;
  lanes.forEach((lane, index) => {
    const columns = columnsByLane[index];
    const maxRows = Math.max(0, ...[...columns.values()].map((column) => Math.min(MAX_STACK_ROWS, column.length)));
    const height = maxRows === 0 ? EMPTY_LANE_HEIGHT : LANE_PAD_TOP + maxRows * ROW_H + LANE_PAD_BOT;
    placed.push({
      id: lane.id,
      title: lane.title,
      isChild: lane.isChild,
      unreadReason: lane.unreadReason,
      topY,
      height,
      accentIndex: index,
      ...countsOf(lane, readable[index]),
    });
    for (let d = 0; d <= maxDepth; d += 1) {
      (columns.get(d) ?? []).forEach((task, slot) => {
        const subCol = Math.floor(slot / MAX_STACK_ROWS);
        const subRow = slot % MAX_STACK_ROWS;
        nodes.push({
          task,
          laneId: lane.id,
          layer: d,
          subCol,
          subRow,
          x: depthX.get(d)! + subCol * SUB_COL_W,
          y: topY + LANE_PAD_TOP + subRow * ROW_H,
          visualState: visualById.get(task.id)!,
          criticalPath: criticalIds.has(task.id),
          hasExternalDeps: task.dependencies.some((id) => !byId.has(id)),
          agentKey: agentKeyOf(task),
        });
      });
    }
    topY += height + LANE_GAP;
  });

  // A predecessor past the cap has no station, so its dependency is not drawn.
  const position = new Map(nodes.map((node) => [node.task.id, node]));
  const edges: GraphEdge[] = [];
  for (const node of nodes) {
    for (const id of knownDeps(node.task)) {
      const from = position.get(id);
      if (from) {
        edges.push({
          from: id,
          to: node.task.id,
          path: curve(from, node),
          // criticalEdges holds same-lane keys only, so a cross-lane edge is never critical.
          criticalPath: criticalEdges.has(`${id}>${node.task.id}`),
          crossLane: from.laneId !== node.laneId,
        });
      }
    }
  }

  const stateCounts: Record<StationVisualState, number> = {
    succeeded: 0,
    running: 0,
    stalled: 0,
    verifying: 0,
    waiting: 0,
    verification_failed: 0,
    failed: 0,
    cancelled: 0,
    ready: 0,
    queued: 0,
  };
  const agentTasks = new Map<string, number>();
  for (const task of tasks) {
    stateCounts[visualById.get(task.id)!] += 1;
    const key = agentKeyOf(task);
    agentTasks.set(key, (agentTasks.get(key) ?? 0) + 1);
  }
  const agents = [...agentTasks]
    .map(([key, count]) => ({ key, count }))
    .sort((a, b) => b.count - a.count || a.key.localeCompare(b.key));

  const last = placed.at(-1);
  return {
    placed,
    graph: {
      nodes,
      edges,
      width: lanes.length === 0 ? 0 : Math.max(MIN_WIDTH, cursor + 24),
      height: last === undefined ? 0 : last.topY + last.height,
      connected,
      omitted: tasks.length - drawnCount,
      cyclic,
      done: stateCounts.succeeded,
      total: tasks.length,
      criticalCount: criticalIds.size,
      stateCounts,
      agents,
    },
  };
}

/** Lays out every lane on shared depth columns. One readable lane gives the DPES-1290 layout exactly. */
export function layoutMultiLaneGraph(lanes: readonly SubwayLaneInput[]): MultiLaneGraphLayout {
  const { placed, graph } = layoutSubway(lanes);
  return { lanes: placed, ...graph };
}

/** Single self lane, with `lanes` dropped. */
export function layoutGraph(tasks: readonly WsTask[]): GraphLayout {
  return layoutSubway([{ id: "self", title: "", tasks, unreadReason: null, isChild: false }]).graph;
}

/**
 * The lanes a workstream's map draws: the workstream itself when it has tasks or no active child, then one lane
 * per active child in list order.
 */
export function progressLanesOf(group: WsGroup, children: readonly WsGroup[]): SubwayLaneInput[] {
  const active = children.filter((child) => child.state !== "archived");
  const self: SubwayLaneInput = {
    id: group.id,
    title: group.title,
    tasks: group.tasks,
    unreadReason: group.unreadReason,
    isChild: false,
  };
  const lanes: SubwayLaneInput[] = group.tasks.length > 0 || active.length === 0 ? [self] : [];
  for (const child of active) {
    lanes.push({ id: child.id, title: child.title, tasks: child.tasks, unreadReason: child.unreadReason, isChild: true });
  }
  return lanes;
}

export interface GridTile {
  task: WsTask;
  laneId: string;
  /** Top-left corner. */
  x: number;
  y: number;
  size: number;
  visualState: StationVisualState;
  agentKey: string;
}

export interface GridLaneSection {
  id: string;
  title: string;
  isChild: boolean;
  unreadReason: string | null;
  topY: number;
  height: number;
  done: number | null;
  total: number | null;
  pct: number | null;
  tiles: GridTile[];
}

export interface CompletionGridLayout {
  sections: GridLaneSection[];
  width: number;
  height: number;
}

/**
 * The completion grid: every readable task as a square, one section per lane in lane order. There is no cap, and
 * tiles keep each lane's task order rather than depth order.
 */
export function layoutCompletionGrid(lanes: readonly SubwayLaneInput[], width = GRID_DEFAULT_WIDTH): CompletionGridLayout {
  const usableW = Math.max(GRID_MIN_BODY_W, width - 2 * GRID_MARGIN);
  const cols = Math.max(1, Math.floor((usableW + TILE_GAP) / (TILE_SIZE + TILE_GAP)));
  const readable = readableTasksByLane(lanes);
  const byId = new Map(readable.flat().map((task) => [task.id, task]));
  const sections: GridLaneSection[] = [];
  let curY = GRID_MARGIN;
  lanes.forEach((lane, index) => {
    const tasks = readable[index];
    const headerY = curY;
    const tiles: GridTile[] = tasks.map((task, slot) => ({
      task,
      laneId: lane.id,
      x: GRID_MARGIN + (slot % cols) * (TILE_SIZE + TILE_GAP),
      y: headerY + GRID_HEADER_H + Math.floor(slot / cols) * (TILE_SIZE + TILE_GAP),
      size: TILE_SIZE,
      visualState: stationVisualStateOf(task, byId),
      agentKey: agentKeyOf(task),
    }));
    const rows = Math.ceil(tasks.length / cols);
    const height = rows === 0 ? GRID_EMPTY_HEIGHT : GRID_HEADER_H + rows * (TILE_SIZE + TILE_GAP) + GRID_BOTTOM_PAD;
    sections.push({
      id: lane.id,
      title: lane.title,
      isChild: lane.isChild,
      unreadReason: lane.unreadReason,
      topY: headerY,
      height,
      ...countsOf(lane, tasks),
      tiles,
    });
    curY += height + LANE_GAP;
  });
  return { sections, width: sections.length === 0 ? 0 : width, height: sections.length === 0 ? 0 : curY + 8 };
}
