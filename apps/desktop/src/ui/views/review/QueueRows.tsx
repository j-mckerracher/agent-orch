// The rows of the Review queue. A row says what the item is (the type chip), what it is about, and offers the one
// thing to do next: a proposed action or a question is decided in the row; a candidate opens its own page.
import { useId, useMemo, useRef, useState, type ReactNode } from "react";
import type { ReviewClient } from "../../../review/client";
import type { ReviewSession } from "../../../review/reviewSession";
import type { ActionProposal, ConversationTarget, UndeclaredRepository } from "../../../sources/surfaces/types";
import { asDaemonError } from "../../../daemon/errors";
import { basename } from "../../format";
import { Button, Disclosure, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { Dialog } from "../../Dialog";
import { releaseBusyKey } from "./useHolds";
import type { ActionDecisions } from "../workspace/useActionDecisions";
import {
  approvedByText,
  briefOf,
  discussDraft,
  fieldsOf,
  newerRecord,
  overrideLines,
  projectFolderField,
  proposalHeadline,
  questionDraft,
  requestErrorText,
  undeclaredRepositoryName,
  viewOf,
  type ProjectFolders,
  type WorkstreamNames,
} from "../workspace/actionCardModel";
import { checkLine, checksSummary, mergeableText, mergeStateText, plainRemote, prStateText, prStateTone, shortSha, agoText } from "./pullsModel";
import { CandidateCheckDetails } from "./CandidateCheckDetails";
import { HOLD_REASON_ID, HoldControl } from "./HoldControl";
import { MAX_HOLD_DAYS, heldUntilText, holdRange } from "./holdDates";
import { KIND_LABEL, REMOVED_COORDINATOR_LABEL, STATE_LABEL, TYPE_LABEL, approvalKind, questionTarget, type QueueItem } from "./queue";
import { ProposalFields } from "../workspace/ProposalFields";
import { workstreamPath } from "../workstreams/tree";
import type { HoldsModel } from "./useHolds";
import { MAX_ANSWER_CHARS, type QuestionsModel } from "./useQuestions";
import type { PullsModel } from "./usePulls";

/** What every row reads from the view: the models that carry its actions, and where a row goes next. */
export interface RowEnv {
  fixture: boolean;
  client: ReviewClient;
  session: ReviewSession;
  refreshApprovals: () => void;
  names: WorkstreamNames;
  /** The parent's id by the id of each sub-workstream, so a row can name where in the tree it came from. */
  parents: ReadonlyMap<string, string>;
  /** Each project's full folder by its code, for a proposal row's Details. */
  projectFolders: ProjectFolders;
  /** Proposed actions: whether the daemon takes a decision now, and who may take it. */
  canDecide: boolean;
  connected: boolean;
  approver: boolean;
  decisions: ActionDecisions;
  questions: QuestionsModel;
  holds: HoldsModel;
  pulls: PullsModel;
  /** Names the row a change started from, so focus can come back to it. */
  start: (rowKey: string) => void;
  focusQueue: () => void;
  open: (taskId: string) => void;
  /** A candidate's title and project, from the task list; null when the task is not known. */
  taskTitle: (taskId: string) => string | null;
  /** Ask about this: opens a chat with a draft that names the item. The id of its card (a proposal or a question) brings that card into view and focuses the box there. */
  discuss: (target: ConversationTarget, text: string, cardId: string) => void;
  /** Ask about this on a task question: opens the task page on that question, with its draft. */
  discussTask: (projectId: string, taskId: string, questionId: string, text: string) => void;
  /** Whether the Workspace offers this chat. A chat it does not offer would open a different one, so its rows have no Ask about this. */
  canOpen: (target: ConversationTarget) => boolean;
  /** The queued proposal that a card depends on, such as the create a route names by `workstream_ref`; null when it is not queued. */
  parentOf: (proposal: ActionProposal) => ActionProposal | null;
  /** Adds a repository to a workstream, for a pending card that names one the workstream does not declare. Live only. */
  declareRepository?: (workstreamId: string, revision: number, projectId: string, repoName: string) => Promise<void>;
}

const projectName = (projectId: string | null) => (projectId === null ? null : basename(projectId));

function Row({ item, env, title, sub, children, actions }: { item: QueueItem; env: RowEnv; title: string; sub: string; children?: ReactNode; actions?: ReactNode }) {
  return (
    <li className="rq-row" data-row-key={item.key} data-type={item.type} tabIndex={-1}>
      <div className="rq-line">
        <Pill tone="neutral" hideMark title={env.fixture ? "Fixture data" : undefined}>
          {TYPE_LABEL[item.type]}
        </Pill>
        <div className="rq-main">
          <span className="rq-title">{title}</span>
          <span className="rq-sub">{sub}</span>
        </div>
        {item.heldUntil !== null && <Pill tone="warn">{heldUntilText(item.heldUntil)}</Pill>}
        {actions && <div className="rq-actions">{actions}</div>}
      </div>
      {children}
    </li>
  );
}

function Release({ item, env, label }: { item: QueueItem; env: RowEnv; label: string }) {
  const { holds } = env;
  if (item.hold === null) return null;
  const hold = item.hold;
  const pending = holds.busy === releaseBusyKey(hold.id);
  return (
    <Button
      aria-label={`Release: ${label}`}
      aria-describedby={holds.blocked !== null ? HOLD_REASON_ID : undefined}
      pending={pending}
      disabled={(holds.blocked !== null || holds.busy !== null) && !pending}
      onClick={() => {
        env.start(item.key);
        void holds.release(hold, label);
      }}
    >
      Release
    </Button>
  );
}

function FieldList({ proposal, parent, names, folders }: { proposal: ActionProposal; parent: ActionProposal | null; names: WorkstreamNames; folders: ProjectFolders }) {
  const folder = projectFolderField(proposal, folders);
  const fields = folder === null ? fieldsOf(proposal, names, parent) : [...fieldsOf(proposal, names, parent), folder];
  return <ProposalFields fields={fields} className="rq-fields" />;
}

/** Where a proposal came from, and for a route its work. A sub-workstream reads `parent › child`; a title not loaded reads as a gap. */
export const whereOf = (item: Extract<QueueItem, { source: "proposal" }>["proposal"], env: Pick<RowEnv, "names" | "parents">): string => {
  const scope = item.scope;
  const origin =
    scope.kind === "global"
      ? "Global orchestrator"
      : scope.kind === "project"
        ? REMOVED_COORDINATOR_LABEL
        : workstreamPath(scope.workstreamId, env);
  if (item.proposal.kind !== "coordinator.route") return origin;
  const work = typeof item.proposal.params.work === "string" ? item.proposal.params.work.trim().replace(/\s+/g, " ") : "";
  if (work === "") return origin;
  const chars = Array.from(work);
  const summary = chars.length <= 120 ? work : `${chars.slice(0, 119).join("").trimEnd()}…`;
  return `${origin} · ${summary}`;
};

function ProposalRow({ item, env }: { item: Extract<QueueItem, { source: "proposal" }>; env: RowEnv }) {
  const messageId = useId();
  const briefId = useId();
  const { decisions } = env;
  const listed = item.proposal.proposal;
  const proposal = newerRecord(listed, decisions.confirmed.get(listed.id));
  const deciding = decisions.inFlight.has(proposal.id);
  // Which button the person pressed: useActionDecisions tracks the proposal, not the button, so the row keeps that.
  const [chosen, setChosen] = useState<"approve" | "reject" | null>(null);
  const sending = deciding ? chosen : null;
  const view = viewOf(proposal, null, {
    canDecide: env.canDecide,
    connected: env.connected,
    approver: env.approver,
    deciding,
    names: env.names,
    projectFolders: env.projectFolders,
  });
  const { heading, subject, phrase } = proposalHeadline(proposal, env.names, item.proposal.scope.kind === "workstream");
  const notice = decisions.notices.get(proposal.id) ?? null;
  const error = decisions.errors.get(proposal.id) ?? null;
  const approvedBy = approvedByText(proposal);
  const pending = view.state === "pending";
  const brief = briefOf(proposal);
  const undeclared = proposal.undeclaredRepository ?? null;
  const repoFolder = undeclared === null ? undefined : env.projectFolders.get(undeclared.projectCode);
  // Declaring is its own write, never decisions.decide, so it keeps its own pending state, result and Retry.
  // Keep the latest undeclared target in a ref so Retry after a revision conflict uses the refreshed revision.
  const declareTargetRef = useRef<{ target: UndeclaredRepository; folder: string } | null>(null);
  declareTargetRef.current =
    undeclared !== null && repoFolder !== undefined ? { target: undeclared, folder: repoFolder } : null;
  const declare = useAction();
  const declareRepository = async (fallback: UndeclaredRepository, fallbackFolder: string): Promise<Outcome> => {
    const current = declareTargetRef.current;
    const target = current?.target ?? fallback;
    const folder = current?.folder ?? fallbackFolder;
    try {
      await env.declareRepository?.(target.workstreamId, target.workstreamRevision, folder, undeclaredRepositoryName(target));
    } catch (thrown) {
      throw new Error(requestErrorText(asDaemonError(thrown), null));
    }
    return { kind: "saved", text: `Repository ${undeclaredRepositoryName(target)} is declared on ${target.workstreamTitle}.` };
  };
  // Also on a decided row: the card is settled, but the conversation about it does not end. A removed repository
  // coordinator's proposal has no chat to open.
  const scope = item.proposal.scope;
  const askAbout =
    scope.kind !== "project" && env.canOpen(scope) ? (
      <Button
        variant="quiet"
        aria-label={`Ask about this: ${phrase}`}
        onClick={() => env.discuss(scope, discussDraft(proposal, env.names, scope.kind === "workstream"), proposal.id)}
      >
        Ask about this
      </Button>
    ) : null;
  // Approve and Reject are destructive: a refused decision stays here until the person decides again, and an accepted one
  // moves the row to Resolved, where it stays for the session.
  return (
    <Row
      item={item}
      env={env}
      title={subject === "" ? heading : `${heading}: ${subject}`}
      sub={whereOf(item.proposal, env)}
      actions={
        pending ? (
          <>
            <Button
              variant="approve"
              aria-label={`Approve: ${phrase}`}
              aria-describedby={view.message.tone === "info" ? briefId : `${briefId} ${messageId}`}
              pending={sending === "approve"}
              disabled={!view.approve.enabled && sending !== "approve"}
              onClick={() => {
                setChosen("approve");
                void decisions.decide(proposal, "approve", null, env.names);
              }}
            >
              Approve
            </Button>
            <Button
              variant="danger"
              aria-label={`Reject: ${phrase}`}
              aria-describedby={view.reject.enabled ? briefId : `${briefId} ${messageId}`}
              pending={sending === "reject"}
              disabled={!view.reject.enabled && sending !== "reject"}
              onClick={() => {
                setChosen("reject");
                void decisions.decide(proposal, "reject", null, env.names);
              }}
            >
              Reject
            </Button>
            {undeclared !== null && repoFolder !== undefined && env.declareRepository !== undefined && (
              <Button
                variant="quiet"
                aria-label={`Declare repository ${undeclaredRepositoryName(undeclared)} on ${undeclared.workstreamTitle}`}
                pending={declare.pending}
                disabled={deciding || !env.canDecide || !env.connected}
                onClick={() => void declare.run("Declaring…", () => declareRepository(undeclared, repoFolder))}
              >
                Declare repository
              </Button>
            )}
            {item.hold !== null && <Release item={item} env={env} label={phrase} />}
            {askAbout}
          </>
        ) : (
          <>
            <Pill tone={view.pill.tone}>{view.pill.text}</Pill>
            {askAbout}
          </>
        )
      }
    >
      <div id={briefId}>
        {brief.why !== null && <p className="rq-detail">{brief.why}</p>}
        {brief.approve !== null &&
          (pending ? (
            <>
              <p className="rq-note">If you approve: {brief.approve}</p>
              <p className="rq-note">If you reject: nothing runs.</p>
            </>
          ) : (
            <p className="rq-note">What approving does: {brief.approve}</p>
          ))}
      </div>
      {(!pending || view.message.tone !== "info") && (
        <Notice id={messageId} tone={view.message.tone}>
          {view.message.text}
        </Notice>
      )}
      {view.detail !== null && <p className="rq-detail">{view.detail}</p>}
      {approvedBy !== null && <p className="rq-note">{approvedBy}</p>}
      {overrideLines(proposal).map((line) => (
        <p key={line} className="rq-note">
          {line}
        </p>
      ))}
      {notice !== null && <Notice tone="info" role="status">{notice}</Notice>}
      {error !== null && (
        <Notice tone="bad" role="alert">
          {requestErrorText(error, null)}
        </Notice>
      )}
      {(undeclared !== null || declare.state.phase !== "idle") && <ActionStatus action={declare} />}
      <Disclosure summary="Details">
        <FieldList proposal={proposal} parent={env.parentOf(proposal)} names={env.names} folders={env.projectFolders} />
      </Disclosure>
    </Row>
  );
}

/**
 * Where Ask about this sends a question. A task question goes to its task page, where it is answered, when the task's
 * project is known; otherwise to the chat it was raised in. Null when neither is available, so the row has no button.
 */
function askAboutQuestion(item: Extract<QueueItem, { type: "question" }>, env: RowEnv): (() => void) | null {
  const { question, projectId } = item;
  const taskId = question.taskId;
  const draft = questionDraft(question);
  if (taskId !== null && projectId !== null) return () => env.discussTask(projectId, taskId, question.id, draft);
  const target = questionTarget(question.scope);
  return target === null || !env.canOpen(target) ? null : () => env.discuss(target, draft, question.id);
}

/** The workstream a question was raised in, as `parent › child` for a sub-workstream; null for Global, a repository chat or no scope. */
export function questionOrigin(scope: string | null, env: Pick<RowEnv, "names" | "parents">): string | null {
  const target = questionTarget(scope);
  return target?.kind === "workstream" ? workstreamPath(target.workstreamId, env) : null;
}

function questionSubtitle(item: Extract<QueueItem, { type: "question" }>, env: RowEnv) {
  const { question } = item;
  return [
    projectName(item.projectId),
    questionOrigin(question.scope, env),
    question.taskId !== null ? `Task: ${question.taskTitle || question.taskId}` : "Conversation decision",
  ].filter(Boolean).join(" · ");
}

function AnsweredQuestionRow({ item, env }: { item: Extract<QueueItem, { type: "question"; tab: "resolved" }>; env: RowEnv }) {
  const { question } = item;
  const { questions } = env;
  const [draft, setDraft] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const draftBox = useRef<HTMLTextAreaElement>(null);
  const amendId = useId();
  const retractId = useId();
  const amendHint = useId();
  const retractHint = useId();
  const amendReason = questions.blocked ?? (question.amendable ? null : "This answer cannot be amended.");
  const retractReason = questions.blocked ?? (question.retractable ? null : "This answer cannot be retracted.");
  const busy = questions.busy !== null;
  const ours = questions.busy === question.id;
  const amending = ours && draft !== null;
  const retracting = ours && draft === null;
  const changed = draft !== null && draft.trim() !== "" && draft !== question.answer;
  const canSave = changed && amendReason === null && !busy;
  const close = () => setConfirming(false);
  const closeEdit = (restoreFocus: boolean) => {
    if (restoreFocus) document.getElementById(amendId)?.focus();
    setDraft(null);
  };

  return (
    <Row
      item={item}
      env={env}
      title={question.question}
      sub={questionSubtitle(item, env)}
      actions={
        <>
          <Button
            id={amendId}
            variant="quiet"
            disabled={(busy && !amending) || amendReason !== null}
            aria-describedby={amendReason === null ? undefined : amendHint}
            onClick={() => {
              if (draft === null) setDraft(question.answer);
              else draftBox.current?.focus();
            }}
          >
            Amend answer
          </Button>
          <Button
            id={retractId}
            variant="quiet"
            pending={retracting}
            disabled={(busy && !retracting) || retractReason !== null || draft !== null}
            aria-describedby={retractReason === null ? undefined : retractReason === amendReason ? amendHint : retractHint}
            onClick={() => setConfirming(true)}
          >
            Retract answer
          </Button>
        </>
      }
    >
      <p className="rq-detail" style={{ whiteSpace: "pre-wrap" }}>Your answer{question.amended ? " (amended)" : ""}: {question.answer}</p>
      {amendReason !== null && <p className="rq-note" id={amendHint}>{amendReason}</p>}
      {retractReason !== null && retractReason !== amendReason && <p className="rq-note" id={retractHint}>{retractReason}</p>}
      {draft !== null && (
        <form
          className="rq-answer"
          onSubmit={(event) => {
            event.preventDefault();
            if (!canSave) return;
            const form = event.currentTarget;
            void questions.amend(question, draft).then((done) => {
              if (done) closeEdit(form.contains(document.activeElement));
            });
          }}
        >
          <textarea
            aria-label="Amended answer"
            aria-keyshortcuts="Enter"
            rows={2}
            maxLength={MAX_ANSWER_CHARS}
            ref={draftBox}
            readOnly={busy}
            autoFocus
            value={draft}
            onChange={(event) => setDraft(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || event.keyCode === 229) return;
              event.preventDefault();
              if (canSave) event.currentTarget.form?.requestSubmit();
            }}
          />
          <Button type="submit" pending={amending} disabled={!canSave && !amending}>Send amendment</Button>
          <Button disabled={busy} onClick={() => closeEdit(true)}>Cancel edit</Button>
        </form>
      )}
      {confirming && (
        <Dialog
          title="Retract answer?"
          onClose={close}
          footer={
            <>
              <Button onClick={close}>Keep answer</Button>
              <Button
                variant="danger"
                data-dialog-default
                disabled={busy || retractReason !== null}
                onClick={() => {
                  const opener = document.getElementById(retractId);
                  close();
                  void questions.retract(question).then((done) => {
                    const active = document.activeElement;
                    if (done && (active === opener || active === document.body)) env.focusQueue();
                  });
                }}
              >
                Confirm retraction
              </Button>
            </>
          }
        >
          <p>
            The question goes back to Needs you.
            {question.taskId !== null && " The task waits for a new answer. A running agent may be interrupted first."}
            {" This does not undo anything already done with your answer."}
          </p>
        </Dialog>
      )}
    </Row>
  );
}

