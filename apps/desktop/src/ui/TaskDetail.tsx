/** S4: a task's page: state, one next action, then Conversation, Attempts and Timeline; the rest under Technical details. */
import { useEffect, useState } from "react";
import { timelineKey } from "../daemon/appData";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, attemptFailureText } from "../daemon/errors";
import { taskDisplayTitle, type TaskRecord } from "../daemon/types";
import type { SimulatedReceipt, TaskRef } from "../sources/types";
import { ActionStatus, type Outcome, useAction } from "./action";
import { Crumbs } from "./ConnectionStrip";
import { Dialog } from "./Dialog";
import { useLastingAction } from "./lastingAction";
import { AssignmentFacts } from "./AssignmentFacts";
import { basename, canArchive, canCancel, pendingApprovals, stateLabel, taskStateLabel, verificationText } from "./format";
import { agentDisplayName } from "../daemon/agentDisplayNames";
import { useGate, useServices, useSource, useStore } from "./services";
import { Button, Disclosure, Pill } from "./theme";
import { TaskQueueStatus } from "./TaskQueueStatus";
import { PlacementNote } from "./PlacementNote";
import { GitHubWaitNote } from "./GitHubWaitNote";
import { deliveryCheckLine } from "./githubWaitCopy";
import { placementOfTask } from "../daemon/placement";
import { TaskConversation } from "./TaskConversation";
import { TaskPermissionBadge, ToolsNotice } from "./TaskPermission";
import { taskPermissionLevel } from "./views/workspace/permissionLevel";
import { ActionMenu, type MenuItem } from "./views/workstreams/ActionMenu";
import { WsTabs } from "./views/workstreams/WsTabs";
import { ErrorNotice, LoadableRegion, SimulatedReceipts, SourceSection, StateText, TableWrap, failureText } from "./widgets";
import "./projectScreens.css";

/** Outcome and recovery, plus (fixture preview only) a simulated retry. A real task's retry is the page's own action. */
export function PlaceholderPanels({ taskRef, previewId, withRetry = false }: { taskRef: TaskRef; previewId?: string; withRetry?: boolean }) {
  const { sources } = useServices();
  const refKey = taskRef.origin === "real" ? `real:${taskRef.taskId}:${taskRef.state}` : `fixture:${taskRef.id}`;
  const outcome = useSource(() => sources.execution.outcomeFor(taskRef), `outcome:${refKey}`, sources.execution.provenance);
  const recovery = useSource(() => sources.recovery.recoveryFor(taskRef), `recovery:${refKey}`, sources.recovery.provenance);
  const retry = useSource(() => sources.retry.retryFor(taskRef), `retry:${refKey}`, sources.retry.provenance);
  const [receipts, setReceipts] = useState<SimulatedReceipt[]>([]);
  /** Logs a simulated receipt. Its notice is also the control's result, shown beside the control. */
  const note = (receipt: SimulatedReceipt): Outcome => {
    setReceipts((list) => [...list, receipt]);
    return { kind: "fixture", text: receipt.notice };
  };
  const retryAction = useAction();
  const launchAction = useAction();
  const cancelAction = useLastingAction();
  const ownId = taskRef.origin === "real" ? taskRef.taskId : taskRef.id;

  return (
    <div>
      {withRetry && (
        <SourceSection
          title="Retry"
          provenance={sources.retry.provenance}
          result={retry}
          emptyText="No retry information."
        >
          {(info) => (
            <div>
              <p>
                Retry {info.available ? "would be available" : "is not available"}: {info.reason}
              </p>
              {info.available && (
                <div className="ps-actions">
                  <Button
                    pending={retryAction.pending}
                    onClick={() =>
                      void retryAction.run("Simulating retry…", async () => {
                        const r = await sources.retry.simulateRetry(taskRef);
                        return note({ ...r, notice: `${r.notice} (new attempt ${r.newAttemptId})` });
                      })
                    }
                  >
                    Preview retry
                  </Button>
                  <ActionStatus action={retryAction} />
                </div>
              )}
            </div>
          )}
        </SourceSection>
      )}
      <SourceSection
        title="Execution outcome"
        provenance={sources.execution.provenance}
        result={outcome}
        emptyText="No execution outcome."
      >
        {(info) => (
          <div>
            <p>
              State: {stateLabel(info.state)}. Launch: {info.launchOutcome}.
              {info.cancelOutcome ? ` Cancel: ${info.cancelOutcome}.` : ""}
            </p>
            {previewId && (
              <>
                <div className="ps-actions">
                  <Button
                    pending={launchAction.pending}
                    onClick={() =>
                      void launchAction.run("Simulating launch…", async () => note(await sources.execution.simulateLaunch(previewId)))
                    }
                  >
                    Simulate launch
                  </Button>
                  <ActionStatus action={launchAction} />
                </div>
                <div className="ps-actions">
                  <Button
                    pending={cancelAction.pending}
                    onClick={() =>
                      void cancelAction.run("Simulating cancel…", async () => note(await sources.execution.simulateCancel(previewId)))
                    }
                  >
                    Simulate cancel
                  </Button>
                  <ActionStatus action={cancelAction} />
                </div>
              </>
            )}
          </div>
        )}
      </SourceSection>
      <SourceSection
        title="Recovery classification"
        provenance={sources.recovery.provenance}
        result={recovery}
        emptyText="No recovery information."
      >
        {(info) => (
          <div>
            <p>
              {info.classification}: {info.reason} (phase: {info.phase})
            </p>
            <ul className="ps-steps">
              <li>Process: {info.checks.process}</li>
              <li>Workspace: {info.checks.workspace}</li>
              <li>Delivery: {info.checks.delivery}</li>
            </ul>
          </div>
        )}
      </SourceSection>
      {receipts.length > 0 && <SimulatedReceipts label={`Simulated receipts for ${ownId}`} receipts={receipts} />}
    </div>
  );
}


