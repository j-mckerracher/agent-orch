/**
 * Layout and station states for the workstream Progress Map (DPES-1290). Pure and DOM-free so
 * it can be tested. Every task of a workstream gets a station. Depth is the longest chain of
 * predecessors inside the workstream, so independent tasks sit at depth 0. A depth wraps into
 * sub-columns of MAX_STACK_ROWS stations, and every dependency is a cubic Bezier. The text list
 * stays the complete accessible equivalent and is the only view on narrow layouts.
 */
import type { WsTask } from "./model";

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

const FIRST_DEPTH_X = LEFT_RAIL_W + 44;
const MIN_WIDTH = 680;
const MIN_HEIGHT = 110;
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

export interface GraphNode {
  task: WsTask;
  /** Depth: the longest chain of in-workstream predecessors above this task. */
  layer: number;
  subCol: number;
  subRow: number;
  /** Station center, in drawing units. */
  x: number;
  y: number;
  visualState: StationVisualState;
  criticalPath: boolean;
  /** The task waits on a predecessor this workstream does not carry. */
  hasExternalDeps: boolean;
  agentKey: string;
}

export interface GraphEdge {
  from: string;
  to: string;
  path: string;
  criticalPath: boolean;
}

export interface GraphLayout {
  nodes: GraphNode[];
  edges: GraphEdge[];
  width: number;
  height: number;
  /** Tasks that depend on, or are depended on by, another task of the workstream. */
  connected: number;
  /** Tasks left out of the drawing because of `MAX_GRAPH_NODES`. */
  omitted: number;
  /** A dependency cycle was found; the layers are a best effort. */
  cyclic: boolean;
  /** Succeeded tasks, and all tasks, drawn or not. */
  done: number;
  total: number;
  /** Drawn stations on the open critical path. */
  criticalCount: number;
  /** Every task of the workstream, drawn or not, by station state. */
  stateCounts: Record<StationVisualState, number>;
  /** Every task of the workstream, drawn or not, by agent key; most tasks first. */
  agents: { key: string; count: number }[];
}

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

export function layoutGraph(tasks: readonly WsTask[]): GraphLayout {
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

  // Shallow tasks come first, so the cap drops the deepest tail of a long chain.
  const drawn = [...tasks]
    .sort((a, b) => depthOf.get(a.id)! - depthOf.get(b.id)! || a.id.localeCompare(b.id))
    .slice(0, MAX_GRAPH_NODES);

  // Longest chain of open stations. `drawn` is in depth order, so a predecessor is settled first.
  const openIds = new Set(drawn.filter((task) => OPEN[visualById.get(task.id)!]).map((task) => task.id));
  const longest = new Map<string, number>();
  const previous = new Map<string, string>();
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
  const criticalIds = new Set<string>();
  const criticalEdges = new Set<string>();
  if (end !== undefined && ((longest.get(end) ?? 0) >= 2 || openIds.size === 1)) {
    for (let cur: string | undefined = end; cur !== undefined && !criticalIds.has(cur); cur = previous.get(cur)) {
      criticalIds.add(cur);
      const prev = previous.get(cur);
      if (prev !== undefined) criticalEdges.add(`${prev}>${cur}`);
    }
  }
  // One column per depth; a column wraps into sub-columns of MAX_STACK_ROWS stations.
  const columns = new Map<number, WsTask[]>();
  for (const task of drawn) {
    const d = depthOf.get(task.id)!;
    const column = columns.get(d) ?? [];
    column.push(task);
    columns.set(d, column);
  }
  const maxDepth = drawn.reduce((max, task) => Math.max(max, depthOf.get(task.id)!), -1);
  const depthX = new Map<number, number>();
  let cursor = FIRST_DEPTH_X;
  let maxRows = 1;
  for (let d = 0; d <= maxDepth; d += 1) {
    const members = columns.get(d) ?? [];
    depthX.set(d, cursor);
    cursor += Math.max(1, Math.ceil(members.length / MAX_STACK_ROWS)) * SUB_COL_W + DEPTH_GAP;
    maxRows = Math.max(maxRows, Math.min(MAX_STACK_ROWS, members.length));
  }

  const nodes: GraphNode[] = [];
  for (let d = 0; d <= maxDepth; d += 1) {
    (columns.get(d) ?? []).forEach((task, index) => {
      const subCol = Math.floor(index / MAX_STACK_ROWS);
      const subRow = index % MAX_STACK_ROWS;
      nodes.push({
        task,
        layer: d,
        subCol,
        subRow,
        x: depthX.get(d)! + subCol * SUB_COL_W,
        y: LANE_PAD_TOP + subRow * ROW_H,
        visualState: visualById.get(task.id)!,
        criticalPath: criticalIds.has(task.id),
        hasExternalDeps: task.dependencies.some((id) => !byId.has(id)),
        agentKey: agentKeyOf(task),
      });
    });
  }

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
          criticalPath: criticalEdges.has(`${id}>${node.task.id}`),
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

  return {
    nodes,
    edges,
    width: nodes.length === 0 ? 0 : Math.max(MIN_WIDTH, cursor + 24),
    height: nodes.length === 0 ? 0 : Math.max(MIN_HEIGHT, LANE_PAD_TOP + maxRows * ROW_H + LANE_PAD_BOT),
    connected,
    omitted: tasks.length - drawn.length,
    cyclic,
    done: stateCounts.succeeded,
    total: tasks.length,
    criticalCount: criticalIds.size,
    stateCounts,
    agents,
  };
}
