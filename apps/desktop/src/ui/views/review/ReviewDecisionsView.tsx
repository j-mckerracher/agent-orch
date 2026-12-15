// Review (#/review): the queue of everything that needs the user, and one candidate opened from it (`?task=`).
//
// Decisions on a candidate are made in the accepted ReviewScreen (approvals.resolve, review.request_changes,
// delivery.request, idempotency keys, stale handling), embedded without its own <main> because the app shell
// already provides one. Proposed actions and questions are decided in the queue's rows. The session is shared per
// daemon connection so an approved-but-undelivered candidate survives leaving and re-entering the view.
import { useEffect, useMemo, useState, useSyncExternalStore, type ReactNode } from "react";
import type { ConnectionManager } from "../../../daemon/connection";
import type { Approval } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import { createReviewClient } from "../../../review/client";
import { createDaemonChangeRequestSource, createDaemonReviewEvidenceSource } from "../../../review/daemonSources";
import { createFixtureDaemonClient } from "../../../review/fixtureDaemon";
import { ReviewScreen } from "../../../review/ReviewScreen";
import { createReviewSession, sessionFor, type ReviewSession } from "../../../review/reviewSession";
import {
  createFixtureChangeRequestSource,
  createFixtureReviewEvidenceSource,
  type ChangeRequestSource,
  type ReviewEvidenceSource,
} from "../../../review/sources";
import type { ReviewState } from "../../../review/useReview";
import { useWorkstreamOf } from "../../../review/workstreamOf";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useServices, useStore } from "../../services";
import { Button } from "../../theme/primitives";
import type { AttemptsLoader } from "./Attempts";
import { HoldControl } from "./HoldControl";
import { PullRequestCreateCard } from "./PullRequestCreateCard";
import { isPullRequestCreate } from "./pullRequestCreateModel";
import { ReviewQueue } from "./ReviewQueue";
import { SixFactsRecord } from "./ReviewRecord";
import { useApprovalQueue } from "./useApprovalQueue";
import { useHolds } from "./useHolds";
import "./review-decisions.css";

export interface ReviewDecisionsViewProps {
  /** Explicit demo mode (no daemon bridge and `?fixture=1`). Never inferred from a failed request. */
  fixtureMode?: boolean;
  /** Fixture scenarios (`?evidence=`, `?changes=`); ignored outside fixture mode. */
  evidenceScenario?: string;
  changesScenario?: string;
  /** Test seams; the defaults are chosen from the boot mode. */
  client?: ReviewClient;
  evidenceSource?: ReviewEvidenceSource;
  changeRequestSource?: ChangeRequestSource;
  newKey?: () => string;
}

