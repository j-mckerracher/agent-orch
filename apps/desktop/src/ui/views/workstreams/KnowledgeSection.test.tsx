import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { installFakeKnowledge, type FakeKnowledgeArchived, type FakeKnowledgeDocument, type KnowledgeSeed } from "../../../test/fakeKnowledge";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { repositoryOwner, workstreamOwner } from "../../../sources/surfaces/knowledge";
import type { KnowledgeOwner } from "../../../sources/surfaces/types";
import { KnowledgeSection } from "./KnowledgeSection";
import { ARCHIVED_REASON, ARCHIVED_REPOSITORY_REASON, INSTRUCTIONS_EMPTY } from "./knowledgeModel";

const DAY = 86_400_000;
const NOW = Date.UTC(2026, 10, 19);

/** A document of `ws-1` as the fake keeps it. Its summary is its title plus "summary", its body "Body of" its title. */
const doc = (key: string, title: string, over: Partial<FakeKnowledgeDocument> = {}): FakeKnowledgeDocument => ({
  key,
  kind: "reference",
  title,
  summary: `${title} summary`,
  body: `Body of ${title}.`,
  written_by: "user",
  created_at_ms: NOW - 10 * DAY,
  confirmed_at_ms: NOW - DAY,
  ...over,
});

const docs = (...list: FakeKnowledgeDocument[]): KnowledgeSeed => ({ documents: { "ws-1": list } });

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

interface Options {
  seed?: KnowledgeSeed;
  locked?: string | null;
  approver?: boolean;
  configure?: (fake: FakeDaemon) => void;
  /** The knowledge shown; a workstream by default. */
  owner?: KnowledgeOwner;
  declared?: string[];
  onOpen?: (projectId: string) => void;
}

/** Mounts the section against the stateful fake, with the connection open, and waits for the index to load. */
async function section({ seed = {}, locked = null, approver = true, configure, owner = workstreamOwner("ws-1"), declared, onOpen }: Options = {}) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  const state = installFakeKnowledge(fake, seed, () => NOW);
  configure?.(fake);
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <KnowledgeSection owner={owner} locked={locked} declaredRepositories={declared} onOpenRepositoryKnowledge={onOpen} />
    </ServicesProvider>,
  );
  await screen.findByRole("list", { name: "Knowledge documents" });
  return { fake, state, user: userEvent.setup() };
}

const list = () => screen.getByRole("list", { name: "Knowledge documents" });
const rowOf = (key: string) => within(list()).getByRole("button", { name: `View document ${key}` }).closest("li") as HTMLElement;
const openAdd = async (user: UserEvent) => user.click(screen.getByText("Add document", { selector: "summary > .ui-disclosure-title" }));

/** Types a valid new reference document; each test changes the one field it is about. */
async function fillNew(user: UserEvent, over: Partial<Record<"key" | "title" | "summary" | "body", string>> = {}) {
  const values = { key: "api", title: "API key", summary: "A note", body: "Use it.", ...over };
  await user.type(screen.getByLabelText("New document key"), values.key);
  await user.type(screen.getByLabelText("New document title"), values.title);
  await user.type(screen.getByLabelText("New document summary"), values.summary);
  await user.type(screen.getByLabelText("New document body"), values.body);
}

