import type { Approval, ForceStopOutcome, Session, SessionEntry, TaskAssignmentWire, TaskRecord, TaskState, VerificationPolicy, WaitingOnWire } from "../daemon/types";
import { NO_HELD, type HeldSets } from "../sources/surfaces/holds";
import type { TaskStall } from "../sources/surfaces/types";
import type { TaskFilter } from "./router";
import type { VerificationEscalation } from "../review/sources";

/** Local-only match for the top bar, the Agents view and the project list: not the project list's three filters. */
export type TaskMatch = "all" | "queued" | "running" | "blocked" | "review" | "terminal" | `state:${string}`;

/** Display name only; the full project id (canonical path) is always shown too. */
export function basename(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/**
 * Fleet and Activity wording for a daemon stall; minutes are whole, floored from `forMs`. The
 * daemon only proves the files stayed unchanged between its last two checks, so the text claims no more.
 */
export function stallText(stall: TaskStall): string {
  return `No events for ${Math.floor(stall.forMs / 60_000)} min; files unchanged since the last check`;
}

/** How a task's verification reads: `None`, or its commands, one per line. */
export function verificationText(verification: VerificationPolicy): string {
  return verification === "None" ? "None" : `Commands: ${verification.Commands.commands.map((argv) => argv.join(" ")).join("; ")}`;
}

/** The stored assignment on one line. The base commit is shortened to 12 characters; an in-place task has none. */
export function assignmentText(assignment: TaskAssignmentWire): string {
  const reasons = assignment.reason_codes.length === 0 ? "none" : assignment.reason_codes.join(", ");
  const base = assignment.base_commit === null ? "in place, no base" : `base ${assignment.base_commit.slice(0, 12)}`;
  return `${assignment.profile} · ${assignment.stage} · reasons: ${reasons} · ${base}`;
}

/** The verifier's escalation on one line: `none` when the run raised nothing; a record this view cannot read is shown as unreadable. */
export function escalationText(escalation: VerificationEscalation | "unreadable" | null): string {
  if (escalation === null) return "none";
  if (escalation === "unreadable") return "recorded but unreadable";
  const change = escalation.status === "unresolved" ? "unresolved change set, every check runs" : "raised";
  const from = escalation.from ?? "no stored profile";
  const reasons = escalation.reasonCodes.length === 0 ? "none" : escalation.reasonCodes.join(", ");
  const paths = escalation.paths.length === 0 ? "none" : escalation.paths.join(", ");
  const more = escalation.pathsTotal > escalation.paths.length ? ` (+${escalation.pathsTotal - escalation.paths.length} more)` : "";
  return `${change}: ${from} -> ${escalation.to} · reasons: ${reasons} · paths: ${paths}${more}`;
}

/** The evidence kinds the stored decision obliges, comma separated. */
export function evidenceText(assignment: TaskAssignmentWire): string {
  return assignment.evidence_obligations.length === 0 ? "none" : assignment.evidence_obligations.join(", ");
}

/** `sha256:` and the first 12 hex characters of a digest; the full value belongs in a title. */
export function shortDigest(digest: string): string {
  const [algorithm, hex] = digest.split(":");
  return hex === undefined ? digest : `${algorithm}:${hex.slice(0, 12)}`;
}

export const TASK_STATES: readonly TaskState[] = [
  "Created",
  "Queued",
  "Running",
  "Waiting",
  "Verifying",
  "Succeeded",
  "VerificationFailed",
  "Failed",
  "Cancelled",
];

/** Display text for a daemon state. The wire value stays `Cancelled`; only the label is US-spelled. */
const STATE_LABELS: Readonly<Record<string, string>> = {
  Cancelled: "Canceled",
  cancelled: "Canceled",
  Waiting: "Waiting for a reply",
};

export function stateLabel(state: string): string {
  return STATE_LABELS[state] ?? state;
}

/** The state text of a task. A Waiting task that waits for its pull request names it (DPES-1108). */
export function taskStateLabel(state: string, waitingOn?: WaitingOnWire | null): string {
  if (state === "Waiting" && waitingOn?.kind === "pull_request") {
    return waitingOn.number === null
      ? "Waiting on its pull request"
      : `Waiting on PR #${waitingOn.number}`;
  }
  return stateLabel(state);
}

export const TERMINAL_STATES: ReadonlySet<TaskState> = new Set([
  "Succeeded",
  "VerificationFailed",
  "Failed",
  "Cancelled",
]);

/** Tasks still active or waiting (Created, Queued, Running, Waiting, Verifying): the top-bar task count. */
export function openTaskCount(tasks: readonly TaskRecord[]): number {
  return tasks.filter((task) => !TERMINAL_STATES.has(task.state)).length;
}

/** States the daemon accepts `tasks.cancel` from; any other state is refused. */
export const CANCELLABLE_STATES: ReadonlySet<TaskState> = new Set([
  "Created",
  "Queued",
  "Running",
  "Waiting",
  "Verifying",
]);

export function canCancel(state: TaskState): boolean {
  return CANCELLABLE_STATES.has(state);
}

const UNCONFIRMED_TEXT: Record<Extract<ForceStopOutcome, { proof: "unconfirmed" }>["reason"], string> = {
  identity_unverifiable: "The agent's process could not be verified, so there is no proof it ended.",
  kill_survivors: "Some of the agent's processes were still alive after the attempt.",
  local_stop_unverified: "Force stop could not confirm that all local processes ended. Some may still be running.",
  owner_not_live: "The daemon could not verify a live cancellation owner, so it could not confirm the agent ended.",
  cloud_stop_pending: "The cloud service has not confirmed the run cancelled.",
  cloud_unreachable: "The cloud service could not complete the request.",
};

/** What a force stop proved, in words. An unconfirmed outcome never claims the task stopped. */
export function forceStopMessage(outcome: ForceStopOutcome, taskState: TaskState): string {
  const state = `The task is ${stateLabel(taskState)}.`;
  switch (outcome.proof) {
    case "cloud_cancelled":
      return `The cloud service confirmed the run cancelled. ${state}`;
    case "unconfirmed":
      return [
        "Force stop is not confirmed.",
        UNCONFIRMED_TEXT[outcome.reason],
        outcome.detail ? `The service reports: ${outcome.detail}.` : null,
        state,
      ]
        .filter(Boolean)
        .join(" ");
  }
}

/** `tasks.archive` takes only finished tasks; any other state is refused with Conflict. */
export function canArchive(state: TaskState): boolean {
  return TERMINAL_STATES.has(state);
}

export const FILTER_LABELS: Array<{ filter: TaskFilter; label: string }> = [
  { filter: "open", label: "Open" },
  { filter: "review", label: "Awaiting review" },
  { filter: "done", label: "Done" },
];

/**
 * The project list's three filters partition its tasks: a task with a requested approval is awaiting review
 * whatever its state, any other finished task is done, and the rest are open.
 */
export function taskBucket(task: TaskRecord, approvals: readonly Approval[]): TaskFilter {
  if (pendingApprovals(approvals).some((approval) => approval.action.task_id === task.contract.id)) return "review";
  return TERMINAL_STATES.has(task.state) ? "done" : "open";
}

export function pendingApprovals(approvals: readonly Approval[]): Approval[] {
  return approvals.filter((approval) => approval.state.state === "requested");
}

/** Proposed actions (DPES-1105) still waiting for a decision. A decided one never counts, whatever list it is in. */
export function pendingProposals<T extends { state: string }>(proposals: readonly T[]): T[] {
  return proposals.filter((proposal) => proposal.state === "pending");
}

/** Questions still waiting for an answer. A deferred question is postponed, so it is not waiting. */
export function openQuestions<T extends { deferredUntil: string | null; state: string }>(questions: readonly T[]): T[] {
  return questions.filter((question) => question.state === "open" && question.deferredUntil === null);
}

/**
 * Pending approvals plus pending proposed actions: one number nav, top bar activity badge show. A held decision
 * (the user postponed it) is not counted, so it matches the Actionable tab; with no `held` every decision counts.
 */
export function pendingDecisionCount(
  approvals: readonly Approval[],
  proposals: readonly { id?: string; state: string }[],
  held: HeldSets = NO_HELD,
  questions: readonly { deferredUntil: string | null; state: string }[] = [],
): number {
  const approvalCount = pendingApprovals(approvals).filter((approval) => !held.tasks.has(approval.action.task_id)).length;
  const proposalCount = pendingProposals(proposals).filter((proposal) => proposal.id === undefined || !held.proposals.has(proposal.id)).length;
  return approvalCount + proposalCount + openQuestions(questions).length;
}

/**
 * A pending count as text. `more` means the daemon held more pending proposed actions than it sent (it caps the list),
 * so the count is a lower bound and reads "100+"; every place that shows the count uses this, so they cannot disagree.
 */
export function decisionCountText(count: number, more: boolean): string {
  return more ? `${count}+` : String(count);
}

export function isCloudTask(task: TaskRecord): boolean {
  return task.placement === "cloud" || task.contract.execution_target === "cloud";
}

/**
 * Local-only filter semantics (no server filter parameter exists).
 * - blocked: not yet running, and a dependency in this list has not succeeded
 *   (an unknown dependency counts as unmet);
 * - review: a returned approval for the task is still requested.
 */
export function matchesFilter(
  task: TaskRecord,
  filter: TaskMatch,
  all: readonly TaskRecord[],
  approvals: readonly Approval[],
): boolean {
  const state = task.state;
  switch (filter) {
    case "all":
      return true;
    case "queued":
      return state === "Created" || state === "Queued";
    case "running":
      return state === "Running" || state === "Verifying";
    case "terminal":
      return TERMINAL_STATES.has(state);
    case "blocked":
      return (
        (state === "Created" || state === "Queued") &&
        task.contract.dependencies.some(
          (dep) => all.find((other) => other.contract.id === dep)?.state !== "Succeeded",
        )
      );
    case "review":
      return pendingApprovals(approvals).some((a) => a.action.task_id === task.contract.id);
    default:
      return filter.startsWith("state:") && state === filter.slice("state:".length);
  }
}

export function latestSession(task: TaskRecord, entries: readonly SessionEntry[] | null): Session | null {
  const fromList = entries?.filter((entry) => entry.task_id === task.contract.id).map((e) => e.session);
  const sessions = fromList && fromList.length > 0 ? fromList : task.sessions;
  return sessions[sessions.length - 1] ?? null;
}

export function formatTime(ms: number | null): string {
  return ms === null ? "never" : new Date(ms).toISOString();
}
