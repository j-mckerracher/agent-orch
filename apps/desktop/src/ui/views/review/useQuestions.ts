/** Reads decisions and records the person's answers, revisions and deferrals. */
import { useCallback, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, type DaemonError } from "../../../daemon/errors";
import { FIXTURE_HOLD_NOTICE } from "../../../sources/surfaces/holds";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { AnsweredQuestion, QuestionItem, QuestionReceipt } from "../../../sources/surfaces/types";
import { type Action, type Outcome, useAction } from "../../action";
import { useGate, useServices, useSurface } from "../../services";
import { useRetained } from "../workspace/useRetained";
import { formatHoldDay, holdErrorText } from "./holdDates";
import { HOLDS_POLL_MS } from "./useHolds";

/** The longest answer the daemon accepts. */
export const MAX_ANSWER_CHARS = 4096;

const NO_QUESTIONS: QuestionItem[] = [];
const NO_ANSWERS: AnsweredQuestion[] = [];
const PENDING_TEXT = {
  answer: "Sending answer…",
  defer: "Deferring…",
  amend: "Amending answer…",
  retract: "Retracting answer…",
} as const;
type Operation = keyof typeof PENDING_TEXT;
const RETRACT_INTERRUPT = "An interrupt was requested. The answer is still in effect. Try retracting again when the task is waiting.";

export interface QuestionsModel {
  /** False for a live daemon without the `holds` capability: no list, no controls, no error. */
  supported: boolean;
  loading: boolean;
  /** Why the list could not be read; null while it can. */
  unavailable: string | null;
  items: QuestionItem[];
  answered: AnsweredQuestion[];
  historyUnavailable: string | null;
  fixture: boolean;
  /** The visible reason the controls are off; null when they work. */
  blocked: string | null;
  /** The question being changed now; null when idle. */
  busy: string | null;
  /** The last answer or deferral: pending, then what happened. Render it with ActionStatus beside the controls. */
  action: Action;
  /** The question the last answer or deferral was for; null before the first. Its card shows the result. */
  actionId: string | null;
  /** Snapshot of the acted-on question so a host can keep its card visible if it leaves `items` during a pending/failed action. */
  actionQuestion?: QuestionItem | null;
  /** The last result's words, or "" before the first change. */
  announcement: string;
  /** Sends `text` exactly as given. Resolves true when the daemon confirmed it. */
  answer: (question: QuestionItem, text: string) => Promise<boolean>;
  amend: (question: AnsweredQuestion, text: string) => Promise<boolean>;
  retract: (question: AnsweredQuestion) => Promise<boolean>;
  defer: (question: QuestionItem, until: string) => Promise<boolean>;
  /** Reloads the questions list immediately. */
  refresh?: () => void;
}

/** Plain words for a refused answer or deferral. Each says nothing was changed, except when the outcome is unknown. */
function questionErrorText(error: DaemonError, operation: Operation): string {
  switch (error.kind) {
    case "invalid-params":
      return operation === "answer" || operation === "amend"
        ? `The daemon did not accept that answer. It must have text and at most ${MAX_ANSWER_CHARS} characters. Nothing was changed.`
        : holdErrorText(error, "hold");
    case "not-found":
      return "That question is no longer known. Nothing was changed.";
    case "conflict":
      if (operation === "retract" && error.message === RETRACT_INTERRUPT) return RETRACT_INTERRUPT;
      if (operation === "amend" || operation === "retract") {
        return `That answer can no longer be ${operation === "amend" ? "amended" : "retracted"}. Nothing was changed.`;
      }
      return "That question is already closed. Nothing was changed.";
    default:
      return holdErrorText(error, "hold");
  }
}

