// Pure policy for which S6 actions are enabled. Real evidence must be bound to
// the exact approval, candidate, action, digest and workspace being reviewed;
// fixture evidence can never enable Accept or delivery.
import { isFixtureId } from "../daemon/api";
import { APPROVER_REQUIRED_NOTICE } from "../daemon/errors";
import type { Approval, DeliveryActionName, TaskRecord } from "../daemon/types";
import type { ReviewEvidence, ReviewEvidenceResult } from "./sources";

export type DiffState =
  | { status: "loading" }
  | { status: "ok"; workspaceId: string; text: string }
  | { status: "empty"; workspaceId: string }
  | { status: "too_large" }
  | { status: "unavailable"; reason: string };

export interface ActionContext {
  connected: boolean;
  /** False when this session is not the approver; Accept and Reject need it (DPES-1105). */
  approver: boolean;
  loading: boolean;
  /** A task event arrived (or a mutation failed) since the context loaded. */
  stale: boolean;
  /** A mutation failed since the last completed refresh. */
  refreshRequired: boolean;
  approval: Approval | null;
  task: TaskRecord | null;
  diff: DiffState;
  evidence: ReviewEvidenceResult | null;
}

export function digestHex(bytes: number[]): string {
  return bytes.map((b) => (b & 0xff).toString(16).padStart(2, "0")).join("");
}

export function deliveryKindOf(approval: Approval): string | null {
  return approval.action.kind.type === "delivery" ? approval.action.kind.kind : null;
}

/** Uses the candidate already bound to the selected approval; never fetches a replacement. */
export function reviewCandidateBlocker(candidateCommit: string): string | null {
  return isFixtureId(candidateCommit)
    ? "The candidate is PLACEHOLDER DATA; fixture-like commits cannot authorize real review actions."
    : null;
}

/**
 * Whether a stored command status started a command: `true` when it ran, `false` when it never
 * started (`Skipped` and the like), `null` when the status is missing or unknown.
 */
export function commandStarted(status: unknown): boolean | null {
  if (typeof status !== "string") return null;
  switch (status.toLowerCase()) {
    case "passed":
    case "failed":
    case "timedout":
      return true;
    case "skipped":
    case "untrusted":
    case "invalidtimeout":
    case "spawnfailed":
      return false;
    default:
      return null;
  }
}

/** Commands that started in a status summary; null when a status is missing or unknown, so the run stays unknown. */
function startedIn(statuses: readonly unknown[]): number | null {
  let count = 0;
  for (const status of statuses) {
    const started = commandStarted(status);
    if (started === null) return null;
    if (started) count++;
  }
  return count;
}

/**
 * Commands that started. A run whose details were dropped (`commandsRun` is null) keeps the same run's
 * validated status summary, `testEvidence.ran`, which still lists the commands that ran.
 */
function commandsStarted(evidence: ReviewEvidence): number | null {
  const { verification, testEvidence } = evidence;
  if (testEvidence?.runId === verification.runId && (testEvidence.ran.length === 0 || verification.commandsRun === null)) {
    return startedIn(testEvidence.ran);
  }
  return verification.commandsRun === undefined ? verification.checks.length : verification.commandsRun;
}

/** A pass needs evidence that at least one command started. Only a passed run with no command reads as not run. */
export function verificationOutcome(evidence: ReviewEvidence): "passed" | "failed" | "not_run" | "unknown" {
  const { outcome } = evidence.verification;
  if (outcome === "not_run") return "not_run";
  if (outcome !== "passed") return outcome;
  const started = commandsStarted(evidence);
  if (started === null) return "unknown";
  return started === 0 ? "not_run" : "passed";
}

function commonBlockers(ctx: ActionContext): string[] {
  const blockers: string[] = [];
  if (!ctx.connected) blockers.push("The daemon connection is not established; actions are unavailable.");
  if (ctx.loading) blockers.push("Review context is still loading.");
  if (ctx.stale) blockers.push("The review may be stale; refresh before acting.");
  if (ctx.refreshRequired) {
    blockers.push("A previous request failed; refresh to reconcile before retrying.");
  }
  if (!ctx.approval) blockers.push("No decision is selected.");
  else if (ctx.approval.action.kind.type !== "delivery") {
    blockers.push("This decision is not a delivery candidate review.");
  }
  if (ctx.approval) {
    const reason = reviewCandidateBlocker(ctx.approval.action.candidate_commit);
    if (reason) blockers.push(reason);
  }
  return blockers;
}