export const UNDELIVERED_TEXT = "This task has changes that were not delivered. Deliver them, or discard them first.";
export const DISCARD_CONFIRM_TEXT =
  "Discard this task's changes? The branch stays in the repository, but the app will no longer keep the task's workspace for it.";

const DELIVERY_PHRASE = {
  ReportOnly: "reports only",
  LocalReview: "keeps changes local",
  PullRequest: "ends in a pull request",
} as const;

export function TaskDetail({ projectId, taskId, questionId }: { projectId: string; taskId: string; questionId?: string }) {
  const { data, router } = useServices();
  const { taskDetails } = useStore(data);
  const gate = useGate();

  useEffect(() => {
    void data.watchTask(taskId);
    return () => data.unwatchTask(taskId);
  }, [data, taskId]);

  const detail = taskDetails[taskId] ?? { status: "idle" as const, data: null, error: null };
  return (
    <main className="ps-page">
      <Crumbs
        items={[
          { label: basename(projectId), onClick: () => router.navigate({ name: "project", projectId }) },
          { label: "Task" },
        ]}
      />
      {detail.data === null && <h1>Task</h1>}
      <LoadableRegion
        what="task"
        loadable={detail}
        connected={gate.connected}
        isEmpty={() => false}
        emptyText=""
        onRetry={() => void data.reloadTask(taskId)}
      >
        {(record) => <TaskView projectId={projectId} taskId={taskId} questionId={questionId} record={record} />}
      </LoadableRegion>
    </main>
  );
}

