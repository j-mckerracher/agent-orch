/**
 * The approval card's state and copy as plain functions of one proposal (DPES-1105). No React: the card
 * renders these, and the tests read them directly. The daemon's answer is the only state shown; nothing here
 * guesses an outcome.
 */
import { APPROVER_REQUIRED_NOTICE, presentError, type DaemonError } from "../../../daemon/errors";
import type { ProjectRow } from "../../../daemon/types";
import type { ActionProposal, QuestionItem, UndeclaredRepository } from "../../../sources/surfaces/types";
import { parseInstant } from "../../../sources/surfaces/instant";
import { basename } from "../../format";
import { isWorktreeProject, repositoryPathProblem } from "../../repositoryPath";
import type { Tone } from "../../theme";
import { formatHoldDay } from "../review/holdDates";
import { agoText, checkLine, mergeMethodText, mergeVerdict, plainRemote, shortSha } from "../review/pullsModel";
import { verbText } from "./coordinatorModel";
import { CORE_KNOWLEDGE_LIMITS } from "../../../sources/surfaces/knowledge";
import { isRefusalCode, refusalText } from "../workstreams/knowledgeModel";

export type CardState = "pending" | "approved" | "executed" | "rejected" | "failed" | "superseded" | "expired" | "unknown";

const KNOWN_STATES: readonly string[] = ["pending", "approved", "executed", "rejected", "failed", "superseded", "expired"];

interface KindCopy {
  /** The card heading after "Proposed: ". Lower-cased, it is the verb phrase the announcements use. */
  heading: string;
  /** The pill text once the daemon has executed the change. */
  done: string;
}

const KINDS: Readonly<Record<string, KindCopy>> = {
  "workstream.create": { heading: "Create workstream", done: "Created" },
  "workstream.update": { heading: "Update workstream", done: "Updated" },
  "objective.add": { heading: "Add objective", done: "Created" },
  "objective.revise": { heading: "Revise objective", done: "Revised" },
  "task.propose": { heading: "Create task", done: "Queued" },
  // The daemon only confirms it asked the task to stop (decisions-2 Q11), so the card never says "Cancelled".
  "task.cancel": { heading: "Cancel task", done: "Cancellation requested" },
  "task.retry": { heading: "Retry task", done: "Retry queued" },
  "workstream.link_task": { heading: "Link task", done: "Linked" },
  "task.revise": { heading: "Revise task", done: "Revision started" },
  "decision.hold": { heading: "Hold decision", done: "Held" },
  "decision.ask": { heading: "Ask for your decision", done: "Asked" },
  "decision.answer": { heading: "Answer a worker's question", done: "Answered" },
  "decision.escalate": { heading: "Pass a worker's question up", done: "Passed up" },
  "task.message": { heading: "Message the waiting worker", done: "Sent" },
  // The heading names the document: see `MEMORY_HEADINGS`.
  "memory.set": { heading: "Save a preference", done: "Saved" },
  "project.remove": { heading: "Remove repository", done: "Removed" },
  "project.register": { heading: "Add a repository", done: "Added" },
  "task.archive": { heading: "Archive task", done: "Archived" },
  "task.discard": { heading: "Discard task", done: "Discarded" },
  "memory.remove": { heading: "Remove a saved entry", done: "Removed" },
  // The heading names the document: see `KNOWLEDGE_HEADINGS`.
  "knowledge.set": { heading: "Save a reference document", done: "Saved" },
  "knowledge.remove": { heading: "Remove a workstream document", done: "Removed" },
  "workstream.unlink_task": { heading: "Take a task out of a workstream", done: "Taken out" },
  "workstream.prioritize": { heading: "Move a workstream to the top", done: "Moved" },
  "workstream.add_repository": { heading: "Add repository to workstream", done: "Added" },
  "workstream.remove_repository": { heading: "Remove repository from workstream", done: "Removed" },
  "workstream.transfer_work": { heading: "Move work to a sub-workstream", done: "Moved" },
  "delivery.merge": { heading: "Merge pull request", done: "Merged" },
  "coordinator.route": { heading: "Route work to a workstream", done: "Routed" },
  "coordinator.report": { heading: "Report to the orchestrator", done: "Reported" },
  "task.cancel_open": { heading: "Cancel open tasks", done: "Cancellations requested" },
  "task.interrupt": { heading: "Interrupt task", done: "Interrupt requested" },
  "task.steer": { heading: "Steer running worker", done: "Sent" },
  "task.recover": { heading: "Recover worker", done: "Recovery started" },
  "workstream.split_task": { heading: "Split planned task", done: "Split" },
  "workstream.combine_tasks": { heading: "Combine planned tasks", done: "Combined" },
  "workstream.remove_task": { heading: "Remove task from workstream", done: "Removed" },
  "workstream.reassign_task": { heading: "Reassign planned task", done: "Reassigned" },
  "workstream.set_task_policy": { heading: "Change task policy", done: "Updated" },
};

/** A `memory.set` heading by its `document` param. */
const MEMORY_HEADINGS: Readonly<Record<string, string>> = {
  shared: "Save a shared preference",
  local: "Save a preference for this conversation",
  learnings: "Record a learning",
};

/** Where a `memory.set` saves, in card words. */
const MEMORY_DOCUMENTS: Readonly<Record<string, string>> = {
  shared: "Shared preferences",
  local: "This conversation's preferences",
  learnings: "Learnings",
};

/** A `knowledge.set` heading by its `document` param. */
const KNOWLEDGE_HEADINGS: Readonly<Record<string, string>> = {
  reference: "Save a reference document",
  instructions: "Save standing instructions",
};

/** The kinds that save or remove a workstream document. Their card copy and refusals read in document words. */
const KNOWLEDGE_KINDS: readonly string[] = ["knowledge.set", "knowledge.remove"];

const REPOSITORY_NOT_DECLARED = "This workstream does not declare that repository. Declare it on the workstream first.";
/** A knowledge card names the repository it changes by `project`; a workstream's card names its workstream by `workstream_id`. */
const isRepositoryKnowledge = (params: Readonly<Record<string, unknown>>): boolean => text(params.project) !== "";
/** The line a knowledge card shows for the workstream or repository it changes. */
function knowledgeTargetField(p: ActionProposal, names: WorkstreamNames, parent: ActionProposal | null): Field {
  if (!isRepositoryKnowledge(p.params)) return field("Workstream", workstreamOf(text(p.params.workstream_id), names, parent));
  const project = text(p.params.project);
  const name = p.target?.projectName;
  return field("Repository", name ? `${name} (${project})` : project);
}

/** The kinds that act on a task. Their failures read in task words. */
const TASK_KINDS: readonly string[] = [
  "task.propose",
  "task.cancel",
  "task.retry",
  "workstream.link_task",
  "task.cancel_open",
  "task.interrupt",
  "task.steer",
  "task.recover",
  "workstream.split_task",
  "workstream.combine_tasks",
  "workstream.remove_task",
  "workstream.reassign_task",
  "workstream.set_task_policy",
];

/** The task states a `task.cancel_open` card names, in card words. */
const OPEN_STATE_WORDS: Readonly<Record<string, string>> = {
  created: "Created",
  queued: "Queued",
  running: "Running",
  waiting: "Waiting",
  verifying: "Verifying",
};

const FAILURE_TEXT: Readonly<Record<string, string>> = {
  stale_revision: "A newer change to this workstream exists. Ask the orchestrator to propose again.",
  not_found: "The workstream, objective or gate this names no longer exists. Nothing was changed.",
  conflict: "The workstream is not in a state that allows this change, for example it is archived. Nothing was changed.",
  invalid: "The daemon could not apply these values. Nothing was changed. Ask the orchestrator to propose again.",
  dependency_not_executed: "The workstream this needs was not created, so this did not run. Nothing was changed.",
  forbidden: "The app does not allow this change. Nothing was changed.",
  grant_revoked: "The standing approval was revoked before this ran. Nothing was changed. Ask the orchestrator to propose again, or approve it yourself.",
  autonomy_off: "Acting on its own was turned off before this ran. Nothing was changed. Ask the orchestrator to propose again.",
  no_user_origin: "The orchestrator cannot start new work on its own without a message from you. Nothing was changed.",
  web_content_read: "The orchestrator did not run this on its own, because its turn fetched web content. Nothing was changed.",
  undeclared_repository: "This workstream does not declare that repository, so it did not run on its own. Nothing was changed.",
  user_word_required: "This change needs your approval, so it did not run on its own. Nothing was changed.",
  grant_expired: "The standing approval had expired before this ran. Nothing was changed. Ask the orchestrator to propose again, or approve it yourself.",
  internal: "The app could not finish this change. Nothing else was changed. Ask the orchestrator to propose it again.",
};

/** Replaces `FAILURE_TEXT` for a task kind, where the workstream wording would mislead. */
const TASK_FAILURE_TEXT: Readonly<Record<string, string>> = {
  not_found: "The repository, task or workstream this names was not found. Nothing was changed.",
  conflict:
    "The task, workstream or link is not in a state that allows this (for example the task is already running or finished). Nothing was changed.",
};

