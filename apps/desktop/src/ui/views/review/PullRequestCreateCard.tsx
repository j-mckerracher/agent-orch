// The approval card for a `delivery.pull_request_create` approval (DPES-880 S6). It shows the candidate commit, branch,
// checks and evidence from `review.evidence`, and approves or denies through `approvals.resolve`. The approval record
// binds the commit. A decision reads the evidence again first and goes to that approval id only. The card shows the
// approval as voided or changed when the daemon reports another commit, a moved worktree or a superseded state.
import { useEffect, useId, useState } from "react";
import type { DaemonApi } from "../../../daemon/api";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { Approval, ReviewEvidenceWire } from "../../../daemon/types";
import type { ReviewSession } from "../../../review/reviewSession";
import { Button } from "../../theme/primitives";
import {
  factsOf,
  FULL_SHA,
  GONE,
  phaseOf,
  type CardPhase,
  type LiveApproval,
  type PullRequestFacts,
} from "./pullRequestCreateModel";

/** The daemon calls the card makes. `DaemonApi` satisfies it. */
export type PullRequestCardApi = Pick<DaemonApi, "reviewEvidence" | "approvalsResolve">;

type Decision = "approve" | "reject";

const PHASE_TEXT: Record<CardPhase, string> = {
  pending: "Waiting for your decision. Nothing is pushed or opened until you approve.",
  approved: "Approved. The app opens the pull request for this commit. It does not merge.",
  denied: "Denied. Nothing is pushed or opened.",
  voided: "Voided. This approval no longer applies to the current state. Nothing is pushed or opened by it.",
  changed: "Changed. Whether a pull request was already opened is not shown here.",
};

const defaultNewKey = () => crypto.randomUUID();

/**
 * The shared-session key of one decision on one approval. It holds the idempotency key from the moment a decision is
 * in flight until the decision settles, so a retry after a timeout or a remount replays the same request.
 */
export function decisionKey(approvalId: string, decision: Decision): string {
  return `pr-resolve|${approvalId}|${decision}`;
}

export interface PullRequestCreateCardProps {
  api: PullRequestCardApi;
  session: ReviewSession;
  approval: Approval;
  /** False for a session that is not the approver. Both decisions need it. */
  approver: boolean;
  /** Test seam: the idempotency key source. */
  newKey?: () => string;
}

