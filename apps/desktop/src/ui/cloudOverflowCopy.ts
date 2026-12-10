/**
 * All overflow copy (DPES-1296): the reason lines, the held duration, the data boundary, the settings and
 * project-card labels, the degrade strings, and the cloud agent naming. Views import from here; no overflow
 * text is written inline elsewhere. The CLI keeps the same wording in its own function.
 */
import type { PlacementReason } from "../daemon/placement";

export const PLACEMENT_BADGE = "Cloud";
export const PLACEMENT_UNRECOGNISED = "Placement not recognised";
export const REASON_NOT_RECORDED = "Placed on the cloud; the reason was not recorded.";
export const UNKNOWN_REASON_BODY = "this machine is over its limits";
export const RUNNING_PREFIX = "Running in the cloud because ";
export const QUEUED_PREFIX = "Queued for the cloud because ";
export const PLACED_PREFIX = "Placed on the cloud because ";
/** The task state a reason line is worded for: running, queued, or any other state (the run has ended). */
export type PlacementPhase = "running" | "queued" | "other";
export const QUEUED_NEXT_STEP = "The cloud agent runs this task. Its result comes home only through reviewed delivery, never applied automatically.";
export const UNRECOGNISED_NEXT_STEP = "Update this app. It does not recognise the placement the daemon reported, so this task is not shown as cloud or local.";
export const UNREPORTED_AGENT = "Cloud agent not reported.";
export const CLOUD_WAIT_GROUP_TITLE = "Waiting for the cloud";
export const CLOUD_WAIT_GROUP_EMPTY = "No queued task is waiting for the cloud.";

/** The held duration as the reason line states it: "2m 10s", or "45s" under a minute. */
export function heldDuration(heldMs: number): string {
  const seconds = Math.floor(heldMs / 1000);
  if (seconds < 60) return `${seconds}s`;
  return `${Math.floor(seconds / 60)}m ${seconds % 60}s`;
}

const percent = (value: number): string => `${Math.round(value)}%`;

/** The clause after "because", worded from the structured fields. An unknown reason code gets the generic clause. */
export function reasonBody(reason: PlacementReason): string {
  if (reason.source === "cloud_first") return "the Workspace is set to try cloud first";
  switch (reason.reasonCode) {
    case "cpu_over_threshold":
      return `CPU ${percent(reason.observed)} is over the ${percent(reason.limit)} limit`;
    case "memory_over_threshold":
      return `memory ${percent(reason.observed)} is over the ${percent(reason.limit)} limit`;
    case "disk_over_threshold":
      return `disk ${percent(reason.observed)} is over the ${percent(reason.limit)} limit`;
    case "running_agents_at_limit":
      return `running agents are at the limit of ${Math.round(reason.limit)} (${Math.round(reason.observed)} running)`;
    default:
      return UNKNOWN_REASON_BODY;
  }
}

const PREFIX: Readonly<Record<PlacementPhase, string>> = { running: RUNNING_PREFIX, queued: QUEUED_PREFIX, other: PLACED_PREFIX };

/** The reason line for a placed task. A missing reason says so and invents no numbers. */
export function placementReasonLine(reason: PlacementReason | null, phase: PlacementPhase): string {
  if (reason === null) return REASON_NOT_RECORDED;
  const sentence = `${PREFIX[phase]}${reasonBody(reason)}.`;
  return reason.source === "cloud_first" ? sentence : `${sentence} Held ${heldDuration(reason.heldMs)}.`;
}

/** The cloud agent, model and thinking. A name the daemon did not send is left out, never invented. */
export function cloudAgentLine(names: { agent: string | null; model: string | null; thinking: string | null }): string {
  if (names.agent === null) return UNREPORTED_AGENT;
  const parts = [`Cloud agent: ${names.agent}`];
  if (names.model !== null) parts.push(`model ${names.model}`);
  if (names.thinking !== null) parts.push(`thinking ${names.thinking}`);
  return `${parts.join(", ")}.`;
}

const BOUNDARY_TAIL = "What is sent: the repository reference, the pushed base commit, the task's objective and identifiers, and the run settings. The requester is named only when cloud attribution is on. No file content and no secrets.";

/** The data boundary the settings and the project card show beside the cloud agent. */
export function dataBoundarySentence(agent: string | null, model: string | null): string {
  if (agent === null) return `Overflowed tasks run on a cloud agent the daemon did not name. ${BOUNDARY_TAIL}`;
  const who = model === null ? agent : `${agent} (${model})`;
  return `Overflowed tasks run on ${who}. ${BOUNDARY_TAIL}`;
}

/** The count of cloud runs, shown on its own line in the activity panel only when it is above zero. */
export function cloudRunningLine(count: number): string {
  return `${count} running in the cloud`;
}

export const CLOUD_SECTION_TITLE = "When this machine is over its limits";
export const CLOUD_SECTION_INTRO =
  "When CPU, memory, or disk use is over its limit, or this machine is running as many agents as it allows, a waiting task can run in the cloud instead. Tasks held by the project or daemon-wide caps stay here.";
export const CLOUD_SWITCH_LABEL = "Overflow to cloud";
export const CLOUD_SWITCH_HELP = "Turning this off stops new placements in the cloud. Tasks already placed on the cloud still run.";
export const CLOUD_SWITCH_SAVED = "Saved. New tasks follow this setting. Tasks already placed on the cloud still run.";
export const CLOUD_AFTER_MIN = 30;
export const CLOUD_AFTER_LABEL = "Wait before overflow (seconds)";
export const CLOUD_AFTER_HINT = `Whole number, at least ${CLOUD_AFTER_MIN}. A task waits this long on this machine before it moves to the cloud.`;
export const CLOUD_AFTER_ERROR = `Enter a whole number of seconds, at least ${CLOUD_AFTER_MIN}.`;
export const CLOUD_AFTER_SAVED = "Saved. The new wait applies from the next placement check.";

export const PROJECT_OVERFLOW_LABEL = "Allow overflow to cloud";
export const PROJECT_OVERFLOW_HINT = "When this machine is over its limits, a task in this repository may run in the cloud instead of waiting here.";
export const PROJECT_OVERFLOW_OFF = "Cloud execution is off for this project, so its tasks cannot overflow.";
export const PROJECT_CLOUD_EXECUTION_LABEL = "Allow cloud tasks";
export const PROJECT_CLOUD_EXECUTION_HINT = "Allow tasks in this repository to run on cloud agents.";
export const PROJECT_CLOUD_EXECUTION_LOCAL_ONLY = "Requires a pull request delivery mode (direct-pr or no-mistakes).";
export const CLOUD_REPOS_SECTION_TITLE = "Repositories";
export const CLOUD_REPOS_SECTION_INTRO = "Choose which registered repositories may run tasks in the cloud. A repository must use a pull request delivery mode (direct-pr or no-mistakes) first.";