/** Replaces both tables above for a kind whose failures need their own words. */
const KIND_FAILURE_TEXT: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  "task.revise": {
    not_found: "The task is gone. Nothing was changed.",
    conflict: "The task has already finished, so it cannot be revised. Ask the orchestrator to create a new task instead. Nothing was changed.",
    invalid:
      "The app could not revise this task: the request is outside this conversation, or the task text would be too long. Nothing was changed.",
  },
  "task.cancel_open": {
    not_found: "The repository or workstream this names was not found. Nothing was changed.",
    conflict: "The repository or workstream is not in a state that allows this, for example it is archived. Nothing was changed.",
  },
  "task.interrupt": {
    not_found: "The task is gone. Nothing was changed.",
    conflict: "The worker is not running, so there is no turn to stop. Nothing was changed.",
  },
  "task.steer": {
    not_found: "The task is gone. Nothing was sent.",
    conflict: "The worker is not running, so there is no turn to steer. Nothing was sent.",
  },
  "task.recover": {
    not_found: "The task is gone. Nothing was changed.",
    conflict: "The task is neither running nor waiting, or its agent cannot resume it at this permission level. Nothing was changed.",
  },
  "workstream.remove_task": {
    not_found: "The task is not linked to this workstream, or it is gone. Nothing was changed.",
    conflict: "The task cannot be removed now, for example it is running or other unfinished work depends on it. Nothing was changed.",
  },
  "decision.answer": {
    not_found: "The question is gone. Nothing was changed.",
    conflict: "The question is already closed, so it cannot be answered. Nothing was changed.",
    forbidden: "This conversation does not hold that question now. Nothing was changed.",
    invalid: "The app could not read this answer. Nothing was changed.",
  },
  "decision.escalate": {
    not_found: "The question is gone. Nothing was changed.",
    conflict: "The question is closed or has already moved. Nothing was changed.",
    forbidden:
      "This conversation does not hold that question, or the stance it was raised under does not let it go to you. Nothing was changed.",
    invalid: "The app could not read this request. Nothing was changed.",
  },
  "decision.hold": {
    not_found: "The task is gone, or it has no decision waiting. Nothing was changed.",
    conflict: "The task has already finished, so there is nothing to hold. Nothing was changed.",
    invalid:
      "The date is not allowed (it must be from today to 60 days from today), or the request is outside this conversation. Nothing was changed.",
  },
  // Each merge failure says whether the host was asked: only `merge_unconfirmed` leaves that open.
  "delivery.merge": {
    head_moved: "The pull request changed after you were shown it. Nothing was merged. Ask the orchestrator to propose again.",
    checks_red: "A required check failed. Nothing was merged.",
    checks_pending: "A required check has not finished. Nothing was merged.",
    checks_missing: "No required check was reported, so the app does not merge. Nothing was merged.",
    not_open: "The pull request is no longer open. Nothing was merged.",
    not_mergeable: "GitHub says this cannot be merged now (for example a conflict or a required review). Nothing was merged.",
    stale: "The app last looked at this pull request too long ago. Nothing was merged.",
    merge_unconfirmed:
      "The app asked GitHub to merge but could not confirm it. Check the pull request on GitHub before asking again.",
    not_signed_in: "The GitHub command line is not signed in on this machine. Nothing was merged.",
    project_mode: "This repository's mode is local-only. Nothing was merged.",
    delivery_not_authorized: "This task does not deliver by pull request, or it has not finished. Nothing was merged.",
    not_found: "The task or its pull request is no longer known. Nothing was merged.",
    conflict: "The task is not in a state that allows a merge. Nothing was merged.",
    invalid: "The app could not read this merge request. Nothing was merged. Ask the orchestrator to propose again.",
  },
  "memory.set": {
    over_budget: "The document is over its byte budget. Nothing was saved.",
    invalid:
      "The app refused this entry: the key or the text is not allowed, for example it looks like a password or a token. Nothing was saved.",
    not_found: "The repository or workstream of this conversation is gone. Nothing was saved.",
  },
  "coordinator.route": {
    not_found: "The workstream is gone or archived. Nothing was routed.",
    conflict: "The coordinator cannot take this work now. Nothing was routed.",
    invalid: "The request is outside this conversation, or the work is not valid. Nothing was routed.",
  },
  "coordinator.report": {
    not_found: "This coordinator is no longer active. Nothing was reported.",
    conflict: "The routed request this names is unknown or already answered. Nothing was reported.",
    invalid: "The request is outside this conversation, or the note is not valid. Nothing was reported.",
  },
  "project.register": {
    invalid:
      "The folder is not a Git repository with a working tree (a bare repository cannot be registered), or it is already registered. Nothing was added.",
    conflict: "A repository with this folder is registered already. Nothing was added.",
  },
  "task.archive": {
    conflict: "The task is not finished, so it was not archived. Nothing was changed.",
    not_found: "The task is gone. Nothing was changed.",
  },
  "task.discard": {
    conflict: "The task is still running, so it was not discarded. Nothing was changed.",
    not_found: "The task is gone. Nothing was changed.",
  },
  "workstream.prioritize": {
    conflict: "The workstream is archived, so it cannot move. Nothing was changed.",
    not_found: "The workstream is gone. Nothing was changed.",
  },
  "project.remove": {
    not_found: "The repository is gone. Nothing was changed.",
    conflict: "The repository still has running work or decisions waiting, so it was not removed. Nothing was changed.",
    invalid: "The request is outside this conversation. Nothing was changed.",
  },
  "workstream.add_repository": {
    not_found: "The workstream is gone, or the repository is no longer registered. Nothing was changed.",
    conflict: "The workstream changed or is archived, or it already declares this repository. Nothing was changed.",
    invalid: "The workstream already declares the most repositories it can, or the change is not valid. Nothing was changed.",
  },
  "knowledge.set": { repository_not_declared: REPOSITORY_NOT_DECLARED },
  "knowledge.remove": { repository_not_declared: REPOSITORY_NOT_DECLARED },
  "workstream.remove_repository": {
    not_found: "The workstream is gone. Nothing was changed.",
    conflict: "The workstream changed or is archived, or it does not declare this repository. Nothing was changed.",
    invalid: "The change is not valid. Nothing was changed. Ask the orchestrator to propose again.",
  },
};

/** Why the app refused a task before it reached the user, by the daemon's `denial` key. */
const DENIAL_TEXT: Readonly<Record<string, string>> = {
  delivery_not_authorized:
    "This task asks for a delivery the app does not allow from chat. Nothing was created. Ask the orchestrator for local review or a report only.",
  autonomy_not_authorized: "This task asks for more autonomy than chat may request. Nothing was created.",
  verification_not_authorized: "This task asks for verification commands, which chat may not request. Nothing was created.",
  execution_not_authorized: "This task asks for cloud execution, which is not allowed for this task. Nothing was created.",
  execution_target_missing: "This task did not specify whether to run locally or in the cloud. Nothing was created.",
  contract_invalid: "The task text is not valid. Nothing was created. Ask the orchestrator to propose again.",
  shared_preferences_read_only:
    "Shared preferences are read-only here. Report it to the global conversation, or set it in Settings.",
  no_local_preferences_here: "The global conversation has no local preferences. Use a shared preference instead.",
  project_unavailable:
    "The repository's folder is missing or is not a Git repository, so the task cannot run there. Nothing was created.",
  always_decide_refused:
    "Always decide and log is on, so the orchestrator decides this itself instead of asking you. Nothing was changed.",
};

const DENIAL_FALLBACK = "The app refused this task. Nothing was created.";
const MERGE_DENIAL_FALLBACK = "The app refused this merge. Nothing was merged.";
const MEMORY_DENIAL_FALLBACK = "The app refused this entry. Nothing was saved.";
const KNOWLEDGE_DENIAL_FALLBACK = "The app refused this change. Nothing was changed.";

const REVISE_EFFECT =
  "The current attempt stops. Its work is kept. A new task starts with the old objective plus this instruction.";
const HOLD_EFFECT = "It stays in Review and Decisions, marked Held, and comes back on that day.";
const ANSWER_EFFECT =
  "The worker gets this as the orchestrator's answer, not as yours, and the question closes. The answer and its reason are kept in the decision log.";
const ESCALATE_EFFECT =
  "The question moves to the next level: the global orchestrator, then you. A question raised while \"Always decide and log\" was set never reaches you.";
const MERGE_WARNING = "Approving merges exactly this commit on GitHub and cannot be undone from here.";
const ROUTE_EFFECT =
  "The workstream's coordinator gets this work as a routed request and reports back here. Its tasks wake that coordinator, not this conversation.";
const REPORT_EFFECT = "The global orchestrator reads this report. An answer closes the routed request it names.";

const REMOVE_EFFECT =
  "The repository leaves the repository list. Its folder, worktrees and branches are not touched. Register the folder again to bring it back.";

const REFERENCE_EFFECT = "The document is saved to this workstream. Its old text, if it had any, goes under Removed documents.";
const INSTRUCTIONS_EFFECT =
  "These standing instructions replace the current ones for this workstream. The old text goes under Removed documents.";
