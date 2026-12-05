/**
 * Pure parts of the workstream coordinator panel (DPES-1108 phase 7): the scope sentence, the open work it owns and its
 * parent channel. Ids, verbs and counts are the daemon's; a coordinator note is agent text and is shown as plain text only.
 */
import type { CoordinatorReport, CoordinatorState, RoutedRequest } from "../../../sources/surfaces/types";
import { plainRemote } from "../review/pullsModel";
import { formatAt } from "./time";

export const COORDINATOR_HEADING = "Coordinator scope and work";
export const NO_SCOPE_TEXT = "No scope set";
export const REQUESTS_HEADING = "Open routed requests";
export const REPORTS_HEADING = "Latest reports";
export const COORDINATOR_MAX_ROWS = 3;

/** Work and notes are cut to this many characters, so one row stays a few lines. */
const ROW_CHARS = 160;

/** The coordinator's state, or null when the daemon did not send one (an older daemon, or Global). */
export const stateFrom = (snapshot: { coordinator?: CoordinatorState } | null | undefined): CoordinatorState | null =>
  snapshot?.coordinator ?? null;

/** The newest few routed requests still waiting for an answer, in the daemon's order. */
export const openRequestsOf = (state: CoordinatorState): RoutedRequest[] =>
  state.routedRequests.filter((request) => !request.answered).slice(0, COORDINATOR_MAX_ROWS);

/** The newest few reports, in the daemon's order. */
export const reportsOf = (state: CoordinatorState): CoordinatorReport[] => state.reports.slice(0, COORDINATOR_MAX_ROWS);

/** `Open tasks: 1. Open routed requests: 2.` */
export const countsText = (state: CoordinatorState): string =>
  `Open tasks: ${state.openTasks}. Open routed requests: ${state.openRequests}.`;

/** `r-0123456789abcdef: Write the troubleshooting page`. */
export const requestLabel = (request: RoutedRequest): string => `${request.id}: ${plainRemote(request.work, ROW_CHARS)}`;

/** Who wrote a report: the app for a fact it recorded, the coordinator for its own judgment. */
export function authorText(author: string): string {
  if (author === "daemon") return "App";
  return author === "coordinator" ? "Coordinator" : "Unknown author";
}

const VERBS: Readonly<Record<string, string>> = {
  task_ready: "Task ready for review",
  report_ready: "Report ready",
  task_done: "Task done",
  task_failed: "Task failed",
  worker_blocked: "Worker blocked",
  question_raised: "Question raised",
  question_answered: "Question answered",
  merged: "Merged",
  answer: "Answer",
  caveat: "Caveat",
  blocked: "Blocked",
};

/** A report verb in plain words. An unknown verb is named as the daemon sent it. */
export function verbText(verb: string): string {
  return Object.prototype.hasOwnProperty.call(VERBS, verb) ? VERBS[verb] : `Unknown (${plainRemote(verb, 40)})`;
}

/** `Coordinator: Caveat, request r-01…, 10:04 PM EST`. The note is shown on its own, as plain text. */
export function reportLabel(report: CoordinatorReport): string {
  const ids = [
    report.requestId && `request ${report.requestId}`,
    report.taskId && `task ${report.taskId}`,
    report.key && `key ${plainRemote(report.key, 40)}`,
  ].filter(Boolean);
  return [`${authorText(report.author)}: ${verbText(report.verb)}`, ...ids, formatAt(report.createdAt)].join(", ");
}

/** A coordinator's note as one plain line; null when there is none. */
export const noteText = (report: CoordinatorReport): string | null =>
  report.note === null || report.note.trim() === "" ? null : plainRemote(report.note, ROW_CHARS);
