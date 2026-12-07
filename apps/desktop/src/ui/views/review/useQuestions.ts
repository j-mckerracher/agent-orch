/** Open questions for the user in the Review view, and the two user-only changes: answer and defer (DPES-1108). */
import { useCallback, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, type DaemonError } from "../../../daemon/errors";
import { FIXTURE_HOLD_NOTICE } from "../../../sources/surfaces/holds";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { QuestionItem, QuestionReceipt } from "../../../sources/surfaces/types";
import { type Action, type Outcome, useAction } from "../../action";
import { useGate, useServices, useSurface } from "../../services";
import { useRetained } from "../workspace/useRetained";
import { formatHoldDay, holdErrorText } from "./holdDates";
import { HOLDS_POLL_MS } from "./useHolds";

/** The longest answer the daemon accepts. */
export const MAX_ANSWER_CHARS = 4096;

const NO_QUESTIONS: QuestionItem[] = [];

export interface QuestionsModel {
  /** False for a live daemon without the `holds` capability: no list, no controls, no error. */
  supported: boolean;
  loading: boolean;
  /** Why the list could not be read; null while it can. */
  unavailable: string | null;
  items: QuestionItem[];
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
  defer: (question: QuestionItem, until: string) => Promise<boolean>;
  /** Reloads the questions list immediately. */
  refresh?: () => void;
}

/** Plain words for a refused answer or deferral. Each says nothing was changed, except when the outcome is unknown. */
function questionErrorText(error: DaemonError, operation: "answer" | "defer"): string {
  switch (error.kind) {
    case "invalid-params":
      return operation === "answer"
        ? `The daemon did not accept that answer. It must have text and at most ${MAX_ANSWER_CHARS} characters. Nothing was changed.`
        : holdErrorText(error, "hold");
    case "not-found":
      return "That question is no longer known. Nothing was changed.";
    case "conflict":
      return "That question is already closed. Nothing was changed.";
    default:
      return holdErrorText(error, "hold");
  }
}

export function useQuestions(enabled = true): QuestionsModel {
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

  const blocked = !live
    ? null
    : !gate.connected
      ? "Reconnect to the daemon to answer or defer a question."
      : !gate.connection.approver
        ? APPROVER_REQUIRED_NOTICE
        : null;

  const change = useCallback(
    async (question: QuestionItem, operation: "answer" | "defer", send: () => Promise<QuestionReceipt>, done: string): Promise<boolean> => {
      if (busy !== null) return false;
      let confirmed = false;
      await action.run(operation === "answer" ? "Sending answer…" : "Deferring…", async (): Promise<Outcome> => {
        setKey(question.id);
        setActionQuestion(question);
        try {
          const receipt = await send();
          setNonce((value) => value + 1);
          void data.refreshQuestions();
          confirmed = true;
          return receipt.simulated ? { kind: "fixture", text: `${done} ${FIXTURE_HOLD_NOTICE}` } : { kind: "saved", text: done };
        } catch (error) {
          throw new Error(questionErrorText(asDaemonError(error), operation));
        }
      });
      return confirmed;
    },
    [action.run, busy, data],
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
  const refresh = useCallback(() => setNonce((value) => value + 1), []);

  return {
    supported,
    loading: active && result.status === "loading",
    unavailable: active && (result.status === "unavailable" || result.status === "unknown") ? result.reason : null,
    items: active && result.status === "ok" ? result.data : NO_QUESTIONS,
    fixture: !live,
    blocked,
    busy,
    action,
    actionId: key,
    actionQuestion,
    announcement: action.state.phase === "done" ? action.state.outcome.text : "",
    answer,
    defer,
    refresh,
  };
}