const KNOWLEDGE_REMOVE_EFFECT = "The document is archived and leaves this workstream. Restore brings it back from Removed documents.";
const REPOSITORY_REFERENCE_EFFECT = "The document is saved to this repository. Its old text, if it had any, goes under Removed documents.";
const REPOSITORY_REMOVE_EFFECT = "The document is archived and leaves this repository. Restore brings it back from Removed documents.";

const CANCEL_OPEN_EFFECT = "Each open task in this scope is asked to stop. It stops when its agent confirms.";
const INTERRUPT_EFFECT = "The worker stops its current turn and the task waits. Its session is kept.";
const STEER_EFFECT =
  "The worker stops its current turn and queues this message for the turn that resumes next. While the work is paused, that resume stays blocked.";
const RECOVER_EFFECT = "The worker resumes with this message. Its worktree and uncommitted changes are kept, and a running turn stops first.";
const SPLIT_EFFECT = "The planned task is replaced by one new task for each objective. A task that has not started is cancelled first.";
const COMBINE_EFFECT = "The planned tasks are replaced by one new task with this objective. Tasks that have not started are cancelled first.";
const REASSIGN_EFFECT = "The planned task is replaced by a new task for the agent shown. A task that has not started is cancelled first.";
const POLICY_EFFECT = "The planned task is replaced by a new task with these settings. A task that has not started is cancelled first.";
const REMOVE_TASK_EFFECT =
  "A task that has not finished is cancelled, then taken out of the workstream. A finished task is only taken out. A running task is not removed.";

/** What approving does, for each kind whose card says it above its details (DPES-1105). */
const EFFECT_OF: Readonly<Record<string, string>> = {
  "task.revise": REVISE_EFFECT,
  "decision.hold": HOLD_EFFECT,
  "decision.answer": ANSWER_EFFECT,
  "decision.escalate": ESCALATE_EFFECT,
  "delivery.merge": MERGE_WARNING,
  "coordinator.route": ROUTE_EFFECT,
  "coordinator.report": REPORT_EFFECT,
  "project.remove": REMOVE_EFFECT,
  "workstream.add_repository": "The repository joins this workstream's declared repositories. Its folder is not changed.",
  "workstream.remove_repository": "The repository leaves this workstream's declared repositories. Its folder and linked tasks are not changed.",
  "project.register": "The folder joins the repository list, so orchestrators can run tasks in it.",
  "task.archive": "The finished task is hidden from the task lists.",
  "task.discard": "The task's work is marked as not wanted.",
  "memory.remove": "The entry is archived and leaves its document.",
  "knowledge.remove": KNOWLEDGE_REMOVE_EFFECT,
  "task.interrupt": INTERRUPT_EFFECT,
  "task.steer": STEER_EFFECT,
  "task.recover": RECOVER_EFFECT,
  "workstream.split_task": SPLIT_EFFECT,
  "workstream.combine_tasks": COMBINE_EFFECT,
  "workstream.remove_task": REMOVE_TASK_EFFECT,
  "workstream.reassign_task": REASSIGN_EFFECT,
  "workstream.set_task_policy": POLICY_EFFECT,
};

/** What approving does, in card words. A `knowledge.set` names the document it saves, so its effect depends on that. */
function effectOf(p: ActionProposal): string | null {
  if (p.kind === "knowledge.set") {
    if (text(p.params.document) === "instructions") return INSTRUCTIONS_EFFECT;
    return isRepositoryKnowledge(p.params) ? REPOSITORY_REFERENCE_EFFECT : REFERENCE_EFFECT;
  }
  if (p.kind === "knowledge.remove" && isRepositoryKnowledge(p.params)) return REPOSITORY_REMOVE_EFFECT;
  if (p.kind === "task.cancel_open") return cancelOpenEffect(p);
  return lookup(EFFECT_OF, p.kind);
}

/** Approving a bulk cancel names the repository and workstream it is limited to, when the card names one. */
function cancelOpenEffect(p: ActionProposal): string {
  const scope = subjectOf(p, NO_NAMES);
  return scope === "" ? CANCEL_OPEN_EFFECT : `Each open task in “${scope}” is asked to stop. It stops when its agent confirms.`;
}

/** The reason a card shows while it waits, when the orchestrator gave none. */
const NO_REASON = "The orchestrator gave no reason.";

/** The delivery a project mode asks for, in card words. An unknown mode is named as the daemon sent it. */
function modeDeliveryWords(mode: string | undefined): string {
  if (mode === "direct-pr" || mode === "no-mistakes") return "pull request";
  return mode === "local-only" ? "local review" : (mode ?? "not available");
}

function deliveryWords(delivery: string): string {
  if (delivery === "LocalReview") return "local review";
  if (delivery === "ReportOnly") return "report only";
  return delivery === "PullRequest" ? "pull request" : delivery;
}

/** One sentence for the "Below this project's default" row: text, so the card never leans on colour. */
function belowDefaultText(mode: string | undefined, delivery: string): string {
  return `Repository default: ${modeDeliveryWords(mode)}. This task: ${deliveryWords(delivery)}.`;
}

/** The longest subject shown in a heading phrase, a button name or an announcement. */
const SUBJECT_CHARS = 60;

const NO_NAMES: ReadonlyMap<string, string> = new Map();

/** The workstream titles by daemon id. An id with no title is shown as the id. */
export type WorkstreamNames = ReadonlyMap<string, string>;

export interface Field {
  label: string;
  value: string | string[];
  /** Shown as written, with its whitespace and blank lines kept (a knowledge body), instead of one list item per line. */
  preformatted?: boolean;
}

export interface ViewContext {
  /** False while the daemon cannot take a decision, for example when disconnected or not an approver. */
  canDecide: boolean;
  /** False while the daemon session is not connected. */
  connected: boolean;
  /** False when this app did not start the running daemon, so it cannot approve or reject for it (DPES-1105). */
  approver: boolean;
  /** True while this card's decision is in flight. */
  deciding: boolean;
  names: WorkstreamNames;
  projectFolders?: ProjectFolders;
}

export interface Control {
  enabled: boolean;
  /** The visible reason a control is off; null when it is on or the card shows no control. */
  reason: string | null;
}

export interface CardView {
  state: CardState;
  pill: { tone: Tone; text: string };
  message: { tone: Tone; text: string };
  /** The daemon's reason for a failure, shown apart from the summary. Null when the card did not fail or the daemon sent none. */
  detail: string | null;
  approve: Control;
  reject: Control;
}

function copyOf(kind: string): KindCopy | null {
  return Object.prototype.hasOwnProperty.call(KINDS, kind) ? KINDS[kind] : null;
}

/**
 * The heading of a proposal: a `memory.set` names the document it saves to, a create with a parent makes a
 * sub-workstream, and a route from a workstream's own conversation goes to a sub-workstream. Null for a kind this app
 * does not know.
 */
function headingOf(kind: string, params: Readonly<Record<string, unknown>>, fromWorkstream: boolean): string | null {
  const copy = copyOf(kind);
  if (copy === null) return null;
  if (kind === "memory.set") return lookup(MEMORY_HEADINGS, typeof params.document === "string" ? params.document : null) ?? copy.heading;
  if (KNOWLEDGE_KINDS.includes(kind) && isRepositoryKnowledge(params)) {
    return kind === "knowledge.set" ? "Save a repository reference document" : "Remove a repository document";
  }
  if (kind === "knowledge.set") return lookup(KNOWLEDGE_HEADINGS, typeof params.document === "string" ? params.document : null) ?? copy.heading;
  if (kind === "workstream.create" && text(params.parent_workstream_id) !== "") return "Create sub-workstream";
  if (isRepositoryRoute(kind, params)) return "Route work to a removed repository coordinator";
  if (kind === "coordinator.route" && fromWorkstream) return "Route work to a sub-workstream";
  return copy.heading;
}

/** A route stored before routing went to workstreams only: it names a repository, which no longer has a coordinator, and the daemon refuses to run it. */
function isRepositoryRoute(kind: string, params: Readonly<Record<string, unknown>>): boolean {
  return kind === "coordinator.route" && text(params.project) !== "" && text(params.workstream_id) === "" && text(params.workstream_ref) === "";
}

