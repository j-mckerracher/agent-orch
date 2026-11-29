// The approval card for `delivery.pull_request_create` (DPES-880 S6). These helpers turn the approval record and its
// review evidence into the fields the card shows. They read typed fields only: verification details, the evidence
// markdown, artifact checksums and the daemon's reason text never reach the screen.
import type { Approval, ReviewEvidenceWire } from "../../../daemon/types";

export const FULL_SHA = /^[0-9a-f]{40}$/;
const RUN_ID = /^[A-Za-z0-9_-]{1,80}$/;
const WORD = /^[a-z_]{1,32}$/;
// A plain git branch name. A value with a scheme, credentials, a query string or a space is never shown.
const BRANCH = /^[A-Za-z0-9._/-]{1,200}$/;

export type CardPhase = "pending" | "approved" | "denied" | "voided";

/** The approval as the daemon reports it now: its state and the commit it is bound to. */
export interface LiveApproval {
  state: string;
  candidateCommit: string;
}

/** An approval the daemon no longer holds for its task. The empty commit never matches a bound one. */
export const GONE: LiveApproval = { state: "gone", candidateCommit: "" };

export interface PullRequestFacts {
  branch: string | null;
  checks: Array<{ run: string | null; status: string }>;
  /** Command outcomes of the run S3 cites; null when that run has no test record. */
  commands: { passed: number; ran: number } | null;
  evidence: { run: string | null; admitted: boolean; artifacts: number } | null;
}

export function isPullRequestCreate(approval: Approval): boolean {
  const { kind } = approval.action;
  return kind.type === "delivery" && kind.kind === "PullRequestCreate";
}

/**
 * The card's phase for the commit it was opened on. A changed commit or a superseded approval voids it. So does a
 * worktree whose HEAD moved away from the commit while the approval is open: S3 refuses to create the pull request.
 */
export function phaseOf(boundCommit: string, live: LiveApproval, workspaceHead: string | null): CardPhase {
  if (live.candidateCommit !== boundCommit || live.state === "superseded") return "voided";
  const open = live.state === "requested" || live.state === "approved";
  if (open && workspaceHead !== null && workspaceHead !== boundCommit) return "voided";
  if (live.state === "requested") return "pending";
  if (live.state === "approved") return "approved";
  if (live.state === "rejected") return "denied";
  return "voided";
}

export function factsOf(wire: ReviewEvidenceWire): PullRequestFacts {
  const candidateRuns = wire.verification.filter((run) => run.matches_candidate);
  // S3 cites the newest candidate run, which is the last one the store returns, and only when it passed.
  const newest = candidateRuns.length > 0 ? candidateRuns[candidateRuns.length - 1] : null;
  const tests = wire.test_evidence ?? null;
  const cited =
    tests !== null && newest !== null && newest.id === tests.run_id && newest.status === "passed" ? tests : null;
  const branch = wire.workspace?.branch ?? null;
  return {
    branch: branch !== null && BRANCH.test(branch) ? branch : null,
    checks: candidateRuns.map((run) => ({
      run: RUN_ID.test(run.id) ? run.id : null,
      status: WORD.test(run.status) ? run.status : "unknown",
    })),
    commands:
      cited === null
        ? null
        : {
            // The daemon forwards S3's command status words as written: `Passed`.
            passed: cited.ran.filter((status) => typeof status === "string" && status.toLowerCase() === "passed").length,
            ran: cited.ran.length,
          },
    evidence:
      cited === null
        ? null
        : {
            run: RUN_ID.test(cited.run_id) ? cited.run_id : null,
            admitted: cited.admitted,
            artifacts: wire.artifacts.length,
          },
  };
}