function QuestionRow({ item, env }: { item: Extract<QueueItem, { type: "question" }>; env: RowEnv }) {
  const { question } = item;
  const { questions } = env;
  const ask = askAboutQuestion(item, env);
  const [text, setText] = useState("");
  const [day, setDay] = useState("");
  // Which of the two the person sent: questions.busy names the question, not the button.
  const [sent, setSent] = useState<"answer" | "defer">("answer");
  const answerId = useId();
  const deferId = useId();
  const reasonId = useId();
  const range = useMemo(() => holdRange(new Date()), []);
  const off = questions.blocked !== null || questions.busy !== null;
  const ours = questions.busy === question.id;
  const answering = ours && sent === "answer";
  const deferring = ours && sent === "defer";
  const reason = questions.blocked !== null ? reasonId : undefined;
  const canSend = !off && text.trim() !== "";
  const sendAnswer = () => {
    setSent("answer");
    void questions.answer(question, text).then((done) => {
      if (done) setText("");
    });
  };
  const label = question.taskTitle || question.taskId || "Conversation decision";
  const sub = questionSubtitle(item, env);
  return (
    <Row
      item={item}
      env={env}
      title={question.question}
      sub={sub}
      actions={
        ask && (
          <Button variant="quiet" aria-label={`Ask about this: ${label}`} onClick={ask}>
            Ask about this
          </Button>
        )
      }
    >
      {questions.blocked !== null && (
        <p id={reasonId} className="rq-note">
          {questions.blocked}
        </p>
      )}
      {question.options.length > 0 && (
        <div className="rq-options" role="group" aria-label={`Options for ${label}`}>
          {question.options.map((option, index) => (
            <Button key={option.label} variant="quiet" onClick={() => setText(option.label)}>
              {option.label}
              {question.recommended === index ? " (Recommended)" : ""}
            </Button>
          ))}
        </div>
      )}
      <form
        className="rq-answer"
        onSubmit={(event) => {
          event.preventDefault();
          sendAnswer();
        }}
      >
        <textarea
          id={answerId}
          aria-label={`Your answer for ${label}`}
          aria-keyshortcuts="Enter"
          placeholder="Your answer"
          rows={2}
          maxLength={MAX_ANSWER_CHARS}
          value={text}
          onChange={(event) => setText(event.target.value)}
          onKeyDown={(event) => {
            // Enter that confirms an IME composition is left to the IME; Shift+Enter keeps the newline.
            if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || event.keyCode === 229) return;
            event.preventDefault();
            if (canSend) sendAnswer();
          }}
        />
        <Button type="submit" pending={answering} disabled={(off && !answering) || text.trim() === ""} aria-describedby={reason}>
          Send answer
        </Button>
      </form>
      {question.deferredUntil === null && (
        <Disclosure summary="Defer">
          <form
            className="rq-answer"
            onSubmit={(event) => {
              event.preventDefault();
              setSent("defer");
              void questions.defer(question, day);
            }}
          >
            <label htmlFor={deferId}>Defer until</label>
            <input id={deferId} type="date" required min={range.min} max={range.max} value={day} onChange={(event) => setDay(event.target.value)} />
            <Button type="submit" pending={deferring} disabled={(off && !deferring) || day === ""} aria-describedby={reason}>
              Defer
            </Button>
            <span className="rd-reason">The task stays blocked until you answer. Up to {MAX_HOLD_DAYS} days.</span>
          </form>
        </Disclosure>
      )}
    </Row>
  );
}

