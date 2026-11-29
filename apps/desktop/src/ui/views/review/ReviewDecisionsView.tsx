// Review (#/review): the queue of everything that needs the user, and one candidate opened from it (`?task=`).
//
// Decisions on a candidate are made in the accepted ReviewScreen (approvals.resolve, review.request_changes,
// delivery.request, idempotency keys, stale handling), embedded without its own <main> because the app shell
// already provides one. Proposed actions and questions are decided in the queue's rows. The session is shared per
// daemon connection so an approved-but-undelivered candidate survives leaving and re-entering the view.
import { useMemo, type ReactNode } from "react";
import type { ConnectionManager } from "../../../daemon/connection";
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
import { ActionStatus } from "../../action";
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
    () => clientOverride ?? (fixtureMode ? createFixtureDaemonClient() : createReviewClient(connection)),
    [clientOverride, fixtureMode, connection],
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
 * A task whose pull request approval is pending, or was decided in this session, shows that approval's card in place
 * of the review screen: the review screen's accept and delivery steps do not apply to this approval kind. Any other
 * task, and a task while the daemon is not connected, shows the review screen.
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
  // The queue reads again when the shell's pending approvals or the connection change, as ReviewQueue's list does.
  const approvalIds = shell.approvals.data?.map((item) => item.id).join(",") ?? "";
  const { queue, resolved } = useApprovalQueue(client, session, `${snapshot.status}:${snapshot.generation}:${approvalIds}`);
  const pending = (queue.status === "ready" ? queue.candidates : []).filter((item) => item.action.task_id === taskId);
  // A pending approval of the task decides what it shows. A decided pull request approval stands in only when nothing
  // is pending, and then the newest decision is the one shown.
  const approval =
    pending.length > 0
      ? pending.find(isPullRequestCreate)
      : resolved.filter((item) => item.action.task_id === taskId && isPullRequestCreate(item)).at(-1);
  if (approval === undefined || snapshot.status !== "connected") return children;
  return (
    <>
      <Button variant="quiet" onClick={onBack}>
        ← Review
      </Button>
      <PullRequestCreateCard
        key={approval.id}
        api={connection.api()}
        approval={approval}
        session={session}
        approver={snapshot.approver}
      />
    </>
  );
}