function text(value: unknown): string {
  if (typeof value === "string") return value;
  if (typeof value === "number") return String(value);
  return "";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** A gate is a string in the design's example, and `{ description }` once the daemon stores it. */
function gateText(gate: unknown): string {
  if (isRecord(gate) && typeof gate.description === "string") return gate.description;
  return typeof gate === "string" ? gate : JSON.stringify(gate);
}

function gatesOf(value: unknown): string[] {
  return Array.isArray(value) ? value.map(gateText) : [];
}

/** Task ids a proposal names, joined for one card row; empty when it names none. */
function idsOf(value: unknown): string {
  return Array.isArray(value) ? value.map(text).filter((id) => id !== "").join(", ") : "";
}

/**
 * Repository codes, each with its folder name when the daemon read one, as `name (p-code)`. The names follow the codes'
 * order. A code with no name, or whose name is the code itself (the daemon's answer for a code that no longer resolves),
 * is shown bare.
 */
function repositoriesOf(value: unknown, names: readonly string[] | null | undefined): string {
  if (!Array.isArray(value)) return "";
  return value
    .map((entry, index) => {
      const code = text(entry);
      const name = names?.[index];
      return name && name !== code && code !== "" ? `${name} (${code})` : code;
    })
    .filter((item) => item !== "")
    .join(", ");
}

function lookup(table: Readonly<Record<string, string>>, key: string | null): string | null {
  return key !== null && Object.prototype.hasOwnProperty.call(table, key) ? table[key] : null;
}

/** One line of at most `SUBJECT_CHARS` characters, cut on a character boundary. */
function shorten(value: string): string {
  const line = value.replace(/\s+/g, " ").trim();
  const chars = Array.from(line);
  return chars.length > SUBJECT_CHARS ? `${chars.slice(0, SUBJECT_CHARS).join("").trimEnd()}…` : line;
}

/** A task the app refused when the reply arrived. It is never pending, so it has no decision. */
function isDenied(p: ActionProposal): boolean {
  return p.state === "failed" && p.errorCode === "action_denied";
}

function denialText(p: ActionProposal): string {
  if (p.kind === "delivery.merge") return lookup(KIND_FAILURE_TEXT["delivery.merge"], p.denial) ?? MERGE_DENIAL_FALLBACK;
  const fallback = p.kind === "memory.set" ? MEMORY_DENIAL_FALLBACK : KNOWLEDGE_KINDS.includes(p.kind) ? KNOWLEDGE_DENIAL_FALLBACK : DENIAL_FALLBACK;
  return lookup(DENIAL_TEXT, p.denial) ?? fallback;
}

/** The workstream a `task.cancel_open` card scopes to: its params', else the one the daemon read for the card. */
function cancelWorkstreamIdOf(p: ActionProposal): string {
  return text(p.params.workstream_id) || text(p.target?.workstreamId);
}

/** The counts a bulk cancel's result reports, `cancelled=N` or `cancelled=N,skipped=M`. Null for any other text. */
function cancelCountsOf(resultRef: string | null): { cancelled: number; skipped: number } | null {
  const match = /^cancelled=(\d+)(?:,skipped=(\d+))?$/.exec(resultRef ?? "");
  return match === null ? null : { cancelled: Number(match[1]), skipped: Number(match[2] ?? 0) };
}

/**
 * The name of what a proposal changes: a title for a create or an objective, the workstream's title for an update,
 * the start of the objective for a new task, and the task's title (else its id) for a cancel, retry or link.
 */
function subjectOf(p: ActionProposal, names: WorkstreamNames): string {
  if (p.kind === "workstream.update") {
    const id = text(p.params.workstream_id);
    return names.get(id) ?? id;
  }
  if (p.kind === "objective.revise") return text(p.params.objective_id);
  if (p.kind === "task.propose") return shorten(text(p.params.title) || text(p.params.objective));
  if (
    p.kind === "task.cancel" ||
    p.kind === "task.retry" ||
    p.kind === "workstream.link_task" ||
    p.kind === "task.revise" ||
    p.kind === "decision.hold" ||
    p.kind === "decision.ask" ||
    p.kind === "task.message" ||
    p.kind === "task.archive" ||
    p.kind === "task.discard" ||
    p.kind === "task.interrupt" ||
    p.kind === "task.steer" ||
    p.kind === "task.recover" ||
    p.kind === "workstream.split_task" ||
    p.kind === "workstream.remove_task" ||
    p.kind === "workstream.reassign_task" ||
    p.kind === "workstream.set_task_policy"
  ) {
    return shorten(p.target?.taskTitle || text(p.params.task_id));
  }
  if (p.kind === "decision.answer" || p.kind === "decision.escalate") return text(p.params.question_id);
  if (p.kind === "project.remove") return shorten(p.target?.projectName || text(p.params.project));
  // The daemon names the registered folder; a card from an older daemon still has the folder it asked to add.
  if (p.kind === "project.register") return shorten(text(p.target?.projectName).trim() || basename(text(p.params.path)).trim());
  if (p.kind === "workstream.add_repository" || p.kind === "workstream.remove_repository") return shorten(p.target?.projectName || text(p.params.project));
  if (p.kind === "memory.set" || KNOWLEDGE_KINDS.includes(p.kind)) return shorten(text(p.params.key));
  if (p.kind === "coordinator.route") {
    const id = text(p.params.workstream_id);
    return shorten(p.target?.workstreamTitle || names.get(id) || id || text(p.params.project) || "new workstream");
  }
  if (p.kind === "workstream.transfer_work") return names.get(text(p.params.target_workstream_id)) ?? "the new sub-workstream";
  if (p.kind === "workstream.combine_tasks") return shorten(text(p.params.objective));
  if (p.kind === "task.cancel_open") {
    const project = text(p.params.project);
    const repository = project === "" ? "" : p.target?.projectName || project;
    const workstream = cancelWorkstreamIdOf(p);
    const workstreamName = workstream === "" ? "" : (names.get(workstream) ?? p.target?.workstreamTitle ?? workstream);
    return shorten([repository, workstreamName].filter((part) => part !== "").join(" in "));
  }
  if (p.kind === "coordinator.report") return text(p.params.request) || shorten(text(p.params.note));
  // The number and the commit name the merge in a button, so the title (remote text) stays out of it.
  if (p.kind === "delivery.merge") return `${text(p.params.pr_number)} at commit ${shortSha(text(p.params.head_sha))}`;
  return text(p.params.title);
}

/** "Create workstream: Post-MVP work", the label a dependent card gives its parent. */
function parentLabel(parent: ActionProposal): string {
  return `${headingOf(parent.kind, parent.params, false) ?? parent.kind}: ${subjectOf(parent, NO_NAMES)}`;
}

function field(label: string, value: string | string[]): Field {
  return { label, value: value.length === 0 ? "(none)" : value };
}

/** The longest a Details row reads, and the most lines it shows, before the rest waits behind a click. */
const GLANCE_CHARS = 200;
const GLANCE_LINES = 4;

/** Fields an approver rarely needs: fixed policy, defaults and ids. Details lists them under "More fields". */
const ROUTINE_LABELS: readonly string[] = ["Agent", "Model", "Effort", "Parent", "Task kind", "Autonomy", "Verification", "Repository folder", "Routed request"];

/**
 * A one-line start of a value that is longer than `GLANCE_CHARS` or has more than `GLANCE_LINES` lines, cut on a character
 * boundary; null when the value is short enough to show whole. The size is measured on the text as displayed, so a body
 * that keeps its whitespace cannot grow tall below the cutoff.
 */
export function glimpseOf(value: string | string[]): string | null {
  const raw = (typeof value === "string" ? value : value.join("\n")).trim();
  if (Array.from(raw).length <= GLANCE_CHARS && raw.split("\n").length <= GLANCE_LINES) return null;
  const chars = Array.from(raw.replace(/\s+/g, " "));
  return chars.length <= GLANCE_CHARS ? chars.join("") : `${chars.slice(0, GLANCE_CHARS - 1).join("").trimEnd()}…`;
}

/** The fields that decide an approval, then the routine ones, each in the order `fieldsOf` gave them. */
export function splitRoutine(fields: readonly Field[]): { main: Field[]; routine: Field[] } {
  return {
    main: fields.filter((f) => !ROUTINE_LABELS.includes(f.label)),
    routine: fields.filter((f) => ROUTINE_LABELS.includes(f.label)),
  };
}

/** The text one entry per non-blank line, so a long task is shown whole and stays readable. */
function linesOf(value: string): string[] {
  return value.split(/\r\n|\r|\n/).filter((line) => line.trim() !== "");
}

/** The text entries of a list a proposal carries, such as the objectives it moves. */
function idList(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((id): id is string => typeof id === "string") : [];
}

/**
 * The tasks a transfer moves. The card names some, and the daemon also moves each not-yet-started task under a listed
 * objective, which the card cannot count, so with objectives the named count is a floor and says so.
 */
function unstartedTasksText(named: number, withObjectives: boolean): string {
  return withObjectives ? `${named} named, and any not yet started under the objectives above (count not available)` : String(named);
}

/** Where moved work goes: the sub-workstream's title, or the create in this reply that makes it. Never its id. */
function destinationOf(p: ActionProposal, names: WorkstreamNames, parent: ActionProposal | null): string {
  const id = text(p.params.target_workstream_id);
  if (id !== "") return names.get(id) ?? "(name not available)";
  return parent !== null ? `The sub-workstream from “${parentLabel(parent)}”` : "A sub-workstream made earlier in this reply";
}

/** The workstream a new objective or task goes into: named by id, or by the proposal that creates it. */
function workstreamOf(id: string, names: WorkstreamNames, parent: ActionProposal | null): string {
  if (id !== "") return names.get(id) ?? id;
  return parent !== null ? `The workstream from “${parentLabel(parent)}”` : "";
}

/**
 * The workstream a route card names: its id, with the title the daemon read when it read one, else the create in this
 * reply that its `workstream_ref` names. A route that names neither (stored before routing went to workstreams) names none.
 */
function routedWorkstreamText(p: ActionProposal, parent: ActionProposal | null): string {
  const title = p.target?.workstreamTitle;
  const id = p.target?.workstreamId || text(p.params.workstream_id);
  if (id !== "") return title ? `${title} (${id})` : id;
  if (text(p.params.workstream_ref) === "") return "";
  return parent !== null ? `The workstream from “${parentLabel(parent)}”` : "New workstream from this reply";
}

/** The state the daemon reported, or `unknown` for a value this app version does not know. */
export function stateOf(p: ActionProposal): CardState {
  return KNOWN_STATES.includes(p.state) ? (p.state as CardState) : "unknown";
}

/**
 * The lead of a card (DPES-1105): why the orchestrator proposed it, and what approving does. A reason the orchestrator
 * did not give reads as unknown while the card waits, and as nothing once the card is settled.
 */
export function briefOf(p: ActionProposal): { why: string | null; approve: string | null } {
  return { why: p.why || (stateOf(p) === "pending" ? NO_REASON : null), approve: effectOf(p) };
}

/** The later of the transcript's record and the daemon's answer to a decision, by `updatedAt`. */
export function newerRecord(listed: ActionProposal, confirmed: ActionProposal | undefined): ActionProposal {
  if (confirmed === undefined) return listed;
  // The daemon recomputes the target on each read. Removing a repository does not edit the original proposal.
  if (confirmed.state === listed.state && confirmed.updatedAt === listed.updatedAt) return listed;
  return parseInstant(confirmed.updatedAt) >= parseInstant(listed.updatedAt) ? confirmed : listed;
}

/**
 * "Proposed: Create workstream". The heading never changes with the state, so the card's name stays stable. `params`
 * are the proposal's: a `memory.set` heading names its document. `fromWorkstream` is true when a workstream's
 * conversation holds the card, where a route can only go to one of its sub-workstreams.
 */
export function cardTitle(kind: string, params: Readonly<Record<string, unknown>>, fromWorkstream = false): string {
  return `Proposed: ${headingOf(kind, params, fromWorkstream) ?? "Unknown action"}`;
}

/** The lower-case action phrase used in button names and announcements, for example "create workstream Post-MVP work". */
export function actionPhrase(p: ActionProposal, names: WorkstreamNames, fromWorkstream = false): string {
  const heading = headingOf(p.kind, p.params, fromWorkstream);
  if (heading === null) return `action ${p.kind}`;
  return `${heading.toLowerCase()} ${subjectOf(p, names)}`.trim();
}

/** The heading and subject that name a proposal's card. The row title and the Ask about this draft both read them, so they agree. */
export function proposalHeadline(
  p: ActionProposal,
  names: WorkstreamNames,
  fromWorkstream = false,
): { heading: string; subject: string; phrase: string } {
  const heading = cardTitle(p.kind, p.params, fromWorkstream).replace(/^Proposed: /, "");
  const phrase = actionPhrase(p, names, fromWorkstream);
  return { heading, subject: phrase.slice(heading.length).trim(), phrase };
}

/**
 * The opening of an Ask about this draft for a proposal. It quotes the card so the agent knows which one is meant. The
 * state word tells the agent whether the card is still waiting for a decision.
 */
export function discussDraft(p: ActionProposal, names: WorkstreamNames, fromWorkstream = false): string {
  const { heading, subject } = proposalHeadline(p, names, fromWorkstream);
  const label = subject === "" ? heading : `${heading}: ${subject}`;
  const state = stateOf(p);
  const card = state === "unknown" ? "card" : `${state} card`;
  return `About your ${card} "${label}" (proposal ${p.id}): `;
}

const QUOTED_QUESTION_CHARS = 120;

/**
 * The opening of an Ask about this draft for a question. The quote is one line, so a question with line breaks cannot
 * split the draft, and it is cut to the length Review shows for a proposal's work.
 */
export function questionDraft(q: QuestionItem): string {
  const line = q.question.trim().replace(/\s+/g, " ");
  const chars = Array.from(line);
  const quoted = chars.length <= QUOTED_QUESTION_CHARS ? line : `${chars.slice(0, QUOTED_QUESTION_CHARS - 1).join("").trimEnd()}…`;
  return `About your question "${quoted}" (question ${q.id}): `;
}

/**
 * The exact fields of a proposal, read from its canonical parameters. Free text is shown as the daemon stored it.
 * `parent` names the workstream an objective or a task goes into when it does not name one yet.
 */
export function fieldsOf(p: ActionProposal, names: WorkstreamNames, parent: ActionProposal | null): Field[] {
  const undeclared = p.undeclaredRepository;
  let effectiveNames = names;
  if (undeclared && undeclared.workstreamTitle !== "" && !names.has(undeclared.workstreamId)) {
    const merged = new Map(names);
    merged.set(undeclared.workstreamId, undeclared.workstreamTitle);
    effectiveNames = merged;
  }
  const fields = kindFieldsOf(p, effectiveNames, parent);
  if (!undeclared) return fields;
  // A card that waits on an undeclared repository names it and its workstream, unless the kind's own fields already do.
  const labels = fields.map((f) => f.label);
  return [
    ...(labels.includes("Repository") ? [] : [field("Repository", undeclaredRepositoryName(undeclared))]),
    ...(labels.includes("Workstream") ? [] : [field("Workstream", undeclared.workstreamTitle || undeclared.workstreamId)]),
    ...fields,
  ];
}

/** One kind's own fields, before `fieldsOf` adds an undeclared repository's. */
function kindFieldsOf(p: ActionProposal, names: WorkstreamNames, parent: ActionProposal | null): Field[] {
  const x = p.params;
  switch (p.kind) {
    case "workstream.create": {
      const repositories = repositoriesOf(x.repositories, p.target?.repositoryNames);
      const parentId = text(x.parent_workstream_id);
      return [
        field("Title", text(x.title)),
        // A workstream's own split: the card says whose sub-workstream it makes, among the first facts it shows.
        ...(parentId !== "" ? [field("Parent workstream", names.get(parentId) ?? "(name not available)")] : []),
        field("Summary", text(x.summary)),
        ...(repositories !== "" ? [field("Repositories", repositories)] : []),
      ];
    }
    case "workstream.update": {
      const id = text(x.workstream_id);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Based on revision", text(x.expected_revision)),
        field("New title", text(x.title)),
        field("New summary", text(x.summary)),
        field("New state", text(x.state)),
      ];
    }
    case "objective.add":
      return [
        field("Workstream", workstreamOf(text(x.workstream_id), names, parent)),
        field("Title", text(x.title)),
        field("Description", text(x.description)),
        field("Gates", gatesOf(x.gates)),
      ];
    case "objective.revise":
      return [
        field("Objective", text(x.objective_id)),
        field("Based on revision", text(x.expected_revision)),
        field("New title", text(x.title)),
        field("New description", text(x.description)),
        field("Add gates", gatesOf(x.add_gates)),
      ];
    case "task.propose": {
      const project = text(x.project);
      const name = p.target?.projectName;
      const workstream = workstreamOf(text(x.workstream_id), names, parent);
      const objective = text(x.objective_id);
      return [
        field("Repository", name ? `${name} (${project})` : project),
        ...(text(x.title) !== "" ? [field("Title", text(x.title))] : []),
        field("Task", linesOf(text(x.objective))),
        field("Agent", text(x.agent)),
        ...(text(x.model) !== "" ? [field("Model", text(x.model))] : []),
        ...(text(x.effort) !== "" ? [field("Effort", text(x.effort))] : []),
        // A task with no level named runs at Auto, the default for a task request.
        field("Permission", text(x.permission) !== "" ? text(x.permission) : "Auto (default)"),
        ...(idsOf(x.dependencies) !== "" ? [field("Depends on", idsOf(x.dependencies))] : []),
        ...(text(x.parent_id) !== "" ? [field("Parent", text(x.parent_id))] : []),
        // The worker runs on the ask, and approving the card confirms the criteria, so the card shows both.
        ...(isRecord(x.work_item)
          ? [field("Work item", text(x.work_item.title)), field("Ask", linesOf(text(x.work_item.ask))), field("Acceptance criteria", gatesOf(x.work_item.acceptance_criteria))]
          : []),
        field("Task kind", text(x.task_kind)),
        field("Delivery", text(x.delivery)),
        ...(p.target?.belowProjectDefault ? [field("Below this repository's default", belowDefaultText(p.target.projectMode, text(x.delivery)))] : []),
        // The envelope fixes both: chat cannot raise them, and the card says so.
        field("Autonomy", "Approval required, fixed by the app"),
        field("Verification", "None, fixed by the app"),
        ...(workstream !== "" ? [field("Workstream", workstream)] : []),
        ...(objective !== "" ? [field("Objective", objective)] : []),
        ...(text(x.request) !== "" ? [field("Routed request", text(x.request))] : []),
      ];
    }
    case "coordinator.route": {
      if (isRepositoryRoute(p.kind, x)) return [field("Repository", text(x.project)), field("Work", linesOf(text(x.work)))];
      const active = p.target?.workstreamActive;
      return [
        field("Workstream", routedWorkstreamText(p, parent)),
        field("Workstream state", active === undefined ? "(not available)" : active ? "Active" : "Archived. This work cannot be routed here."),
        field("Work", linesOf(text(x.work))),
      ];
    }
    case "coordinator.report": {
      const request = text(x.request);
      const work = p.target?.requestWork;
      const answered = p.target?.requestAnswered;
      return [
        field("Report", verbText(text(x.verb))),
        field("Note", linesOf(text(x.note))),
        ...(request !== ""
          ? [
              field("Routed request", request),
              field("Request work", work === undefined ? "(not available)" : linesOf(work)),
              field("Request answered", answered === undefined ? "(not available)" : answered ? "Yes" : "No"),
            ]
          : []),
        ...(text(x.key) !== "" ? [field("Key", text(x.key))] : []),
      ];
    }
    case "task.cancel":
    case "task.retry":
    case "task.interrupt":
      return [
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Task id", text(x.task_id)),
      ];
    case "workstream.link_task": {
      const id = text(x.workstream_id);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task id", text(x.task_id)),
        field("Objective", text(x.objective_id)),
      ];
    }
    case "task.revise":
      return [
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Instruction for the worker", linesOf(text(x.added_intent))),
        field("Task id", text(x.task_id)),
      ];
    case "decision.hold":
      return [
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Until", formatHoldDay(text(x.until), true)),
        field("Task id", text(x.task_id)),
      ];
    case "decision.ask": {
      const optionLabels = Array.isArray(x.options)
        ? x.options.map((opt) => (typeof opt === "object" && opt !== null && "label" in opt ? text(opt.label) : text(opt)))
        : [];
      const taskId = text(x.task_id);
      return [
        ...(taskId !== ""
          ? [
              field("Task title", p.target?.taskTitle ?? "(not available)"),
              field("Task state now", p.target?.taskState ?? "(not available)"),
            ]
          : []),
        field("Question", linesOf(text(x.question))),
        field("Options", optionLabels),
        ...(taskId !== "" ? [field("Task id", taskId)] : []),
      ];
    }
    case "decision.answer":
      return [
        field("Question id", text(x.question_id)),
        field("Answer", linesOf(text(x.answer))),
        field("Reason", linesOf(text(x.reason))),
      ];
    case "decision.escalate":
      return [
        field("Question id", text(x.question_id)),
        field("Reason", linesOf(text(x.reason))),
      ];
    case "task.message":
    case "task.steer":
    case "task.recover":
      return [
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Message", linesOf(text(x.text))),
        field("Task id", text(x.task_id)),
      ];
    case "memory.set": {
      const document = text(x.document);
      // The key and the text are shown whole, exactly as they would be saved.
      return [
        field("Saves to", lookup(MEMORY_DOCUMENTS, document) ?? document),
        field("Key", text(x.key)),
        field("Text", text(x.text)),
      ];
    }
    case "knowledge.set": {
      const document = text(x.document);
      return [
        knowledgeTargetField(p, names, parent),
        field("Saves as", document === "instructions" ? "Standing instructions" : "Reference document"),
        field("Key", text(x.key)),
        field("Title", text(x.title)),
        field("Summary", text(x.summary)),
        { ...field("Body", text(x.body)), preformatted: true },
      ];
    }
    case "knowledge.remove":
      return [knowledgeTargetField(p, names, parent), field("Key", text(x.key))];
    case "delivery.merge": {
      const pull = p.target?.pull;
      const verdict = mergeVerdict(pull, p.denial);
      return [
        field("Task title", plainRemote(p.target?.taskTitle ?? "(not available)")),
        field("Pull request", text(x.pr_number)),
        field("Commit", shortSha(text(x.head_sha))),
        field("Merge method", pull === undefined ? "(not available)" : mergeMethodText(pull.mergeMethod)),
        field("Checks", pull === undefined ? [] : pull.checks.map(checkLine)),
        field("Check summary", verdict?.text ?? "(not available)"),
        ...(pull === undefined ? [] : [field("Seen", agoText(pull.observedAgeSecs))]),
        field("Task id", text(x.task_id)),
      ];
    }
    case "project.register":
      return [field("Folder", text(x.path))];
    case "task.archive":
    case "task.discard":
      return [field("Task id", text(x.task_id))];
    case "memory.remove":
      return [field("Document", text(x.document)), field("Key", text(x.key))];
    case "workstream.unlink_task":
      return [field("Workstream id", text(x.workstream_id)), field("Task id", text(x.task_id))];
    case "workstream.prioritize":
      return [field("Workstream id", text(x.workstream_id))];
    case "workstream.add_repository":
    case "workstream.remove_repository": {
      const id = text(x.workstream_id);
      const project = text(x.project);
      const name = p.target?.projectName;
      return [
        field("Workstream", names.get(id) ?? id),
        field("Repository", name ? `${name} (${project})` : project),
        field("Based on revision", text(x.expected_revision)),
      ];
    }
    case "project.remove": {
      const project = text(x.project);
      const name = p.target?.projectName;
      const count = p.target?.taskCount;
      const running = p.target?.runningTasks;
      return [
        field("Repository", name ? `${name} (${project})` : project),
        field(
          "Tasks",
          count === undefined || running === undefined
            ? "(not available)"
            : `${count} ${count === 1 ? "task is" : "tasks are"} kept in history. Running tasks: ${running}`,
        ),
      ];
    }
    case "workstream.transfer_work": {
      const objectiveIds = idList(x.objective_ids);
      const taskCount = idList(x.task_ids).length;
      return [
        field("Destination", destinationOf(p, names, parent)),
        field(
          `Objectives (${objectiveIds.length})`,
          objectiveIds.map((id) => names.get(id) ?? "(title not available)"),
        ),
        field("Unstarted tasks", unstartedTasksText(taskCount, objectiveIds.length > 0)),
      ];
    }
    case "task.cancel_open": {
      const project = text(x.project);
      const name = p.target?.projectName;
      const workstream = cancelWorkstreamIdOf(p);
      const states = idList(x.states).map((state) => lookup(OPEN_STATE_WORDS, state) ?? state);
      return [
        ...(project !== "" ? [field("Repository", name ? `${name} (${project})` : project)] : []),
        ...(workstream !== "" ? [field("Workstream", names.get(workstream) ?? p.target?.workstreamTitle ?? workstream)] : []),
        ...(project === "" && workstream === "" ? [field("Repository", "All repositories")] : []),
        field("Task states", states.length > 0 ? states : "All open states"),
      ];
    }
    case "workstream.split_task": {
      const id = text(x.workstream_id);
      const objectives = idList(x.objectives);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Task id", text(x.task_id)),
        field(`New tasks (${objectives.length})`, objectives),
      ];
    }
    case "workstream.combine_tasks": {
      const id = text(x.workstream_id);
      const taskIds = idList(x.task_ids);
      return [
        field("Workstream", names.get(id) ?? id),
        field(`Tasks to combine (${taskIds.length})`, taskIds),
        field("New task", linesOf(text(x.objective))),
      ];
    }
    case "workstream.remove_task": {
      const id = text(x.workstream_id);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Task id", text(x.task_id)),
      ];
    }
    case "workstream.reassign_task": {
      const id = text(x.workstream_id);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Task id", text(x.task_id)),
        field("New agent", text(x.agent)),
        ...(text(x.model) !== "" ? [field("Model", text(x.model))] : []),
        ...(text(x.effort) !== "" ? [field("Effort", text(x.effort))] : []),
      ];
    }
    case "workstream.set_task_policy": {
      const id = text(x.workstream_id);
      return [
        field("Workstream", names.get(id) ?? id),
        field("Task title", p.target?.taskTitle ?? "(not available)"),
        field("Task state now", p.target?.taskState ?? "(not available)"),
        field("Task id", text(x.task_id)),
        ...(text(x.permission) !== "" ? [field("Permission", text(x.permission))] : []),
        ...(text(x.delivery) !== "" ? [field("Delivery", deliveryWords(text(x.delivery)))] : []),
        ...(text(x.max_retries) !== "" ? [field("Max retries", text(x.max_retries))] : []),
        ...(text(x.max_repairs) !== "" ? [field("Max repairs", text(x.max_repairs))] : []),
      ];
    }
    default:
      return Object.keys(x)
        .sort()
        .map((key) => field(key, JSON.stringify(x[key])));
  }
}