function CandidateRow({ item, env }: { item: Extract<QueueItem, { type: "candidate" }>; env: RowEnv }) {
  const { approval } = item;
  const taskId = approval.action.task_id;
  const pending = approval.state.state === "requested";
  // A requested approval listed as Resolved is a decision whose outcome is unknown: its card settles it.
  const recovery = item.tab === "resolved" && pending;
  const title = `Review changes: ${env.taskTitle(taskId) ?? `task ${taskId}`}`;
  const sub = [
    projectName(item.projectId),
    `commit ${approval.action.candidate_commit.slice(0, 7)}`,
    recovery ? "Decision outcome unknown" : pending ? null : STATE_LABEL[approval.state.state],
  ]
    .filter(Boolean)
    .join(" · ");
  return (
    <Row
      item={item}
      env={env}
      title={title}
      sub={sub}
      actions={
        <>
          <Button aria-label={`Review: ${title}`} onClick={() => env.open(taskId)}>
            {pending ? "Review" : "Open"}
          </Button>
          {pending && !recovery && item.hold === null && env.holds.supported && (
            <HoldControl taskId={taskId} holds={env.holds} onStart={() => env.start(item.key)} />
          )}
          <Release item={item} env={env} label={`task ${taskId}`} />
        </>
      }
    />
  );
}