describe("knowledge section", () => {
  it("shows the Instructions slot first and the reference index after it, without bodies", async () => {
    await section({ seed: docs(doc("api-notes", "API notes"), doc("standing-rules", "Standing rules", { kind: "instructions" })) });
    const items = within(list()).getAllByRole("listitem");
    expect(items[0]).toHaveAttribute("data-slot", "instructions");
    expect(items[0]).toHaveTextContent("Standing rules");
    expect(items[1]).toHaveTextContent("API notes");
    expect(screen.queryByText("Body of API notes.")).not.toBeInTheDocument();
  });

  it("says only what the empty Instructions slot is for", async () => {
    await section({ seed: docs(doc("api-notes", "API notes")) });
    const slot = list().querySelector('[data-slot="instructions"]') as HTMLElement;
    expect(slot.textContent).toBe(INSTRUCTIONS_EMPTY);
  });

  it("marks a stale document and one the orchestrator wrote", async () => {
    await section({ seed: docs(doc("release-freeze", "Release freeze", { written_by: "orchestrator", confirmed_at_ms: NOW - 200 * DAY })) });
    const row = rowOf("release-freeze");
    expect(within(row).getByText("Stale")).toBeInTheDocument();
    expect(within(row).getByText(/Written by the orchestrator/)).toBeInTheDocument();
    expect(within(rowOf("release-freeze")).queryByText(/Written by the user/)).not.toBeInTheDocument();
  });

  it("opens a document's body on View, read from the daemon", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes", { body: "Pages are cursor based." })) });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "View document api-notes" }));
    expect(await screen.findByText("Pages are cursor based.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.get").map((call) => call.params)).toEqual([{ workstream_id: "ws-1", key: "api-notes" }]);
  });

  it("marks View busy while the body is read, then opens it with the result inside its row", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes", { body: "Pages are cursor based." })) });
    fake.delayNext("knowledge.get", 200);
    const row = rowOf("api-notes");
    const view = within(row).getByRole("button", { name: "View document api-notes" });
    await user.click(view);
    expect(view).toHaveAttribute("aria-busy", "true");
    expect(await within(row).findByText("Opened api-notes.")).toBeInTheDocument();
    expect(within(row).getByText("Pages are cursor based.")).toBeInTheDocument();
  });

  it("shows a failed View inside its row with Retry, and Retry opens the body", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes", { body: "Pages are cursor based." })) });
    fake.failNext("knowledge.get", { code: -32603, message: "boom" });
    const row = rowOf("api-notes");
    await user.click(within(row).getByRole("button", { name: "View document api-notes" }));
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("api-notes could not be read. The daemon reported an internal error.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Pages are cursor based.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.get")).toHaveLength(2);
  });

  it("adds a reference document with the typed fields and shows what the daemon saved", async () => {
    const { fake, user } = await section();
    await openAdd(user);
    await fillNew(user, { key: "rate-limits", title: "Rate limits", summary: "Requests are capped per minute", body: "The API allows 100 requests a minute." });
    await user.click(screen.getByRole("button", { name: "Add document" }));
    await waitFor(() => expect(fake.callsTo("knowledge.set")).toHaveLength(1));
    expect(fake.callsTo("knowledge.set")[0]!.params).toEqual({
      workstream_id: "ws-1",
      key: "rate-limits",
      kind: "reference",
      title: "Rate limits",
      summary: "Requests are capped per minute",
      body: "The API allows 100 requests a minute.",
      idempotency_key: expect.any(String),
    });
    expect(await screen.findByText("Added rate-limits.")).toBeInTheDocument();
    await waitFor(() => expect(within(list()).getByText("Rate limits")).toBeInTheDocument());
  });

  it("adds standing instructions when the kind is Instructions, and they take the first slot", async () => {
    const { fake, user } = await section();
    await openAdd(user);
    await user.selectOptions(screen.getByLabelText("Kind"), "instructions");
    await fillNew(user, { key: "standing-rules", title: "Standing rules", summary: "Rules for this workstream", body: "Keep changes small." });
    await user.click(screen.getByRole("button", { name: "Add document" }));
    expect(await screen.findByText("Added standing-rules.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.set")[0]!.params).toMatchObject({ key: "standing-rules", kind: "instructions" });
    await waitFor(() => expect(list().querySelector('[data-slot="instructions"]')).toHaveTextContent("Standing rules"));
  });

  it("refuses a second set of standing instructions before it is sent", async () => {
    const { fake, user } = await section({ seed: docs(doc("standing-rules", "Standing rules", { kind: "instructions" })) });
    await openAdd(user);
    await user.selectOptions(screen.getByLabelText("Kind"), "instructions");
    await fillNew(user, { key: "more-rules", title: "More rules", summary: "A second set", body: "Ask before deleting anything." });
    expect(await screen.findByText(/already has standing instructions, and it allows one/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add document" })).toBeDisabled();
    expect(fake.callsTo("knowledge.set")).toHaveLength(0);
  });

  it("shows the size a save would reach and refuses a save that passes the budget before sending it", async () => {
    const { fake, user } = await section({ seed: docs(doc("bulk", "Bulk", { body: "x".repeat(262_124) })) });
    expect(screen.getByText("262144 of 262144 bytes used.")).toBeInTheDocument();
    await openAdd(user);
    await fillNew(user, { key: "over-1", title: "Over", summary: "Over", body: "Over" });
    const reason = await screen.findByText(/^Over the budget: 262162 of 262144 bytes\./);
    expect(reason).toHaveAttribute("data-refusal", "over_budget");
    expect(screen.getByRole("button", { name: "Add document" })).toBeDisabled();
    expect(fake.callsTo("knowledge.set")).toHaveLength(0);
  });

  it("edits a document's text under the same key and reports the old text as removed", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes", { body: "Old body." })) });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "Edit document api-notes" }));
    const body = await screen.findByLabelText("Body for api-notes");
    await user.clear(body);
    await user.type(body, "New body.");
    await user.click(screen.getByRole("button", { name: "Save document api-notes" }));
    await waitFor(() => expect(fake.callsTo("knowledge.set")).toHaveLength(1));
    expect(fake.callsTo("knowledge.set")[0]!.params).toEqual({
      workstream_id: "ws-1",
      key: "api-notes",
      kind: "reference",
      title: "API notes",
      summary: "API notes summary",
      body: "New body.",
      idempotency_key: expect.any(String),
    });
    expect(await screen.findByText("Changed api-notes. The old text is under Removed documents.")).toBeInTheDocument();
  });

  it("marks Edit busy while the document is read, then opens the form", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    fake.delayNext("knowledge.get", 200);
    const edit = within(rowOf("api-notes")).getByRole("button", { name: "Edit document api-notes" });
    await user.click(edit);
    expect(edit).toHaveAttribute("aria-busy", "true");
    expect(await screen.findByLabelText("Body for api-notes")).toHaveValue("Body of API notes.");
  });

  it("shows a failed Edit read inside its row with Retry, and Retry opens the form", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    fake.failNext("knowledge.get", { code: -32603, message: "boom" });
    const row = rowOf("api-notes");
    await user.click(within(row).getByRole("button", { name: "Edit document api-notes" }));
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("api-notes could not be read. The daemon reported an internal error.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByLabelText("Body for api-notes")).toHaveValue("Body of API notes.");
  });

  it("confirms a document, removes it, and restores it from the removed documents", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    await user.click(screen.getByRole("button", { name: "Confirm document api-notes" }));
    expect(await screen.findByText("Confirmed api-notes.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.confirm")[0]!.params).toEqual({ workstream_id: "ws-1", key: "api-notes", idempotency_key: expect.any(String) });

    await waitFor(() => expect(screen.getByRole("button", { name: "Remove document api-notes" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Remove document api-notes" }));
    expect(await screen.findByText("Removed api-notes. It is under Removed documents.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.remove")[0]!.params).toEqual({ workstream_id: "ws-1", key: "api-notes", idempotency_key: expect.any(String) });

    await user.click(await screen.findByText("Removed documents (1)"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Restore document api-notes" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Restore document api-notes" }));
    expect(await screen.findByText("Restored api-notes.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.restore")[0]!.params).toEqual({ archive_id: 1, idempotency_key: expect.any(String) });
  });

  it("shows a confirmed document's result inside its row, and nowhere else", async () => {
    const { user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    const row = rowOf("api-notes");
    await user.click(within(row).getByRole("button", { name: "Confirm document api-notes" }));
    expect(await within(row).findByText("Confirmed api-notes.")).toBeInTheDocument();
    expect(screen.getAllByText("Confirmed api-notes.")).toHaveLength(1);
  });

  it("shows a failed Confirm inside its row with Retry, and Retry sends the same request", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    fake.failNext("knowledge.confirm", { code: -32603, message: "boom" });
    const row = rowOf("api-notes");
    await user.click(within(row).getByRole("button", { name: "Confirm document api-notes" }));
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("The daemon reported an internal error. The outcome may be unknown. Refresh before retrying.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Confirmed api-notes.")).toBeInTheDocument();
    const sent = fake.callsTo("knowledge.confirm").map((call) => call.params);
    expect(sent).toHaveLength(2);
    expect(sent[1]).toEqual(sent[0]);
  });

  it("refuses a restore whose key a live document has taken, and leaves the removed row to restore later", async () => {
    const archive: FakeKnowledgeArchived[] = [
      {
        ...doc("api-notes", "API notes", { body: "Old body." }),
        id: 4,
        workstream_id: "ws-1",
        reason: "removed",
        archived_at_ms: NOW - DAY,
        archived_by: "user",
        restored: false,
      },
    ];
    const { fake, user } = await section({ seed: { documents: { "ws-1": [doc("api-notes", "API notes v2")] }, archive } });
    await user.click(screen.getByText("Removed documents (1)"));
    await user.click(screen.getByRole("button", { name: "Restore document api-notes" }));
    const row = document.querySelector('[data-archive-id="4"]') as HTMLElement;
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("A live document already has this key, so nothing was changed. To save under this key, pick another key or remove the existing document first. To restore an archived document, remove the live document with this key first.");
    expect(fake.callsTo("knowledge.restore")[0]!.params).toEqual({ archive_id: 4, idempotency_key: expect.any(String) });
    await waitFor(() => expect(screen.getByRole("button", { name: "Restore document api-notes" })).toBeEnabled());
  });

  it("shows a restored document's result inside its removed row", async () => {
    const archive: FakeKnowledgeArchived[] = [
      {
        ...doc("api-notes", "API notes"),
        id: 1,
        workstream_id: "ws-1",
        reason: "removed",
        archived_at_ms: NOW - DAY,
        archived_by: "user",
        restored: false,
      },
    ];
    const { user } = await section({ seed: { archive } });
    await user.click(screen.getByText("Removed documents (1)"));
    await user.click(screen.getByRole("button", { name: "Restore document api-notes" }));
    const row = document.querySelector('[data-archive-id="1"]') as HTMLElement;
    expect(await within(row).findByText("Restored api-notes.")).toBeInTheDocument();
  });

  it("shows a failed Restore inside its removed row with Retry, and Retry restores the document", async () => {
    const archive: FakeKnowledgeArchived[] = [
      {
        ...doc("api-notes", "API notes"),
        id: 1,
        workstream_id: "ws-1",
        reason: "removed",
        archived_at_ms: NOW - DAY,
        archived_by: "user",
        restored: false,
      },
    ];
    const { fake, user } = await section({ seed: { archive } });
    await user.click(screen.getByText("Removed documents (1)"));
    fake.failNext("knowledge.restore", { code: -32603, message: "boom" });
    await user.click(screen.getByRole("button", { name: "Restore document api-notes" }));
    const row = document.querySelector('[data-archive-id="1"]') as HTMLElement;
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("The daemon reported an internal error. The outcome may be unknown. Refresh before retrying.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Restored api-notes.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.restore")).toHaveLength(2);
  });

  it("refuses a save that would change the kind of a live key before it is sent, and names how to fix it", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    await openAdd(user);
    await user.selectOptions(screen.getByLabelText("Kind"), "instructions");
    await fillNew(user, { key: "api-notes" });
    const reason = await screen.findByText(/^A live document already has this key, so nothing was changed\./);
    expect(reason).toHaveAttribute("data-refusal", "key_in_use");
    expect(screen.getByRole("button", { name: "Add document" })).toBeDisabled();
    expect(fake.callsTo("knowledge.set")).toHaveLength(0);
  });

  it("reads the index again when the page regains focus, so an orchestrator's change shows without a reload", async () => {
    const { state } = await section({ seed: docs(doc("api-notes", "API notes")) });
    state.documents["ws-1"]![0]!.title = "API notes, revised";
    act(() => void window.dispatchEvent(new Event("focus")));
    expect(await screen.findByText("API notes, revised")).toBeInTheDocument();
  });

  it("drops a viewed body and an open edit when an orchestrator writes that document, and keeps the others", async () => {
    const { state, user } = await section({
      seed: docs(doc("api-notes", "API notes", { body: "Pages are cursor based." }), doc("release-freeze", "Release freeze")),
    });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "View document api-notes" }));
    expect(await screen.findByText("Pages are cursor based.")).toBeInTheDocument();
    await user.click(within(rowOf("release-freeze")).getByRole("button", { name: "Edit document release-freeze" }));
    expect(await screen.findByLabelText("Body for release-freeze")).toBeInTheDocument();

    state.documents["ws-1"]!.find((item) => item.key === "api-notes")!.confirmed_at_ms = NOW;
    act(() => void window.dispatchEvent(new Event("focus")));
    await waitFor(() => expect(screen.queryByText("Pages are cursor based.")).not.toBeInTheDocument());
    expect(screen.getByLabelText("Body for release-freeze")).toBeInTheDocument();

    state.documents["ws-1"]!.find((item) => item.key === "release-freeze")!.confirmed_at_ms = NOW;
    act(() => void window.dispatchEvent(new Event("focus")));
    await waitFor(() => expect(screen.queryByLabelText("Body for release-freeze")).not.toBeInTheDocument());
  });

  it("clears a viewed body when an add replaces its document", async () => {
    const { user } = await section({ seed: docs(doc("api-notes", "API notes", { body: "Old body." })) });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "View document api-notes" }));
    expect(await screen.findByText("Old body.")).toBeInTheDocument();
    await openAdd(user);
    await fillNew(user, { key: "api-notes", title: "API notes v2", summary: "New summary", body: "New body." });
    await user.click(screen.getByRole("button", { name: "Add document" }));
    expect(await screen.findByText("Changed api-notes. The old text is under Removed documents.")).toBeInTheDocument();
    await waitFor(() => expect(within(list()).getByText("API notes v2")).toBeInTheDocument());
    expect(screen.queryByText("Old body.")).not.toBeInTheDocument();
  });

  it("clears an open edit of the document an add replaces", async () => {
    const { user } = await section({ seed: docs(doc("api-notes", "API notes")) });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "Edit document api-notes" }));
    expect(await screen.findByLabelText("Body for api-notes")).toBeInTheDocument();
    await openAdd(user);
    await fillNew(user, { key: "api-notes", title: "API notes v2", summary: "New summary", body: "New body." });
    await user.click(screen.getByRole("button", { name: "Add document" }));
    await waitFor(() => expect(screen.queryByLabelText("Body for api-notes")).not.toBeInTheDocument());
  });

  it("keeps the button of its own pending write enabled, so focus stays on it, and disables the others", async () => {
    const { fake, user } = await section({ seed: docs(doc("api-notes", "API notes"), doc("release-freeze", "Release freeze")) });
    fake.delayNext("knowledge.confirm", 200);
    const confirm = screen.getByRole("button", { name: "Confirm document api-notes" });
    await user.click(confirm);
    expect(confirm).toHaveAttribute("aria-busy", "true");
    expect(confirm).toBeEnabled();
    expect(screen.getByRole("button", { name: "Confirm document release-freeze" })).toBeDisabled();
    expect(await screen.findByText("Confirmed api-notes.")).toBeInTheDocument();
  });

  it("keeps Add document enabled while its own save is pending", async () => {
    const { fake, user } = await section();
    fake.delayNext("knowledge.set", 200);
    await openAdd(user);
    await fillNew(user);
    const add = screen.getByRole("button", { name: "Add document" });
    await user.click(add);
    expect(add).toHaveAttribute("aria-busy", "true");
    expect(add).toBeEnabled();
    expect(await screen.findByText("Added api.")).toBeInTheDocument();
  });

  it("shows the newest 50 removed documents, appends the older ones on request, and restores an appended row", async () => {
    const archive: FakeKnowledgeArchived[] = Array.from({ length: 60 }, (_, index) => ({
      ...doc(`old-${index + 1}`, `Old ${index + 1}`),
      id: index + 1,
      workstream_id: "ws-1",
      reason: "removed",
      archived_at_ms: NOW - DAY,
      archived_by: "user",
      restored: false,
    }));
    const { fake, user } = await section({ seed: { archive } });
    await user.click(screen.getByText("Removed documents (50)"));
    const removed = screen.getByRole("list", { name: "Removed documents" });
    expect(within(removed).getAllByRole("listitem")).toHaveLength(50);
    expect(within(removed).queryByRole("button", { name: "Restore document old-1" })).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Show older removed documents" }));
    expect(await screen.findByText("Removed documents (60)")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.list").at(-1)!.params).toEqual({ workstream_id: "ws-1", archive_before_id: 11 });
    expect(within(removed).getAllByRole("listitem")).toHaveLength(60);
    expect(screen.queryByRole("button", { name: "Show older removed documents" })).not.toBeInTheDocument();

    await user.click(within(removed).getByRole("button", { name: "Restore document old-1" }));
    expect(await screen.findByText("Restored old-1.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.restore")[0]!.params).toEqual({ archive_id: 1, idempotency_key: expect.any(String) });
    await waitFor(() => expect(document.querySelector('[data-archive-id="1"]')).toHaveTextContent("Restored"));
  });

  /** Sixty removed documents of ws-1, newest first: the first page shows 50, so the other ten load on request. */
  const removedSixty = (): FakeKnowledgeArchived[] =>
    Array.from({ length: 60 }, (_, index) => ({
      ...doc(`old-${index + 1}`, `Old ${index + 1}`),
      id: index + 1,
      workstream_id: "ws-1",
      reason: "removed",
      archived_at_ms: NOW - DAY,
      archived_by: "user",
      restored: false,
    }));

  it("marks Show older busy while the next page of removed documents loads", async () => {
    const { fake, user } = await section({ seed: { archive: removedSixty() } });
    await user.click(screen.getByText("Removed documents (50)"));
    fake.delayNext("knowledge.list", 200);
    await user.click(screen.getByRole("button", { name: "Show older removed documents" }));
    expect(screen.getByRole("button", { name: "Show older removed documents" })).toHaveAttribute("aria-busy", "true");
    expect(await screen.findByText("Removed documents (60)")).toBeInTheDocument();
  });

  it("keeps the 50 removed rows when an older page fails, and Retry shows all 60", async () => {
    const { fake, user } = await section({ seed: { archive: removedSixty() } });
    await user.click(screen.getByText("Removed documents (50)"));
    fake.failNext("knowledge.list", { code: -32603, message: "boom" });
    await user.click(screen.getByRole("button", { name: "Show older removed documents" }));
    const details = screen.getByText("Removed documents (50)").closest("details") as HTMLElement;
    const alert = await within(details).findByRole("alert");
    expect(alert).toHaveTextContent("Older removed documents could not be read. The daemon reported an internal error.");
    expect(within(screen.getByRole("list", { name: "Removed documents" })).getAllByRole("listitem")).toHaveLength(50);
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Removed documents (60)")).toBeInTheDocument();
    expect(within(screen.getByRole("list", { name: "Removed documents" })).getAllByRole("listitem")).toHaveLength(60);
  });

  // Each refusal the daemon can name shows its own sentence, on the field the core named, and nothing is saved.
  const REFUSALS: Array<{ code: string; field: string | null; sentence: string }> = [
    { code: "bad_key", field: "key", sentence: "The key is not allowed." },
    { code: "empty_title", field: "title", sentence: "The title is empty." },
    { code: "title_too_long", field: "title", sentence: "longer than 200 characters." },
    { code: "empty_summary", field: "summary", sentence: "The summary is empty." },
    { code: "summary_too_long", field: "summary", sentence: "longer than 200 bytes." },
    { code: "empty_body", field: "body", sentence: "The body is empty." },
    { code: "body_too_long", field: "body", sentence: "longer than 32768 bytes." },
    { code: "instructions_too_long", field: "body", sentence: "Standing instructions are longer than 4096 bytes." },
    { code: "control_character", field: "title", sentence: "The title holds a hidden or control character" },
    { code: "looks_sensitive", field: "summary", sentence: "The summary looks like a password, a token or another secret" },
    { code: "over_budget", field: null, sentence: "Over the budget: 262162 of 262144 bytes." },
    { code: "too_many_documents", field: null, sentence: "already holds the most documents it allows" },
    { code: "instructions_exists", field: null, sentence: "already has standing instructions, and it allows one" },
    { code: "workstream_archived", field: null, sentence: "archived, so its knowledge cannot change" },
  ];
  it.each(REFUSALS)("shows the refusal $code in plain words and saves nothing", async ({ code, field, sentence }) => {
    const { fake, user } = await section({
      configure: (daemon) =>
        daemon.stub("knowledge.set", {
          workstream_id: "ws-1",
          key: "api",
          outcome: "refused",
          refusal: code,
          ...(field === null ? {} : { field }),
          bytes: 262162,
          budget: 262144,
        }),
    });
    await openAdd(user);
    await fillNew(user);
    await user.click(screen.getByRole("button", { name: "Add document" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-refusal", code);
    if (field !== null) expect(alert).toHaveAttribute("data-field", field);
    expect(alert).toHaveTextContent(sentence);
    expect(screen.queryByText(/^Added /)).not.toBeInTheDocument();
    expect(fake.callsTo("knowledge.set")).toHaveLength(1);
    expect(screen.getByLabelText("New document key")).toHaveValue("api");
  });

  it("turns every write off, with the reason, while the workstream is archived", async () => {
    await section({ seed: { ...docs(doc("api-notes", "API notes")), archived: ["ws-1"] } });
    expect(screen.getByText(ARCHIVED_REASON)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Edit document api-notes" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Remove document api-notes" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Confirm document api-notes" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "View document api-notes" })).toBeEnabled();
  });

  it("turns writes off, with the approver reason, for a session that is not the approver", async () => {
    await section({ seed: docs(doc("api-notes", "API notes")), approver: false });
    expect(screen.getByText(APPROVER_REQUIRED_NOTICE)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove document api-notes" })).toBeDisabled();
  });
});

const REPO = "/work/api";
const REPO_WEB = "/work/web";

describe("repository knowledge (DPES-1108)", () => {
  it("shows a repository's reference documents with no Instructions slot and repository words", async () => {
    const { fake } = await section({ owner: repositoryOwner(REPO), seed: { repositories: { [REPO]: [doc("api-notes", "API notes")] } } });
    expect(list().querySelector('[data-slot="instructions"]')).toBeNull();
    expect(within(list()).getByText("API notes")).toBeInTheDocument();
    expect(screen.getByText(/^Reference material for this repository\./)).toBeInTheDocument();
    expect(fake.callsTo("knowledge.list")[0]!.params).toEqual({ project_id: REPO });
  });

  it("adds a reference document to a repository with no kind choice, and sends its project_id", async () => {
    const { fake, user } = await section({ owner: repositoryOwner(REPO) });
    await openAdd(user);
    expect(screen.queryByLabelText("Kind")).not.toBeInTheDocument();
    await fillNew(user, { key: "build-steps", title: "Build steps", summary: "How to build", body: "Run make." });
    await user.click(screen.getByRole("button", { name: "Add document" }));
    expect(await screen.findByText("Added build-steps.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.set")[0]!.params).toEqual({
      project_id: REPO,
      key: "build-steps",
      kind: "reference",
      title: "Build steps",
      summary: "How to build",
      body: "Run make.",
      idempotency_key: expect.any(String),
    });
  });

  it("shows a repository's refusal in plain words and keeps what was typed", async () => {
    const { user } = await section({
      owner: repositoryOwner(REPO),
      configure: (daemon) => daemon.stub("knowledge.set", { project_id: REPO, key: "api", outcome: "refused", refusal: "instructions_not_allowed", bytes: 0, budget: 262144 }),
    });
    await openAdd(user);
    await fillNew(user);
    await user.click(screen.getByRole("button", { name: "Add document" }));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-refusal", "instructions_not_allowed");
    expect(alert).toHaveTextContent("Repositories hold reference documents only. Put instructions in the repository's AGENTS.md or CLAUDE.md.");
    expect(screen.getByLabelText("New document key")).toHaveValue("api");
  });

  it("edits, confirms, removes and restores a repository document under its project_id", async () => {
    const archive: FakeKnowledgeArchived[] = [
      { ...doc("old-build", "Old build"), id: 9, project_id: REPO, reason: "removed", archived_at_ms: NOW - DAY, archived_by: "user", restored: false },
    ];
    const { fake, user } = await section({ owner: repositoryOwner(REPO), seed: { repositories: { [REPO]: [doc("api-notes", "API notes")] }, archive } });
    await user.click(within(rowOf("api-notes")).getByRole("button", { name: "Confirm document api-notes" }));
    expect(await screen.findByText("Confirmed api-notes.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.confirm")[0]!.params).toEqual({ project_id: REPO, key: "api-notes", idempotency_key: expect.any(String) });

    await waitFor(() => expect(screen.getByRole("button", { name: "Remove document api-notes" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Remove document api-notes" }));
    expect(await screen.findByText("Removed api-notes. It is under Removed documents.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.remove")[0]!.params).toEqual({ project_id: REPO, key: "api-notes", idempotency_key: expect.any(String) });

    await user.click(await screen.findByText("Removed documents (2)"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Restore document old-build" })).toBeEnabled());
    await user.click(screen.getByRole("button", { name: "Restore document old-build" }));
    expect(await screen.findByText("Restored old-build.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.restore")[0]!.params).toEqual({ archive_id: 9, project_id: REPO, idempotency_key: expect.any(String) });
  });

  it("turns every write off, with the repository's reason, while the repository is archived", async () => {
    await section({ owner: repositoryOwner(REPO), seed: { repositories: { [REPO]: [doc("api-notes", "API notes")] }, archivedRepositories: [REPO] } });
    expect(screen.getByText(ARCHIVED_REPOSITORY_REASON)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Edit document api-notes" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "View document api-notes" })).toBeEnabled();
  });

  it("lists each declared repository's documents read only, grouped by repository, with a link to its Knowledge tab", async () => {
    const onOpen = vi.fn();
    const { user } = await section({
      seed: { repositories: { [REPO]: [doc("api-notes", "API notes")], [REPO_WEB]: [] } },
      declared: [REPO, REPO_WEB],
      onOpen,
    });
    const inherited = screen.getByRole("region", { name: "Inherited from declared repositories" });
    expect(await within(inherited).findByText("API notes")).toBeInTheDocument();
    expect(await within(inherited).findByText(/No reference documents yet/)).toBeInTheDocument();
    expect(within(inherited).queryAllByRole("button").map((button) => button.textContent)).toEqual(["Open Knowledge", "View", "Open Knowledge"]);
    await user.click(within(inherited).getByRole("button", { name: "Open api knowledge" }));
    expect(onOpen).toHaveBeenCalledWith(REPO);
  });

  it("opens an inherited document's body on View, read from its repository", async () => {
    const { fake, user } = await section({
      seed: { repositories: { [REPO]: [doc("api-notes", "API notes", { body: "Pages are cursor based." })] } },
      declared: [REPO],
    });
    const inherited = screen.getByRole("region", { name: "Inherited from declared repositories" });
    await user.click(await within(inherited).findByRole("button", { name: "View document api-notes of api" }));
    expect(await within(inherited).findByText("Pages are cursor based.")).toBeInTheDocument();
    expect(fake.callsTo("knowledge.get").map((call) => call.params)).toContainEqual({ project_id: REPO, key: "api-notes" });
  });

  it("marks an inherited document's View busy while its body is read", async () => {
    const { fake, user } = await section({
      seed: { repositories: { [REPO]: [doc("api-notes", "API notes", { body: "Pages are cursor based." })] } },
      declared: [REPO],
    });
    const inherited = screen.getByRole("region", { name: "Inherited from declared repositories" });
    const view = await within(inherited).findByRole("button", { name: "View document api-notes of api" });
    fake.delayNext("knowledge.get", 200);
    await user.click(view);
    expect(view).toHaveAttribute("aria-busy", "true");
    expect(await within(inherited).findByText("Pages are cursor based.")).toBeInTheDocument();
  });

  it("shows an inherited document's failed View inside its row with Retry, and Retry opens the body", async () => {
    const { fake, user } = await section({
      seed: { repositories: { [REPO]: [doc("api-notes", "API notes", { body: "Pages are cursor based." })] } },
      declared: [REPO],
    });
    const inherited = screen.getByRole("region", { name: "Inherited from declared repositories" });
    const view = await within(inherited).findByRole("button", { name: "View document api-notes of api" });
    const row = view.closest("li") as HTMLElement;
    fake.failNext("knowledge.get", { code: -32603, message: "boom" });
    await user.click(view);
    const alert = await within(row).findByRole("alert");
    expect(alert).toHaveTextContent("api-notes could not be read. The daemon reported an internal error.");
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Pages are cursor based.")).toBeInTheDocument();
  });

  it("shows no inherited section for a workstream that declares no repository", async () => {
    await section({ seed: docs(doc("api-notes", "API notes")) });
    expect(screen.queryByRole("region", { name: "Inherited from declared repositories" })).not.toBeInTheDocument();
  });
});
