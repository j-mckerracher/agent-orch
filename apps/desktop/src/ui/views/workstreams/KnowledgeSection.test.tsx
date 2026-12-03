import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { installFakeKnowledge, type FakeKnowledgeArchived, type FakeKnowledgeDocument, type KnowledgeSeed } from "../../../test/fakeKnowledge";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { KnowledgeSection } from "./KnowledgeSection";
import { ARCHIVED_REASON, INSTRUCTIONS_EMPTY } from "./knowledgeModel";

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
}

/** Mounts the section against the stateful fake, with the connection open, and waits for the index to load. */
async function section({ seed = {}, locked = null, approver = true, configure }: Options = {}) {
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
      <KnowledgeSection workstreamId="ws-1" locked={locked} />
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
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveAttribute("data-refusal", "key_in_use");
    expect(alert).toHaveTextContent("A live document already has this key, so the archived document was not restored.");
    expect(fake.callsTo("knowledge.restore")[0]!.params).toEqual({ archive_id: 4, idempotency_key: expect.any(String) });
    await waitFor(() => expect(screen.getByRole("button", { name: "Restore document api-notes" })).toBeEnabled());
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