export function ReviewDecisionsView({
  fixtureMode = false,
  evidenceScenario,
  changesScenario,
  client: clientOverride,
  evidenceSource: evidenceOverride,
  changeRequestSource: changesOverride,
  newKey,
}: ReviewDecisionsViewProps) {
  const { connection, router } = useServices();
  const route = useStore(router);
  const holds = useHolds();
  const workstreamOf = useWorkstreamOf();
  const client = useMemo(
    () => clientOverride ?? (fixtureMode ? createFixtureDaemonClient(evidenceScenario) : createReviewClient(connection)),
    [clientOverride, fixtureMode, evidenceScenario, connection],
  );
  // The fixture client is rebuilt on every mount (its approvals come back pending), so its session is private too.
  const sessionOwner = clientOverride ?? (fixtureMode ? null : connection);
  const session = useMemo(() => (sessionOwner ? sessionFor(sessionOwner) : createReviewSession()), [sessionOwner]);
  const evidenceSource = useMemo(
    () =>
      evidenceOverride ??
      (fixtureMode
        ? createFixtureReviewEvidenceSource(evidenceScenario)
        : createDaemonReviewEvidenceSource(() => connection.api())),
    [evidenceOverride, fixtureMode, evidenceScenario, connection],
  );
  const changeRequestSource = useMemo(
    () =>
      changesOverride ??
      (fixtureMode
        ? createFixtureChangeRequestSource(changesScenario)
        : createDaemonChangeRequestSource(() => connection.api())),
    [changesOverride, fixtureMode, changesScenario, connection],
  );
  const loadAttempts = useMemo<AttemptsLoader | undefined>(
    () =>
      fixtureMode || evidenceOverride
        ? undefined
        : async (taskId, approvalId) => (await connection.api().reviewEvidence(taskId, approvalId)).attempts ?? null,
    [fixtureMode, evidenceOverride, connection],
  );
  const taskId = route.name === "global" && route.view === "review" ? route.taskId : undefined;
  const projectId = route.name === "global" && route.view === "review" ? route.projectId : undefined;

  const back = () => router.navigate({ name: "global", view: "review" });

  return (
    <div className="review-decisions" data-testid="review-decisions">
      {taskId === undefined ? (
        <ReviewQueue client={client} session={session} projectId={projectId} />
      ) : (
        <TaskDecision
          key={taskId}
          client={client}
          session={session}
          connection={connection}
          taskId={taskId}
          onBack={back}
        >
          <ReviewScreen
            key={taskId}
            client={client}
            evidenceSource={evidenceSource}
            changeRequestSource={changeRequestSource}
            scope={{ taskId }}
            onBack={back}
            newKey={newKey}
            session={session}
            workstreamOf={workstreamOf}
            hold={(state: ReviewState) =>
              holds.supported ? (
                <>
                  {state.approval?.state.state === "requested" && (
                    <HoldControl taskId={state.approval.action.task_id} holds={holds} onStart={() => undefined} />
                  )}
                  {/* Outside the condition above: the result of a hold stays beside the control, whatever the approval does next. */}
                  <ActionStatus action={holds.action} />
                </>
              ) : null
            }
            record={(state: ReviewState) => <SixFactsRecord state={state} loadAttempts={loadAttempts} />}
          />
        </TaskDecision>
      )}
    </div>
  );
}

/**
 * The pull request approval a task shows by default: a pending one first, so a replacement is never hidden behind an old
 * decision; then an unsettled one, whose decision must still settle; then, once the list is read and nothing is pending
 * for the task, the newest decision. `listing` is null while the list is not trusted.
 */
function pullRequestFor(
  taskId: string,
  unsettled: Readonly<Record<string, Approval>>,
  listing: { pending: readonly Approval[]; resolved: readonly Approval[] } | null,
): Approval | undefined {
  const pending = listing?.pending.find((item) => item.action.task_id === taskId && isPullRequestCreate(item));
  if (pending !== undefined) return pending;
  const stuck = Object.values(unsettled).find((item) => item.action.task_id === taskId && isPullRequestCreate(item));
  if (stuck !== undefined) return stuck;
  if (listing === null || listing.pending.some((item) => item.action.task_id === taskId)) return undefined;
  return listing.resolved.filter((item) => item.action.task_id === taskId && isPullRequestCreate(item)).at(-1);
}

/**
 * Every pull request approval of the task: pending first, then unsettled, then receipts, each approval once. A task with
 * more than one can be opened from the selector, so none is out of reach.
 */
function pullRequestsOf(
  taskId: string,
  unsettled: Readonly<Record<string, Approval>>,
  listing: { pending: readonly Approval[]; resolved: readonly Approval[] } | null,
): Approval[] {
  const pending = listing?.pending.filter((item) => item.action.task_id === taskId && isPullRequestCreate(item)) ?? [];
  const stuck = Object.values(unsettled).filter((item) => item.action.task_id === taskId && isPullRequestCreate(item));
  const receipts = listing?.resolved.filter((item) => item.action.task_id === taskId && isPullRequestCreate(item)) ?? [];
  const seen = new Set<string>();
  return [...pending, ...stuck, ...receipts].filter((item) => {
    if (seen.has(item.id)) return false;
    seen.add(item.id);
    return true;
  });
}