export function useQuestions(enabled = true, { history = false } = {}): QuestionsModel {
  const { surfaces, data } = useServices();
  const gate = useGate();
  const source = surfaces.questions;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("holds");
  // A caller that cannot yet use the list (the task window, before its reply box is on) reads nothing.
  const active = enabled && supported;
  const [nonce, setNonce] = useState(0);
  const [key, setKey] = useState<string | null>(null);
  const [actionQuestion, setActionQuestion] = useState<QuestionItem | null>(null);
  const action = useAction();
  // Busy lasts as long as the action is pending, which includes its minimum visible time, so a fast answer still shows a spinner.
  const busy = action.pending ? key : null;
  const loaded = useSurface(
    () =>
      active
        ? source.list()
        : Promise.resolve(notOk<QuestionItem[]>(source.provenance, "unsupported", "This daemon has no questions.", observation(Date.now()))),
    `questions${active ? "" : "-off"}#${nonce}`,
    source.provenance,
    active ? { pollMs: HOLDS_POLL_MS, onFocus: true } : undefined,
  );
  const result = useRetained(loaded, "questions");
  const readHistory = active && history;
  const recent = useRetained(
    useSurface(
      () => readHistory
        ? source.recent()
        : Promise.resolve(notOk<AnsweredQuestion[]>(source.provenance, "unsupported", "Answer history is not requested.", observation(Date.now()))),
      `answered-questions${readHistory ? "" : "-off"}#${nonce}`,
      source.provenance,
      readHistory ? { pollMs: HOLDS_POLL_MS, onFocus: true } : undefined,
    ),
    "answered-questions",
  );

  const blocked = !live
    ? null
    : !gate.connected
      ? "Reconnect to the daemon to change a decision."
      : !gate.connection.approver
        ? APPROVER_REQUIRED_NOTICE
        : null;

  const change = useCallback(
    async (question: QuestionItem, operation: Operation, send: () => Promise<QuestionReceipt>, done: string): Promise<boolean> => {
      if (blocked !== null || busy !== null) return false;
      let confirmed = false;
      await action.run(PENDING_TEXT[operation], async (): Promise<Outcome> => {
        setKey(question.id);
        setActionQuestion(question);
        try {
          const receipt = await send();
          setNonce((value) => value + 1);
          void data.refreshQuestions();
          confirmed = true;
          if (receipt.historyOnly) return { kind: "saved", text: "Answer amended in Review. It was not sent to the task." };
          return receipt.simulated ? { kind: "fixture", text: `${done} ${FIXTURE_HOLD_NOTICE}` } : { kind: "saved", text: done };
        } catch (error) {
          throw new Error(questionErrorText(asDaemonError(error), operation));
        }
      });
      return confirmed;
    },
    [action.run, blocked, busy, data],
  );

  const answer = useCallback(
    (question: QuestionItem, text: string) =>
      text.trim() === ""
        ? Promise.resolve(false)
        : change(
            question,
            "answer",
            () => source.answer(question.id, text),
            `Answered: ${question.taskTitle || question.taskId || question.question}.`,
          ),
    [change, source],
  );

  const defer = useCallback(
    (question: QuestionItem, until: string) =>
      change(
        question,
        "defer",
        () => source.defer(question.id, until),
        `Deferred: ${question.taskTitle || question.taskId || question.question} until ${formatHoldDay(until, true)}.`,
      ),
    [change, source],
  );
  const amend: QuestionsModel["amend"] = (question, text) =>
    question.amendable && text.trim() !== ""
      ? change(question, "amend", () => source.amend(question.id, text), "Answer amended.")
      : Promise.resolve(false);
  const retract: QuestionsModel["retract"] = (question) =>
    question.retractable
      ? change(question, "retract", () => source.retract(question.id), "Answer retracted. The question is open again.")
      : Promise.resolve(false);
  const refresh = useCallback(() => setNonce((value) => value + 1), []);

  return {
    supported,
    loading: active && result.status === "loading",
    unavailable: active && (result.status === "unavailable" || result.status === "unknown") ? result.reason : null,
    items: active && result.status === "ok" ? result.data : NO_QUESTIONS,
    answered: readHistory && recent.status === "ok" ? recent.data : NO_ANSWERS,
    historyUnavailable: readHistory && (recent.status === "unavailable" || recent.status === "unknown") ? recent.reason : null,
    fixture: !live,
    blocked,
    busy,
    action,
    actionId: key,
    actionQuestion,
    announcement: action.state.phase === "done" ? action.state.outcome.text : "",
    answer,
    defer,
    amend,
    retract,
    refresh,
  };
}