function OtherApprovalRow({ item, env }: { item: Extract<QueueItem, { source: "daemon" }>; env: RowEnv }) {
  const { approval } = item;
  const taskId = approval.action.task_id;
  const candidateCheck = approval.action.kind.type === "candidate_check";
  const taskTitle = candidateCheck ? env.taskTitle(taskId) : null;
  const pending = approval.state.state === "requested";
  const status = candidateCheck
    ? {
        requested: "Waiting for permission to run local checks",
        approved: "Local verification approved",
        rejected: "Candidate rejected",
        superseded: "Approval superseded",
      }[approval.state.state]
    : "Cannot be decided in this app";
  return (
    <Row
      item={item}
      env={env}
      title={candidateCheck
        ? `Cloud candidate check${taskTitle === null ? "" : `: ${taskTitle}`}`
        : `${KIND_LABEL[approvalKind(approval)] ?? approvalKind(approval)} for task ${taskId}`}
      sub={[projectName(item.projectId), status].filter(Boolean).join(" · ")}
      actions={pending && (
        <>
          {item.hold === null && env.holds.supported && <HoldControl taskId={taskId} holds={env.holds} onStart={() => env.start(item.key)} />}
          <Release item={item} env={env} label={`task ${taskId}`} />
        </>
      )}
    >
      {candidateCheck && (
        <CandidateCheckDetails
          approval={approval}
          client={env.client}
          session={env.session}
          onResolved={(restoreFocus) => {
            if (restoreFocus) env.focusQueue();
            env.refreshApprovals();
          }}
        />
      )}
    </Row>
  );
}