/** Plain words for a failed execution, by the daemon's error code. */
export function failureText(p: ActionProposal): string {
  const code = p.errorCode;
  if (code === "action_denied") return denialText(p);
  if (isRefusalCode(code) && KNOWLEDGE_KINDS.includes(p.kind)) {
    return refusalText(code, null, CORE_KNOWLEDGE_LIMITS, null, null, isRepositoryKnowledge(p.params) ? "repository" : "workstream");
  }
  const own = Object.prototype.hasOwnProperty.call(KIND_FAILURE_TEXT, p.kind) ? lookup(KIND_FAILURE_TEXT[p.kind], code) : null;
  if (own !== null) return own;
  if (code === "stale_revision" && p.kind === "objective.revise") {
    return "A newer change to this objective exists. Ask the orchestrator to propose again.";
  }
  const known = (TASK_KINDS.includes(p.kind) ? lookup(TASK_FAILURE_TEXT, code) : null) ?? lookup(FAILURE_TEXT, code);
  if (known !== null) return known;
  return code === null ? "The action failed." : `The action failed (${code}).`;
}

/** Visible repository folders by unambiguous `p-xxxxxxxx` code. An older daemon may send no codes. */
export type ProjectFolders = ReadonlyMap<string, string>;

export function projectFoldersOf(rows: readonly ProjectRow[]): ProjectFolders {
  const folders = new Map<string, string>();
  const seen = new Set<string>();
  for (const row of rows) {
    if (!row.code || row.archived || isWorktreeProject(row)) continue;
    if (seen.has(row.code)) folders.delete(row.code);
    else folders.set(row.code, row.id);
    seen.add(row.code);
  }
  return folders;
}

