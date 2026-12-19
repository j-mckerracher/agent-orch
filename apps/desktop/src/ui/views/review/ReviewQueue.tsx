// The Review queue (#/review): one list of everything that needs the user, newest first. A chip marks each item
// Approval, Question, Candidate or PR. Three tabs split it into Needs you, Held and Resolved; a project filter and a
// type filter narrow it. Simple items are decided in their row; a candidate opens its own page.
import { useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";
import { taskDisplayTitle } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import type { ReviewSession } from "../../../review/reviewSession";
import { heldSets } from "../../../sources/surfaces/holds";
import type { ProposalItem } from "../../../sources/surfaces/types";
import { ActionStatus, useAction } from "../../action";
import { basename, decisionCountText, pendingDecisionCount } from "../../format";
import { appendDraft } from "../../drafts";
import { useGate, useServices, useStore, useSurface } from "../../services";
import { Button, EmptyState } from "../../theme";
import { asDaemonError, presentError } from "../../../daemon/errors";
import { projectFoldersOf } from "../workspace/actionCardModel";
import { useActionDecisions } from "../workspace/useActionDecisions";
import { useRetained } from "../workspace/useRetained";
import { targetKey } from "../workspace/targets";
import { buildOptions } from "../workspace/WorkspaceView";
import { reloadWorkstreams, useWorkstreamsVersion } from "../workstreams/model";
import { nameDirectoryOf } from "../workstreams/tree";
import { WsTabs } from "../workstreams/WsTabs";
import { HOLD_REASON_ID } from "./HoldControl";
import { LessonAuditBatchCard } from "./LessonAuditBatchCard";
import { PullRequestFeedback } from "./PullRequestFeedback";
import { QueueRow, type RowEnv } from "./QueueRows";
import { TABS, TYPE_LABEL, buildQueue, filterQueue, projectsOf, type ItemType, type QueueItem, type QueueTab } from "./queue";
import { useApprovalQueue } from "./useApprovalQueue";
import { useHolds } from "./useHolds";
import { useQuestions } from "./useQuestions";
import { usePulls } from "./usePulls";

const NO_PROPOSALS: ProposalItem[] = [];
const TYPES = Object.keys(TYPE_LABEL) as ItemType[];

/**
 * The same number the shell shows as "need you": pending approvals plus pending proposed actions, held ones left out.
 * Null until both lists have loaded: it is unknown then, never 0.
 */
export function useWaitingCount(): string | null {
  const { data } = useServices();
  const { approvals, proposals, holds, questions } = useStore(data);
  if (approvals.data === null || proposals.data === null) return null;
  return decisionCountText(pendingDecisionCount(approvals.data, proposals.data, heldSets(holds.data ?? []), questions.data ?? []), proposals.more);
}

/**
 * A decision's own result is shown by its row (ProposalRow): a decided row moves to Resolved, so nothing is written to a
 * shared region for it.
 */
const noAnnounce = () => undefined;

const EMPTY: Record<QueueTab, { title: string; description: string }> = {
  needs: { title: "Nothing needs you", description: "Approvals, questions, candidates and pull requests that wait for you appear here." },
  held: { title: "Nothing is held", description: "Hold a decision and it waits here until its day." },
  resolved: { title: "Nothing resolved yet", description: "Decisions you make in this session appear here." },
};

export function ReviewQueue({ client, session, projectId }: { client: ReviewClient; session: ReviewSession; projectId?: string }) {
  const { surfaces, data, router, drafts } = useServices();
  const gate = useGate();
  const [project, setProject] = useState<string | null>(projectId ?? null);
  const [type, setType] = useState<ItemType | null>(null);
  const holds = useHolds();
  const questions = useQuestions(true, { history: true });
  const pulls = usePulls();
  const waiting = useWaitingCount();
  const refreshList = useAction();

  // The shell's lists refresh on their own. This view reads again when the pending ids in them change, and keeps
  // the last answer on screen meanwhile, so the list and the count do not stay apart.
  const { approvals, proposals, tasks, projects: registered } = useStore(data);
  const approvalIds = approvals.data?.map((item) => item.id).join(",") ?? "";
  const pendingIds = proposals.data?.map((item) => item.id).join(",") ?? "";
  const { queue, resolved, refresh } = useApprovalQueue(client, session, approvalIds);
  const { candidateChecks } = useSyncExternalStore(session.subscribe, session.state);
  // A workstream write changes what a pending card waits on, so this queue reads again when one lands.
  const workstreamsVersion = useWorkstreamsVersion();
  const decisions = useRetained(
    useSurface(() => surfaces.decisions.queue(), `review-decisions:${pendingIds}#${workstreamsVersion}`, surfaces.decisions.provenance),
    "review-decisions",
  );

  useEffect(() => {
    void data.refreshApprovals();
    void data.refreshProposals();
  }, [data]);

  const live = surfaces.conversation.provenance.kind === "daemon";
  const workstreams = useSurface(
    () => surfaces.workstreams.workstreams(),
    `review-chats#${workstreamsVersion}`,
    surfaces.workstreams.provenance,
  );
  const directory = useMemo(
    () => (workstreams.status === "ok" ? nameDirectoryOf(workstreams.data) : { names: new Map<string, string>(), parents: new Map<string, string>() }),
    [workstreams],
  );
  const chats = useMemo(() => buildOptions(workstreams, live), [workstreams, live]);
  const decided = useActionDecisions({
    scope: "review",
    resolve: surfaces.conversation.resolve,
    announce: noAnnounce,
    reload: () => undefined,
  });

  // A proposal this view decided leaves the daemon's pending list, but stays here, as Resolved, for the session.
  const seen = useRef(new Map<string, ProposalItem>());
  const listed = decisions.status === "ok" ? decisions.data.proposals : NO_PROPOSALS;
  for (const item of listed) seen.current.set(item.proposal.id, item);
  const proposalItems = useMemo(() => {
    const open = listed.filter((item) => item.proposal.state === "pending" && !decided.confirmed.has(item.proposal.id));
    const done = [...decided.confirmed.values()].flatMap((proposal) => {
      const was = seen.current.get(proposal.id);
      return was ? [{ ...was, proposal }] : [];
    });
    return [...open, ...done];
  }, [listed, decided.confirmed]);

  const taskById = useMemo(() => new Map((tasks.data ?? []).map((task) => [task.contract.id, task])), [tasks.data]);
  const otherApprovals = useMemo(() => {
    const others = new Map(queue.status === "ready" ? queue.other.map((approval) => [approval.id, approval]) : []);
    for (const decision of Object.values(candidateChecks)) {
      if (decision) others.set(decision.approval.id, decision.approval);
    }
    return [...others.values()];
  }, [queue, candidateChecks]);
  const items = useMemo(
    () =>
      buildQueue({
        proposals: proposalItems,
        questions: questions.items,
        answeredQuestions: questions.answered,
        candidates: queue.status === "ready" ? queue.candidates : [],
        resolved,
        other: otherApprovals,
        pulls: pulls.rows,
        holds: holds.items,
        held: holds.held,
        projectOfTask: (taskId) => taskById.get(taskId)?.contract.project_id ?? null,
      }),
    [proposalItems, questions.items, questions.answered, queue, resolved, otherApprovals, pulls.rows, holds.items, holds.held, taskById],
  );

  // The control a person used leaves the page once the daemon confirms. Focus then goes to the row if it is still
  // listed (a refusal), else to the list.
  const panelRef = useRef<HTMLDivElement>(null);
  const startedFrom = useRef<string | null>(null);
  const wasBusy = useRef(false);
  useEffect(() => {
    if (holds.busy !== null) {
      wasBusy.current = true;
      return;
    }
    if (!wasBusy.current) return;
    wasBusy.current = false;
    const root = panelRef.current;
    const row = Array.from(root?.querySelectorAll<HTMLElement>("[data-row-key]") ?? []).find((el) => el.dataset.rowKey === startedFrom.current);
    (row ?? root)?.focus();
  }, [holds.busy]);

  // A declared repository changes what a card waits on: the workstreams and this queue read again.
  const declareRepository = async (workstreamId: string, revision: number, projectId: string) => {
    try {
      await surfaces.workstreams.addRepository({ id: workstreamId, revision }, projectId);
    } finally {
      reloadWorkstreams();
      void data.refreshProposals();
    }
  };

  const env: RowEnv = {
    fixture: client.provenance === "fixture",
    client,
    session,
    refreshApprovals: () => { void data.refreshApprovals(); },
    names: directory.names,
    parents: directory.parents,
    parentOf: (proposal) => proposalItems.find((other) => other.proposal.id === proposal.dependsOn)?.proposal ?? null,
    projectFolders: projectFoldersOf(registered.status === "ready" ? registered.data ?? [] : []),
    canDecide: !live || (gate.can("orchestrator_actions") && gate.connection.approver),
    connected: !live || gate.connected,
    approver: !live || gate.connection.approver,
    decisions: decided,
    declareRepository: live ? declareRepository : undefined,
    questions,
    holds,
    pulls,
    start: (key) => {
      startedFrom.current = key;
    },
    focusQueue: () => panelRef.current?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus(),
    open: (taskId) => router.navigate({ name: "global", view: "review", taskId }),
    taskTitle: (taskId) => {
      const task = taskById.get(taskId);
      return task ? taskDisplayTitle(task.contract) : null;
    },
    discuss: (target, text, cardId) => {
      const key = targetKey(target);
      drafts.setWorkspaceTarget(key);
      drafts.setWorkspaceDraft(key, appendDraft(drafts.workspaceDraft(key), text));
      router.navigate({ name: "global", view: "workspace", proposalId: cardId });
    },
    // Deliberate: the task window sends its draft as the answer, so this prefix goes out with it unless the person edits it.
    discussTask: (projectId, taskId, questionId, text) => {
      drafts.setTaskDraft(questionId, appendDraft(drafts.taskDraft(questionId), text));
      router.navigate({ name: "task", projectId, taskId, questionId });
    },
    // Without a daemon the Workspace offers fixture chats, which this view cannot judge, so every chat is allowed.
    canOpen: (target) => !live || chats.some((chat) => chat.key === targetKey(target)),
  };

  const [hasPendingLessonAudit, setHasPendingLessonAudit] = useState(false);
  const effectiveWaiting = !hasPendingLessonAudit
    ? waiting
    : waiting === null
      ? "1"
      : /^\d+$/.test(waiting)
        ? String(Number(waiting) + 1)
        : waiting;
  const tabs = TABS.filter((tab) => tab.id !== "held" || holds.supported);
  const heldCount = holds.loading || holds.unavailable !== null ? null : items.filter((item) => item.tab === "held").length;
  const countOf = (tab: QueueTab) => (tab === "needs" ? effectiveWaiting : tab === "held" ? heldCount : null);
  // Registered projects too: pull request feedback can belong to a project with no queue item (an archived task, or a
  // pull request past the pulls.list page), and the filter must still reach it.
  const registeredIds = (registered.data ?? []).filter((row) => row.archived !== true).map((row) => row.id);
  const projects = [...new Set([...projectsOf(items), ...registeredIds])].sort();
  const loaded = queue.status === "ready";

  const notices = [
    queue.status === "error" ? `Pending decisions are unavailable (${queue.kind}): ${queue.message}. No data is shown instead; retry with Refresh.` : null,
    holds.unavailable !== null ? `Held decisions are not available: ${holds.unavailable}` : null,
    questions.unavailable !== null ? `Questions are not available: ${questions.unavailable}` : null,
    questions.historyUnavailable !== null ? `Answered questions are not available: ${questions.historyUnavailable}` : null,
    pulls.unavailable !== null ? `Pull requests are not available: ${pulls.unavailable}` : null,
    decisions.status !== "ok" && decisions.status !== "loading" ? `Proposed actions are not available: ${decisions.reason}` : null,
  ].filter((text): text is string => text !== null);

  /** Refresh reads the pending decisions again; a refusal says so beside the button, and names the next step. */
  const refreshPending = () =>
    void refreshList.run("Refreshing…", async () => {
      try {
        holds.refresh?.();
        questions.refresh?.();
        await Promise.all([
          refresh(),
          data.refreshApprovals(),
          data.refreshProposals(),
          data.refreshHolds(),
          data.refreshQuestions(),
        ]);
        const snap = data.getSnapshot();
        const sliceError = snap.approvals.error ?? snap.proposals.error ?? snap.holds.error ?? snap.questions.error;
        if (sliceError !== null) {
          throw sliceError;
        }
      } catch (error) {
        const { reason, nextStep } = presentError(asDaemonError(error));
        throw new Error(`Pending decisions were not refreshed. ${reason} ${nextStep}`);
      }
      return { kind: "saved", text: "Pending decisions refreshed." };
    });

  const queueView = (
    <section className="rq" aria-label="Review" data-testid="review-queue">
      <header className="rq-head">
        <h1>Review</h1>
        {effectiveWaiting !== null && <span className="rq-waiting">{effectiveWaiting} waiting</span>}
        <span className="rq-spacer" />
        <Button variant="quiet" pending={refreshList.pending} onClick={refreshPending}>
          Refresh
        </Button>
        <ActionStatus action={refreshList} />
      </header>
      {notices.map((text) => (
        <p key={text} role="alert">
          {text}
        </p>
      ))}
      {holds.blocked !== null && holds.supported && (
        <p id={HOLD_REASON_ID} className="rq-note">
          {holds.blocked}
        </p>
      )}
      <div ref={panelRef} tabIndex={-1} className="rq-panel">
        {/* Outside the tabs, so a result stays on screen when the row it came from moves to another tab. */}
        <div className="rq-outcomes" data-testid="queue-status">
          <ActionStatus action={holds.action} />
          <ActionStatus action={questions.action} />
          <ActionStatus action={pulls.action} />
        </div>
        <WsTabs
          label="Review queue"
          actions={
            <div className="rq-filters">
              <select aria-label="Repository" value={project ?? ""} onChange={(event) => setProject(event.target.value || null)}>
                <option value="">All repositories</option>
                {projects.map((id) => (
                  <option key={id} value={id}>
                    {basename(id)}
                  </option>
                ))}
                {project !== null && !projects.includes(project) && <option value={project}>{basename(project)}</option>}
              </select>
              <select aria-label="Type" value={type ?? ""} onChange={(event) => setType((event.target.value || null) as ItemType | null)}>
                <option value="">All types</option>
                {TYPES.map((id) => (
                  <option key={id} value={id}>
                    {TYPE_LABEL[id]}
                  </option>
                ))}
              </select>
            </div>
          }
          tabs={tabs.map(({ id, label }) => {
            const count = countOf(id);
            const shown = filterQueue(items, { tab: id, project, type });
            return {
              id,
              label: count === null ? label : `${label} ${count}`,
              content: (
                <>
                  {id === "needs" && <LessonAuditBatchCard onPendingChange={setHasPendingLessonAudit} />}
                  {shown.length === 0 ? (
                    loaded && !(id === "needs" && hasPendingLessonAudit) && (
                      <EmptyState title={EMPTY[id].title} description={EMPTY[id].description} />
                    )
                  ) : (
                    <ul className="rq-rows" aria-label={`${label} items`}>
                      {shown.map((item: QueueItem) => (
                        <QueueRow key={item.key} item={item} env={env} />
                      ))}
                    </ul>
                  )}
                </>
              ),
            };
          })}
        />
      </div>
    </section>
  );

  return (
    <>
      {queueView}
      <PullRequestFeedback projectId={project} />
    </>
  );
}