function PrRow({ item, env }: { item: Extract<QueueItem, { type: "pr" }>; env: RowEnv }) {
  const { pull } = item;
  const { pulls } = env;
  const open = pull.state === "open";
  const merge = mergeStateText(pull.merge);
  const reasonId = useId();
  const cooling = pulls.cooling.has(pull.taskId);
  return (
    <Row
      item={item}
      env={env}
      title={`Pull request ${pull.number}: ${plainRemote(pull.title)}`}
      sub={[projectName(item.projectId), `${plainRemote(pull.branch, 80)} into ${plainRemote(pull.baseBranch, 80)}`, prStateText(pull.state), checksSummary(pull)]
        .filter(Boolean)
        .join(" · ")}
      actions={
        <>
          <Pill tone={prStateTone(pull.state)}>{prStateText(pull.state)}</Pill>
          {open && (
            <Button
              variant="quiet"
              aria-label={`Refresh pull request ${pull.number}`}
              aria-describedby={cooling ? reasonId : undefined}
              pending={pulls.busy === pull.taskId}
              disabled={pulls.busy !== pull.taskId && (cooling || pulls.busy !== null)}
              onClick={() => void pulls.refresh(pull)}
            >
              Refresh
            </Button>
          )}
        </>
      }
    >
      {cooling && (
        <span id={reasonId} className="rd-reason">
          Read a moment ago. Refresh is available again in about 10 seconds.
        </span>
      )}
      <Disclosure summary="Details">
        <p className="rq-note">
          Commit <code aria-label={`Commit ${shortSha(pull.headSha)}`}>{shortSha(pull.headSha)}</code> · {mergeableText(pull.mergeable)} · {agoText(pull.observedAgeSecs)}
        </p>
        {merge !== null && <p className="rq-note">{merge}</p>}
        {pull.checks.length > 0 && (
          <ul aria-label={`Checks for pull request ${pull.number}`}>
            {pull.checks.map((check, index) => (
              <li key={index}>{checkLine(check)}</li>
            ))}
          </ul>
        )}
      </Disclosure>
    </Row>
  );
}

export function QueueRow({ item, env }: { item: QueueItem; env: RowEnv }) {
  switch (item.type) {
    case "approval":
      return item.source === "proposal" ? <ProposalRow item={item} env={env} /> : <OtherApprovalRow item={item} env={env} />;
    case "question":
      return item.tab === "resolved" ? <AnsweredQuestionRow item={item} env={env} /> : <QuestionRow item={item} env={env} />;
    case "candidate":
      return <CandidateRow item={item} env={env} />;
    case "pr":
      return <PrRow item={item} env={env} />;
  }
}