/** The full folder of the project a proposal names, shown in its Details. Null when no row carries that project's code. */
export function projectFolderField(p: ActionProposal, folders: ProjectFolders): Field | null {
  const folder = folders.get(text(p.params.project));
  return folder === undefined ? null : { label: "Repository folder", value: folder };
}

/** The name an undeclared repository is shown by: its folder name, else its code. */
export function undeclaredRepositoryName(repository: UndeclaredRepository): string {
  return repository.projectName || repository.projectCode;
}

/** The reason a pending card gives for a repository its workstream does not declare. Null when there is none. */
function undeclaredRepositoryReason(p: ActionProposal): string | null {
  if (p.cardReasonCode !== "undeclared_repository" || !p.undeclaredRepository) return null;
  return `This workstream does not declare ${undeclaredRepositoryName(p.undeclaredRepository)}. Approve to run it once, or declare the repository first.`;
}

/** A short grant id is enough to tell two apart; the full id is never shown. */
const GRANT_LABEL_CHARS = 10;

/**
 * The line under a card whose action a standing approval approved, with the grant's short label. Null for a card a
 * person approved, one nobody approved yet, or an older daemon that does not say. Read from the proposal event's actor
 * (`grant:<id>`); the id is cut short and never shown as a path or a token.
 */
export function approvedByText(p: ActionProposal): string | null {
  if (p.approvedBy?.kind !== "grant") return null;
  return `Approved by a standing approval (${p.approvedBy.grantId.slice(0, GRANT_LABEL_CHARS)}).`;
}

