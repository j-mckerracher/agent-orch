// The approval card for a `delivery.pull_request_create` approval (DPES-880 S6). It shows the candidate commit, branch,
// checks and evidence from `review.evidence`, and approves or denies through `approvals.resolve`. The approval record
// binds the commit. A decision reads the evidence first and goes to that approval id only. A decision whose outcome is
// unknown keeps its idempotency key, and the card stays unknown until the daemon settles that key.
import { useEffect, useId, useRef, useState, useSyncExternalStore } from "react";
import type { DaemonApi } from "../../../daemon/api";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { Approval, ReviewEvidenceWire } from "../../../daemon/types";
import type { ReviewSession } from "../../../review/reviewSession";
import { Button } from "../../theme/primitives";
import {
  factsOf,
  FULL_SHA,
  GONE,
  movedOf,
  phaseOf,
  type CardPhase,
  type Citation,
  type LiveApproval,
  type PullRequestFacts,
} from "./pullRequestCreateModel";

/** The daemon calls the card makes. `DaemonApi` satisfies it. */
export type PullRequestCardApi = Pick<DaemonApi, "reviewEvidence" | "approvalsResolve">;

type Decision = "approve" | "reject";
const DECISIONS: readonly Decision[] = ["approve", "reject"];

/** Refusals that prove the daemon did not record the decision. Any other error leaves its outcome unknown. */
const REFUSED: Readonly<Record<string, true>> = {
  conflict: true,
  "not-found": true,
  "invalid-params": true,
  "idempotency-conflict": true,
};

/** The decisions a saved key of a decided approval may replay: the one that decided it, or both when superseded. */
const REPLAYS: Readonly<Record<string, readonly Decision[]>> = {
  approved: ["approve"],
  rejected: ["reject"],
  superseded: DECISIONS,
};

const PHASE_TEXT: Record<CardPhase, string> = {
  pending: "Waiting for your decision. Nothing is pushed or opened until you approve.",
  approved:
    "Approved. This grants an attempt to open a pull request for this commit. Whether the attempt succeeds is not shown here. It never merges.",
  denied: "Denied. Nothing is pushed or opened.",
  voided: "Voided. This approval no longer applies to the current state. Nothing is pushed or opened by it.",
  changed: "Changed. Whether a pull request was already opened is not shown here.",
  unknown:
    "The outcome of an earlier decision is unknown. Check again to read the approval, or choose again to settle it.",
};

const SENDING = "Sending your decision. The outcome is shown when the daemon answers.";
const MOVED = "The worktree moved, so this approval cannot be approved for this commit. Deny it, or check again.";
const MOVED_VOIDED = "The worktree moved, so this approval can no longer be approved for this commit.";
const CHANGES = "Changes were requested on this approval, so it cannot be approved. Deny it instead.";
const UNKNOWN_OUTCOME =
  "The outcome is unknown: the decision may have been recorded. Choosing again retries the same decision.";

const defaultNewKey = () => crypto.randomUUID();

/** The idempotency key of one decision on one approval. A retry after a timeout or a remount reuses it. */
export function decisionKey(approvalId: string, decision: Decision): string {
  return `pr-resolve|${approvalId}|${decision}`;
}

/** Whether any decision on the approval still holds its idempotency key. */
export function holdsDecision(session: ReviewSession, approvalId: string): boolean {
  return DECISIONS.some((decision) => session.keys.has(decisionKey(approvalId, decision)));
}

/** Holds a decision's key and its approval, so a remounted card, or a lost reply, still finds the decision. */
function hold(session: ReviewSession, approval: Approval, decision: Decision, key: string): void {
  session.keys.set(decisionKey(approval.id, decision), key);
  session.update((state) => ({ ...state, unsettled: { ...state.unsettled, [approval.id]: approval } }));
}