export function PullRequestCreateCard({
  api,
  session,
  approval,
  approver,
  newKey = defaultNewKey,
}: PullRequestCreateCardProps) {
  const bound = approval.action.candidate_commit;
  const task = approval.action.task_id;
  const reasonId = useId();
  const [live, setLive] = useState<LiveApproval>({ state: approval.state.state, candidateCommit: bound });
  const [facts, setFacts] = useState<PullRequestFacts | null>(null);
  const [workspaceHead, setWorkspaceHead] = useState<string | null>(null);
  const [changesRequested, setChangesRequested] = useState(false);
  const [loadFailure, setLoadFailure] = useState<string | null>(null);
  const [actionFailure, setActionFailure] = useState<string | null>(null);
  const [sending, setSending] = useState<Decision | null>(null);
  // Counts the evidence reads the card asks for: a retry, or an unknown outcome, reads the approval again.
  const [reads, setReads] = useState(0);

  // Takes the evidence the daemon reports now, and returns the phase it implies.
  function apply(wire: ReviewEvidenceWire): CardPhase {
    const now: LiveApproval = wire.approval
      ? { state: wire.approval.state, candidateCommit: wire.approval.candidate_commit }
      : GONE;
    setLive(now);
    setFacts(factsOf(wire));
    setWorkspaceHead(wire.candidate.workspace_head);
    setChangesRequested(wire.review_state === "changes_requested");
    return phaseOf(bound, now, wire.candidate.workspace_head);
  }

  // Keeps what the daemon returned for a decision in the shared session, so Back and a refreshed list keep it.
  function record(answer: Approval) {
    session.keys.delete(decisionKey(approval.id, "approve"));
    session.keys.delete(decisionKey(approval.id, "reject"));
    session.update((state) => ({ ...state, resolved: { ...state.resolved, [approval.id]: answer } }));
    setLive({ state: answer.state.state, candidateCommit: answer.action.candidate_commit });
  }

  // Settles a decision whose outcome is unknown by replaying its saved key. A recorded decision returns its receipt.
  async function settle() {
    for (const decision of ["approve", "reject"] as const) {
      const fingerprint = decisionKey(approval.id, decision);
      const key = session.keys.get(fingerprint);
      if (key === undefined) continue;
      try {
        record(await api.approvalsResolve(approval.id, decision, key));
        return;
      } catch (error) {
        const reason = asDaemonError(error);
        if (reason.indeterminate) return;
        session.keys.delete(fingerprint);
      }
    }
  }

  useEffect(() => {
    let current = true;
    setLoadFailure(null);
    api
      .reviewEvidence(task, approval.id)
      .then((wire) => {
        if (!current) return;
        apply(wire);
        if (wire.approval?.state !== "requested") void settle();
      })
      .catch((error: unknown) => {
        if (!current) return;
        const reason = asDaemonError(error);
        if (reason.kind === "not-found") {
          setLive(GONE);
          setLoadFailure("This approval is no longer on the task.");
        } else {
          setLoadFailure(`The evidence could not be read: ${reason.message}`);
        }
      });
    return () => {
      current = false;
    };
    // One read per approval, and one per retry. A new `api` object from a parent render does not read again.
  }, [approval.id, task, reads]);

  async function decide(decision: Decision) {
    if (!approver || sending !== null) return;
    const other = decision === "approve" ? "reject" : "approve";
    if (session.keys.has(decisionKey(approval.id, other))) {
      setActionFailure("The other decision's outcome is unknown. Retry it to settle it, before choosing this one.");
      return;
    }
    const fingerprint = decisionKey(approval.id, decision);
    const prior = session.keys.get(fingerprint);
    const key = prior ?? newKey();
    // Reserved before the first await: a remount during the reads sees this decision in flight.
    session.keys.set(fingerprint, key);
    setSending(decision);
    setActionFailure(null);
    let sent = false;
    try {
      // Read the evidence again first, so a moved commit, a moved worktree or a superseded approval voids before any
      // decision goes out.
      const wire = await api.reviewEvidence(task, approval.id);
      if (apply(wire) !== "pending") {
        if (prior === undefined) session.keys.delete(fingerprint);
        await settle();
        return;
      }
      if (decision === "approve" && wire.review_state === "changes_requested") {
        if (prior === undefined) session.keys.delete(fingerprint);
        setActionFailure("Changes were requested on this approval, so it cannot be approved. Deny it instead.");
        return;
      }
      sent = true;
      record(await api.approvalsResolve(approval.id, decision, key));
    } catch (error) {
      const reason = asDaemonError(error);
      if (!sent) {
        if (prior === undefined) session.keys.delete(fingerprint);
        setActionFailure(`The approval could not be read, so nothing was decided: ${reason.message}`);
      } else if (reason.indeterminate) {
        setActionFailure(
          "The outcome is unknown: the decision may have been recorded. Retry the same decision to settle it. The other one stays blocked until then.",
        );
        setReads((n) => n + 1);
      } else {
        session.keys.delete(fingerprint);
        setActionFailure(`The decision was not recorded: ${reason.message}`);
      }
    } finally {
      setSending(null);
    }
  }

  const phase = phaseOf(bound, live, workspaceHead);
  const approveBlocked = !approver || changesRequested;
  const reason = !approver
    ? APPROVER_REQUIRED_NOTICE
    : changesRequested
      ? "Changes were requested on this approval. Deny it instead."
      : null;
  return (
    <section aria-label="Pull request approval">
      <h1>Create pull request</h1>
      <p>Approving pushes this commit to a new branch and opens a pull request for it. It never merges.</p>
      <p>Candidate {FULL_SHA.test(bound) ? <code>{bound}</code> : "Not shown: not a full commit id."}</p>
      {facts !== null && <Evidence facts={facts} />}
      {facts === null && loadFailure === null && <p>Loading the evidence.</p>}
      {loadFailure !== null && (
        <p role="alert">
          {loadFailure}{" "}
          <Button onClick={() => setReads((n) => n + 1)}>Try again</Button>
        </p>
      )}
      <p role="status">{PHASE_TEXT[phase]}</p>
      {actionFailure !== null && <p role="alert">{actionFailure}</p>}
      {phase === "pending" && facts !== null && (
        <>
          {reason !== null && <p id={reasonId}>{reason}</p>}
          <div>
            <Button
              variant="primary"
              pending={sending === "approve"}
              disabled={approveBlocked || (sending !== null && sending !== "approve")}
              aria-describedby={approveBlocked ? reasonId : undefined}
              onClick={() => void decide("approve")}
            >
              Approve pull request
            </Button>
            <Button
              variant="quiet"
              pending={sending === "reject"}
              disabled={!approver || (sending !== null && sending !== "reject")}
              aria-describedby={!approver ? reasonId : undefined}
              onClick={() => void decide("reject")}
            >
              Deny
            </Button>
          </div>
        </>
      )}
    </section>
  );
}

function Evidence({ facts }: { facts: PullRequestFacts }) {
  return (
    <dl>
      <dt>Branch</dt>
      <dd>{facts.branch === null ? "No branch is shown for this candidate." : <code>{facts.branch}</code>}</dd>
      <dt>Checks</dt>
      <dd>
        {facts.checks.length === 0 ? (
          "No verification run for this candidate."
        ) : (
          <ul>
            {facts.checks.map((check, index) => (
              <li key={index}>{`${check.run ?? "unnamed run"}: ${check.status}`}</li>
            ))}
          </ul>
        )}
      </dd>
      <dt>Commands</dt>
      <dd>
        {facts.commands === null
          ? "No test record for the newest candidate run."
          : `${facts.commands.passed} of ${facts.commands.ran} passed`}
      </dd>
      <dt>Evidence</dt>
      <dd>
        {facts.evidence === null
          ? "No evidence record for the newest candidate run."
          : `Run ${facts.evidence.run ?? "not shown"}, ${facts.evidence.admitted ? "admitted" : "not admitted"}, ${facts.evidence.artifacts} artifact(s) recorded for this task.`}
      </dd>
    </dl>
  );
}
