// The approval card for `delivery.pull_request_create` (DPES-880 S6). These helpers turn the approval record and its
// review evidence into the fields the card shows. They read typed fields only: verification details, the evidence
// markdown, artifact checksums and the daemon's reason text never reach the screen.
import type { Approval, ReviewEvidenceWire, ReviewTestEvidenceWire, ReviewVerificationRun } from "../../../daemon/types";

export const FULL_SHA = /^[0-9a-f]{40}$/;
// A daemon verification id carries a task digest, a cloud-attempt suffix and a timestamp, so it can run past 100 bytes.
const RUN_ID = /^[A-Za-z0-9_-]{1,256}$/;
const WORD = /^[a-z_]{1,32}$/;
// A plain git branch name. A value with a scheme, credentials, a query string or a space is never shown.
const BRANCH = /^[A-Za-z0-9._/-]{1,200}$/;

/**
 * `pending`: nothing decided. `approved` and `denied`: decided. `changed`: approved or superseded, so a pull request may
 * exist. `voided`: a pending approval that no longer applies. `unknown`: an open approval with a decision whose outcome
 * is not settled yet.
 */
export type CardPhase = "pending" | "approved" | "denied" | "voided" | "changed" | "unknown";

/** The approval as the daemon reports it now: its state and the commit it is bound to. */
export interface LiveApproval {
  state: string;
  candidateCommit: string;
}

/** An approval the daemon no longer holds for its task. The empty commit never matches a bound one. */
export const GONE: LiveApproval = { state: "gone", candidateCommit: "" };

/**
 * The verification record the card can show. S3 cites the newest candidate run, and only when it passed, so the card
 * shows that run's record and nothing else.
 */
export type Citation =
  | { kind: "none" }
  | { kind: "not_passed" }
  | { kind: "unavailable" }
  | { kind: "cited"; run: string | null; passed: number; ran: number; admitted: boolean };

export interface PullRequestFacts {
  branch: string | null;
  checks: Array<{ run: string | null; status: string }>;
  citation: Citation;
  artifacts: number;
}

export function isPullRequestCreate(approval: Approval): boolean {
  const { kind } = approval.action;
  return kind.type === "delivery" && kind.kind === "PullRequestCreate";
}

/** Whether the candidate or the worktree is no longer the commit the approval is bound to. */
export function movedOf(boundCommit: string, live: LiveApproval, workspaceHead: string | null): boolean {
  return live.candidateCommit !== boundCommit || (workspaceHead !== null && workspaceHead !== boundCommit);
}

/**
 * The card's phase. While a decision's outcome is unknown, an open approval stays unknown, whether or not the worktree
 * moved: the request may still record. Without one, a pending approval whose worktree moved no longer applies.
 */
export function phaseOf(
  boundCommit: string,
  live: LiveApproval,
  workspaceHead: string | null,
  outcomeUnknown: boolean,
): CardPhase {
  if (live.state === "requested") {
    if (outcomeUnknown) return "unknown";
    return movedOf(boundCommit, live, workspaceHead) ? "voided" : "pending";
  }
  if (live.state === "approved") return movedOf(boundCommit, live, workspaceHead) ? "changed" : "approved";
  if (live.state === "rejected") return "denied";
  if (live.state === "superseded") return "changed";
  return "voided";
}

/** S3 cites the newest candidate run, the last one the store returns, when it passed or ran no command. */
function citationOf(newest: ReviewVerificationRun | null, tests: ReviewTestEvidenceWire | null): Citation {
  if (newest === null) return { kind: "none" };
  if (newest.status !== "passed" && newest.status !== "not_run") return { kind: "not_passed" };
  if (tests === null || tests.run_id !== newest.id) return { kind: "unavailable" };
  return {
    kind: "cited",
    run: RUN_ID.test(tests.run_id) ? tests.run_id : null,
    // The daemon forwards stored command statuses as raw JSON, so a status may be missing or not a string.
    passed: tests.ran.filter((status) => typeof status === "string" && status.toLowerCase() === "passed").length,
    ran: tests.ran.length,
    admitted: tests.admitted,
  };
}

/** A run recorded as passed with no command is a legacy empty run: it ran no tests, so it is labelled not_run. */
function statusLabelOf(run: ReviewVerificationRun): string {
  if (run.status === "passed" && ranNoCommand(run.details)) return "not_run";
  return WORD.test(run.status) ? run.status : "unknown";
}

function ranNoCommand(details: unknown): boolean {
  if (typeof details !== "object" || details === null || !("commands" in details)) return false;
  return Array.isArray(details.commands) && details.commands.length === 0;
}

export function factsOf(wire: ReviewEvidenceWire): PullRequestFacts {
  const candidateRuns = wire.verification.filter((run) => run.matches_candidate);
  const branch = wire.workspace?.branch ?? null;
  return {
    branch: branch !== null && BRANCH.test(branch) ? branch : null,
    checks: candidateRuns.map((run) => ({
      run: RUN_ID.test(run.id) ? run.id : null,
      status: statusLabelOf(run),
    })),
    citation: citationOf(candidateRuns.at(-1) ?? null, wire.test_evidence ?? null),
    artifacts: wire.artifacts.length,
  };
}
