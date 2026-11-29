// The approval card for a `delivery.pull_request_create` approval (DPES-880 S6). It shows the candidate commit, branch,
// checks and evidence from `review.evidence`, and approves or denies through `approvals.resolve`. The approval record
// binds the commit. A decision reads the evidence again first and goes to that approval id only. The card shows the
// approval as voided when the daemon reports another commit, a moved worktree or a superseded state.
import { useEffect, useState } from "react";
import type { DaemonApi } from "../../../daemon/api";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { Approval, ReviewEvidenceWire } from "../../../daemon/types";
import type { ReviewSession } from "../../../review/reviewSession";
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

const PHASE_TEXT: Record<CardPhase, string> = {
  pending: "Waiting for your decision. Nothing is pushed or opened until you approve.",
  approved: "Approved. The app opens the pull request for this commit. It does not merge.",
  denied: "Denied. Nothing is pushed or opened.",
  voided: "Voided. The candidate changed, so this approval no longer applies. Nothing is pushed or opened.",
};

const defaultNewKey = () => crypto.randomUUID();

/** The session key of one decision on one approval. A retry after a timeout or a remount reuses it. */
function decisionKey(approvalId: string, decision: "approve" | "reject"): string {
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
  const [live, setLive] = useState<LiveApproval>({ state: approval.state.state, candidateCommit: bound });
  const [facts, setFacts] = useState<PullRequestFacts | null>(null);
  const [workspaceHead, setWorkspaceHead] = useState<string | null>(null);
  const [changesRequested, setChangesRequested] = useState(false);
  const [loadFailure, setLoadFailure] = useState<string | null>(null);
  const [actionFailure, setActionFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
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
    if (now.state !== "requested") {
      // Decided or gone: no decision on this approval is unknown any more.
      session.keys.delete(decisionKey(approval.id, "approve"));
      session.keys.delete(decisionKey(approval.id, "reject"));
    }
    return phaseOf(bound, now, wire.candidate.workspace_head);
  }

  useEffect(() => {
    let current = true;
    setLoadFailure(null);
    api
      .reviewEvidence(task, approval.id)
      .then((wire) => {
        if (current) apply(wire);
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

  async function decide(decision: "approve" | "reject") {
    if (!approver) return;
    const other = decision === "approve" ? "reject" : "approve";
    if (session.keys.has(decisionKey(approval.id, other))) {
      setActionFailure("The other decision's outcome is unknown. Read the approval again before choosing this one.");
      return;
    }
    const fingerprint = decisionKey(approval.id, decision);
    setBusy(true);
    setActionFailure(null);
    let sent = false;
    try {
      // Read the evidence again first, so a moved commit, a moved worktree or a superseded approval voids before
      // any decision goes out.
      const wire = await api.reviewEvidence(task, approval.id);
      if (apply(wire) !== "pending") return;
      if (decision === "approve" && wire.review_state === "changes_requested") {
        setActionFailure("Changes were requested on this approval, so it cannot be approved. Deny it instead.");
        return;
      }
      const key = session.keys.get(fingerprint) ?? newKey();
      session.keys.set(fingerprint, key);
      sent = true;
      const answer = await api.approvalsResolve(approval.id, decision, key);
      session.keys.delete(fingerprint);
      session.update((state) => ({ ...state, resolved: { ...state.resolved, [approval.id]: answer } }));
      setLive({ state: answer.state.state, candidateCommit: answer.action.candidate_commit });
    } catch (error) {
      const reason = asDaemonError(error);
      if (!sent) {
        setActionFailure(`The approval could not be read, so nothing was decided: ${reason.message}`);
      } else if (reason.indeterminate) {
        // The daemon may have recorded it. The key stays, so a retry replays the same decision.
        setActionFailure("The outcome is unknown: the decision may have been recorded. The approval is read again.");
        setReads((n) => n + 1);
      } else {
        session.keys.delete(fingerprint);
        setActionFailure(`The decision was not recorded: ${reason.message}`);
      }
    } finally {
      setBusy(false);
    }
  }

  const phase = phaseOf(bound, live, workspaceHead);
  const decidable = phase === "pending" && facts !== null && !busy;
  return (
    <section aria-label="Pull request approval">
      <h3>Create pull request</h3>
      <p>Approving pushes this commit to a new branch and opens a pull request for it. It never merges.</p>
      <p>Candidate {FULL_SHA.test(bound) ? <code>{bound}</code> : "Not shown: not a full commit id."}</p>
      {facts !== null && <Evidence facts={facts} />}
      {facts === null && loadFailure === null && <p>Loading the evidence.</p>}
      {loadFailure !== null && (
        <p role="alert">
          {loadFailure}{" "}
          <button type="button" onClick={() => setReads((n) => n + 1)}>
            Try again
          </button>
        </p>
      )}
      <p role="status">{PHASE_TEXT[phase]}</p>
      {!approver && <p>{APPROVER_REQUIRED_NOTICE}</p>}
      {changesRequested && phase === "pending" && <p>Changes were requested on this approval. Deny it instead.</p>}
      {actionFailure !== null && <p role="alert">{actionFailure}</p>}
      {phase === "pending" && facts !== null && (
        <div>
          <button
            type="button"
            disabled={!decidable || !approver || changesRequested}
            onClick={() => void decide("approve")}
          >
            Approve pull request
          </button>
          <button type="button" disabled={!decidable || !approver} onClick={() => void decide("reject")}>
            Deny
          </button>
        </div>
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
