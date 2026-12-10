import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { PullRequestFeedbackItemWire, QuestionWire } from "../../../daemon/types";
import { approval, fail, makeClient, taskRecord } from "../../../review/testing";
import { ALPHA, BETA, populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import type { Route } from "../../router";
import { ServicesProvider, type Services } from "../../services";
import { holdRange } from "./holdDates";
import { ReviewDecisionsView } from "./ReviewDecisionsView";

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const APPROVALS = [approval({ id: "approval-1", taskId: "task-1" }), approval({ id: "approval-2", taskId: "task-2", commit: "c".repeat(40) })];

function mount(services: Services) {
  const client = makeClient({
    "approvals.list": () => APPROVALS,
    "tasks.list": () => [taskRecord("task-1", "project-1"), taskRecord("task-2", "project-2")],
  });
  render(
    <ServicesProvider services={services}>
      <ReviewDecisionsView client={client} />
    </ServicesProvider>,
  );
  return client;
}

async function connected(setup: (fake: FakeDaemon) => void = () => undefined, base: (fake: FakeDaemon) => FakeDaemon = (fake) => fake, initialRoute?: Route) {
  const fake = base(new FakeDaemon());
  setup(fake);
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 }, initialRoute });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  mount(services);
  return { fake, services };
}

const status = () => screen.getByTestId("queue-status");
const rowOf = (type: string, text: string | RegExp) =>
  screen.getAllByRole("listitem").find((item) => item.getAttribute("data-type") === type && (typeof text === "string" ? item.textContent?.includes(text) : text.test(item.textContent ?? "")))!;

