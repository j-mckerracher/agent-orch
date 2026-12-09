import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { ActionProposalWire } from "../../../daemon/types";
import { ALL_CAPABILITIES } from "../../../daemon/types";
import { createFixtureSources } from "../../../sources/fixtures";
import { populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { CODEX_CATALOG, stubActionsResolve, stubConversation } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { CHOICE_PREFERENCE_KEY } from "./modelChoice";
import { WorkspaceView } from "./WorkspaceView";

const at = "2026-11-10T21:00:00Z";

function build(options: { fake?: FakeDaemon } = {}): Services {
  return createServices({
    connector: options.fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
}

async function mountLive(services: Services) {
  const user = userEvent.setup();
  render(
    <ServicesProvider services={services}>
      <WorkspaceView />
    </ServicesProvider>,
  );
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  return user;
}

const liveDaemon = () => populate(new FakeDaemon());
const created: Services[] = [];
const track = (services: Services) => (created.push(services), services);

afterEach(() => {
  for (const services of created.splice(0)) services.connection.stop();
});

async function pickTarget(user: ReturnType<typeof userEvent.setup>, name: RegExp) {
  const button = screen.getByRole("button", { name: /Choose conversation target/ });
  if (button.getAttribute("aria-expanded") !== "true") await user.click(button);
  await user.click(await screen.findByRole("radio", { name }));
}

async function pickGlobal(user: ReturnType<typeof userEvent.setup>) {
  await pickTarget(user, /Global orchestrator/);
}

/** Holds every `actions.resolve` call until the returned release runs, so a test can watch the in-flight state. */
function gateResolve(services: Services): () => void {
  let release: () => void = () => undefined;
  const open = new Promise<void>((done) => {
    release = () => done();
  });
  const source = services.surfaces.conversation;
  const real = source.resolve.bind(source);
  source.resolve = async (proposalId, decision, digest) => {
    await open;
    return real(proposalId, decision, digest);
  };
  return release;
}

/** One proposed workstream creation in the Global conversation's first turn, as the daemon lists it. */
function proposal(over: Partial<ActionProposalWire> = {}): ActionProposalWire {
  return {
    id: "proposal-1",
    turn_id: "turn-1",
    index: 0,
    kind: "workstream.create",
    params: { kind: "workstream.create", title: "Post-MVP work", summary: "" },
    digest: "digest-1",
    depends_on: null,
    state: "pending",
    result_ref: null,
    error_code: null,
    created_at: at,
    updated_at: at,
    ...over,
  };
}

/** One proposed task in the Global conversation's first turn, as the daemon lists it. */
function taskProposal(over: Partial<ActionProposalWire> = {}): ActionProposalWire {
  return proposal({
    kind: "task.propose",
    params: {
      kind: "task.propose",
      project: "p-3fa9c1d2",
      objective: "Add unit tests for the retry module.\nRun them locally.",
      agent: "codex",
      task_kind: "Implement",
      delivery: "LocalReview",
    },
    denial: null,
    target: { project_name: "alpha" },
    ...over,
  });
}

/** Sends one message in Global and waits for the stubbed reply, so the proposals sit under it. */
async function sendAndReply(user: ReturnType<typeof userEvent.setup>) {
  await user.type(await screen.findByRole("textbox", { name: "Message Global orchestrator" }), "hello");
  await user.click(screen.getByRole("button", { name: "Send message to Global orchestrator" }));
  return screen.findByText("Hello from the runtime.");
}

function cardNamed(name: string): HTMLElement {
  return screen.getByRole("article", { name });
}

function pillOf(card: HTMLElement): HTMLElement {
  return card.querySelector<HTMLElement>(".ui-pill") as HTMLElement;
}

describe("orchestrator action cards over the daemon stub", () => {
  it("renders one card per proposal under its reply with the exact canonical fields as a list", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    const reply = await sendAndReply(user);

    const card = cardNamed("Proposed: Create workstream");
    expect(screen.getAllByRole("article", { name: /^Proposed:/ })).toHaveLength(1);
    // The compact card shows the first two facts; Details lists every field.
    const factsOf = (root: Element) =>
      Array.from(root.querySelectorAll("dt")).map((term) => [term.textContent, term.nextElementSibling?.textContent]);
    const expected = [
      ["Title", "Post-MVP work"],
      ["Summary", "(none)"],
    ];
    expect(factsOf(card.querySelector(".ws-action-fields")!)).toEqual(expected);
    expect(factsOf(card.querySelector(".ws-action-details")!)).toEqual(expected);
    expect(reply.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("styles Approve green and Reject red even for destructive proposals", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal({
        kind: "workstream.update",
        params: { workstream_id: "ws-1", expected_revision: 2, state: "archived" },
      }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const approve = await screen.findByRole("button", { name: /^Approve:/ });
    const reject = screen.getByRole("button", { name: /^Reject:/ });
    expect(approve).toHaveClass("ui-btn-approve");
    expect(reject).toHaveClass("ui-btn-danger");
  });

  it("approves once through actions.resolve and disables both buttons while in flight", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);
    const release = gateResolve(services);

    await user.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    expect(screen.getByRole("button", { name: "Approve: create workstream Post-MVP work" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("button", { name: "Reject: create workstream Post-MVP work" })).toBeDisabled();
    expect(screen.getByText("Sending your decision…")).toBeInTheDocument();
    expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Pending approval");
    expect(fake.callsTo("actions.resolve")).toHaveLength(0);

    release();
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Created"));
    expect(fake.callsTo("actions.resolve")).toHaveLength(1);
    expect(fake.callsTo("actions.resolve")[0]!.params).toMatchObject({ proposal_id: "proposal-1", decision: "approve" });
  });

  it("reuses the key after a timeout and mints a new one after idempotency-in-progress", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    // The first call never answers and times out; the second is refused as in progress; the third succeeds.
    fake.failNext("actions.resolve", "hang");
    fake.failNext("actions.resolve", { code: -32014, message: "decision in progress" });
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);
    const approve = () => screen.getByRole("button", { name: "Approve: create workstream Post-MVP work" });

    await user.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    expect(
      (await screen.findAllByText(/The daemon did not answer\. Your decision may have been recorded/)).length,
    ).toBeGreaterThan(0);
    await waitFor(() => expect(approve()).toBeEnabled());

    await user.click(approve());
    expect(
      (await screen.findAllByText("Still finishing. Refresh to see the result, then try again if it is still pending.")).length,
    ).toBeGreaterThan(0);
    await waitFor(() => expect(approve()).toBeEnabled());

    await user.click(approve());
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Created"));
    const keys = fake.callsTo("actions.resolve").map((call) => (call.params as Record<string, unknown>).idempotency_key);
    expect(keys).toHaveLength(3);
    expect(keys[1]).toBe(keys[0]);
    expect(keys[2]).not.toBe(keys[0]);
  });

  it("keeps an in-flight decision when the target changes and comes back", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);
    const release = gateResolve(services);

    await user.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await pickTarget(user, /Session hardening orchestrator/);
    await pickTarget(user, /Global orchestrator/);

    const approve = await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" });
    expect(approve).toBeDisabled();
    expect(screen.getByText("Sending your decision…")).toBeInTheDocument();

    release();
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Created"));
    expect(fake.callsTo("actions.resolve")).toHaveLength(1);
  });

  it("shows Created with Open workstream only after the daemon confirms execution", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    await user.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Created"));
    const link = within(cardNamed("Proposed: Create workstream")).getByRole("link", { name: "Open workstream" });
    expect(link.getAttribute("href")).toMatch(/^#\/workstreams\?workstream=/);
    expect(screen.queryByRole("button", { name: /^Approve:/ })).toBeNull();
  });

  it("shows Rejected after the daemon confirms the rejection", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    await user.click(await screen.findByRole("button", { name: "Reject: create workstream Post-MVP work" }));
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create workstream"))).toHaveTextContent("Rejected"));
    expect(within(cardNamed("Proposed: Create workstream")).queryAllByRole("button")).toHaveLength(0);
    expect(screen.getByText("You rejected this. Nothing was changed.")).toBeInTheDocument();
  });

  it("renders Approved, Superseded, Expired and an unknown state as text and a glyph without buttons", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal({ id: "p-approved", state: "approved", params: { kind: "workstream.create", title: "A", summary: "" } }),
      proposal({ id: "p-superseded", state: "superseded", params: { kind: "workstream.create", title: "B", summary: "" } }),
      proposal({ id: "p-expired", state: "expired", params: { kind: "workstream.create", title: "C", summary: "" } }),
      proposal({ id: "p-unknown", state: "archived-later", params: { kind: "workstream.create", title: "D", summary: "" } }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const cards = await screen.findAllByRole("article", { name: "Proposed: Create workstream" });
    expect(cards).toHaveLength(4);
    expect(cards.map((card) => pillOf(card).textContent)).toEqual([
      "iApproved, running",
      "–Superseded",
      "!Expired",
      "–Unknown state: archived-later",
    ]);
    for (const card of cards) expect(within(card).queryAllByRole("button")).toHaveLength(0);
  });

  it("shows a stale_revision failure in plain words", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal({
        kind: "workstream.update",
        state: "failed",
        error_code: "stale_revision",
        params: { kind: "workstream.update", workstream_id: "ws-1", expected_revision: 1, title: "Renamed" },
      }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const card = await screen.findByRole("article", { name: "Proposed: Update workstream" });
    expect(within(card).getByText("A newer change to this workstream exists. Ask the orchestrator to propose again.")).toBeInTheDocument();
  });

  it("shows the daemon's failure detail under a failed card, and no detail line when the daemon sent none", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      taskProposal({
        state: "failed",
        error_code: "invalid",
        error_detail: "The base cannot be selected. Re-register the repository at its real checkout.",
      }),
      taskProposal({ id: "proposal-2", index: 1, digest: "digest-2", state: "failed", error_code: "invalid" }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const [withDetail, withoutDetail] = await screen.findAllByRole("article", { name: "Proposed: Create task" });
    expect(within(withDetail!).getByText("The base cannot be selected. Re-register the repository at its real checkout.")).toBeInTheDocument();
    expect(withoutDetail!.querySelector(".ws-action-detail")).toBeNull();
  });

  it("names the full folder of a card's project in its Details, and no folder for a project no row names", async () => {
    const fake = liveDaemon();
    fake.projects = [{ id: "/work/alpha", code: "p-3fa9c1d2" }];
    const state = stubConversation(fake, "completed");
    state.proposals = [
      taskProposal(),
      taskProposal({
        id: "proposal-2",
        index: 1,
        digest: "digest-2",
        params: { kind: "task.propose", project: "p-00000000", objective: "Other project.", agent: "codex", task_kind: "Implement", delivery: "LocalReview" },
      }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const [known, unknown] = await screen.findAllByRole("article", { name: "Proposed: Create task" });
    expect(within(known!).getByText("/work/alpha")).toBeInTheDocument();
    expect(within(unknown!).queryByText(/\/work\//)).toBeNull();
  });

  it("keeps a dependent objective's Approve disabled until its workstream is created", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal(),
      proposal({
        id: "proposal-2",
        index: 1,
        kind: "objective.add",
        depends_on: "proposal-1",
        params: { kind: "objective.add", workstream_ref: "proposal-1", title: "Ship it", description: "", gates: [] },
      }),
    ];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const child = await screen.findByRole("button", { name: "Approve: add objective Ship it" });
    expect(child).toBeDisabled();
    expect(screen.getByText("Approve “Create workstream: Post-MVP work” first. This objective goes into that workstream.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Approve: add objective Ship it" })).toBeEnabled());
  });

  it("shows proposal_not_pending and proposal_not_found on the card and reloads", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const reads = fake.callsTo("conversations.get").length;
    fake.failNext("actions.resolve", { code: -32022, message: "proposal is not pending" });
    const card = await screen.findByRole("article", { name: "Proposed: Create workstream" });
    await user.click(within(card).getByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    // The card shows the reason as an alert beside its buttons.
    expect(await within(card).findByRole("alert")).toHaveTextContent("This proposal was already decided. Showing the daemon's current state.");
    await waitFor(() => expect(fake.callsTo("conversations.get").length).toBeGreaterThan(reads));

    fake.failNext("actions.resolve", { code: -32021, message: "proposal not found" });
    await user.click(within(card).getByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    expect(await within(card).findByText("This proposal no longer exists. The conversation history may have been cleared.")).toBeInTheDocument();
  });

  it("names buttons after the action, announces the outcome politely and keeps focus on the card", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    await user.click(await screen.findByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await waitFor(() => expect(document.querySelector(".ws-feedback")).toHaveTextContent("Created workstream “Post-MVP work”."));
    expect(document.querySelector(".ws-feedback")?.getAttribute("aria-live")).toBe("polite");
    await waitFor(() => expect(cardNamed("Proposed: Create workstream")).toHaveFocus());
  });

  it("shows the unreadable-block notice when the turn's action_block is rejected", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "running");
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await user.type(await screen.findByRole("textbox", { name: "Message Global orchestrator" }), "hello");
    await user.click(screen.getByRole("button", { name: "Send message to Global orchestrator" }));
    await screen.findByText(/Waiting for the orchestrator.s reply…/);

    state.finishRunning(null, "Here is the plan.");
    state.turn = {
      ...state.turn!,
      action_block: "rejected",
      action_rejections: "action_block_parse_error: malformed",
    };
    expect(await screen.findByText(/action block in this reply was rejected/, undefined, { timeout: 5000 })).toBeInTheDocument();
    expect(screen.getByText("action_block_parse_error: malformed")).toBeInTheDocument();
    expect(screen.queryByRole("article", { name: /^Proposed:/ })).toBeNull();
  });

  it("lists what the daemon recorded for each action of a reply, whatever the reply says about them", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "running");
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await user.type(await screen.findByRole("textbox", { name: "Message Global orchestrator" }), "hello");
    await user.click(screen.getByRole("button", { name: "Send message to Global orchestrator" }));
    await screen.findByText(/Waiting for the orchestrator.s reply…/);

    state.finishRunning(null, "I created the workstream and proposed the rest.");
    const completed = state.entries.find((entry) => entry.kind === "turn_completed")!;
    completed.action_outcomes = [
      { disposition: "executed", position: 0, kind: "workstream.create", result_ref: "workstream-alpha" },
      { disposition: "pending_approval", position: 1, kind: "task.propose", proposal_id: "p-1" },
      { disposition: "refused", position: 2, kind: "task.propose", reason: "action_denied: delivery_not_authorized" },
      { disposition: "parse_failed", position: 3, kind: "memory.set", reason: "invalid_field:key" },
    ];
    const recorded = await screen.findByRole(
      "region",
      { name: "What the daemon recorded for this reply" },
      { timeout: 5000 },
    );
    expect(recorded).toHaveTextContent("Done: workstream.create");
    expect(recorded).toHaveTextContent("Waiting for your approval: task.propose");
    expect(recorded).toHaveTextContent("Refused: task.propose — action_denied: delivery_not_authorized");
    expect(recorded).toHaveTextContent("Not read: memory.set — invalid_field:key");
    expect(screen.queryByText(/action block in this reply was rejected/)).toBeNull();
  });

  it("shows no card or notice when the daemon lacks orchestrator_actions, and chat still works", async () => {
    const fake = liveDaemon();
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "orchestrator_actions");
    const state = stubConversation(fake, "completed");
    state.proposals = [proposal()];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    expect(screen.queryByRole("article", { name: /^Proposed:/ })).toBeNull();
    expect(screen.queryByText(/Proposed:/)).toBeNull();
    expect(fake.callsTo("conversations.send")).toHaveLength(1);
  });

  it("keeps working against a daemon that sends no proposals field", async () => {
    const fake = liveDaemon();
    stubConversation(fake, "completed");
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    expect(screen.queryByRole("article", { name: /^Proposed:/ })).toBeNull();
    expect(screen.getByText("Hello from the runtime.")).toBeInTheDocument();
  });

  it("shows no actions note in any mode, since every permission level can propose actions", async () => {
    const note = "Action proposals are off in this mode. The orchestrator can answer, but it cannot propose changes.";
    window.localStorage.clear();
    window.localStorage.setItem(CHOICE_PREFERENCE_KEY, JSON.stringify({ agent: "codex" }));
    const fake = liveDaemon();
    fake.stub("agents.catalog", [CODEX_CATALOG]);
    stubConversation(fake, "completed");
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);

    await user.click(screen.getByRole("button", { name: /Chat mode:/ }));
    const permission = () => within(screen.getByRole("group", { name: "Permission" }));
    await user.click(permission().getByRole("radio", { name: /^Full access/ }));
    await user.click(await screen.findByRole("button", { name: "Use Full" }));
    expect(screen.queryByText(note)).toBeNull();

    await user.click(screen.getByRole("button", { name: /Chat mode:/ }));
    expect(permission().getByRole("radio", { name: /^Full access/ })).toBeChecked();
    await user.click(permission().getByRole("radio", { name: /^Read only/ }));
    expect(permission().getByRole("radio", { name: /^Read only/ })).toBeChecked();
    expect(screen.queryByText(note)).toBeNull();

    cleanup();
    window.localStorage.clear();
    const fixtures = track(build());
    render(
      <ServicesProvider services={fixtures}>
        <WorkspaceView />
      </ServicesProvider>,
    );
    await screen.findByRole("article", { name: "Proposed: Create workstream" });
    expect(screen.queryByText(note)).toBeNull();
  });

  it("fixture mode renders fixture cards; Approve says Fixture data: nothing was created", async () => {
    const services = track(build());
    render(
      <ServicesProvider services={services}>
        <WorkspaceView />
      </ServicesProvider>,
    );
    const user = userEvent.setup();
    const card = await screen.findByRole("article", { name: "Proposed: Create workstream" });
    expect(within(card).getByText("Fixture data")).toBeInTheDocument();

    await user.click(within(card).getByRole("button", { name: "Approve: create workstream Post-MVP work" }));
    await waitFor(() => expect(document.querySelector(".ws-feedback")).toHaveTextContent("Fixture data: nothing was created."));
    expect(within(card).getByText("Fixture data: nothing was created.")).toBeInTheDocument();
    expect(pillOf(card)).toHaveTextContent("Pending approval");
  });

  it("renders a proposed task as a card with its exact parameters, one list entry per objective line and the fixed policy rows", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [taskProposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    const reply = await sendAndReply(user);

    const card = cardNamed("Proposed: Create task");
    // The compact card shows two facts; the full field list is under Details.
    expect(Array.from(card.querySelectorAll(".ws-action-fields")[0]!.querySelectorAll("dt")).map((term) => term.textContent)).toEqual([
      "Repository",
      "Task",
    ]);
    const details = card.querySelector<HTMLElement>(".ws-action-details")!;
    expect(within(card).getByText("Details")).toBeInTheDocument();
    const row = (label: string) =>
      Array.from(details.querySelectorAll("dt")).find((term) => term.textContent === label)?.nextElementSibling?.textContent;
    expect(Array.from(details.querySelectorAll("dt")).map((term) => term.textContent)).toEqual([
      "Repository",
      "Task",
      "Permission",
      "Delivery",
      "Agent",
      "Task kind",
      "Autonomy",
      "Verification",
    ]);
    expect(row("Repository")).toBe("alpha (p-3fa9c1d2)");
    expect(row("Agent")).toBe("codex");
    expect(row("Permission")).toBe("Auto (default)");
    expect(row("Delivery")).toBe("LocalReview");
    expect(row("Autonomy")).toBe("Approval required, fixed by the app");
    expect(row("Verification")).toBe("None, fixed by the app");
    expect(within(details).getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      "Add unit tests for the retry module.",
      "Run them locally.",
    ]);
    expect(pillOf(card)).toHaveTextContent("Pending approval");
    expect(within(card).getByRole("button", { name: "Approve: create task Add unit tests for the retry module. Run them locally." })).toBeEnabled();
    expect(within(card).getByRole("button", { name: "Reject: create task Add unit tests for the retry module. Run them locally." })).toBeEnabled();
    expect(reply.compareDocumentPosition(card) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("approves a proposed task once with a key, disables both buttons while in flight and then says Queued", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [taskProposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);
    const release = gateResolve(services);
    const approve = "Approve: create task Add unit tests for the retry module. Run them locally.";

    await user.click(await screen.findByRole("button", { name: approve }));
    expect(screen.getByRole("button", { name: approve })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("button", { name: /^Reject: create task/ })).toBeDisabled();
    expect(screen.getByText("Sending your decision…")).toBeInTheDocument();
    expect(fake.callsTo("actions.resolve")).toHaveLength(0);

    release();
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Create task"))).toHaveTextContent("Queued"));
    expect(fake.callsTo("actions.resolve")).toHaveLength(1);
    const params = fake.callsTo("actions.resolve")[0]!.params as Record<string, unknown>;
    expect(params).toMatchObject({ proposal_id: "proposal-1", decision: "approve", digest: "digest-1" });
    expect(typeof params.idempotency_key).toBe("string");
    expect(within(cardNamed("Proposed: Create task")).queryAllByRole("button")).toHaveLength(0);
    expect(
      within(cardNamed("Proposed: Create task")).getByText(
        "Created and queued task “Add unit tests for the retry module. Run them locally.”. Open the task to follow it.",
      ),
    ).toBeInTheDocument();
  });

  it("announces a task approval once in the polite region and keeps focus on the card", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [taskProposal()];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    await user.click(await screen.findByRole("button", { name: /^Approve: create task/ }));
    await waitFor(() =>
      expect(document.querySelector(".ws-feedback")).toHaveTextContent(
        "Created and queued task “Add unit tests for the retry module. Run them locally.”. Open the task to follow it.",
      ),
    );
    expect(document.querySelector(".ws-feedback")?.querySelectorAll("[role=status]")).toHaveLength(1);
    expect(document.querySelector(".ws-feedback")?.getAttribute("aria-live")).toBe("polite");
    expect(cardNamed("Proposed: Create task").getAttribute("aria-live")).toBe("off");
    await waitFor(() => expect(cardNamed("Proposed: Create task")).toHaveFocus());
  });

  it("says Cancellation requested, never Cancelled, once a task cancel is approved", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal({
        kind: "task.cancel",
        params: { kind: "task.cancel", task_id: "t-run" },
        target: { task_title: "Add refresh-token expiry", task_state: "Running" },
      }),
    ];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    await user.click(await screen.findByRole("button", { name: "Approve: cancel task Add refresh-token expiry" }));
    await waitFor(() => expect(pillOf(cardNamed("Proposed: Cancel task"))).toHaveTextContent("Cancellation requested"));
    const card = cardNamed("Proposed: Cancel task");
    expect(within(card).getByText("Cancellation requested for “Add refresh-token expiry”. The task stops when its agent confirms.")).toBeInTheDocument();
    expect(card.textContent).not.toMatch(/cancelled/i);
    expect(document.querySelector(".ws-feedback")).toHaveTextContent("Cancellation requested for “Add refresh-token expiry”.");
  });

  it("links Open task to the task's page once the tasks list holds it, and shows no link before that", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      proposal({
        id: "p-cancelled",
        kind: "task.cancel",
        state: "executed",
        params: { kind: "task.cancel", task_id: "t-run" },
        target: { task_title: "Document the session model", task_state: "Running" },
      }),
      taskProposal({ id: "p-unlisted", index: 1, state: "executed", result_ref: "task-not-listed" }),
    ];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const stopped = await screen.findByRole("article", { name: "Proposed: Cancel task" });
    const link = await within(stopped).findByRole("link", { name: "Open task" });
    expect(link.getAttribute("href")).toBe("#/project/%2Frepos%2Falpha/task/t-run");
    expect(within(cardNamed("Proposed: Create task")).queryByRole("link", { name: "Open task" })).toBeNull();
  });

  it("shows Denied with the reason and no buttons for a proposal the app refused", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    state.proposals = [
      taskProposal({
        state: "failed",
        error_code: "action_denied",
        denial: "delivery_not_authorized",
        params: {
          kind: "task.propose",
          project: "p-3fa9c1d2",
          objective: "Fix the flaky login test and open a pull request.",
          agent: "codex",
          task_kind: "Implement",
          delivery: "PullRequest",
        },
      }),
    ];
    stubActionsResolve(fake, state);
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const card = await screen.findByRole("article", { name: "Proposed: Create task" });
    expect(pillOf(card)).toHaveTextContent("Denied");
    expect(card.textContent).not.toMatch(/Failed/);
    expect(
      within(card).getByText(
        "This task asks for a delivery the app does not allow from chat. Nothing was created. Ask the orchestrator for local review or a report only.",
      ),
    ).toBeInTheDocument();
    expect(within(card).getByText("PullRequest")).toBeInTheDocument();
    expect(within(card).queryAllByRole("button")).toHaveLength(0);
    expect(fake.callsTo("actions.resolve")).toHaveLength(0);
  });

  it("falls back to the project code when an older daemon sends no target or denial", async () => {
    const fake = liveDaemon();
    const state = stubConversation(fake, "completed");
    const { denial: _denial, target: _target, ...older } = taskProposal();
    state.proposals = [older];
    const services = track(build({ fake }));
    const user = await mountLive(services);
    await pickGlobal(user);
    await sendAndReply(user);

    const card = await screen.findByRole("article", { name: "Proposed: Create task" });
    const project = Array.from(card.querySelectorAll("dt")).find((term) => term.textContent === "Repository");
    expect(project?.nextElementSibling).toHaveTextContent(/^p-3fa9c1d2$/);
    expect(pillOf(card)).toHaveTextContent("Pending approval");
  });

  it("fixture mode renders a card for each task kind and a denied card, and Approve says nothing was created", async () => {
    const services = track(build());
    render(
      <ServicesProvider services={services}>
        <WorkspaceView />
      </ServicesProvider>,
    );
    const user = userEvent.setup();
    await screen.findByRole("article", { name: "Proposed: Create workstream" });
    const created = screen.getAllByRole("article", { name: "Proposed: Create task" });
    expect(created).toHaveLength(2);
    expect(pillOf(created[0]!)).toHaveTextContent("Pending approval");
    expect(pillOf(created[1]!)).toHaveTextContent("Denied");
    expect(within(created[1]!).queryAllByRole("button")).toHaveLength(0);
    expect(within(created[1]!).getByText("Fixture data")).toBeInTheDocument();
    for (const name of ["Proposed: Cancel task", "Proposed: Retry task", "Proposed: Link task"]) cardNamed(name);

    const cancel = cardNamed("Proposed: Cancel task");
    await user.click(within(cancel).getByRole("button", { name: "Approve: cancel task Add refresh-token expiry" }));
    await waitFor(() => expect(within(cancel).getByText("Fixture data: nothing was created.")).toBeInTheDocument());
    expect(pillOf(cancel)).toHaveTextContent("Pending approval");
  });
});