/** Keeps an approval the daemon shows decided, with no key left, until its receipt is stored or it is gone. */
function remember(session: ReviewSession, approval: Approval): void {
  const known = session.state();
  if (known.unsettled[approval.id] !== undefined || known.resolved[approval.id] !== undefined) return;
  session.update((state) => ({ ...state, unsettled: { ...state.unsettled, [approval.id]: approval } }));
}

/**
 * Drops one decision's key and notifies the card. The approval stays unsettled, so its decided state stays listed, until
 * its receipt is stored or the daemon no longer holds it.
 */
function release(session: ReviewSession, approvalId: string, decision: Decision): void {
  session.keys.delete(decisionKey(approvalId, decision));
  session.update((state) => ({ ...state }));
}

/** Drops both keys and the unsettled record of an approval the daemon no longer holds. */
function forget(session: ReviewSession, approvalId: string): void {
  for (const decision of DECISIONS) session.keys.delete(decisionKey(approvalId, decision));
  session.update((state) => ({
    ...state,
    unsettled: Object.fromEntries(Object.entries(state.unsettled).filter(([id]) => id !== approvalId)),
  }));
}

/** Records the daemon's answer: both keys of the approval settle, and the answer is kept for Back and refreshes. */
function record(session: ReviewSession, answer: Approval): void {
  for (const decision of DECISIONS) session.keys.delete(decisionKey(answer.id, decision));
  session.update((state) => ({
    ...state,
    unsettled: Object.fromEntries(Object.entries(state.unsettled).filter(([id]) => id !== answer.id)),
    resolved: { ...state.resolved, [answer.id]: answer },
  }));
}

/** Decisions being sent, by session. A card mounted again while a send is in flight waits for it instead of sending. */
const decisionsInFlight = new WeakMap<ReviewSession, Set<string>>();

function flightsOf(session: ReviewSession): Set<string> {
  const existing = decisionsInFlight.get(session);
  if (existing !== undefined) return existing;
  const created = new Set<string>();
  decisionsInFlight.set(session, created);
  return created;
}

/** Replays in progress, by session: a saved key replays once, however many mounts of the card ask for it. */
type ReplayOutcome = { kind: "recorded" } | { kind: "refused"; message: string } | { kind: "unconfirmed" };
const replaysInFlight = new WeakMap<ReviewSession, Map<string, Promise<ReplayOutcome>>>();

/**
 * Replays a saved key once. Returns `recorded` when the daemon confirmed the decision, `refused` on a definitive
 * refusal (releasing the key here, since the daemon recorded nothing), or `unconfirmed` on any other failure.
 */
function replayOnce(
  session: ReviewSession,
  api: PullRequestCardApi,
  approval: Approval,
  decision: Decision,
  key: string,
): Promise<ReplayOutcome> {
  const flights = replaysInFlight.get(session) ?? new Map<string, Promise<ReplayOutcome>>();
  replaysInFlight.set(session, flights);
  const flight = `${approval.id}|${decision}|${key}`;
  const running = flights.get(flight);
  if (running !== undefined) return running;
  const replay = (async (): Promise<ReplayOutcome> => {
    try {
      record(session, await api.approvalsResolve(approval.id, decision, key));
      return { kind: "recorded" };
    } catch (error) {
      const reason = asDaemonError(error);
      if (REFUSED[reason.kind] === true) {
        release(session, approval.id, decision);
        return { kind: "refused", message: reason.message };
      }
      return { kind: "unconfirmed" };
    } finally {
      flights.delete(flight);
    }
  })();
  flights.set(flight, replay);
  return replay;
}