/** Reasons the real evidence does not authorize (empty = bound, trusted, verified). */
export function evidenceBlockers(ctx: ActionContext): string[] {
  const { approval, evidence, diff } = ctx;
  if (!approval) return [];
  if (!evidence) return ["Review evidence has not loaded."];
  if (evidence.state !== "available") {
    return [
      `Real review evidence is ${evidence.state}: ${evidence.reason}${
        evidence.provenance === "fixture" ? " (PLACEHOLDER DATA)" : ""
      }`,
    ];
  }
  const e = evidence.evidence;
  const problems: string[] = [];
  if (e.provenance !== "daemon") {
    problems.push("Evidence is PLACEHOLDER DATA (fixture); it cannot authorize approval or delivery.");
  }
  const a = approval.action;
  if (e.taskId !== a.task_id) problems.push("Evidence task does not match the approval's task.");
  if (e.approvalId !== approval.id) problems.push("Evidence approval does not match the selected approval.");
  if (e.candidate.commit !== a.candidate_commit) {
    problems.push("Evidence candidate commit does not match the approval's candidate.");
  }
  if (e.action.kind !== deliveryKindOf(approval)) problems.push("Evidence action kind does not match the approval.");
  if (e.action.digestHex !== digestHex(a.parameter_digest)) {
    problems.push("Evidence action parameters do not match the approval's parameter digest.");
  }
  if (e.verification.commit !== a.candidate_commit) {
    problems.push("Verification run is for a different commit than the candidate.");
  }
  const outcome = verificationOutcome(e);
  const admittedDocs = outcome === "not_run" && (e.verification.outcome === "not_run" || e.verification.outcome === "passed")
    && e.testEvidence?.runId === e.verification.runId
    && e.testEvidence.admitted && e.testEvidence.ran.length === 0;
  if (outcome !== "passed" && !admittedDocs) {
    problems.push(outcome === "not_run" ? "Verification checks were not run." : "Verification did not pass.");
  } else if (e.action.kind === "LocalReviewMerge" && !e.action.target) {
    problems.push("This candidate was queued for review only and has no delivery target.");
  }
  if (diff.status === "ok" || diff.status === "empty") {
    if (e.workspaceId !== diff.workspaceId) problems.push("Evidence workspace does not match the diff's workspace.");
  } else {
    problems.push("The scoped diff is not available to bind to the evidence.");
  }
  return problems;
}

/** A pull request approval is decided in its own approval card, which shows its evidence and keeps its recovery. */
const PR_IN_CARD = "A pull request approval is decided in its approval card.";

export function acceptBlockers(ctx: ActionContext): string[] {
  const blockers = commonBlockers(ctx);
  if (ctx.connected && !ctx.approver) blockers.push(APPROVER_REQUIRED_NOTICE);
  if (ctx.approval && ctx.approval.state.state !== "requested") {
    blockers.push("This decision is no longer pending.");
  }
  if (ctx.diff.status === "too_large") {
    blockers.push("The diff is too large to review as a whole; Accept needs the full candidate diff.");
  }
  if (ctx.approval && deliveryKindOf(ctx.approval) === "PullRequestCreate") blockers.push(PR_IN_CARD);
  return [...blockers, ...evidenceBlockers(ctx)];
}

/** Reject is protective, so it does not require real evidence. */
export function rejectBlockers(ctx: ActionContext): string[] {
  const blockers = commonBlockers(ctx);
  if (ctx.connected && !ctx.approver) blockers.push(APPROVER_REQUIRED_NOTICE);
  if (ctx.approval && ctx.approval.state.state !== "requested") {
    blockers.push("This decision is no longer pending.");
  }
  if (ctx.approval && deliveryKindOf(ctx.approval) === "PullRequestCreate") blockers.push(PR_IN_CARD);
  return blockers;
}

export interface DeliveryRequestDraft {
  task_id: string;
  workspace_id: string;
  approval_id: string;
  verification_run_id: string;
  action: DeliveryActionName;
  target_ref?: string;
}

export function deliveryPlan(ctx: ActionContext): { blockers: string[]; request: DeliveryRequestDraft | null } {
  const blockers = commonBlockers(ctx);
  const { approval, task, evidence, diff } = ctx;
  let action: DeliveryActionName | null = null;
  if (approval) {
    if (approval.state.state !== "approved") blockers.push("Delivery needs an approved decision.");
    const kind = deliveryKindOf(approval);
    if (kind === "LocalReviewMerge") action = "local_review";
    else if (kind === "ReportPublish") action = "report_only";
    else if (kind !== null) blockers.push("This action kind is not supported by delivery.request.");
  }
  if (!task) blockers.push("Task context is unavailable.");
  else if (action) {
    const policy = action === "local_review" ? "LocalReview" : "ReportOnly";
    if (task.contract.delivery !== policy) blockers.push("The task's delivery policy does not allow this action.");
  }
  blockers.push(...evidenceBlockers(ctx));
  if (blockers.length > 0 || !approval || !action || evidence?.state !== "available") {
    return { blockers, request: null };
  }
  const target = evidence.evidence.action.target;
  if (action === "local_review" && !target) {
    return { blockers: [...blockers, "No bound target ref is available for local review."], request: null };
  }
  if (diff.status !== "ok" && diff.status !== "empty") return { blockers, request: null };
  return {
    blockers,
    request: {
      task_id: approval.action.task_id,
      workspace_id: diff.workspaceId,
      approval_id: approval.id,
      verification_run_id: evidence.evidence.verification.runId,
      action,
      ...(action === "local_review" && target ? { target_ref: target } : {}),
    },
  };
}