/**
 * A task with a pull request approval shows that approval's card in place of the review screen. The review screen's
 * accept step needs evidence the daemon never reports for this approval kind. The review screen keeps its place in the
 * tree while the list is read, fails, or the connection drops, so a draft in it survives. A failed read, when connected,
 * says so and offers a check again. The card stays mounted while the list is read again, so an in-flight decision keeps
 * its state.
 */
function TaskDecision({
  client,
  session,
  connection,
  taskId,
  onBack,
  children,
}: {
  client: ReviewClient;
  session: ReviewSession;
  connection: ConnectionManager;
  taskId: string;
  onBack: () => void;
  children: ReactNode;
}) {
  const { data } = useServices();
  const snapshot = useStore(connection);
  const shell = useStore(data);
  const { unsettled } = useSyncExternalStore(session.subscribe, session.state);
  // The queue reads again when the shell's pending approvals or the connection change, as ReviewQueue's list does.
  const approvalIds = shell.approvals.data?.map((item) => item.id).join(",") ?? "";
  const { queue, resolved, reading, refresh } = useApprovalQueue(
    client,
    session,
    `${snapshot.status}:${snapshot.generation}:${approvalIds}`,
  );
  // A list being read again is not trusted yet: meanwhile only this task's recovery records can show.
  const listing = queue.status === "ready" && !reading ? { pending: queue.candidates, resolved } : null;
  const trusted = listing !== null;
  const chosen = pullRequestFor(taskId, unsettled, listing);
  const options = pullRequestsOf(taskId, unsettled, listing);
  const [picked, setPicked] = useState<string | null>(null);
  // An explicit pick wins, even while the list is untrusted, so a selector click always shows the approval it names.
  const picking = options.find((item) => item.id === picked);
  // The card last shown stays through an untrusted list read, so a refresh never swaps it mid-decision. A trusted list
  // that selects no approval for the task clears it. The card is cached whether or not the list is trusted.
  const [shown, setShown] = useState<Approval | undefined>(undefined);
  const displayed = picking ?? (!trusted && shown?.action.task_id === taskId ? shown : chosen);
  useEffect(() => {
    if (displayed !== undefined) {
      if (displayed.id !== shown?.id) setShown(displayed);
    } else if (trusted && shown !== undefined) {
      setShown(undefined);
    }
  }, [displayed, trusted, shown]);
  // A failed list read, while connected, is said here whether or not a card is shown, and offers a check again. Check
  // again is pending while it reads; its result stays beside it, and a failure keeps its reason with Retry.
  const listFailed = queue.status === "error" && snapshot.status === "connected";
  const check = useAction();
  const checkAgain = async (): Promise<Outcome> => {
    await refresh();
    return { kind: "saved", text: "Checked the pull request approvals for this task." };
  };
  const notice = (
    <>
      {listFailed && (
        <p aria-live="polite">
          The pull request approvals for this task could not be checked: {queue.message}{" "}
          <Button pending={check.pending} onClick={() => void check.run("Checking…", checkAgain)}>
            Check again
          </Button>
        </p>
      )}
      {(listFailed || check.state.phase !== "idle") && <ActionStatus action={check} />}
    </>
  );
  if (displayed === undefined) {
    return (
      <>
        {notice}
        {children}
      </>
    );
  }
  if (snapshot.status !== "connected") {
    return <p role="status">Not connected to the daemon. The approval is shown again when it reconnects.</p>;
  }
  return (
    <>
      {notice}
      <Button variant="quiet" onClick={onBack}>
        ← Review
      </Button>
      {options.length > 1 && (
        <div role="group" aria-label="Pull request approvals for this task">
          {options.map((item, index) => (
            <Button
              key={item.id}
              variant={item.id === displayed.id ? "primary" : "quiet"}
              aria-pressed={item.id === displayed.id}
              onClick={() => setPicked(item.id)}
            >
              {`Approval ${index + 1} (${item.action.candidate_commit.slice(0, 12)})`}
            </Button>
          ))}
        </div>
      )}
      <PullRequestCreateCard
        key={displayed.id}
        api={connection.api()}
        approval={displayed}
        session={session}
        approver={snapshot.approver}
      />
    </>
  );
}