export interface PullRequestCreateCardProps {
  api: PullRequestCardApi;
  session: ReviewSession;
  approval: Approval;
  /** False for a session that is not the approver. Every decision and every replay needs it. */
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
  // Subscribed, so a key the card holds or releases shows at once.
  useSyncExternalStore(session.subscribe, session.state);
  const outcomeUnknown = holdsDecision(session, approval.id);
  const [live, setLive] = useState<LiveApproval>({ state: approval.state.state, candidateCommit: bound });
  const [facts, setFacts] = useState<PullRequestFacts | null>(null);
  const [workspaceHead, setWorkspaceHead] = useState<string | null>(null);
  const [changesRequested, setChangesRequested] = useState(false);
  const [loadFailure, setLoadFailure] = useState<string | null>(null);
  const [actionFailure, setActionFailure] = useState<string | null>(null);
  const [sending, setSending] = useState<Decision | null>(null);
  // Each evidence read bumps this: a retry, a check again and an unknown outcome read the approval again.
  const [reads, setReads] = useState(0);
  const again = () => setReads((n) => n + 1);
  // True while an evidence read and its replays run: Try again, Check again and Settle show it as pending.
  const [reading, setReading] = useState(false);
  // The confirmation that a person's Check again or Settle asked for, shown once its read is applied.
  const wanted = useRef<string | null>(null);
  const [confirmed, setConfirmed] = useState<string | null>(null);
  const checkAgain = (text: string) => {
    wanted.current = text;
    setConfirmed(null);
    again();
  };

  // Takes the evidence the daemon reports now, and settles the keys it rules out.
  function apply(wire: ReviewEvidenceWire): LiveApproval {
    const now: LiveApproval = wire.approval
      ? { state: wire.approval.state, candidateCommit: wire.approval.candidate_commit }
      : GONE;
    const changes = wire.review_state === "changes_requested";
    setLive(now);
    setFacts(factsOf(wire));
    setWorkspaceHead(wire.candidate.workspace_head);
    setChangesRequested(changes);
    settleKeys(now, changes);
    return now;
  }

  // A decided approval cannot record the other decision, and a removed one cannot be decided. While changes are
  // requested the store refuses every approval, so a saved approve key can never succeed; the reject key stays.
  function settleKeys(now: LiveApproval, changes: boolean): void {
    if (now.state === "gone") forget(session, approval.id);
    if (now.state === "approved") {
      release(session, approval.id, "reject");
      remember(session, approval);
    }
    if (now.state === "rejected") {
      release(session, approval.id, "approve");
      remember(session, approval);
    }
    if (now.state === "superseded") remember(session, approval);
    if (now.state === "requested" && changes) release(session, approval.id, "approve");
  }

  // Replays the saved keys of a decided approval, so their receipts are kept. Only the approver's session replays: the
  // daemon refuses any other session before it reads a key, so those keys stay. Resolves false if a replay is unconfirmed.
  async function settleDecided(now: LiveApproval): Promise<boolean> {
    if (!approver) return true;
    let settled = true;
    for (const decision of REPLAYS[now.state] ?? []) {
      const fingerprint = decisionKey(approval.id, decision);
      const key = session.keys.get(fingerprint);
      if (key === undefined) continue;
      const outcome = await replayOnce(session, api, approval, decision, key);
      if (outcome.kind === "recorded") {
        setActionFailure(null);
      } else if (outcome.kind === "refused") {
        setActionFailure(`The earlier decision was not recorded: ${outcome.message}`);
        settled = false;
      } else if (session.keys.get(fingerprint) === key) {
        // A key settled or replaced while the replay ran has nothing left to report.
        setActionFailure("The earlier decision is not confirmed yet. Settle it again to keep its receipt.");
        settled = false;
      }
    }
    return settled;
  }

