/** Reply box on the task window (DPES-1106, DPES-1133): answers the agent's open question, or sends it a message. A message sent while the agent works is queued or steered; not offered while verification runs. */
import { useEffect, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, type DaemonError } from "../daemon/errors";
import type { SkillSummary, TaskState } from "../daemon/types";
import { attachmentRefusalOf } from "../sources/surfaces/conversationLive";
import type { QuestionItem } from "../sources/surfaces/types";
import { ChatComposer } from "./chat/ChatComposer";
import { imageTextBudgetFor, type PendingAttachments } from "./chat/pendingAttachments";
import { type Gate, useGate, useServices, useStore } from "./services";
import { Button } from "./theme";
import { ErrorNotice, Notice } from "./widgets";
import { type QuestionsModel, useQuestions } from "./views/review/useQuestions";

/** One thing the person said (or the question they answered) in this window. The daemon keeps no message history to read back. `at` is an ISO instant. */
export interface Turn {
  key: string;
  from: "agent" | "you";
  text: string;
  at: string;
  /** The pictures the message carried. Their bytes stay in this window, so they show without a daemon read. */
  images?: readonly TurnImage[];
}

/** A picture a message in this window carried (J2-01). `base64` is standard base64 without a `data:` prefix. */
export interface TurnImage {
  id: string;
  mimeType: string;
  byteSize: number;
  base64: string;
}

/** The agents whose task route carries a message's pictures. The daemon refuses a message's pictures for any other agent. */
export const TASK_IMAGE_AGENTS: readonly string[] = ["omp"];

/** What the reply box can do right now: why it is off, the open question it answers, the question list, and the task's state. */
export interface TaskReplyModel {
  reason: string | null;
  question: QuestionItem | undefined;
  questions: QuestionsModel;
  /** Sends an answer; resolves true when the daemon confirmed it. A refusal sets `answerFailed`. */
  answer: (question: QuestionItem, text: string) => Promise<boolean>;
  /** The last answer was refused: the reason is `questions.announcement`, shown as an alert with Retry. */
  answerFailed: boolean;
  state: TaskState;
}

/** The first reason the reply box is off, or null. Runs before the question list is read, so a non-approver never reaches `decisions.list`. */
function blockedReason(gate: Gate, state: TaskState): string | null {
  if (!gate.connected) return "Reconnect to the daemon to reply to the agent.";
  if (!gate.connection.approver) return APPROVER_REQUIRED_NOTICE;
  if (!gate.can("tasks")) return "This daemon does not support replies to tasks.";
  if (state === "Verifying") return "The agent's work is being verified. You can reply when verification finishes.";
  return null;
}

export function useTaskReply(taskId: string, state: TaskState, questionId?: string): TaskReplyModel {
  const base = blockedReason(useGate(), state);
  const questions = useQuestions(base === null);
  const [answerFailed, setAnswerFailed] = useState(false);
  const answer = async (question: QuestionItem, text: string) => {
    setAnswerFailed(false);
    const ok = await questions.answer(question, text);
    setAnswerFailed(!ok);
    return ok;
  };
  if (base !== null) return { reason: base, question: undefined, questions, answer, answerFailed, state };
  // Without the list the app cannot tell whether a question is open, so a message could queue behind one.
  const unknown = !questions.supported
    ? "This daemon does not report open questions, so the app cannot tell whether one is open."
    : (questions.unavailable ?? (questions.loading ? "Checking whether a question is open." : null));
  const open = questions.items.filter((item) => item.taskId === taskId && item.state === "open");
  const question = unknown === null ? (open.find((item) => item.id === questionId) ?? open[0]) : undefined;
  return { reason: unknown, question, questions, answer, answerFailed, state };
}

/** What the person is told once the daemon accepts a message. The wording follows the task's state when it was sent. */
function sentNotice(state: TaskState): string {
  if (state === "Running") return "Queued. The agent reads it when the current turn finishes.";
  if (state === "Waiting") return "Sent. The agent resumes shortly.";
  if (state === "Created" || state === "Queued") return "Sent. The agent reads it when it starts.";
  return "Sent. The agent picks the task back up shortly.";
}

let nextMessage = 0;

