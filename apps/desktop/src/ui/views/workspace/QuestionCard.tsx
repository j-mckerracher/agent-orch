import { useId, useMemo, useState } from "react";
import type { QuestionItem } from "../../../sources/surfaces/types";
import { ActionStatus } from "../../action";
import { Badge, Button, Disclosure, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { MAX_HOLD_DAYS, holdRange } from "../review/holdDates";
import { MAX_ANSWER_CHARS, type QuestionsModel } from "../review/useQuestions";
import "./QuestionCard.css";

export interface QuestionCardProps {
  question: QuestionItem;
  questions: QuestionsModel;
  /** Answer already confirmed in this session, so the card stays visible in a resolved state. */
  answeredText?: string | null;
  onAnswered?: (questionId: string, answer: string) => void;
}

/**
 * Interactive decision card rendered inline beneath an orchestrator reply (DPES-1220).
 * Clicking an option submits that choice immediately; free-text input and Defer stay available.
 */
export function QuestionCard({ question, questions, answeredText = null, onAnswered }: QuestionCardProps) {
  const headingId = useId();
  const inputId = useId();
  const deferId = useId();
  const reasonId = useId();
  const [customText, setCustomText] = useState("");
  const [day, setDay] = useState("");
  const [pendingChoice, setPendingChoice] = useState<string | null>(null);
  const [sentKind, setSentKind] = useState<"option" | "custom" | "defer">("option");
  const range = useMemo(() => holdRange(new Date()), []);

  const settled = answeredText !== null || question.state !== "open";
  const deferred = !settled && question.deferredUntil !== null;
  const ours = questions.busy === question.id;
  const disabled = questions.blocked !== null || questions.busy !== null;
  const reason = questions.blocked !== null ? reasonId : undefined;

  const submitAnswer = async (text: string, kind: "option" | "custom") => {
    const trimmed = text.trim();
    if (trimmed === "" || disabled) return;
    setSentKind(kind);
    setPendingChoice(kind === "option" ? text : null);
    const ok = await questions.answer(question, text);
    setPendingChoice(null);
    if (ok) {
      if (kind === "custom") setCustomText("");
      onAnswered?.(question.id, text);
    }
  };

  const pill = settled
    ? { tone: "ok" as const, text: "Answered" }
    : deferred
      ? { tone: "neutral" as const, text: `Deferred until ${question.deferredUntil}` }
      : { tone: "warn" as const, text: "Needs your decision" };

  return (
    <article
      className={`ws-question-card${settled ? " ws-question-card-settled" : ""}`}
      aria-live="off"
      aria-labelledby={headingId}
      data-testid={`question-card-${question.id}`}
      // The id Ask about this carries in the route, so the Workspace can scroll to this card and flash it.
      data-proposal-id={question.id}
    >
      <header className="ws-question-head">
        <h3 id={headingId}>{question.question}</h3>
        <Pill tone={pill.tone}>{pill.text}</Pill>
      </header>

      {settled ? (
        <p className="ws-question-resolved">
          Your answer: <strong>{answeredText ?? "Recorded"}</strong>
        </p>
      ) : (
        <>
          {questions.blocked !== null && (
            <Notice id={reasonId} tone="info">
              {questions.blocked}
            </Notice>
          )}

          {question.options.length > 0 && (
            <div className="ws-question-options" role="group" aria-label={`Options for ${question.question}`}>
              {question.options.map((option, index) => {
                const isRecommended = question.recommended === index;
                const isPending = ours && sentKind === "option" && pendingChoice === option.label;
                return (
                  <button
                    key={option.label}
                    type="button"
                    className={`ws-question-option${isRecommended ? " ws-question-option-recommended" : ""}`}
                    disabled={disabled && !isPending}
                    aria-busy={isPending || undefined}
                    aria-describedby={reason}
                    onClick={() => void submitAnswer(option.label, "option")}
                  >
                    <span className="ws-question-option-top">
                      <span className="ws-question-option-index">{index + 1}.</span>
                      <span className="ws-question-option-label">{option.label}</span>
                      {isRecommended && <Badge tone="info">Recommended</Badge>}
                      {isPending && <span className="ws-question-option-pending">Sending…</span>}
                    </span>
                    {option.description && <span className="ws-question-option-desc">{option.description}</span>}
                  </button>
                );
              })}
            </div>
          )}

          <form
            className="ws-question-custom"
            onSubmit={(event) => {
              event.preventDefault();
              void submitAnswer(customText, "custom");
            }}
          >
            <input
              id={inputId}
              type="text"
              aria-label={`Custom answer for ${question.question}`}
              placeholder={question.options.length > 0 ? "Type something else…" : "Type your decision…"}
              maxLength={MAX_ANSWER_CHARS}
              value={customText}
              disabled={disabled}
              onChange={(event) => setCustomText(event.target.value)}
            />
            <Button
              type="submit"
              variant="quiet"
              pending={ours && sentKind === "custom"}
              disabled={(disabled && !(ours && sentKind === "custom")) || customText.trim() === ""}
              aria-describedby={reason}
            >
              Send
            </Button>
          </form>

          {!deferred && (
            <Disclosure summary="Defer">
              <form
                className="ws-question-defer"
                onSubmit={(event) => {
                  event.preventDefault();
                  setSentKind("defer");
                  void questions.defer(question, day);
                }}
              >
                <label htmlFor={deferId}>Defer until</label>
                <input
                  id={deferId}
                  type="date"
                  required
                  min={range.min}
                  max={range.max}
                  value={day}
                  onChange={(event) => setDay(event.target.value)}
                />
                <Button
                  type="submit"
                  variant="quiet"
                  pending={ours && sentKind === "defer"}
                  disabled={(disabled && !(ours && sentKind === "defer")) || day === ""}
                  aria-describedby={reason}
                >
                  Defer
                </Button>
                <span className="ws-question-defer-note">Up to {MAX_HOLD_DAYS} days.</span>
              </form>
            </Disclosure>
          )}

          {questions.actionId === question.id && questions.action.state.phase !== "idle" && (
            <ActionStatus action={questions.action} />
          )}
        </>
      )}
    </article>
  );
}

export interface QuestionGroupItem {
  question: QuestionItem;
  answeredText: string | null;
}

/**
 * Renders one or more decision questions for a turn. Multiple questions collapse into a compact
 * tabbed card so a multi-decision turn stays scannable in the transcript.
 */
export function QuestionGroup({
  items,
  questions,
  onAnswered,
}: {
  items: readonly QuestionGroupItem[];
  questions: QuestionsModel;
  onAnswered?: (questionId: string, answer: string) => void;
}) {
  const [selectedId, setSelectedId] = useState<string | null>(null);
  if (items.length === 0) return null;
  if (items.length === 1) {
    const only = items[0]!;
    return (
      <QuestionCard
        key={only.question.id}
        question={only.question}
        questions={questions}
        answeredText={only.answeredText}
        onAnswered={onAnswered}
      />
    );
  }
  const current = items.find((item) => item.question.id === selectedId) ?? items[0]!;
  return (
    <div className="ws-question-group" data-testid="question-group">
      <div className="ws-question-tabs" role="group" aria-label="Decisions waiting on you">
        {items.map((item, index) => {
          const done = item.answeredText !== null || item.question.state !== "open";
          const active = item.question.id === current.question.id;
          return (
            <button
              key={item.question.id}
              type="button"
              aria-pressed={active}
              className={`ws-question-tab${active ? " ws-question-tab-active" : ""}${done ? " ws-question-tab-done" : ""}`}
              onClick={() => setSelectedId(item.question.id)}
            >
              <span aria-hidden="true">{done ? "✓" : `${index + 1}.`}</span>{" "}
              <span className="ws-question-tab-text">{item.question.question}</span>
            </button>
          );
        })}
      </div>
      <QuestionCard
        key={current.question.id}
        question={current.question}
        questions={questions}
        answeredText={current.answeredText}
        onAnswered={(qid, answer) => {
          onAnswered?.(qid, answer);
          const nextOpen = items.find(
            (it) => it.question.id !== qid && it.answeredText === null && it.question.state === "open",
          );
          if (nextOpen) setSelectedId(nextOpen.question.id);
        }}
      />
    </div>
  );
}