  useEffect(() => {
    let current = true;
    // A receipt stored while this read is in flight means the reply describes a state that has since changed.
    const receiptAtStart = session.state().resolved[approval.id];
    setReading(true);
    api
      .reviewEvidence(task, approval.id)
      .then((wire) => {
        if (!current) return;
        // A receipt stored while this read was in flight makes the reply stale: the evidence is read again.
        if (session.state().resolved[approval.id] !== receiptAtStart) {
          again();
          return;
        }
        const asked = wanted.current;
        wanted.current = null;
        setLoadFailure(null);
        void settleDecided(apply(wire)).then((settled) => {
          if (!current) return;
          setReading(false);
          if (settled && asked !== null) setConfirmed(asked);
        });
      })
      .catch((error: unknown) => {
        if (!current) return;
        if (session.state().resolved[approval.id] !== receiptAtStart) {
          again();
          return;
        }
        wanted.current = null;
        setReading(false);
        const reason = asDaemonError(error);
        if (reason.kind === "not-found") {
          forget(session, approval.id);
          setLive(GONE);
          setLoadFailure("This approval is no longer on the task.");
        } else {
          setLoadFailure(`The evidence could not be read: ${reason.message}`);
        }
      });
    return () => {
      current = false;
    };
    // One read per approval and per `again`. A new `api` object from a parent render does not read again.
  }, [approval.id, task, reads]);

  async function decide(decision: Decision): Promise<void> {
    if (!approver || sending !== null || flightsOf(session).has(approval.id)) return;
    const flights = flightsOf(session);
    flights.add(approval.id);
    session.update((state) => ({ ...state }));
    setSending(decision);
    setActionFailure(null);
    setConfirmed(null);
    let sent = false;
    let reused = false;
    try {
      // The evidence is read first, so a moved worktree, a changes request or a settled approval is answered before any
      // decision goes out.
      const receiptAtStart = session.state().resolved[approval.id];
      const wire = await api.reviewEvidence(task, approval.id);
      // A receipt stored during the read makes this reply stale: the card follows the receipt instead.
      if (session.state().resolved[approval.id] !== receiptAtStart) return;
      const now = apply(wire);
      if (now.state !== "requested") {
        await settleDecided(now);
        return;
      }
      if (decision === "approve" && movedOf(bound, now, wire.candidate.workspace_head)) {
        setActionFailure(holdsDecision(session, approval.id) ? MOVED : MOVED_VOIDED);
        return;
      }
      if (decision === "approve" && wire.review_state === "changes_requested") {
        setActionFailure(CHANGES);
        return;
      }
      reused = session.keys.has(decisionKey(approval.id, decision));
      const key = session.keys.get(decisionKey(approval.id, decision)) ?? newKey();
      hold(session, approval, decision, key);
      sent = true;
      const answer = await api.approvalsResolve(approval.id, decision, key);
      record(session, answer);
      setLive({ state: answer.state.state, candidateCommit: answer.action.candidate_commit });
    } catch (error) {
      const reason = asDaemonError(error);
      if (!sent) {
        setActionFailure(
          holdsDecision(session, approval.id)
            ? "The approval could not be read. An earlier decision is still unknown."
            : `The approval could not be read, so nothing was decided: ${reason.message}`,
        );
      } else if (REFUSED[reason.kind] === true) {
        release(session, approval.id, decision);
        setActionFailure(`The decision was not recorded: ${reason.message}`);
        again();
      } else if (reason.kind === "forbidden") {
        // Refused before the daemon looks up a key, so nothing was recorded: a fresh key is dropped, an earlier one stays.
        if (!reused) release(session, approval.id, decision);
        setActionFailure(APPROVER_REQUIRED_NOTICE);
      } else {
        // The daemon may have recorded the decision, or may still be deciding it. The key stays, and the approval is read again.
        setActionFailure(UNKNOWN_OUTCOME);
        again();
      }
    } finally {
      flights.delete(approval.id);
      session.update((state) => ({ ...state }));
      setSending(null);
    }
  }

