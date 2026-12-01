import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ActionProposalWire } from "../../../daemon/types";
import { createFixtureSources } from "../../../sources/fixtures";
import { populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { stubConversation } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import type { Route } from "../../router";
import { ServicesProvider, type Services } from "../../services";
import { WorkspaceView } from "./WorkspaceView";

const at = "2026-11-10T21:00:00Z";
const COMPOSER_NAME = "Message Global orchestrator";
const DRAFT = "About your proposed card \"Create workstream: Post-MVP work\" (proposal proposal-1): ";

interface ScrollCall {
  proposalId: string | undefined;
  options: ScrollIntoViewOptions | undefined;
}

let scrollCalls: ScrollCall[];
const created: Services[] = [];

beforeEach(() => {
  scrollCalls = [];
  Object.defineProperty(Element.prototype, "scrollIntoView", {
    configurable: true,
    value(this: Element, options?: ScrollIntoViewOptions) {
      scrollCalls.push({ proposalId: (this as HTMLElement).dataset.proposalId, options });
    },
  });
});

afterEach(() => {
  delete (Element.prototype as { scrollIntoView?: unknown }).scrollIntoView;
  vi.unstubAllGlobals();
  for (const services of created.splice(0)) services.connection.stop();
});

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

function liveDaemon(proposals: ActionProposalWire[] = [proposal()]): FakeDaemon {
  const fake = populate(new FakeDaemon());
  stubConversation(fake, "completed").proposals = proposals;
  return fake;
}

function cardOf(proposalId: string): HTMLElement {
  return document.querySelector<HTMLElement>(`[data-proposal-id="${proposalId}"]`) as HTMLElement;
}

async function mount(route: Route, fake: FakeDaemon = liveDaemon()): Promise<Services> {
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
    initialRoute: route,
  });
  created.push(services);
  services.drafts.setWorkspaceTarget("global");
  services.drafts.setWorkspaceDraft("global", DRAFT);
  render(
    <ServicesProvider services={services}>
      <WorkspaceView />
    </ServicesProvider>,
  );
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  return services;
}

function composer(): HTMLTextAreaElement {
  return screen.getByRole("textbox", { name: COMPOSER_NAME }) as HTMLTextAreaElement;
}

describe("Ask about this opens the chat at the proposal's card", () => {
  it("scrolls to the card once, flashes it, and focuses the composer with the caret at the end", async () => {
    await mount({ name: "global", view: "workspace", proposalId: "proposal-1" });
    const card = await screen.findByRole("article", { name: /Proposed:/ });

    await waitFor(() => expect(composer()).toHaveFocus());
    expect(scrollCalls).toEqual([{ proposalId: "proposal-1", options: { block: "center", behavior: "smooth" } }]);
    expect(card).toHaveClass("ws-action-card--flash");
    expect(composer().selectionStart).toBe(DRAFT.length);
    expect(composer().selectionEnd).toBe(DRAFT.length);
  });

  it("does not scroll again when the route echoes the same proposal", async () => {
    const services = await mount({ name: "global", view: "workspace", proposalId: "proposal-1" });
    await waitFor(() => expect(scrollCalls).toHaveLength(1));

    act(() => services.router.navigate({ name: "global", view: "workspace", proposalId: "proposal-1" }));

    expect(scrollCalls).toHaveLength(1);
  });

  it("scrolls to the same proposal again after the route drops it and asks again", async () => {
    const services = await mount({ name: "global", view: "workspace", proposalId: "proposal-1" });
    await waitFor(() => expect(scrollCalls).toHaveLength(1));

    act(() => services.router.navigate({ name: "global", view: "workspace" }));
    act(() => services.router.navigate({ name: "global", view: "workspace", proposalId: "proposal-1" }));

    await waitFor(() => expect(scrollCalls).toHaveLength(2));
    await waitFor(() => expect(composer()).toHaveFocus());
  });

  it("does not scroll again when the transcript reloads after an error", async () => {
    const user = userEvent.setup();
    const fake = liveDaemon();
    await mount({ name: "global", view: "workspace", proposalId: "proposal-1" }, fake);
    await waitFor(() => expect(scrollCalls).toHaveLength(1));

    fake.failNext("conversations.get", { code: -32603, message: "store down" });
    await user.click(screen.getByRole("button", { name: "Send message to Global orchestrator" }));
    await user.click(await screen.findByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.queryByText(/The conversation is unavailable/)).toBeNull());

    expect(scrollCalls).toHaveLength(1);
  });

  it("does not focus the composer on an ordinary visit to the workspace", async () => {
    await mount({ name: "global", view: "workspace" });
    await screen.findByRole("article", { name: /Proposed:/ });

    expect(scrollCalls).toHaveLength(0);
    expect(composer()).not.toHaveFocus();
  });

  it("focuses the composer without scrolling when the proposal is not in the loaded window", async () => {
    await mount({ name: "global", view: "workspace", proposalId: "proposal-missing" });

    await waitFor(() => expect(composer()).toHaveFocus());
    expect(scrollCalls).toHaveLength(0);
  });

  it("scrolls without animation when the person prefers reduced motion", async () => {
    vi.stubGlobal("matchMedia", (query: string) => ({ matches: query === "(prefers-reduced-motion: reduce)" }));

    await mount({ name: "global", view: "workspace", proposalId: "proposal-1" });

    await waitFor(() => expect(scrollCalls).toHaveLength(1));
    expect(scrollCalls[0].options).toEqual({ block: "center", behavior: "auto" });
  });

  it("removes the flash class about two seconds after it is added", async () => {
    await mount({ name: "global", view: "workspace", proposalId: "proposal-1" });
    const card = await screen.findByRole("article", { name: /Proposed:/ });

    await waitFor(() => expect(card).toHaveClass("ws-action-card--flash"));
    await waitFor(() => expect(card).not.toHaveClass("ws-action-card--flash"), { timeout: 3_000 });
  });

  it("removes the previous card's flash when another proposal is asked about", async () => {
    const services = await mount(
      { name: "global", view: "workspace", proposalId: "proposal-1" },
      liveDaemon([proposal(), proposal({ id: "proposal-2", index: 1 })]),
    );
    await waitFor(() => expect(cardOf("proposal-1")).toHaveClass("ws-action-card--flash"));

    act(() => services.router.navigate({ name: "global", view: "workspace", proposalId: "proposal-2" }));

    await waitFor(() => expect(cardOf("proposal-2")).toHaveClass("ws-action-card--flash"));
    expect(cardOf("proposal-1")).not.toHaveClass("ws-action-card--flash");
  });
});
