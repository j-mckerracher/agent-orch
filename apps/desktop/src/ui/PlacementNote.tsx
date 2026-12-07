/**
 * A cloud-placed task's badge, reason line and runner (DPES-1296). The badge and every line are text in the DOM, so
 * colour is never the only sign. A placement the app does not recognise is said so, never shown as cloud or local.
 * The reason line is worded for the task's state: running, queued, or placed after the run ended.
 */
import type { Placement } from "../daemon/placement";
import type { TaskState } from "../daemon/types";
import { PLACEMENT_BADGE, PLACEMENT_UNRECOGNISED, cloudAgentLine, placementReasonLine, type PlacementPhase } from "./cloudOverflowCopy";
import { Pill } from "./theme";

export function PlacementNote({ placement, state }: { placement: Placement; state: TaskState }) {
  if (placement.kind === "local") return null;
  if (placement.kind === "unrecognised") return <Pill tone="warn">{PLACEMENT_UNRECOGNISED}</Pill>;
  const phase: PlacementPhase = state === "Queued" ? "queued" : state === "Running" ? "running" : "other";
  return (
    <div className="placement-note" data-testid="placement-note">
      <Pill tone="info">{PLACEMENT_BADGE}</Pill>
      <div className="muted">{placementReasonLine(placement.reason, phase)}</div>
      {placement.target !== null && <div className="muted">{cloudAgentLine(placement.target)}</div>}
    </div>
  );
}