  // A stored receipt shows a decision made elsewhere before this card reads the evidence again. Evidence the card has read
  // wins over a receipt, such as the old one a replay returns for a superseded approval.
  const receipt = session.state().resolved[approval.id];
  const view: LiveApproval =
    live.state === "requested" && receipt !== undefined
      ? { state: receipt.state.state, candidateCommit: receipt.action.candidate_commit }
      : live;
  const phase = phaseOf(bound, view, workspaceHead, outcomeUnknown);
  const moved = movedOf(bound, view, workspaceHead);
  const decided = view.state === "approved" || view.state === "rejected" || view.state === "superseded";
  // Another mount's send for this approval keeps this card's controls disabled until that send ends.
  const elsewhere = sending === null && flightsOf(session).has(approval.id);
  const busy = sending !== null || elsewhere;
  const open = facts !== null && (phase === "pending" || phase === "unknown");
  const settleable = facts !== null && outcomeUnknown && decided;
  const approveBlocked = !approver || moved || changesRequested;
  const reason = !approver ? APPROVER_REQUIRED_NOTICE : moved ? MOVED : changesRequested ? CHANGES : null;

  return (
    <section aria-label="Pull request approval">
      <h1>Create pull request</h1>
      <p>
        Approving grants an attempt to push this commit to a new branch and open a pull request for it. This card does not
        show whether the attempt succeeds. It never merges.
      </p>
      <p>Candidate {FULL_SHA.test(bound) ? <code>{bound}</code> : "Not shown: not a full commit id."}</p>
      {facts !== null && <Evidence facts={facts} />}
      {facts === null && (loadFailure === null || reading) && <p>Loading the evidence.</p>}
      {loadFailure !== null && (
        <p role="alert">
          {loadFailure} <Button pending={reading} onClick={again}>Try again</Button>
        </p>
      )}
      {facts !== null && <p role="status">{busy ? SENDING : PHASE_TEXT[phase]}</p>}
      {confirmed !== null && <p role="status">{confirmed}</p>}
      {actionFailure !== null && <p role="alert">{actionFailure}</p>}
      {open && (
        <>
          {reason !== null && <p id={reasonId}>{reason}</p>}
          <div>
            <Button
              variant="primary"
              pending={sending === "approve"}
              disabled={approveBlocked || sending === "reject" || elsewhere}
              aria-describedby={approveBlocked ? reasonId : undefined}
              onClick={() => void decide("approve")}
            >
              Approve pull request
            </Button>
            <Button
              variant="quiet"
              pending={sending === "reject"}
              disabled={!approver || sending === "approve" || elsewhere}
              aria-describedby={!approver ? reasonId : undefined}
              onClick={() => void decide("reject")}
            >
              Deny
            </Button>
            {phase === "unknown" && !busy && (
              <Button pending={reading} onClick={() => checkAgain("Checked the approval with the daemon.")}>
                Check again
              </Button>
            )}
          </div>
        </>
      )}
      {settleable &&
        !busy &&
        (approver ? (
          <p>
            <Button pending={reading} onClick={() => checkAgain("The earlier decision is confirmed.")}>
              Settle the earlier decision
            </Button>
          </p>
        ) : (
          <p>{APPROVER_REQUIRED_NOTICE}</p>
        ))}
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
      <dd>{commandsText(facts.citation)}</dd>
      <dt>Evidence</dt>
      <dd>{evidenceText(facts)}</dd>
    </dl>
  );
}

function commandsText(citation: Citation): string {
  switch (citation.kind) {
    case "none":
      return "No verification run for this candidate.";
    case "not_passed":
      return "The newest candidate run did not pass, so its test record is not shown.";
    case "unavailable":
      return "The test record for the newest candidate run is not available here.";
    case "cited":
      if (citation.ran > 0) return `${citation.passed} of ${citation.ran} passed`;
      return citation.admitted
        ? "No tests ran: tests are not required for this docs-only task."
        : "No tests ran, and no admitted decision allows delivery without them.";
  }
}

function evidenceText({ citation, artifacts }: PullRequestFacts): string {
  if (citation.kind === "none") return "No evidence record for this candidate.";
  if (citation.kind !== "cited") return "No evidence record is shown for the newest candidate run.";
  return `Run ${citation.run ?? "not shown"}, ${citation.admitted ? "admitted" : "not admitted"}, ${artifacts} artifact(s) recorded for this task.`;
}