function TaskView({ projectId, taskId, questionId, record }: { projectId: string; taskId: string; questionId?: string; record: TaskRecord }) {
  const { data, router, sources } = useServices();
  const { taskSessions, sessionDetails, timelines, tasks, approvals, archiveUnsupported } = useStore(data);
  const gate = useGate();
  const [chosen, setChosen] = useState<string | null>(null);
  const [discardAsked, setDiscardAsked] = useState(false);
  const [archiveConflict, setArchiveConflict] = useState(false);
  // Retry is minor (a new attempt, nothing lost): its result clears itself. Cancel, archive and discard are
  // destructive, so their results stay until the next run.
  const retryAction = useAction();
  const cancelAction = useLastingAction();
  const archiveAction = useLastingAction();
  const discardAction = useLastingAction();
  const archived = archiveAction.state.phase === "done" && archiveAction.state.outcome.kind === "saved";
  const discarded = discardAction.state.phase === "done" && discardAction.state.outcome.kind === "saved";

  const taskRef: TaskRef = { origin: "real", taskId, state: record.state };
  const retry = useSource(
    () => sources.retry.retryFor(taskRef),
    `retry:real:${taskId}:${record.state}`,
    sources.retry.provenance,
  );
  const realRetry = sources.retry.provenance.kind === "daemon" ? sources.retry.retry : undefined;
  const canRetry = !!realRetry && retry.state === "ready" && retry.data.available && gate.can("tasks");

  const sessionEntries = taskSessions[taskId]?.data ?? null;
  const sessions = sessionEntries?.map((entry) => entry.session) ?? record.sessions;
  const sessionId = chosen && sessions.some((s) => s.id === chosen) ? chosen : (sessions[sessions.length - 1]?.id ?? null);
  const session = sessions.find((s) => s.id === sessionId);
  const running = session?.state === "Spawning" || session?.state === "Running";

  useEffect(() => {
    if (sessionId === null) return;
    void data.watchSession(taskId, sessionId);
    void data.loadTimeline(taskId, sessionId, "reset");
    return () => data.unwatchSession(taskId, sessionId);
  }, [data, taskId, sessionId]);

  const timeline = sessionId ? timelines[timelineKey(taskId, sessionId)] : undefined;
  const sessionDetail = sessionId ? sessionDetails[timelineKey(taskId, sessionId)]?.data : null;
  const awaitingReview = pendingApprovals(approvals.data ?? []).some((a) => a.action.task_id === taskId);
  const dependencyKnown = (id: string) => tasks.data?.some((t) => t.contract.id === id) ?? false;

  const retryTask = () => {
    if (!realRetry) return;
    void retryAction.run("Retrying the task…", async () => {
      try {
        await realRetry.call(sources.retry, taskRef);
      } catch (error) {
        const failure = asDaemonError(error);
        if (failure.committed) {
          void data.reloadTask(taskId);
          void data.refreshAll();
          return { kind: "committed", text: failureText("Retrying the task", failure) };
        }
        return { kind: "failed", text: failureText("Retrying the task", failure) };
      }
      void data.reloadTask(taskId);
      void data.refreshAll();
      return { kind: "saved", text: "The retry request was accepted by the daemon." };
    });
  };

  const archiveTask = () =>
    void archiveAction.run("Archiving the task…", async () => {
      setArchiveConflict(false);
      const result = await data.archiveTasks([taskId]);
      if (result.ok) return { kind: "saved", text: "Archived. The task leaves the task lists; its history is kept." };
      if (result.error.kind === "conflict") {
        setArchiveConflict(true);
        return { kind: "failed", text: UNDELIVERED_TEXT };
      }
      return { kind: "failed", text: failureText("Archiving the task", result.error) };
    });

  // `tasks.discard` is user-only, like the settings.
  const discardLocked = !(gate.connected && gate.connection.approver);
  // The dialog closes once the discard settles, so a failure is shown beside the header control, not behind the dialog.
  const discardChanges = () =>
    void discardAction
      .run("Discarding the changes…", async () => {
        const result = await data.discardTask(taskId);
        if (!result.ok) return { kind: "failed", text: failureText("Discarding the changes", result.error) };
        archiveAction.clear();
        setArchiveConflict(false);
        return { kind: "saved", text: "Changes discarded. You can archive the task now." };
      })
      .then(() => setDiscardAsked(false));

  const cancelTask = () =>
    void cancelAction.run("Canceling the task…", async () => {
      const result = await data.cancelTask(taskId);
      if (!result.ok) {
        if (result.error.committed) {
          void data.reloadTask(taskId);
          return { kind: "committed", text: failureText("Canceling the task", result.error) };
        }
        return { kind: "failed", text: failureText("Canceling the task", result.error) };
      }
      void data.reloadTask(taskId);
      return {
        kind: "saved",
        text: `Cancel request acknowledged; the daemon now records the task as ${stateLabel(result.value.state)}. This is not proof that any process has stopped.`,
      };
    });

  // One primary action by state; an action the task or the daemon cannot take is not shown.
  const failed = record.state === "Failed" || record.state === "VerificationFailed";
  const canReviewCandidate = record.state === "Succeeded" && record.contract.delivery === "LocalReview" && !archived && !discarded;
  const primary = awaitingReview || canReviewCandidate ? (
    <Button variant="primary" onClick={() => router.navigate({ name: "global", view: "review", taskId })}>
      Review changes
    </Button>
  ) : failed && canRetry ? (
    <Button variant="primary" pending={retryAction.pending} onClick={retryTask}>
      Retry
    </Button>
  ) : canCancel(record.state) && gate.can("tasks") ? (
    <Button variant="danger" pending={cancelAction.pending} onClick={cancelTask}>
      Cancel
    </Button>
  ) : null;
  const finished = canArchive(record.state);
  const items: MenuItem[] = [
    ...(canRetry && !(failed && !awaitingReview) ? [{ label: "Retry", onSelect: retryTask }] : []),
    ...(finished && !discardLocked && !discarded ? [{ label: "Discard changes", onSelect: () => setDiscardAsked(true) }] : []),
    ...(!archiveUnsupported && finished && gate.can("tasks") && !archived ? [{ label: "Archive", onSelect: archiveTask }] : []),
  ];
  const conflict = archiveConflict && finished;
  const title = taskDisplayTitle(record.contract);

  return (
    <div>
      <header className="pt-head">
        <div className="pt-title-row">
          <h1>{title}</h1>
          <span data-testid="task-state">
            {awaitingReview ? <Pill tone="warn">Awaiting review</Pill> : <StateText state={record.state} />}
          </span>
          <ToolsNotice notice={record.tools_notice} />
          <TaskPermissionBadge level={taskPermissionLevel(record)} />
          <span className="pt-spacer" />
          {items.length > 0 && <ActionMenu label="Task actions" trigger={<span aria-hidden="true">⋯</span>} items={items} />}
          {primary}
        </div>
        <p className="muted">
          {agentDisplayName(record.contract.agent)} · {DELIVERY_PHRASE[record.contract.delivery]}
        </p>
      </header>
      {/* Outside any conditional: a live update must not take a finished action's result with it. */}
      <ActionStatus action={retryAction} />
      <ActionStatus action={cancelAction} />
      <ActionStatus action={archiveAction} />
      {conflict && (
        <div>
          {discardLocked ? (
            <p className="muted">{APPROVER_REQUIRED_NOTICE}</p>
          ) : (
            <Button variant="danger" onClick={() => setDiscardAsked(true)}>
              Discard changes
            </Button>
          )}
        </div>
      )}
      <ActionStatus action={discardAction} />
      {discardAsked && (
        <Dialog
          title="Discard changes?"
          onClose={() => setDiscardAsked(false)}
          footer={
            <>
              <Button disabled={discardAction.pending} onClick={() => setDiscardAsked(false)}>
                Keep changes
              </Button>
              <Button variant="danger" data-dialog-default pending={discardAction.pending} onClick={discardChanges}>
                Confirm discard
              </Button>
            </>
          }
        >
          <p>{DISCARD_CONFIRM_TEXT}</p>
        </Dialog>
      )}

      <section aria-label="Effective policy" className="ps-section">
        <h3>Effective policy</h3>
        <dl className="ps-facts">
          <dt>Delivery</dt>
          <dd>{record.contract.delivery}</dd>
          <dt>Verification</dt>
          <dd>{verificationText(record.contract.verification)}</dd>
          <dt>Agent</dt>
          <dd>{agentDisplayName(record.contract.agent)}</dd>
        </dl>
      </section>

      <WsTabs
        label="Task views"
        tabs={[
          {
            id: "conversation",
            label: "Conversation",
            content: (
              <>
                {record.state === "Queued" && <TaskQueueStatus key={`queue:${taskId}`} taskId={taskId} agent={record.contract.agent} recordPlacement={placementOfTask(record)} executionTarget={record.contract.execution_target} />}
                {record.state !== "Queued" && <PlacementNote placement={placementOfTask(record)} state={record.state} />}
                {record.state === "Queued" && record.placement_wait && <GitHubWaitNote code={record.placement_wait} />}
                {record.delivery_check && (
                  <p className="muted" data-testid="delivery-check">
                    {deliveryCheckLine(record.delivery_check.state)}
                  </p>
                )}
                {record.state === "Queued" && record.sessions.length === 0 && (
                  <p role="status">
                    Queued: the daemon has admitted this task but no agent has been launched and no session is recorded.
                  </p>
                )}
                <TaskConversation
                  key={`conversation:${taskId}`}
                  taskId={taskId}
                  questionId={questionId}
                  projectId={projectId}
                  state={record.state}
                  sessionId={sessionId}
                  running={running}
                  agent={agentDisplayName(record.contract.agent)}
                  agentId={record.contract.agent}
                  onRetry={canRetry ? retryTask : undefined}
                />
              </>
            ),
          },
          {
            id: "attempts",
            label: `Attempts ${record.attempts.length}`,
            content: (
              <section aria-label="Attempts" className="ps-section">
                {record.attempts.length === 0 ? (
                  <p>No attempts recorded.</p>
                ) : (
                  <ul className="ps-steps">
                    {record.attempts.map((attempt) => (
                      <li key={attempt.id}>
                        #{attempt.attempt_number} <code>{attempt.id}</code>: {stateLabel(attempt.state)}
                        {attempt.state === "Failed" && (
                          <p data-testid={`failure-reason-${attempt.id}`}>
                            Failure reason: {attemptFailureText(attempt.failure_reason)}
                          </p>
                        )}
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            ),
          },
          {
            id: "timeline",
            label: "Timeline",
            content: (
              <section aria-label="Event timeline" className="ps-section">
                {sessionId === null ? (
                  <p>No session events: no session is recorded for this task.</p>
                ) : !timeline || timeline.status === "loading" ? (
                  <p role="status">Loading session events…</p>
                ) : (
                  <div>
                    {timeline.error && timeline.status === "error" && <ErrorNotice error={timeline.error} action="Loading session events" />}
                    {timeline.events.length === 0 ? (
                      <p>No session events recorded.</p>
                    ) : (
                      <TableWrap>
                        <table aria-label="Session events">
                          <thead>
                            <tr>
                              <th>Sequence / time</th>
                              <th>Reported kind</th>
                              <th>Recorded payload</th>
                            </tr>
                          </thead>
                          <tbody>
                            {timeline.events.map((event) => (
                              <tr key={event.sequence}>
                                <td>
                                  {event.sequence} <span className="muted">{event.created_at}</span>
                                </td>
                                <td>{event.kind}</td>
                                <td>
                                  <pre>{JSON.stringify(event.payload, null, 2)}</pre>
                                </td>
                              </tr>
                            ))}
                          </tbody>
                        </table>
                      </TableWrap>
                    )}
                    {(timeline.more || (timeline.error && timeline.status === "ready")) && (
                      <div className="ps-actions">
                        {timeline.more && (
                          <Button
                            pending={timeline.loadingMore}
                            disabled={!gate.connected}
                            onClick={() => void data.loadTimeline(taskId, sessionId, "more")}
                          >
                            Load more session events
                          </Button>
                        )}
                        {timeline.error && timeline.status === "ready" && (
                          <ErrorNotice error={timeline.error} action="Loading more session events" />
                        )}
                      </div>
                    )}
                  </div>
                )}
              </section>
            ),
          },
        ]}
      />

      <Disclosure summary="Technical details" count="outcome, recovery, sessions, audit transitions">
        <section aria-label="Task summary" className="ps-section">
          <dl className="ps-facts">
            <dt>ID</dt>
            <dd><code>{record.contract.id}</code></dd>
            {record.contract.objective !== title && (
              <>
                <dt>Objective</dt>
                <dd>{record.contract.objective}</dd>
              </>
            )}
            <dt>State</dt>
            <dd>{taskStateLabel(record.state, record.waiting_on)}</dd>
            <dt>Version</dt>
            <dd>{record.version}</dd>
            <dt>Kind / agent</dt>
            <dd>{record.contract.kind} / {agentDisplayName(record.contract.agent)}</dd>
            <dt>Delivery / autonomy</dt>
            <dd>{record.contract.delivery} / {record.contract.autonomy}</dd>
            <dt>Limits</dt>
            <dd>retries {record.contract.max_retries}, repairs {record.contract.max_repairs}</dd>
            {record.assignment && <AssignmentFacts assignment={record.assignment} />}
            <dt>Verification</dt>
            <dd><code>{JSON.stringify(record.contract.verification)}</code></dd>
            <dt>Dependencies</dt>
            <dd>
              {record.contract.dependencies.length === 0 && "none"}
              {record.contract.dependencies.map((dep) =>
                dependencyKnown(dep) ? (
                  <Button key={dep} onClick={() => router.navigate({ name: "task", projectId, taskId: dep })}>
                    {dep}
                  </Button>
                ) : (
                  <code key={dep}>{dep} (not in the returned list)</code>
                ),
              )}
            </dd>
          </dl>
        </section>
        <section aria-label="Sessions" className="ps-section">
          <h3>Sessions</h3>
          {sessions.length === 0 ? (
            <p>No recorded session.</p>
          ) : (
            <div>
              <label className="ps-field">
                Recorded session
                <select value={sessionId ?? ""} onChange={(event) => setChosen(event.target.value)}>
                  {sessions.map((session) => (
                    <option key={session.id} value={session.id}>
                      {session.id} ({stateLabel(session.state)})
                    </option>
                  ))}
                </select>
              </label>
              {sessionDetail && (
                <p data-testid="session-detail">
                  Adapter {sessionDetail.session.adapter}, state {stateLabel(sessionDetail.session.state)}, attempt{" "}
                  <code>{sessionDetail.session.attempt_id}</code>
                </p>
              )}
            </div>
          )}
        </section>
        <section aria-label="Audit transitions" className="ps-section">
          <h3>Task audit transitions</h3>
          {record.events.length === 0 ? (
            <p>None recorded.</p>
          ) : (
            <ol className="ps-steps">
              {record.events.map((event, index) => (
                <li key={index}>{event}</li>
              ))}
            </ol>
          )}
        </section>
        <PlaceholderPanels taskRef={taskRef} />
      </Disclosure>
    </div>
  );
}

/** Fixture-only S4: never reads or writes daemon records. */
export function FixtureTaskDetail({ projectId, id }: { projectId: string; id: string }) {
  const { router, sources } = useServices();
  const preview = useSource(() => sources.execution.getPreviewTask(id), `preview:${id}`, sources.execution.provenance);
  return (
    <main className="ps-page">
      <Crumbs
        items={[
          { label: basename(projectId), onClick: () => router.navigate({ name: "project", projectId }) },
          { label: `${id} (preview)` },
        ]}
      />
      <h1>Task preview</h1>
      <SourceSection
        title="Fixture task"
        provenance={sources.execution.provenance}
        result={preview}
        emptyText="This preview task does not exist."
      >
        {(task) => (
          <div>
            <p>
              <strong>{task.objective}</strong> — {stateLabel(task.state)}, agent {agentDisplayName(task.agent)}
            </p>
            <ul aria-label="Preview attempts" className="ps-steps">
              {task.attempts.map((a) => (
                <li key={a.id}>
                  <code>{a.id}</code>: {stateLabel(a.state)}
                </li>
              ))}
            </ul>
            <ul aria-label="Preview sessions" className="ps-steps">
              {task.sessions.map((s) => (
                <li key={s.id}>
                  <code>{s.id}</code>: {stateLabel(s.state)}
                </li>
              ))}
            </ul>
            <TableWrap>
              <table aria-label="Preview timeline">
                <tbody>
                  {task.timeline.map((row) => (
                    <tr key={`${row.at}-${row.kind}`}>
                      <td>{row.at}</td>
                      <td>{row.kind}</td>
                      <td>{row.detail}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </TableWrap>
            <PlaceholderPanels taskRef={{ origin: "fixture", id }} previewId={id} withRetry />
          </div>
        )}
      </SourceSection>
    </main>
  );
}
