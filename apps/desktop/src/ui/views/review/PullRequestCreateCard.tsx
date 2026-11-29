// The approval card for a pending `delivery.pull_request_create` approval (DPES-880 S6). It shows the candidate commit,
// branch, checks and evidence from `review.evidence`, and approves or denies through `approvals.resolve`. The approval
// record binds the commit: a decision goes to that approval id only, and the card shows the approval as voided when the
// daemon reports another commit, or a superseded state, for it. The evidence is read once per approval.
import { useEffect, useState } from "react";
import type { DaemonApi } from "../../../daemon/api";
import { asDaemonError } from "../../../daemon/errors";
import type { Approval } from "../../../daemon/types";
import {
  factsOf,
  FULL_SHA,
  GONE,
  phaseOf,
  type CardPhase,
  type LiveApproval,
  type PullRequestFacts,
} from "./pullRequestCreateModel";

/** The two daemon calls the card makes. `DaemonApi` satisfies it. */
export type PullRequestCardApi = Pick<DaemonApi, "reviewEvidence" | "approvalsResolve">;

const PHASE_TEXT: Record<CardPhase, string> = {
  pending: "Waiting for your decision. Nothing is pushed or opened until you approve.",
  approved: "Approved. The app opens the pull request for this commit. It does not merge.",
  denied: "Denied. Nothing is pushed or opened.",
  voided: "Voided. The candidate changed, so this approval no longer applies. Nothing is pushed or opened.",
};

const defaultNewKey = () => crypto.randomUUID();

export interface PullRequestCreateCardProps {
  api: PullRequestCardApi;
  approval: Approval;
  /** Test seam: the idempotency key of each decision. */
  newKey?: () => string;
}

export function PullRequestCreateCard({ api, approval, newKey = defaultNewKey }: PullRequestCreateCardProps) {
  const bound = approval.action.candidate_commit;
  const task = approval.action.task_id;
  const [live, setLive] = useState<LiveApproval>({ state: approval.state.state, candidateCommit: bound });
  const [facts, setFacts] = useState<PullRequestFacts | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    // One read per approval: a re-render that hands in a new `api` object must not read the evidence again.
    let current = true;
    api
      .reviewEvidence(task, approval.id)
      .then((wire) => {
        if (!current) return;
        setLive(wire.approval ? { state: wire.approval.state, candidateCommit: wire.approval.candidate_commit } : GONE);
        setFacts(factsOf(wire));
      })
      .catch((error: unknown) => {
        if (!current) return;
        const reason = asDaemonError(error);
        if (reason.kind === "not-found") setLive(GONE);
        else setFailure(`The evidence could not be read: ${reason.message}`);
      });
    return () => {
      current = false;
    };
  }, [approval.id, task]);

  async function decide(decision: "approve" | "reject") {
    setBusy(true);
    setFailure(null);
    try {
      const answer = await api.approvalsResolve(approval.id, decision, newKey());
      setLive({ state: answer.state.state, candidateCommit: answer.action.candidate_commit });
    } catch (error) {
      setFailure(`The decision was not recorded: ${asDaemonError(error).message}`);
    } finally {
      setBusy(false);
    }
  }

  const phase = phaseOf(bound, live);
  return (
    <section aria-label="Pull request approval">
      <h3>Create pull request</h3>
      <p>Approving pushes this commit to a new branch and opens a pull request for it. It never merges.</p>
      <p>Candidate {FULL_SHA.test(bound) ? <code>{bound}</code> : "Not shown: not a full commit id."}</p>
      <Evidence facts={facts} />
      <p role="status">{PHASE_TEXT[phase]}</p>
      {failure !== null && <p role="alert">{failure}</p>}
      {phase === "pending" && facts !== null && (
        <div>
          <button type="button" disabled={busy} onClick={() => void decide("approve")}>
            Approve pull request
          </button>
          <button type="button" disabled={busy} onClick={() => void decide("reject")}>
            Deny
          </button>
        </div>
      )}
    </section>
  );
}

function Evidence({ facts }: { facts: PullRequestFacts | null }) {
  if (facts === null) return <p>Loading the evidence.</p>;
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
          ? "No test record for this candidate."
          : `${facts.commands.passed} of ${facts.commands.ran} passed`}
      </dd>
      <dt>Evidence</dt>
      <dd>
        {facts.evidence === null
          ? "No evidence record for this candidate."
          : `Run ${facts.evidence.run ?? "not shown"}, ${facts.evidence.admitted ? "admitted" : "not admitted"}, ${facts.evidence.artifacts} artifact(s) recorded for this task.`}
      </dd>
    </dl>
  );
}
