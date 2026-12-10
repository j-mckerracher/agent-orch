import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { QuestionItem } from "../../../sources/surfaces/types";
import type { QuestionsModel } from "../review/useQuestions";
import { QuestionCard, QuestionGroup } from "./QuestionCard";

afterEach(cleanup);

function makeQuestion(overrides: Partial<QuestionItem> = {}): QuestionItem {
  return {
    id: "q-1",
    taskId: null,
    taskTitle: "",
    scope: "conversation:global",
    turnId: "turn-1",
    question: "Send the DPES-1038 follow-up task?",
    options: [
      { label: "Send follow-up", description: "Queue the task on main" },
      { label: "Hold off", description: "Wait for the current PR to merge" },
    ],
    recommended: 0,
    deferredUntil: null,
    state: "open",
    askedAt: "2026-11-30T10:00:00Z",
    ...overrides,
  };
}

function makeModel(overrides: Partial<QuestionsModel> = {}): QuestionsModel {
  return {
    supported: true,
    loading: false,
    unavailable: null,
    items: [],
    answered: [],
    historyUnavailable: null,
    fixture: false,
    blocked: null,
    busy: null,
    action: { state: { phase: "idle" }, pending: false, run: vi.fn(), retry: vi.fn(), clear: vi.fn() },
    actionId: null,
    announcement: "",
    answer: vi.fn(async () => true),
    amend: vi.fn(async () => true),
    retract: vi.fn(async () => true),
    defer: vi.fn(async () => true),
    ...overrides,
  };
}

describe("QuestionCard", () => {
  it("submits_immediately_when_an_option_is_clicked_and_marks_recommended", async () => {
    const question = makeQuestion();
    const answer = vi.fn(async () => true);
    const onAnswered = vi.fn();
    render(<QuestionCard question={question} questions={makeModel({ answer })} onAnswered={onAnswered} />);

    expect(screen.getByText("Needs your decision")).toBeTruthy();
    expect(screen.getByText("Recommended")).toBeTruthy();
    expect(screen.getByText("Queue the task on main")).toBeTruthy();

    await userEvent.click(screen.getByRole("button", { name: /Send follow-up/ }));
    await waitFor(() => expect(answer).toHaveBeenCalledWith(question, "Send follow-up"));
    expect(onAnswered).toHaveBeenCalledWith("q-1", "Send follow-up");
  });

  it("shows a failed answer inside the card it came from, with Retry", async () => {
    const question = makeQuestion();
    const retry = vi.fn();
    const action = {
      state: { phase: "done" as const, outcome: { kind: "failed" as const, text: "Could not send the answer." } },
      pending: false,
      run: vi.fn(),
      retry,
      clear: vi.fn(),
    };
    render(<QuestionCard question={question} questions={makeModel({ actionId: "q-1", action })} />);
    const card = screen.getByTestId("question-card-q-1");
    expect(within(card).getByRole("alert")).toHaveTextContent("Could not send the answer.");
    await userEvent.click(within(card).getByRole("button", { name: "Retry" }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it("carries_its_question_id_where_the_workspace_looks_for_the_card_ask_about_this_opened", () => {
    render(<QuestionCard question={makeQuestion({ id: "q-ask" })} questions={makeModel()} />);

    expect(screen.getByTestId("question-card-q-ask")).toHaveAttribute("data-proposal-id", "q-ask");
  });

  it("submits_a_custom_answer_verbatim", async () => {
    const question = makeQuestion();
    const answer = vi.fn(async () => true);
    render(<QuestionCard question={question} questions={makeModel({ answer })} />);

    await userEvent.type(screen.getByRole("textbox", { name: /Custom answer/ }), "Wait until Friday");
    await userEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(answer).toHaveBeenCalledWith(question, "Wait until Friday"));
  });

  it("renders_resolved_state_when_answered", () => {
    render(<QuestionCard question={makeQuestion()} questions={makeModel()} answeredText="Send follow-up" />);
    expect(screen.getByText("Answered")).toBeTruthy();
    expect(screen.getByText("Send follow-up")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Hold off/ })).toBeNull();
  });

  it("renders_tabs_for_multiple_questions_in_one_turn", async () => {
    const q1 = makeQuestion({ id: "q-1", question: "First decision?" });
    const q2 = makeQuestion({ id: "q-2", question: "Second decision?", options: [{ label: "Yes", description: null }], recommended: null });
    render(
      <QuestionGroup
        items={[
          { question: q1, answeredText: null },
          { question: q2, answeredText: null },
        ]}
        questions={makeModel()}
      />,
    );
    expect(screen.getByRole("group", { name: "Decisions waiting on you" })).toBeTruthy();
    expect(screen.getByRole("heading", { level: 3, name: "First decision?" })).toBeTruthy();
    await userEvent.click(screen.getByRole("button", { name: /Second decision\?/ }));
    expect(screen.getByRole("heading", { level: 3, name: "Second decision?" })).toBeTruthy();
  });
});