describe("Review queue in fixture mode", () => {
  it("is_one_list_with_a_chip_per_item_and_no_old_tabs", async () => {
    mount(createServices());
    expect(await screen.findByRole("heading", { level: 1, name: "Review" })).toBeTruthy();
    await screen.findByText(/Pull request 42/);
    const rows = screen.getAllByRole("listitem").filter((item) => item.hasAttribute("data-row-key"));
    const chips = new Set(rows.map((item) => item.getAttribute("data-type")));
    expect(chips).toEqual(new Set(["approval", "question", "candidate", "pr"]));
    for (const [type, chip] of [["approval", "Approval"], ["question", "Question"], ["candidate", "Candidate"], ["pr", "PR"]]) {
      expect(within(rowOf(type!, /./)).getByText(chip!)).toBeTruthy();
    }
    for (const old of ["Approvals", "Verification", "Candidates", "Delivery"]) expect(screen.queryByRole("tab", { name: old })).toBeNull();
    expect(screen.getAllByRole("tab").map((tab) => tab.textContent?.replace(/ \d+$/, ""))).toEqual(["Needs you", "Held", "Resolved"]);
  });

  it("filters_by_type_and_offers_all_projects", async () => {
    mount(createServices());
    await screen.findByText(/Pull request 42/);
    expect(within(screen.getByRole("combobox", { name: "Repository" })).getByRole("option", { name: "All repositories" })).toBeTruthy();
    await userEvent.selectOptions(screen.getByRole("combobox", { name: "Type" }), "Question");
    const rows = screen.getAllByRole("listitem").filter((item) => item.hasAttribute("data-row-key"));
    expect(rows.length).toBeGreaterThan(0);
    for (const item of rows) expect(item.getAttribute("data-type")).toBe("question");
  });

  it("decides_a_proposed_action_in_its_row_and_says_fixture_data_changed_nothing", async () => {
    mount(createServices());
    const row = await screen.findByText("Create workstream: Post-MVP work").then((el) => el.closest("li")!);
    await userEvent.click(within(row).getByRole("button", { name: /^Approve:/ }));
    // The row says it, not the top of the view: the decision's own receipt is in the row.
    await waitFor(() => expect(within(row).getByRole("status")).toHaveTextContent("Fixture data: nothing was created."));
  });

  it("styles_proposal_approve_green_and_reject_red", async () => {
    mount(createServices());
    const row = await screen.findByText("Create workstream: Post-MVP work").then((el) => el.closest("li")!);
    expect(within(row).getByRole("button", { name: /^Approve:/ })).toHaveClass("ui-btn-approve");
    expect(within(row).getByRole("button", { name: /^Reject:/ })).toHaveClass("ui-btn-danger");
  });

  it("shows_routed_work_summary_in_review_row_subtitle", async () => {
    const routeWire = (id: string, work: string) => ({
      id,
      turn_id: "turn-1",
      index: 0,
      kind: "coordinator.route",
      params: { project: "p-6d9c819f", work },
      digest: id.repeat(8).slice(0, 64),
      subject: `coordinator.route:p-6d9c819f:${id}`,
      state: "pending",
      created_at: "2026-11-30T02:24:00Z",
      updated_at: "2026-11-30T02:24:00Z",
      target: { project_name: "motif-mcao-cloud" },
      scope: { kind: "global" },
    });
    await connected((fake) => {
      fake.stub("actions.pending", {
        proposals: [
          routeWire("a", "Recover the already-completed tasks DPES-1038 and DPES-1057."),
          routeWire("b", `${"a".repeat(118)}🚀 trailing text`),
        ],
        more: false,
      });
    });
    expect(await screen.findByText(/Global orchestrator · Recover the already-completed tasks/)).toBeTruthy();
    expect(screen.getByText(`Global orchestrator · ${"a".repeat(118)}🚀…`)).toBeTruthy();
  });

  it("shows a failed action's detail under its Resolved row, and no detail line when the daemon sent none", async () => {
    const pending = (id: string, title: string) => ({
      id,
      turn_id: "turn-1",
      index: 0,
      kind: "workstream.create",
      params: { title, summary: "" },
      digest: `digest-${id}`,
      depends_on: null,
      state: "pending",
      result_ref: null,
      error_code: null,
      target: null,
      scope: { kind: "global" },
      created_at: "2026-11-30T02:24:00Z",
      updated_at: "2026-11-30T02:24:00Z",
    });
    const detail = "The base cannot be selected. Re-register the repository at its real checkout.";
    const listed = [pending("proposal-1", "Post-MVP work"), pending("proposal-2", "Side quest")];
    await connected((f) => {
      f.stub("actions.pending", { proposals: listed, more: false });
      f.stub("actions.resolve", (params: Record<string, unknown>) => {
        const wire = listed.find((item) => item.id === params.proposal_id)!;
        return {
          proposal: {
            ...wire,
            state: "failed",
            error_code: "invalid",
            ...(wire.id === "proposal-1" ? { error_detail: detail } : {}),
          },
        };
      });
    });
    await userEvent.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await userEvent.click(await screen.findByRole("button", { name: "Approve: create workstream Side quest" }));
    await userEvent.click(screen.getByRole("tab", { name: "Resolved" }));

    const withDetail = (await screen.findByText("Create workstream: Post-MVP work")).closest("li")!;
    expect(within(withDetail).getByText(detail)).toBeTruthy();
    const withoutDetail = (await screen.findByText("Create workstream: Side quest")).closest("li")!;
    expect(withoutDetail.querySelector(".rq-detail")).toBeNull();
  });

  it("names the queued create that a pending route's workstream_ref points to, in its Details", async () => {
    const wire = (id: string, kind: string, params: Record<string, unknown>, dependsOn: string | null) => ({
      id,
      turn_id: "turn-1",
      index: 0,
      kind,
      params,
      digest: `digest-${id}`,
      depends_on: dependsOn,
      state: "pending",
      result_ref: null,
      error_code: null,
      target: null,
      scope: { kind: "global" },
      created_at: "2026-11-30T02:24:00Z",
      updated_at: "2026-11-30T02:24:00Z",
    });
    await connected((f) => {
      f.stub("actions.pending", {
        proposals: [
          wire("create-1", "workstream.create", { title: "Post-MVP work", summary: "" }, null),
          wire("route-1", "coordinator.route", { workstream_ref: "create-1", work: "Fix the build." }, "create-1"),
        ],
        more: false,
      });
    });
    const row = (await screen.findByText(/Global orchestrator · Fix the build\./)).closest("li")!;
    expect(within(row).getByText("The workstream from “Create workstream: Post-MVP work”")).toBeTruthy();
  });

  it("names the full folder of a row's project in its Details, from the project rows", async () => {
    await connected((f) => {
      f.projects = [{ id: "/work/motif-mcao-cloud", code: "p-6d9c819f" }];
      f.stub("actions.pending", {
        proposals: [
          {
            id: "route-1",
            turn_id: "turn-1",
            index: 0,
            kind: "coordinator.route",
            params: { project: "p-6d9c819f", work: "Recover the tasks." },
            digest: "d".repeat(64),
            depends_on: null,
            state: "pending",
            result_ref: null,
            error_code: null,
            target: { project_name: "motif-mcao-cloud" },
            scope: { kind: "global" },
            created_at: "2026-11-30T02:24:00Z",
            updated_at: "2026-11-30T02:24:00Z",
          },
        ],
        more: false,
      });
    });
    const row = (await screen.findByText(/Global orchestrator · Recover the tasks/)).closest("li")!;
    expect(within(row).getByText("/work/motif-mcao-cloud")).toBeTruthy();
  });

  it("refresh_is_busy_while_it_reads_and_then_says_the_pending_decisions_were_refreshed", async () => {
    mount(createServices());
    await screen.findByText(/Pull request 42/);
    const refresh = screen.getByRole("button", { name: "Refresh" });
    await userEvent.click(refresh);
    expect(refresh).toHaveAttribute("aria-busy", "true");
    expect(await screen.findByText("Pending decisions refreshed.")).toBeTruthy();
  });

  it("refresh_that_the_daemon_refuses_says_why_beside_the_button_and_offers_retry", async () => {
    const client = mount(createServices());
    await screen.findByText(/Pull request 42/);
    client.setHandler("approvals.list", () => fail("timeout"));
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    const header = screen.getByRole("heading", { level: 1, name: "Review" }).parentElement!;
    const alert = await within(header).findByRole("alert");
    expect(alert).toHaveTextContent("Pending decisions were not refreshed.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeTruthy();
  });

  it("a_hold_is_busy_while_it_is_sent_and_then_says_what_it_held", async () => {
    mount(createServices());
    await userEvent.click(await screen.findByRole("button", { name: /^Hold until… decisions for task task-1/ }));
    fireEvent.change(screen.getByLabelText("Hold until"), { target: { value: holdRange(new Date()).max } });
    const submit = screen.getByRole("button", { name: "Hold decision" });
    await userEvent.click(submit);
    expect(submit).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(status()).toHaveTextContent(/Held: task task-1 until/));
  });

  it("answers_a_question_in_its_row", async () => {
    mount(createServices());
    const row = await screen.findByText(/Should existing sessions be migrated/).then((el) => el.closest("li")!);
    await userEvent.click(within(row).getByRole("button", { name: "Let them expire" }));
    expect(within(row).getByRole("textbox")).toHaveValue("Let them expire");
    await userEvent.click(within(row).getByRole("button", { name: "Send answer" }));
    await waitFor(() => expect(status()).toHaveTextContent(/Answered/));
  });

  it("opens_a_candidate_on_its_own_page_from_the_row", async () => {
    const services = createServices();
    mount(services);
    await userEvent.click(await screen.findByRole("button", { name: /^Review: Review changes: .*task-1/ }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review", taskId: "task-1" });
  });
});

describe("Review queue against a daemon", () => {
  const Q = (id: string, fields: Partial<QuestionWire> = {}): QuestionWire => ({
    id,
    task_id: `task-${id}`,
    task_title: `Task for ${id}`,
    project: "p-12345678",
    question: `Question ${id}?`,
    options: [],
    key: null,
    raised_by: "worker",
    state: "open",
    deferred_until: null,
    created_at: "2026-11-18T09:00:00Z",
    closing: null,
    ...fields,
  });
  const Q1 = Q("q1", { question: "Which database?", options: ["Postgres", "SQLite"] });
  const questions = (fake: FakeDaemon) => {
    fake.stub("decisions.list", { questions: [Q1, Q("q2", { deferred_until: "2026-11-21" })] });
    fake.stub("decisions.answer", { question: { ...Q1, state: "answered" } });
    fake.stub("decisions.defer", (p: Record<string, unknown>) => ({ question: { ...Q1, deferred_until: p.until } }));
  };

  it("counts_needs_you_like_the_shell_and_leaves_it_unnumbered_until_known", async () => {
    const fake = populate(new FakeDaemon());
    const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
    stops.push(() => {
      services.connection.stop();
      services.data.dispose();
    });
    mount(services);
    expect(screen.getByRole("tab", { name: "Needs you" })).toBeTruthy();
    services.connection.start();
    await until(() => services.connection.getSnapshot().status === "connected", "connected");
    expect(await screen.findByRole("tab", { name: "Needs you 1" })).toBeTruthy();
    expect(screen.getByText("1 waiting")).toBeTruthy();
  });

  it("sends_the_exact_typed_answer_with_a_key_and_a_deferred_question_is_in_held", async () => {
    const { fake } = await connected(questions);
    const row = (await screen.findByText("Which database?")).closest("li")!;
    expect(row).toHaveTextContent("Task: Task for q1");
    await userEvent.type(within(row).getByRole("textbox"), "  Use SQLite{Shift>}{Enter}{/Shift}then move later  {Enter}");
    await waitFor(() => expect(status()).toHaveTextContent("Answered: Task for q1."));
    const params = fake.callsTo("decisions.answer")[0]!.params as Record<string, unknown>;
    expect(params).toMatchObject({ question_id: "q1", answer: "  Use SQLite\nthen move later  " });
    expect(params.idempotency_key).toBeTruthy();
    await userEvent.click(screen.getByRole("tab", { name: /^Held/ }));
    expect(await screen.findByText("Question q2?")).toBeTruthy();
    expect(screen.getByText("Held until 21 November")).toBeTruthy();
  });

  it("does_not_send_a_blank_answer", async () => {
    const { fake } = await connected(questions);
    const row = (await screen.findByText("Which database?")).closest("li")!;
    await userEvent.type(within(row).getByRole("textbox"), "   {Enter}");
    expect(within(row).getByRole("button", { name: "Send answer" })).toBeDisabled();
    expect(fake.callsTo("decisions.answer")).toEqual([]);
  });

  it("defers_a_question_to_the_chosen_day", async () => {
    const { fake } = await connected(questions);
    const row = (await screen.findByText("Which database?")).closest("li")!;
    await userEvent.click(within(row).getAllByText("Defer")[0]!);
    const day = holdRange(new Date()).max;
    fireEvent.change(within(row).getByLabelText("Defer until"), { target: { value: day } });
    await userEvent.click(within(row).getByRole("button", { name: "Defer" }));
    await waitFor(() => expect(fake.callsTo("decisions.defer")).toHaveLength(1));
    expect(fake.callsTo("decisions.defer")[0]!.params).toMatchObject({ question_id: "q1", until: day });
    await waitFor(() => expect(status()).toHaveTextContent(/Deferred: Task for q1 until/));
  });

  it("keeps_the_typed_answer_when_the_daemon_refuses", async () => {
    await connected((f) => {
      questions(f);
      f.failNext("decisions.answer", { code: -32011, message: "closed" });
    });
    const row = (await screen.findByText("Which database?")).closest("li")!;
    await userEvent.type(within(row).getByRole("textbox"), "Postgres");
    await userEvent.click(within(row).getByRole("button", { name: "Send answer" }));
    expect(within(row).getByRole("button", { name: "Send answer" })).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(within(status()).getByRole("alert")).toHaveTextContent("That question is already closed. Nothing was changed."));
    expect(within(status()).getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(within(row).getByRole("textbox")).toHaveValue("Postgres");
  });

  it("turns_the_answer_off_with_the_reason_linked_without_the_approver_role", async () => {
    await connected((f) => {
      questions(f);
      f.approver = false;
    });
    const row = (await screen.findByText("Which database?")).closest("li")!;
    await userEvent.type(within(row).getByRole("textbox"), "Postgres");
    const send = within(row).getByRole("button", { name: "Send answer" });
    expect(send).toBeDisabled();
    expect(send).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
  });

  const answeredQ1: QuestionWire = {
    ...Q1,
    state: "answered",
    closing: { kind: "answer", text: "SQLite", recorded_at: "2026-11-19T09:00:00Z" },
    amendable: true,
    retractable: true,
  };

  it("amends a stored answer with Enter and keeps a Shift+Enter newline", async () => {
    let saved = answeredQ1;
    const { fake } = await connected((daemon) => {
      daemon.stub("decisions.list", { questions: [] });
      daemon.stub("decisions.recent", () => ({ questions: [saved] }));
      daemon.stub("decisions.amend", (params: Record<string, unknown>) => {
        saved = { ...saved, closing: { kind: "answer", text: String(params.answer), recorded_at: "2026-11-20T09:00:00Z", amended: true } };
        return { question: saved, delivery: "history_only" };
      });
    });
    const user = userEvent.setup();
    await user.click(screen.getByRole("tab", { name: "Resolved" }));
    expect(await screen.findByText("Your answer: SQLite")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Amend answer" }));
    const input = screen.getByRole("textbox", { name: "Amended answer" });
    expect(input).toHaveValue("SQLite");
    await user.type(input, "{Shift>}{Enter}{/Shift}for now{Enter}", { initialSelectionStart: 6, initialSelectionEnd: 6 });
    expect(input).toHaveAttribute("readonly");
    expect(screen.getByRole("button", { name: "Send amendment" })).not.toBeDisabled();
    expect(await screen.findByText("Answer amended in Review. It was not sent to the task.")).toBeVisible();
    expect(await screen.findByText("Your answer (amended): SQLite for now")).toBeVisible();
    await waitFor(() => expect(screen.getByRole("button", { name: "Amend answer" })).toHaveFocus());
    expect(fake.callsTo("decisions.amend")).toHaveLength(1);
    expect(fake.callsTo("decisions.amend")[0]?.params).toMatchObject({ question_id: "q1", answer: "SQLite\nfor now" });
  });

  it("reopens a question in Needs you only after confirming retraction", async () => {
    let retracted = false;
    const { fake } = await connected((daemon) => {
      daemon.stub("decisions.list", () => ({ questions: retracted ? [Q1] : [] }));
      daemon.stub("decisions.recent", () => ({ questions: retracted ? [] : [answeredQ1] }));
      daemon.stub("decisions.retract", () => {
        retracted = true;
        return { question: Q1 };
      });
      daemon.failNext("decisions.retract", {
        code: -32011,
        message: "An interrupt was requested. The answer is still in effect. Try retracting again when the task is waiting.",
      });
    });
    const user = userEvent.setup();
    await user.click(screen.getByRole("tab", { name: "Resolved" }));
    await user.click(await screen.findByRole("button", { name: "Retract answer" }));
    expect(screen.getByRole("dialog", { name: "Retract answer?" })).toHaveTextContent("This does not undo anything already done with your answer.");
    await user.keyboard("{Escape}");
    expect(fake.callsTo("decisions.retract")).toHaveLength(0);
    expect(screen.getByRole("button", { name: "Retract answer" })).toHaveFocus();
    await user.click(screen.getByRole("button", { name: "Retract answer" }));
    await user.click(screen.getByRole("button", { name: "Confirm retraction" }));
    expect(await within(status()).findByRole("alert")).toHaveTextContent("The answer is still in effect.");
    expect(screen.getByText("Your answer: SQLite")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Retract answer" }));
    await user.click(screen.getByRole("button", { name: "Confirm retraction" }));
    expect(await screen.findByText("Answer retracted. The question is open again.")).toBeVisible();
    await waitFor(() => expect(screen.getByRole("tab", { name: "Resolved" })).toHaveFocus());
    const requests = fake.callsTo("decisions.retract");
    expect(requests).toHaveLength(2);
    expect(requests[1]?.params).toMatchObject({ question_id: "q1" });
    expect(requests[1]?.params).not.toEqual(requests[0]?.params);
    await user.click(screen.getByRole("tab", { name: /^Needs you/ }));
    expect(await screen.findByRole("button", { name: "Send answer" })).toBeVisible();
  });

  it("explains why an answer cannot be retracted", async () => {
    await connected((daemon) => {
      daemon.stub("decisions.list", { questions: [] });
      daemon.stub("decisions.recent", { questions: [{ ...answeredQ1, retractable: false }] });
    });
    await userEvent.click(screen.getByRole("tab", { name: "Resolved" }));
    const retract = await screen.findByRole("button", { name: "Retract answer" });
    expect(retract).toBeDisabled();
    expect(retract).toHaveAccessibleDescription("This answer cannot be retracted.");
  });

  const holdWire = { id: "hold-1", subject_kind: "approval", subject_id: "task-1", until_date: "2026-11-21", state: "active" };
  const holds = (fake: FakeDaemon) => fake.stub("holds.list", { holds: [holdWire] });

  it("lists_a_held_candidate_under_held_and_releases_it_with_the_daemons_answer", async () => {
    const { fake } = await connected((f) => {
      holds(f);
      f.stub("holds.release", { hold: { ...holdWire, state: "released" } });
    });
    await userEvent.click(await screen.findByRole("tab", { name: /^Held/ }));
    expect(await screen.findByText("Held until 21 November")).toBeTruthy();
    await userEvent.click(await screen.findByRole("button", { name: "Release: task task-1" }));
    await waitFor(() => expect(status()).toHaveTextContent(/Released: task task-1/));
    expect(fake.callsTo("holds.release")[0]!.params).toMatchObject({ hold_id: "hold-1" });
  });

  it("turns_release_off_with_the_reason_linked_without_the_approver_role", async () => {
    const { fake } = await connected((f) => {
      holds(f);
      f.approver = false;
    });
    await userEvent.click(await screen.findByRole("tab", { name: /^Held/ }));
    const release = await screen.findByRole("button", { name: "Release: task task-1" });
    expect(release).toBeDisabled();
    expect(release).toHaveAccessibleDescription(APPROVER_REQUIRED_NOTICE);
    expect(fake.callsTo("holds.release")).toEqual([]);
  });

  it("says_nothing_was_changed_and_keeps_the_row_when_the_release_is_refused", async () => {
    const { fake } = await connected(holds);
    fake.failNext("holds.release", { code: -32010, message: "not found" });
    await userEvent.click(await screen.findByRole("tab", { name: /^Held/ }));
    const release = await screen.findByRole("button", { name: "Release: task task-1" });
    await userEvent.click(release);
    expect(release).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(within(status()).getByRole("alert")).toHaveTextContent("That hold has already ended. Nothing was changed."));
    expect(within(status()).getByRole("button", { name: "Retry" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Release: task task-1" })).toBeTruthy();
  });

  it("declare_repository_is_pending_in_its_row_and_says_what_it_declared", async () => {
    const undeclared = { workstream_id: "ws-1", workstream_title: "Post-MVP work", workstream_revision: 1, project_code: "alpha", project_name: "alpha" };
    const { fake } = await connected((f) => {
      f.projects = [{ id: "/work/alpha", code: "alpha" } as (typeof f.projects)[number]];
      f.stub("actions.pending", pendingIn(createProposal({ undeclared_repository: undeclared })));
      f.stub("workstreams.add_repository", { id: "ws-1", revision: 2 });
    });
    const row = (await screen.findByText("Create workstream: Post-MVP work")).closest("li")!;
    const declare = await within(row).findByRole("button", { name: /^Declare repository alpha/ });
    fake.delayNext("workstreams.add_repository", 120);
    await userEvent.click(declare);
    expect(declare).toHaveAttribute("aria-busy", "true");
    expect(await within(row).findByText("Repository alpha is declared on Post-MVP work.")).toBeTruthy();
  });

  it("a_refused_declaration_keeps_its_reason_in_the_row_and_retry_declares_again", async () => {
    const undeclared = { workstream_id: "ws-1", workstream_title: "Post-MVP work", workstream_revision: 1, project_code: "alpha", project_name: "alpha" };
    const { fake } = await connected((f) => {
      f.projects = [{ id: "/work/alpha", code: "alpha" } as (typeof f.projects)[number]];
      f.stub("actions.pending", pendingIn(createProposal({ undeclared_repository: undeclared })));
      f.stub("workstreams.add_repository", { id: "ws-1", revision: 2 });
    });
    fake.failNext("workstreams.add_repository", { code: -32010, message: "revision conflict" });
    const row = (await screen.findByText("Create workstream: Post-MVP work")).closest("li")!;
    await userEvent.click(await within(row).findByRole("button", { name: /^Declare repository alpha/ }));
    const alert = await within(row).findByRole("alert");
    await userEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Repository alpha is declared on Post-MVP work.")).toBeTruthy();
  });

  it("has_no_held_tab_and_never_reads_holds_when_the_daemon_has_no_holds_capability", async () => {
    const { fake } = await connected((f) => {
      holds(f);
      f.unknownCapabilities = ["holds"];
    });
    await screen.findByRole("tab", { name: /^Needs you/ });
    expect(screen.queryByRole("tab", { name: /^Held/ })).toBeNull();
    expect(fake.callsTo("holds.list")).toEqual([]);
  });

  const wire = (over: Record<string, unknown> = {}) => ({
    task_id: "t-1",
    number: 42,
    state: "open",
    head_sha: "abc123def4567890abc123def4567890abc12345",
    base_branch: "main",
    branch: "orchestrator/t-1",
    mergeable: "yes",
    required_total: 3,
    required_passed: 3,
    required_failed: 0,
    checks: [{ name: "build", result: "pass" }],
    title: "Retry the sync call",
    observed_age_secs: 40,
    merge: null,
    ...over,
  });
  const pullRow = (number: number) => screen.getByText(new RegExp(`^Pull request ${number}:`)).closest("li")!;

  it("lists_an_open_pull_request_under_needs_you_and_a_merged_one_under_resolved_without_refresh", async () => {
    await connected((f) => {
      f.stub("pulls.list", { pulls: [wire({ merge: { state: "issued", refusal: null } }), wire({ task_id: "t-2", number: 7, state: "merged", head_sha: "b".repeat(40) })] });
    });
    const open = await waitFor(() => pullRow(42));
    expect(within(open).getByText("PR")).toBeTruthy();
    expect(open).toHaveTextContent("Required checks 3 of 3 passed");
    expect(open).toHaveTextContent("Checking whether it merged");
    expect(screen.getByText(/^Pull request 7:/).closest("[role=tabpanel]")).toHaveAttribute("hidden");
    await userEvent.click(screen.getByRole("tab", { name: "Resolved" }));
    expect(screen.getByText(/^Pull request 7:/).closest("[role=tabpanel]")).not.toHaveAttribute("hidden");
    const merged = await waitFor(() => pullRow(7));
    expect(within(merged).getByText("Merged")).toBeTruthy();
    expect(within(merged).queryByRole("button", { name: /Refresh/ })).toBeNull();
  });

  it("renders_a_hostile_pull_request_title_and_check_name_as_plain_text", async () => {
    await connected((f) => {
      f.stub("pulls.list", {
        pulls: [wire({ title: '<a href="https://evil.example">click</a><img src=x onerror=alert(1)>', checks: [{ name: "<script>boom()</script>", result: "pass" }] })],
      });
    });
    const row = await waitFor(() => pullRow(42));
    expect(row).toHaveTextContent('<a href="https://evil.example">click</a>');
    expect(row).toHaveTextContent("<script>boom()</script>: Passed");
    expect(row.querySelector("a, img, script")).toBeNull();
  });

  it("refreshes_a_pull_request_once_and_waits_before_the_next_read", async () => {
    const { fake } = await connected((f) => {
      f.stub("pulls.list", { pulls: [wire({ required_passed: 1 })] });
      f.stub("pulls.refresh", wire({ required_passed: 3, observed_age_secs: 0 }));
    });
    await waitFor(() => pullRow(42));
    await userEvent.click(screen.getByRole("button", { name: "Refresh pull request 42" }));
    expect(screen.getByRole("button", { name: "Refresh pull request 42" })).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(status()).toHaveTextContent("Read pull request 42 again: Required checks 3 of 3 passed."));
    expect(fake.callsTo("pulls.refresh")).toHaveLength(1);
    const again = screen.getByRole("button", { name: "Refresh pull request 42" });
    expect(again).toBeDisabled();
    expect(again).toHaveAccessibleDescription(/available again in about 10 seconds/);
  });

  const feedbackItem = (over: Partial<PullRequestFeedbackItemWire>): PullRequestFeedbackItemWire => ({
    task_id: "t-1",
    project_id: ALPHA,
    number: 42,
    url: "https://github.com/acme/app/pull/42",
    fetched_at_ms: null,
    next_poll_at_ms: 0,
    observed_at_ms: null,
    fault: null,
    feedback: { reviews: [], comments: [], threads: [], complete: true },
    new_keys: [],
    ...over,
  });

  it("scopes_pull_request_feedback_to_the_project_the_queue_filters_to", async () => {
    await connected(
      (fake) => {
        fake.stub("pulls.list", { pulls: [wire({ task_id: "t-run", number: 42 }), wire({ task_id: "t-free", number: 7 })] });
        fake.stub("pulls.feedback", {
          items: [
            feedbackItem({ task_id: "t-run", project_id: ALPHA, number: 42 }),
            feedbackItem({ task_id: "t-free", project_id: BETA, number: 7, url: "https://github.com/acme/beta/pull/7" }),
          ],
        });
      },
      populate,
      { name: "global", view: "review", projectId: ALPHA },
    );
    const feedbackHeading = (number: number) => screen.queryByRole("heading", { name: `PR #${number}` });
    await waitFor(() => expect(feedbackHeading(42)).not.toBeNull());
    expect(feedbackHeading(7)).toBeNull();

    const project = screen.getByRole("combobox", { name: "Repository" });
    await userEvent.selectOptions(project, "");
    await waitFor(() => expect(feedbackHeading(7)).not.toBeNull());
    expect(feedbackHeading(42)).not.toBeNull();

    await userEvent.selectOptions(project, BETA);
    await waitFor(() => expect(feedbackHeading(42)).toBeNull());
    expect(feedbackHeading(7)).not.toBeNull();
  });

  it("offers_every_registered_project_even_one_with_no_queue_items", async () => {
    await connected(
      (fake) => {
        fake.stub("pulls.list", { pulls: [] });
        fake.stub("pulls.feedback", { items: [feedbackItem({ task_id: "t-old", project_id: BETA, number: 7 })] });
      },
      populate,
    );
    const project = await screen.findByRole("combobox", { name: "Repository" });
    await waitFor(() => expect(within(project).queryByRole("option", { name: "beta" })).not.toBeNull());
    await userEvent.selectOptions(project, BETA);
    expect(await screen.findByRole("heading", { name: "PR #7" })).toBeTruthy();
  });

  it("has_no_pull_requests_and_never_asks_when_the_daemon_has_no_landing_capability", async () => {
    const { fake } = await connected((f) => {
      f.unknownCapabilities = ["landing"];
    });
    await screen.findByRole("tab", { name: /^Needs you/ });
    expect(screen.queryByText(/^Pull request/)).toBeNull();
    expect(fake.callsTo("pulls.list")).toEqual([]);
  });

  const createProposal = (over: Record<string, unknown> = {}) => ({
    id: "p-ask",
    turn_id: "turn-1",
    index: 0,
    kind: "workstream.create",
    params: { title: "Post-MVP work" },
    digest: "d".repeat(64),
    subject: "workstream.create:p-ask",
    depends_on: null,
    state: "pending",
    result_ref: null,
    error_code: null,
    created_at: "2026-11-30T02:24:00Z",
    updated_at: "2026-11-30T02:24:00Z",
    target: { project_name: "motif-mcao-cloud" },
    scope: { kind: "global" },
    ...over,
  });
  const pendingIn = (...proposals: Array<Record<string, unknown>>) => ({ proposals, more: false });
  const ASK_CREATE = "Ask about this: create workstream Post-MVP work";

  it("asks_about_a_global_proposal_in_the_global_chat_and_opens_its_card", async () => {
    const { services } = await connected((fake) => fake.stub("actions.pending", pendingIn(createProposal())));
    await userEvent.click(await screen.findByRole("button", { name: ASK_CREATE }));
    expect(services.drafts.workspace().target).toBe("global");
    expect(services.drafts.workspaceDraft("global")).toBe('About your pending card "Create workstream: Post-MVP work" (proposal p-ask): ');
    expect(services.router.getSnapshot()).toStrictEqual({ name: "global", view: "workspace", proposalId: "p-ask" });
  });

  it("appends_the_ask_to_a_draft_already_written_for_that_chat", async () => {
    const { services } = await connected((fake) => fake.stub("actions.pending", pendingIn(createProposal())));
    services.drafts.setWorkspaceDraft("global", "Why is this held?");
    await userEvent.click(await screen.findByRole("button", { name: ASK_CREATE }));
    expect(services.drafts.workspaceDraft("global")).toBe(
      'Why is this held?\n\nAbout your pending card "Create workstream: Post-MVP work" (proposal p-ask): ',
    );
  });

  it("offers_no_ask_about_a_pending_card_of_a_removed_repository_coordinator", async () => {
    const project = { kind: "project", project_id: ALPHA };
    await connected((fake) => fake.stub("actions.pending", pendingIn(createProposal({ id: "p-proj", scope: project }))));
    const row = (await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" })).closest("li")!;
    expect(within(row).getByText("Removed repository coordinator")).toBeTruthy();
    expect(within(row).queryByRole("button", { name: /^Ask about this:/ })).toBeNull();
  });

  it("asks_about_a_decided_proposal_from_resolved_and_names_its_decided_state", async () => {
    const executed = createProposal({ state: "executed", updated_at: "2026-11-30T03:00:00Z" });
    const { services } = await connected((fake) => {
      fake.stub("actions.pending", pendingIn(createProposal()));
      fake.stub("actions.resolve", { proposal: executed });
    });
    await userEvent.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await userEvent.click(screen.getByRole("tab", { name: /^Resolved/ }));
    await userEvent.click(await screen.findByRole("button", { name: ASK_CREATE }));
    expect(services.drafts.workspaceDraft("global")).toBe('About your executed card "Create workstream: Post-MVP work" (proposal p-ask): ');
    expect(services.router.getSnapshot()).toStrictEqual({ name: "global", view: "workspace", proposalId: "p-ask" });
  });

  it("offers_no_ask_about_a_decided_card_of_a_removed_repository_coordinator_and_names_its_origin", async () => {
    const project = { kind: "project", project_id: ALPHA };
    const executed = createProposal({ id: "p-proj", scope: project, state: "executed", updated_at: "2026-11-30T03:00:00Z" });
    await connected((fake) => {
      fake.stub("actions.pending", pendingIn(createProposal({ id: "p-proj", scope: project })));
      fake.stub("actions.resolve", { proposal: executed });
    });
    await userEvent.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await userEvent.click(screen.getByRole("tab", { name: /^Resolved/ }));
    const row = (await screen.findByText("Create workstream: Post-MVP work")).closest("li")!;
    expect(within(row).getByText("Removed repository coordinator")).toBeTruthy();
    expect(within(row).queryByRole("button", { name: /^Ask about this:/ })).toBeNull();
  });

  it("asks_about_a_task_question_on_its_task_page_and_fills_that_questions_task_draft", async () => {
    const { services } = await connected(
      (f) => {
        f.stub("decisions.list", { questions: [Q("q1", { task_id: "t-run", task_title: "Run the sync", question: "Which database?" })] });
      },
      populate,
    );
    await userEvent.click(await screen.findByRole("button", { name: "Ask about this: Run the sync" }));
    expect(services.drafts.taskDraft("q1")).toBe('About your question "Which database?" (question q1): ');
    expect(services.router.getSnapshot()).toStrictEqual({ name: "task", projectId: ALPHA, taskId: "t-run", questionId: "q1" });
  });

  it("asks_about_the_second_open_question_of_a_task_by_naming_that_question_in_the_route", async () => {
    const { services } = await connected(
      (f) => {
        f.stub("decisions.list", {
          questions: [
            Q("q-a", { task_id: "t-run", task_title: "Run the sync", question: "Which database?" }),
            Q("q-b", { task_id: "t-run", task_title: "Run the sync", question: "Which schema?" }),
          ],
        });
      },
      populate,
    );
    const second = await waitFor(() => within(rowOf("question", "Which schema?")).getByRole("button", { name: /^Ask about this:/ }));
    await userEvent.click(second);
    expect(services.drafts.taskDraft("q-b")).toBe('About your question "Which schema?" (question q-b): ');
    expect(services.drafts.taskDraft("q-a")).toBe("");
    expect(services.router.getSnapshot()).toStrictEqual({ name: "task", projectId: ALPHA, taskId: "t-run", questionId: "q-b" });
  });

  it("asks_about_a_conversation_question_in_its_workstream_chat_and_names_the_question_card_to_focus", async () => {
    const { services } = await connected(
      (f) => {
        f.stub("decisions.list", { questions: [Q("q2", { task_id: null, task_title: "", scope: "conversation:workstream:ws-1", question: "Which branch?" })] });
      },
      populate,
    );
    await userEvent.click(await screen.findByRole("button", { name: "Ask about this: Conversation decision" }));
    expect(services.drafts.workspace().target).toBe("workstream:ws-1");
    expect(services.drafts.workspaceDraft("workstream:ws-1")).toBe('About your question "Which branch?" (question q2): ');
    expect(services.router.getSnapshot()).toStrictEqual({ name: "global", view: "workspace", proposalId: "q2" });
  });

  it("offers_no_ask_about_for_a_question_raised_in_a_suspended_workstream_but_does_for_an_active_one", async () => {
    await connected(
      (f) => {
        f.stub("decisions.list", {
          questions: [
            Q("q-active", { task_id: null, task_title: "", scope: "conversation:workstream:ws-1", question: "Active chat?" }),
            Q("q-suspended", { task_id: null, task_title: "", scope: "conversation:workstream:ws-2", question: "Suspended chat?" }),
          ],
        });
      },
      populate,
    );
    await waitFor(() => within(rowOf("question", "Active chat?")).getByRole("button", { name: /^Ask about this:/ }));
    expect(within(rowOf("question", "Suspended chat?")).queryByRole("button", { name: /^Ask about this:/ })).toBeNull();
  });

  it("offers_no_ask_about_for_a_question_in_a_removed_repository_chat_but_does_for_a_workstream_one", async () => {
    await connected(
      (f) => {
        f.stub("decisions.list", {
          questions: [
            Q("q-removed", { task_id: null, task_title: "", scope: `conversation:project:${ALPHA}`, question: "Removed chat?" }),
            Q("q-kept", { task_id: null, task_title: "", scope: "conversation:workstream:ws-1", question: "Kept chat?" }),
          ],
        });
      },
      populate,
    );
    await waitFor(() => within(rowOf("question", "Kept chat?")).getByRole("button", { name: /^Ask about this:/ }));
    expect(within(rowOf("question", "Removed chat?")).queryByRole("button", { name: /^Ask about this:/ })).toBeNull();
  });

  it("offers_no_ask_about_for_a_question_with_no_task_and_no_chat_scope", async () => {
    await connected(
      (f) => {
        f.stub("decisions.list", { questions: [Q("q3", { task_id: null, task_title: "", scope: null, question: "Orphan?" })] });
      },
      populate,
    );
    expect(await screen.findByText("Orphan?")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Ask about this:/ })).toBeNull();
  });

  it("refreshes_waiting_count_on_mount_and_on_refresh_click_when_proposals_arrive_after_connect", async () => {
    const fake = populate(new FakeDaemon());
    let pending = [] as Array<Record<string, unknown>>;
    fake.stub("actions.pending", () => ({ proposals: pending, more: false }));
    const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
    stops.push(() => {
      services.connection.stop();
      services.data.dispose();
    });
    services.connection.start();
    await until(() => services.connection.getSnapshot().status === "connected" && services.data.getSnapshot().proposals.status === "ready", "initial proposals loaded");

    const makeProposal = (id: string) => ({
      id,
      turn_id: "turn-1",
      index: 0,
      kind: "workstream.create",
      params: { title: `Stream ${id}`, summary: "Summary" },
      digest: id.repeat(16).slice(0, 64),
      subject: `workstream.create:${id}`,
      state: "pending",
      created_at: "2026-12-04T03:34:25Z",
      updated_at: "2026-12-04T03:34:25Z",
      scope: { kind: "global" },
    });
    pending = [makeProposal("p1")];
    mount(services);
    expect(await screen.findByText("Create workstream: Stream p1")).toBeTruthy();
    expect(await screen.findByRole("tab", { name: "Needs you 2" })).toBeTruthy();
    expect(screen.getByText("2 waiting")).toBeTruthy();

    pending = [makeProposal("p1"), makeProposal("p2")];
    await userEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(await screen.findByRole("tab", { name: "Needs you 3" })).toBeTruthy();
    expect(screen.getByText("3 waiting")).toBeTruthy();
  });
});
