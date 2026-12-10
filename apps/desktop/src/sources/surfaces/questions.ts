/**
 * Questions for the user (DPES-1108): `decisions.list`, `decisions.answer` and `decisions.defer`.
 *
 * Rules:
 * - The live source never imports fixtures. A failed read is `unavailable`, and `unsupported` when the daemon has
 *   no `holds` capability; it is never answered with fixture data.
 * - Answer and defer are user-only. Each call carries an idempotency key that is reused only while the previous
 *   outcome is unknown. The answer is sent exactly as given.
 * - The fixture source never calls a daemon. It keeps its questions in memory for the session.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { DaemonError, asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type { QuestionOptionWire, QuestionResultWire, QuestionWire } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type { AnsweredQuestion, Provenance, QuestionItem, QuestionOptionItem, QuestionReceipt, QuestionsSource } from "./types";

export const QUESTIONS_METHODS = ["decisions.list", "decisions.answer", "decisions.defer", "decisions.recent", "decisions.amend", "decisions.retract"] as const;

export function mapQuestionOption(option: QuestionOptionWire): QuestionOptionItem {
  if (typeof option === "string") return { label: option, description: null };
  return { label: option.label, description: option.description ?? null };
}

export function mapQuestion(wire: QuestionWire): QuestionItem {
  return {
    id: wire.id,
    taskId: wire.task_id ?? null,
    taskTitle: wire.task_title,
    scope: wire.scope ?? null,
    turnId: wire.turn_id ?? null,
    question: wire.question,
    options: wire.options.map(mapQuestionOption),
    recommended: typeof wire.recommended === "number" ? wire.recommended : null,
    deferredUntil: wire.deferred_until,
    state: wire.state,
    askedAt: wire.created_at,
  };
}

export function createLiveQuestions(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker,
  now: () => number,
): QuestionsSource {
  /** One user-only write: the key survives only an outcome the app cannot know. */
  async function write(scope: string, fingerprint: string, send: (key: string) => Promise<QuestionResultWire>): Promise<QuestionReceipt> {
    const key = keys.keyFor(scope, fingerprint);
    try {
      const result = await send(key);
      keys.settle(scope, null);
      return { simulated: false, provenance, question: mapQuestion(result.question), historyOnly: result.delivery === "history_only" };
    } catch (error) {
      keys.settle(scope, asDaemonError(error));
      throw error;
    }
  }
  return {
    provenance,
    list: () => liveRead(provenance, now, async () => (await connection.api().decisionsList()).questions.map(mapQuestion)),
    recent: () => liveRead(provenance, now, async () =>
      (await connection.api().decisionsRecent()).questions.map((wire): AnsweredQuestion => {
        if (wire.state !== "answered" || wire.closing?.kind !== "answer" || typeof wire.closing.text !== "string") {
          throw new DaemonError("protocol", "The daemon returned a question without its answer.");
        }
        return {
          ...mapQuestion(wire),
          state: "answered",
          answer: wire.closing.text,
          amended: wire.closing.amended === true,
          amendable: wire.amendable === true,
          retractable: wire.retractable === true,
        };
      }),
    ),
    answer: (questionId, answer) =>
      write(`decisions:answer:${questionId}`, answer, (key) => connection.api().decisionsAnswer(questionId, answer, key)),
    amend: (questionId, answer) =>
      write(`decisions:amend:${questionId}`, answer, (key) => connection.api().decisionsAmend(questionId, answer, key)),
    retract: (questionId) =>
      write(`decisions:retract:${questionId}`, "", (key) => connection.api().decisionsRetract(questionId, key)),
    defer: (questionId, until) =>
      write(`decisions:defer:${questionId}`, until, (key) => connection.api().decisionsDefer(questionId, until, key)),
  };
}

const FIXTURE_QUESTION: QuestionItem = {
  id: "fixture:question-1",
  taskId: "fixture:task-auth-1",
  taskTitle: "Fix the login bug",
  scope: null,
  turnId: null,
  question: "Should existing sessions be migrated to the new format, or expire at their next refresh?",
  options: [
    { label: "Migrate them now", description: "Convert active sessions on first request" },
    { label: "Let them expire", description: "Users sign in again after the TTL passes" },
  ],
  recommended: 0,
  deferredUntil: null,
  state: "open",
  askedAt: "2026-11-18T09:00:00Z",
};

export function createFixtureQuestions(scenario: SurfaceFixtureScenario, now: () => number): QuestionsSource {
  const provenance: Provenance = { kind: "fixture", id: "D16", fixture: "questions" };
  let open: QuestionItem[] = [FIXTURE_QUESTION];
  const answered = new Map<string, AnsweredQuestion>();
  const findAnswer = (id: string) => {
    const question = answered.get(id);
    if (question === undefined) throw new DaemonError("conflict", "Fixture data has no answer to revise.");
    return question;
  };
  const find = (id: string) => {
    const question = open.find((item) => item.id === id);
    if (question === undefined) throw new DaemonError("not-found", "Fixture data has no such question.");
    return question;
  };
  return {
    provenance,
    list() {
      if (scenario === "loading") return new Promise(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: questions are ${scenario}.`, observation(now())));
      }
      return Promise.resolve(okResult(provenance, scenario === "empty" ? [] : open.map((item) => ({ ...item })), observation(now())));
    },
    recent: async () => okResult(provenance, Array.from(answered.values()), observation(now())),
    async answer(questionId, answer) {
      const question: AnsweredQuestion = { ...find(questionId), state: "answered", answer, amended: false, amendable: true, retractable: true };
      open = open.filter((item) => item.id !== questionId);
      answered.set(questionId, question);
      return { simulated: true, provenance, question };
    },
    async amend(questionId, answer) {
      const question = { ...findAnswer(questionId), answer, amended: true };
      answered.set(questionId, question);
      return { simulated: true, provenance, question };
    },
    async retract(questionId) {
      const { answer, amended, amendable, retractable, ...previous } = findAnswer(questionId);
      const question = { ...previous, deferredUntil: null, state: "open" };
      answered.delete(questionId);
      open = [...open, question];
      return { simulated: true, provenance, question };
    },
    async defer(questionId, until) {
      const question = { ...find(questionId), deferredUntil: until };
      open = open.map((item) => (item.id === questionId ? question : item));
      return { simulated: true, provenance, question };
    },
  };
}