/**
 * The chat composer for one task. With an open question the text is the answer and the options only fill the box;
 * otherwise it is a free-form message. Either way the words go exactly as typed. A message may carry pictures when
 * its agent's task route takes them, and they go only to a task waiting for its next message.
 */
export function TaskReply({
  taskId,
  agent,
  reply,
  onTurns,
  pictures,
}: {
  taskId: string;
  /** The agent the task runs on, which decides whether its messages may carry pictures. */
  agent: string;
  reply: TaskReplyModel;
  onTurns: (turns: Turn[]) => void;
  /** The staged pictures of the window's composer. Its owner keeps them, so an open question remounts this box without losing them. */
  pictures: PendingAttachments;
}) {
  const { data, drafts, history } = useServices();
  const gate = useGate();
  const { connected } = gate;
  const { reason, question, questions, state } = reply;
  const historyKey = `task:${taskId}`;
  const historyEntries = useStore(history).byTarget[historyKey] ?? [];
  // The draft outlives this box: a message is kept per task, an answer per question, so neither is lost by leaving the window.
  const draftKey = question?.id ?? taskId;
  const text = useStore(drafts).task?.[draftKey] ?? "";
  const setText = (value: string) => drafts.setTaskDraft(draftKey, value);
  const [sending, setSending] = useState(false);
  const [interrupting, setInterrupting] = useState(false);
  const [sent, setSent] = useState<string | null>(null);
  const [error, setError] = useState<DaemonError | null>(null);
  const staged = pictures.attachments;
  const running = state === "Running" && !question;
  const busy = question ? questions.busy !== null : sending;
  // A different text would mint a new key while the old send may still have queued, so the text stays put until it settles.
  const locked = sending || error?.indeterminate === true;
  const offerPictures = !question && !locked && TASK_IMAGE_AGENTS.includes(agent) && gate.can("task_images");
  // Pictures go only with a message that starts a run: the daemon refuses them with `queue` or `steer`. An answer is text.
  let pictureBlock: string | null = null;
  if (staged.length > 0 && !gate.can("task_images")) {
    pictureBlock = "This daemon cannot receive pictures on a task message. Remove them, or update the daemon.";
  } else if (staged.length > 0 && question) {
    pictureBlock = "An answer is text only. Remove the pictures to answer.";
  } else if (staged.length > 0 && running) {
    pictureBlock = "Pictures send when the agent is waiting for you. Wait for it to finish, or remove them.";
  } else if (pictures.reading) {
    pictureBlock = "Pictures are still being read. Send once they appear under the message.";
  }
  const canSend = reason === null && !busy && (text.trim() !== "" || staged.length > 0) && pictureBlock === null;
  // The skills a message can invoke with `/name`, read each time the draft starts with `/` and again when the daemon
  // connects. An answer invokes none.
  const [skills, setSkills] = useState<readonly SkillSummary[]>([]);
  const slashDraft = !question && text.startsWith("/");
  useEffect(() => setSkills([]), [taskId]);
  useEffect(() => {
    if (!slashDraft || !connected) return;
    let current = true;
    data.taskSkills(taskId).then(
      (list) => {
        if (current) setSkills(list);
      },
      () => undefined,
    );
    return () => {
      current = false;
    };
  }, [data, taskId, slashDraft, connected]);

  const send = async () => {
    if (question) {
      if (await reply.answer(question, text)) {
        history.push(historyKey, text);
        onTurns([
          { key: question.id, from: "agent", text: question.question, at: question.askedAt },
          { key: `${question.id}:answer`, from: "you", text, at: new Date().toISOString() },
        ]);
        setText("");
      }
      return;
    }
    setSending(true);
    setSent(null);
    setError(null);
    const images =
      staged.length === 0
        ? undefined
        : staged.map((image) => ({ id: image.id, mimeType: image.mimeType, data: image.base64 }));
    const result = await data.messageTask(taskId, text, running ? "queue" : undefined, images);
    setSending(false);
    if (result.ok) {
      if (text !== "") history.push(historyKey, text);
      const pictured = staged.map((image) => ({
        id: image.id,
        mimeType: image.mimeType,
        byteSize: image.byteSize,
        base64: image.base64,
      }));
      onTurns([
        {
          key: `message-${nextMessage++}`,
          from: "you",
          text,
          at: new Date().toISOString(),
          ...(pictured.length > 0 ? { images: pictured } : {}),
        },
      ]);
      setText("");
      // The pictures went with this message. Any staged since the send began stay.
      for (const image of staged) pictures.remove(image.id);
      setSent(sentNotice(state));
    } else {
      setError(result.error);
    }
  };

  const steer = async () => {
    if (!canSend || !running) return;
    setSending(true);
    setSent(null);
    setError(null);
    const result = await data.steerTask(taskId, text);
    setSending(false);
    if (result.ok) {
      history.push(historyKey, text);
      onTurns([{ key: `message-${nextMessage++}`, from: "you", text, at: new Date().toISOString() }]);
      setText("");
      setSent("Steered. The agent received your message.");
    } else {
      setError(result.error);
    }
  };

  const interrupt = async () => {
    if (!running || interrupting) return;
    setInterrupting(true);
    setSent(null);
    setError(null);
    const result = await data.interruptTask(taskId);
    setInterrupting(false);
    if (result.ok) {
      setSent("Interrupted. The agent is now waiting for your next message.");
    } else {
      setError(result.error);
    }
  };

  return (
    <>
      {question && question.options.length > 0 && (
        <span role="group" aria-label="Options" className="task-chat-options">
          {question.options.map((option, index) => (
            <Button key={option.label} variant="quiet" onClick={() => setText(option.label)}>
              {option.label}
              {question.recommended === index ? " (Recommended)" : ""}
            </Button>
          ))}
        </span>
      )}
      <ChatComposer
        label={question ? "Your answer" : "Message to the agent"}
        sendLabel={question ? "Send answer" : running ? "Queue message" : "Send message"}
        placeholder={
          question
            ? "Answer the agent's question…"
            : running
              ? "Queue a message (Enter) or steer (Ctrl/Cmd+Shift+Enter)…"
              : "Reply to the agent…"
        }
        value={text}
        onChange={setText}
        onSend={() => void send()}
        canSend={canSend}
        busy={busy}
        disabled={reason !== null || locked}
        blocked={reason ?? pictureBlock}
        history={historyEntries}
        skills={question ? undefined : skills}
        running={running}
        onSteer={running ? () => void steer() : undefined}
        onInterrupt={running ? () => void interrupt() : undefined}
        interrupting={interrupting}
        attachments={staged}
        onAddAttachments={
          offerPictures
            ? (files) =>
                void pictures.addFiles(files, { imagesOnly: true, imageTextBudget: imageTextBudgetFor(agent) })
            : undefined
        }
        onRemoveAttachment={pictures.remove}
        attachmentsLocked={locked}
        attachmentNotice={pictures.notice}
      />
      <div aria-live="polite" className="ws-feedback">
        {sent && <p role="status">{sent}</p>}
        {error && <SendError error={error} />}
      </div>
      {reply.answerFailed && (
        <Notice tone="bad" role="alert">
          {questions.announcement}{" "}
          <Button variant="quiet" onClick={() => void send()}>
            Retry
          </Button>
        </Notice>
      )}
    </>
  );
}

/** Plain words for a refused message; each says nothing was changed. Other failures use the shared notice. */
function SendError({ error }: { error: DaemonError }) {
  const picture = attachmentRefusalOf(error);
  if (picture !== null) return <p role="alert">{`${picture} Nothing was changed.`}</p>;
  switch (error.kind) {
    case "invalid-params":
      return (
        <p role="alert">
          The message must not be blank, must be at most 4096 bytes, and must use allowed characters. Nothing was changed.
        </p>
      );
    case "not-found":
      return <p role="alert">That task is no longer known. Nothing was changed.</p>;
    case "conflict":
      return (
        <p role="alert">
          The agent is busy, is waiting on a question, cannot be resumed (it has no saved session, or its permission level does
          not allow resuming), or already has the most messages it can hold. Nothing was changed.
        </p>
      );
    default:
      return (
        <>
          <ErrorNotice error={error} action="Sending the message" />
          {error.indeterminate && <p role="status">The outcome is unknown. Sending again reuses the same request key.</p>}
        </>
      );
  }
}