/** The line under an executed card the orchestrator ran itself (DPES-1108 phase 5). Null otherwise. */
export function doneOnItsOwnText(p: ActionProposal): string | null {
  return p.autonomous === true && stateOf(p) === "executed" ? "The orchestrator did this on its own. You did not need to approve it." : null;
}

/** One line per field this task sets differently from its project's default, at the user's request. */
export function overrideLines(p: ActionProposal): string[] {
  return (p.overrides ?? []).map((o) => {
    const words = (value: string) => (o.field === "delivery" ? deliveryWords(value) : value);
    return `For this task only: ${o.field} ${words(o.chosen)} instead of the repository's ${words(o.projectDefault)}.`;
  });
}

/** The inline text for a request that the daemon refused or never answered. */
export function requestErrorText(error: DaemonError, parent: ActionProposal | null): string {
  switch (error.kind) {
    case "proposal-not-found":
      return "This proposal no longer exists. The conversation history may have been cleared.";
    case "proposal-not-pending":
      return "This proposal was already decided. Showing the daemon's current state.";
    case "proposal-invalid":
      return parent !== null ? `Approve “${parentLabel(parent)}” first.` : "The daemon cannot approve this now.";
    case "idempotency-in-progress":
      return "Still finishing. Refresh to see the result, then try again if it is still pending.";
    case "timeout":
    case "disconnected":
      return "The daemon did not answer. Your decision may have been recorded. Trying again reuses the same request.";
    default:
      return presentError(error).reason;
  }
}

/** The workstream "Open workstream" goes to once the change has executed; null when the card cannot name one. */
export function openWorkstreamId(p: ActionProposal, parent: ActionProposal | null, targetWorkstream: string | null): string | null {
  switch (p.kind) {
    case "workstream.create":
      return p.resultRef;
    case "workstream.update":
      return text(p.params.workstream_id) || null;
    case "objective.add":
      return text(p.params.workstream_id) || parent?.resultRef || null;
    case "objective.revise":
      return targetWorkstream;
    case "task.propose":
      return text(p.params.workstream_id) || parent?.resultRef || null;
    case "workstream.link_task":
      return text(p.params.workstream_id) || null;
    case "workstream.split_task":
    case "workstream.combine_tasks":
    case "workstream.remove_task":
    case "workstream.reassign_task":
    case "workstream.set_task_policy":
      return text(p.params.workstream_id) || null;
    case "task.cancel_open":
      // A workstream conversation's bulk cancel is limited to its workstream when the card names none.
      return cancelWorkstreamIdOf(p) || targetWorkstream;
    case "workstream.transfer_work":
      return text(p.params.target_workstream_id) || parent?.resultRef || null;
    case "knowledge.set":
    case "knowledge.remove":
      return text(p.params.workstream_id) || parent?.resultRef || null;
    default:
      return null;
  }
}

/** The task "Open task" goes to once the change has executed; null when the card names none. */
export function openTaskId(p: ActionProposal): string | null {
  switch (p.kind) {
    case "task.propose":
      return p.resultRef;
    case "task.cancel":
    case "task.retry":
    case "decision.hold":
    case "decision.ask":
    case "task.message":
    case "delivery.merge":
    case "task.interrupt":
    case "task.steer":
    case "task.recover":
      return text(p.params.task_id) || null;
    case "task.revise":
      // The new task: the daemon's result is its id.
      return p.resultRef;
    default:
      return null;
  }
}

/**
 * The line an executed bulk cancel shows, built from the counts its result reports, so it never claims more
 * cancellations than happened.
 */
function cancelOpenDoneText(p: ActionProposal, names: WorkstreamNames): string {
  const subject = subjectOf(p, names);
  const scope = subject === "" ? "" : ` in “${subject}”`;
  const counts = cancelCountsOf(p.resultRef);
  if (counts === null) return `Cancellation requested for matching open tasks${scope}.`;
  const { cancelled, skipped } = counts;
  if (cancelled === 0) {
    return skipped === 0 ? `No open tasks matched${scope}.` : `No open tasks cancelled${scope} (${skipped} skipped).`;
  }
  const tasks = `${cancelled} open ${cancelled === 1 ? "task" : "tasks"}`;
  const skippedText = skipped === 0 ? "" : `; ${skipped} skipped`;
  return `Cancellation requested for ${tasks}${scope}${skippedText}. Each task stops when its agent confirms.`;
}

function executedText(p: ActionProposal, names: WorkstreamNames): string {
  switch (p.kind) {
    case "task.propose":
      return `Created and queued task “${subjectOf(p, names)}”. Open the task to follow it.`;
    case "task.cancel":
      return `Cancellation requested for “${subjectOf(p, names)}”. The task stops when its agent confirms.`;
    case "task.retry":
      return `Retry queued for “${subjectOf(p, names)}”.`;
    case "workstream.link_task":
      return `Linked “${subjectOf(p, names)}” to the workstream.`;
    case "task.revise":
      return `Revision started for “${subjectOf(p, names)}”. The old attempt is stopping and a new task is queued.`;
    case "decision.hold":
      return `Held the decision for “${subjectOf(p, names)}” until ${formatHoldDay(text(p.params.until), true)}.`;
    case "decision.ask":
      return `Asked you about “${subjectOf(p, names)}”. Answer it under Needs your decision in Review & Decisions.`;
    case "decision.answer":
      return `Answered question ${subjectOf(p, names)} for the waiting worker, in the orchestrator's words, not yours. It continues with the answer.`;
    case "decision.escalate":
      return `Passed question ${subjectOf(p, names)} up to the next level. It reaches you only if the levels above cannot answer it.`;
    case "task.message":
      return `Sent the message to the waiting worker of “${subjectOf(p, names)}”. It continues with it.`;
    case "project.remove":
      return `Removed repository “${subjectOf(p, names)}”. Its tasks stay in history.`;
    case "task.archive":
      return `Archived the task “${subjectOf(p, names)}”. It leaves the task lists.`;
    case "task.discard":
      return `Discarded the task “${subjectOf(p, names)}”.`;
    case "memory.remove":
      return `Removed “${subjectOf(p, names)}” from your saved entries.`;
    case "workstream.unlink_task":
      return `Took the task out of the workstream “${subjectOf(p, names)}”.`;
    case "workstream.prioritize":
      return `Moved the workstream “${subjectOf(p, names)}” to the top.`;
    case "workstream.add_repository":
      return `Added the repository “${subjectOf(p, names)}” to the workstream.`;
    case "workstream.remove_repository":
      return `Removed the repository “${subjectOf(p, names)}” from the workstream.`;
    case "memory.set":
      return text(p.params.document) === "learnings"
        ? `Recorded the learning “${subjectOf(p, names)}”.`
        : `Saved the preference “${subjectOf(p, names)}”.`;
    case "knowledge.set":
      return text(p.params.document) === "instructions"
        ? `Saved the standing instructions “${subjectOf(p, names)}”.`
        : `Saved the document “${subjectOf(p, names)}”.`;
    case "knowledge.remove":
      return `Removed the document “${subjectOf(p, names)}” from the workstream. It is under Removed documents.`;
    case "coordinator.route":
      return isRepositoryRoute(p.kind, p.params)
        ? `Routed to the “${subjectOf(p, names)}” repository coordinator, which has since been removed.`
        : `Routed to the “${subjectOf(p, names)}” workstream, which reports back in this conversation.`;
    case "coordinator.report":
      return "Reported to the global orchestrator.";
    case "delivery.merge":
      return `Merged pull request ${text(p.params.pr_number)} at commit ${shortSha(text(p.params.head_sha))}.`;
    case "workstream.create":
      return text(p.params.parent_workstream_id) !== ""
        ? `Created sub-workstream “${text(p.params.title)}”.`
        : `Created workstream “${text(p.params.title)}”.`;
    case "workstream.transfer_work":
      return `Moved work to the sub-workstream “${subjectOf(p, names)}”.`;
    case "objective.add":
      return `Added objective “${text(p.params.title)}”.`;
    case "workstream.update":
      return `Updated workstream “${subjectOf(p, names)}”.`;
    case "objective.revise":
      return `Revised objective “${text(p.params.objective_id)}”.`;
    case "task.cancel_open":
      return cancelOpenDoneText(p, names);
    case "task.interrupt":
      return `Interrupted the worker of “${subjectOf(p, names)}”. Its session is kept.`;
    case "task.steer":
      return `Stopped the current turn of “${subjectOf(p, names)}”. The message is queued for the turn that resumes next.`;
    case "task.recover":
      return `Recovery started for “${subjectOf(p, names)}”. The worker resumes with the message.`;
    case "workstream.split_task":
      return `Split “${subjectOf(p, names)}” into ${idList(p.params.objectives).length} new tasks.`;
    case "workstream.combine_tasks":
      return `Combined the planned tasks into “${subjectOf(p, names)}”.`;
    case "workstream.remove_task":
      return `Removed “${subjectOf(p, names)}” from the workstream.`;
    case "workstream.reassign_task":
      return `Reassigned “${subjectOf(p, names)}” to ${text(p.params.agent)}.`;
    case "workstream.set_task_policy":
      return `Changed the policy of “${subjectOf(p, names)}”.`;
    default:
      return "The daemon ran this action.";
  }
}

