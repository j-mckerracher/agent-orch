import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { FakeDaemon, mkSession, mkTask } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

/** Answering the agent's open question from the task window (DPES-1106). A refused answer is an alert with Retry (DPES-1170). */

const taskRoute = (taskId: string, questionId?: string) => ({ name: "task", projectId: REPO, taskId, ...(questionId === undefined ? {} : { questionId }) }) as const;

const question = {
  id: "q1",
  task_id: "t-w",
  task_title: "Fix the login bug",
  project: "",
  question: "Migrate sessions now?",
  options: [],
  key: null,
  raised_by: "worker",
  state: "open",
  deferred_until: null,
  created_at: "2026-11-18T09:00:00Z",
};

describe("task answer to one of several open questions", () => {
  const second = { ...question, id: "q2", question: "Keep the old cookie name?" };

  const waitingTaskWith = (questions: Array<typeof question>) => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [mkTask("t-w", REPO, { state: "Waiting", sessions: [mkSession("s1", { state: "Running" })] })];
    fake.stub("decisions.list", { questions });
    fake.stub("decisions.answer", { question: { ...questions[1], state: "answered" } });
    return fake;
  };

  it("answers the question the route names, not the first open one", async () => {
    const fake = waitingTaskWith([question, second]);
    const { user } = await mount(fake, { route: taskRoute("t-w", "q2") });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    await log.findByText("Keep the old cookie name?");
    expect(log.queryByText("Migrate sessions now?")).toBeNull();

    await user.type(screen.getByRole("textbox", { name: "Your answer" }), "Yes");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    await screen.findByText("Answered: Fix the login bug.");
    expect(fake.callsTo("decisions.answer")[0]?.params).toMatchObject({ question_id: "q2", answer: "Yes" });
  });

  it("answers the first open question when the route names one that is no longer open", async () => {
    const fake = waitingTaskWith([question, { ...second, state: "answered" }]);
    await mount(fake, { route: taskRoute("t-w", "q2") });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    expect(await log.findByText("Migrate sessions now?")).toBeInTheDocument();
  });
});

describe("task answer", () => {
  it("a refused answer is an alert with Retry, not a status line, and Retry sends it again", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [mkTask("t-w", REPO, { state: "Waiting", sessions: [mkSession("s1", { state: "Running" })] })];
    fake.stub("decisions.list", { questions: [question] });
    fake.stub("decisions.answer", { question: { ...question, state: "answered" } });
    fake.failNext("decisions.answer", { code: -32010, message: "question not found" });
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    await log.findByText("Migrate sessions now?");

    await user.type(screen.getByRole("textbox", { name: "Your answer" }), "Migrate them now");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const refusal = await screen.findByText(/That question is no longer known\. Nothing was changed\./);
    const alert = refusal.closest<HTMLElement>('[role="alert"]');
    expect(alert).not.toBeNull();
    expect(screen.queryAllByRole("status").some((region) => /no longer known/.test(region.textContent ?? ""))).toBe(false);

    await user.click(within(alert!).getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Answered: Fix the login bug.")).toBeInTheDocument();
    expect(screen.queryAllByText(/no longer known/)).toHaveLength(0);
    expect(fake.callsTo("decisions.answer")).toHaveLength(2);
  });

  const waitingTask = () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    fake.tasks = [mkTask("t-w", REPO, { state: "Waiting", sessions: [mkSession("s1", { state: "Running" })] })];
    fake.stub("decisions.list", { questions: [question] });
    return fake;
  };

  /** A daemon reply the test settles itself, so the call stays in flight until then. */
  const deferredReply = () => {
    let settle: (value: unknown) => void = () => undefined;
    const reply = new Promise<unknown>((done) => {
      settle = done;
    });
    return { reply, settle };
  };

  it("shows Sending answer… beside the reply box while the answer is held", async () => {
    const fake = waitingTask();
    const held = deferredReply();
    fake.stub("decisions.answer", () => held.reply);
    const { user } = await mount(fake, { route: taskRoute("t-w"), connection: { requestTimeoutMs: 5_000 } });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    await log.findByText("Migrate sessions now?");

    await user.type(screen.getByRole("textbox", { name: "Your answer" }), "Migrate them now");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const sending = await screen.findByText("Sending answer…");
    expect(sending.closest('[role="status"]')).not.toBeNull();
    expect(screen.getByRole("region", { name: "Agent conversation" })).toContainElement(sending);
    expect(screen.getByRole("log", { name: /^Conversation/ })).not.toContainElement(sending);

    held.settle({ question: { ...question, state: "answered" } });
    expect(await screen.findByText("Answered: Fix the login bug.")).toBeInTheDocument();
  });

  it("confirms an answer in the reply area, not as a turn in the conversation log", async () => {
    const fake = waitingTask();
    fake.stub("decisions.answer", { question: { ...question, state: "answered" } });
    const { user } = await mount(fake, { route: taskRoute("t-w") });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    await log.findByText("Migrate sessions now?");

    await user.type(screen.getByRole("textbox", { name: "Your answer" }), "Migrate them now");
    await user.click(screen.getByRole("button", { name: "Send answer" }));

    const answered = await screen.findByText("Answered: Fix the login bug.");
    expect(answered.closest('[role="status"]')).not.toBeNull();
    expect(screen.getByRole("region", { name: "Agent conversation" })).toContainElement(answered);
    expect(screen.getByRole("log", { name: /^Conversation/ })).not.toContainElement(answered);
  });

  it("shows Sending answer… again while a refused answer's Retry sends it again", async () => {
    const fake = waitingTask();
    fake.failNext("decisions.answer", { code: -32010, message: "question not found" });
    const held = deferredReply();
    fake.stub("decisions.answer", () => held.reply);
    const { user } = await mount(fake, { route: taskRoute("t-w"), connection: { requestTimeoutMs: 5_000 } });
    const log = within(await screen.findByRole("log", { name: /^Conversation/ }));
    await log.findByText("Migrate sessions now?");

    await user.type(screen.getByRole("textbox", { name: "Your answer" }), "Migrate them now");
    await user.click(screen.getByRole("button", { name: "Send answer" }));
    const refusal = await screen.findByText(/That question is no longer known\. Nothing was changed\./);
    const alert = refusal.closest<HTMLElement>('[role="alert"]');
    expect(alert).not.toBeNull();
    await user.click(within(alert!).getByRole("button", { name: "Retry" }));

    expect(await screen.findByText("Sending answer…")).toBeInTheDocument();
    held.settle({ question: { ...question, state: "answered" } });
    expect(await screen.findByText("Answered: Fix the login bug.")).toBeInTheDocument();
    expect(fake.callsTo("decisions.answer")).toHaveLength(2);
  });
});
