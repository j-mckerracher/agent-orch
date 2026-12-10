/**
 * Cloud placement (DPES-1296): the typed model for the `placement`, `placement_reason` and `placement_target`
 * fields on `queue.snapshot` entries and on task records. Unknown values degrade here, so no view has to guess:
 * an unknown `placement` is `unrecognised`, never cloud or local; a missing or malformed reason is `null`; an
 * unknown `reason_code` is kept as text and worded generically by `cloudOverflowCopy`.
 */
import type { TaskRecord } from "./types";

export type PlacementReason =
  | { source: "cloud_first" }
  | { source: "load" | "admission"; reasonCode: string; observed: number; limit: number; heldMs: number };

/** The cloud agent, model and thinking a placed task runs with. */
export interface PlacementTarget {
  agent: string;
  model: string;
  thinking: string;
}

export type Placement =
  | { kind: "local" }
  | { kind: "cloud"; reason: PlacementReason | null; target: PlacementTarget | null }
  | { kind: "unrecognised" };

const LOCAL: Placement = { kind: "local" };

const isFiniteNumber = (value: unknown): value is number => typeof value === "number" && Number.isFinite(value);
const isWholeMs = (value: unknown): value is number => typeof value === "number" && Number.isInteger(value) && value >= 0;
const isText = (value: unknown): value is string => typeof value === "string" && value !== "";

/** The reason, or null when it is missing or does not have the wire shape. Never invents a number. */
export function parsePlacementReason(value: unknown): PlacementReason | null {
  if (typeof value !== "object" || value === null || !("source" in value)) return null;
  const { source } = value;
  if (source === "cloud_first") return { source };
  if (source !== "load" && source !== "admission") return null;
  if (!("reason_code" in value && "observed" in value && "limit" in value && "held_ms" in value)) return null;
  const { reason_code: reasonCode, observed, limit, held_ms: heldMs } = value;
  if (!isText(reasonCode) || !isFiniteNumber(observed) || !isFiniteNumber(limit) || !isWholeMs(heldMs)) return null;
  return { source, reasonCode, observed, limit, heldMs };
}

/** The target, or null when it is missing or any of its names is not text. */
export function parsePlacementTarget(value: unknown): PlacementTarget | null {
  if (typeof value !== "object" || value === null) return null;
  const wire = value as Partial<PlacementTarget>;
  if (!isText(wire.agent) || !isText(wire.model) || !isText(wire.thinking)) return null;
  return { agent: wire.agent, model: wire.model, thinking: wire.thinking };
}

/**
 * The placement of one queue entry or task record. A missing `placement` (an older daemon) or `null` is local.
 * A `placement` that is neither `null` nor `"cloud"` is unrecognised, and is never shown as cloud or local.
 */
export function parsePlacement(entry: { placement?: unknown; placement_reason?: unknown; placement_target?: unknown }): Placement {
  if (entry.placement === undefined || entry.placement === null) return LOCAL;
  if (entry.placement !== "cloud") return { kind: "unrecognised" };
  return { kind: "cloud", reason: parsePlacementReason(entry.placement_reason), target: parsePlacementTarget(entry.placement_target) };
}

/** The placement a task record carries. Task records have no target; the queue snapshot is the source for that. */
export function placementOfTask(task: TaskRecord): Placement {
  return parsePlacement(task);
}