const NO_PULL_FACTS = "No pull request facts yet. Refresh the list.";

/** Why a pending merge card cannot be approved: the daemon says a merge would be refused now. Null for any other card. */
function mergeNotReady(p: ActionProposal): string | null {
  if (p.kind !== "delivery.merge") return null;
  const verdict = mergeVerdict(p.target?.pull, p.denial);
  if (verdict === null) return NO_PULL_FACTS;
  return verdict.ready ? null : verdict.text;
}

/**
 * A pending card. Approve is off while its parent has not executed, the kind is unknown, or the daemon cannot be
 * reached. A dependent whose parent is not in the list waits too: its parent's state is unknown, so the card cannot
 * say it is ready.
 */
function pendingView(p: ActionProposal, parent: ActionProposal | null, ctx: ViewContext): CardView {
  const waiting = p.dependsOn !== null && parent?.state !== "executed";
  const noun = p.kind === "task.propose" ? "task" : "objective";
  const waitingText =
    parent !== null
      ? `Approve “${parentLabel(parent)}” first. This ${noun} goes into that workstream.`
      : `This ${noun} goes into a workstream that is not created yet. Approve that workstream first.`;
  const approveBlock = ctx.deciding
    ? "Sending your decision…"
    : ctx.connected && !ctx.approver
      ? APPROVER_REQUIRED_NOTICE
      : !ctx.canDecide
        ? "Reconnect to the daemon to approve or reject."
        : copyOf(p.kind) === null
          ? "This app version cannot show this action. Update the app to approve it."
          : waiting
            ? waitingText
            : mergeNotReady(p);
  const rejectEnabled = ctx.canDecide && ctx.approver && !ctx.deciding;
  // Approve stays on for an undeclared repository: the card warns, and says Approve runs it once.
  const notice = approveBlock ?? undeclaredRepositoryReason(p);
  // A card from a turn that fetched web content waits for the user, and the card says why (DPES-1105 part 3b).
  const webNote = p.afterWeb === true ? " This came from a turn that fetched web content, so the orchestrator did not run it on its own." : "";
  return {
    state: "pending",
    pill: { tone: "info", text: "Pending approval" },
    message: { tone: notice === null ? "info" : "warn", text: (notice ?? "Nothing runs until you approve.") + webNote },
    detail: null,
    approve: { enabled: approveBlock === null, reason: approveBlock },
    reject: { enabled: rejectEnabled, reason: rejectEnabled ? null : approveBlock },
  };
}

function closedView(state: CardState, pill: CardView["pill"], message: CardView["message"]): CardView {
  const off: Control = { enabled: false, reason: null };
  return { state, pill, message, detail: null, approve: off, reject: off };
}

/** What the card shows for a proposal: the pill, the message, and whether each decision is on. */
export function viewOf(p: ActionProposal, parent: ActionProposal | null, ctx: ViewContext): CardView {
  const state = stateOf(p);
  switch (state) {
    case "pending":
      return pendingView(p, parent, ctx);
    case "approved":
      return closedView(
        state,
        { tone: "info", text: "Approved, running" },
        {
          tone: "info",
          text:
            p.kind === "delivery.merge"
              ? "Approved. The app reads the pull request once more, then asks GitHub to merge this exact commit only if it is unchanged. Checking whether it merged can take a moment."
              : "The daemon is running this action.",
        },
      );
    case "executed": {
      if (p.kind === "project.register") {
        const folder = ctx.connected && p.resultRef && /^p-[0-9a-f]{8}$/.test(p.resultRef)
          ? ctx.projectFolders?.get(p.resultRef)
          : undefined;
        if (p.target?.registered === false && folder === undefined) {
          return closedView(state, { tone: "neutral", text: "Not listed" }, {
            tone: "neutral", text: "This repository is not in Repositories.",
          });
        }
        const name = folder && repositoryPathProblem(folder) === null && basename(folder).trim();
        if (!name || /^[\\/]+$/.test(name)) {
          return closedView(state, { tone: "warn", text: "Registration unconfirmed" }, {
            tone: "warn", text: "Cannot confirm the registration. Check Repositories.",
          });
        }
        return closedView(state, { tone: "ok", text: "Added" }, {
          tone: "ok", text: `Added the repository “${shorten(name)}”.`,
        });
      }
      // A bulk cancel that cancelled nothing must not read as "Cancellations requested". Skipped tasks warn in the message.
      const cancel = p.kind === "task.cancel_open" ? cancelCountsOf(p.resultRef) : null;
      const pill: CardView["pill"] =
        cancel !== null && cancel.cancelled === 0
          ? { tone: "neutral", text: "Nothing cancelled" }
          : { tone: "ok", text: p.autonomous === true ? "Done on its own" : (copyOf(p.kind)?.done ?? "Executed") };
      return closedView(state, pill, {
        tone: cancel !== null && cancel.skipped > 0 ? "warn" : "ok",
        text: executedText(p, ctx.names),
      });
    }
    case "rejected":
      return closedView(state, { tone: "neutral", text: "Rejected" }, { tone: "neutral", text: "You rejected this. Nothing was changed." });
    case "failed": {
      // A denial is the app's refusal, not a fault: a warning, and nothing for the user to retry or approve.
      const view = isDenied(p)
        ? closedView(state, { tone: "warn", text: "Denied" }, { tone: "warn", text: failureText(p) })
        : closedView(state, { tone: "bad", text: "Failed" }, { tone: "bad", text: failureText(p) });
      return { ...view, detail: p.errorDetail ?? null };
    }
    case "superseded":
      return closedView(
        state,
        { tone: "neutral", text: "Superseded" },
        {
          tone: "neutral",
          text:
            p.kind === "delivery.merge"
              ? "Superseded: the pull request changed. Ask the orchestrator to propose again. Nothing was merged."
              : "A newer proposal replaced this one. Nothing was changed.",
        },
      );
    case "expired":
      return closedView(
        state,
        { tone: "warn", text: "Expired" },
        { tone: "warn", text: "This proposal expired. Nothing was changed. Ask the orchestrator to propose again." },
      );
    case "unknown":
      return closedView(
        state,
        { tone: "neutral", text: `Unknown state: ${p.state}` },
        { tone: "neutral", text: "This app version does not know this state." },
      );
  }
}

/** What the polite region says once the daemon has answered a decision. */
export function outcomeAnnouncement(p: ActionProposal, parent: ActionProposal | null, names: WorkstreamNames): string {
  if (p.kind === "project.register" && p.state === "executed" && p.target?.registered !== false) {
    return "Registration approved. Checking Repositories.";
  }
  const phrase = actionPhrase(p, names);
  // A task's words can already end in a full stop or an ellipsis.
  const sentence = /[.…]$/.test(phrase) ? phrase : `${phrase}.`;
  switch (stateOf(p)) {
    case "rejected":
      return `Rejected: ${sentence} Nothing was changed.`;
    case "failed":
      return `${isDenied(p) ? "Denied" : "Failed"}: ${sentence} ${failureText(p)}`;
    default:
      return viewOf(p, parent, { canDecide: true, connected: true, approver: true, deciding: false, names }).message.text;
  }
}
