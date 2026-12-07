/**
 * A workstream's or a repository's knowledge on its Knowledge tab (DPES-1108). A workstream shows its Instructions slot
 * first, then its reference documents; a repository shows reference documents only. A document's body opens on request;
 * its edit, confirm and remove controls send one write each. Below the index: the add form and the removed documents,
 * which can be restored. A workstream also lists, read only, the documents of each repository it declares. A refusal is
 * named by its plain sentence, keeps the typed text, and saves nothing.
 */
import { useEffect, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import { repositoryOwner } from "../../../sources/surfaces/knowledge";
import { notOk, observation } from "../../../sources/surfaces/result";
import type {
  KnowledgeArchived,
  KnowledgeDocument,
  KnowledgeEntry,
  KnowledgeField,
  KnowledgeKind,
  KnowledgeOwner,
  KnowledgeReceipt,
  KnowledgeRefusalCode,
  KnowledgeSetResult,
  KnowledgeSnapshot,
  KnowledgeSource,
  SurfaceResult,
} from "../../../sources/surfaces/types";
import { ActionStatus, useAction, useKeyedActions, type Outcome } from "../../action";
import { basename } from "../../format";
import { useGate, useServices, useSurface, type SurfaceState } from "../../services";
import { Badge, Button, Disclosure, Markdown, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { bytesText, dayText, textBytes } from "../settings/preferencesModel";
import {
  ARCHIVED_REASON,
  ARCHIVED_REPOSITORY_REASON,
  INSTRUCTIONS_EMPTY,
  changeFailedText,
  documentBytes,
  draftRefusal,
  notConnectedReason,
  projectedBytes,
  refusalText,
  savedText,
  staleCaption,
  writtenByText,
  type DraftRefusal,
} from "./knowledgeModel";

interface Draft {
  key: string;
  kind: KnowledgeKind;
  title: string;
  summary: string;
  body: string;
}

const EMPTY_DRAFT: Draft = { key: "", kind: "reference", title: "", summary: "", body: "" };

/** An open edit: its draft, and the `confirmed_at_ms` of the version it was read from. A listed change to that version drops it. */
interface Edit extends Draft {
  confirmedAtMs: number;
}

/** How often an open page reads its index again, so an orchestrator's write shows without a reload. */
const KNOWLEDGE_POLL_MS = 15_000;

/** What a finished write says: the sentence, and for a refusal the code and field the core named. */
interface Status {
  tone: "ok" | "info" | "bad";
  text: string;
  refusal?: { code: string; field: KnowledgeField | null };
}

/**
 * The index and its first `pages` pages of removed documents. Each page after the first starts below the oldest row read so far.
 */
async function readIndex(source: KnowledgeSource, owner: KnowledgeOwner, pages: number): Promise<SurfaceResult<KnowledgeSnapshot>> {
  const first = await source.list(owner);
  if (first.status !== "ok") return first;
  let snapshot = first.data;
  for (let page = 1; page < pages && snapshot.archiveHasMore; page++) {
    const older = await source.list(owner, snapshot.archived[snapshot.archived.length - 1].id);
    if (older.status !== "ok") return older;
    snapshot = { ...snapshot, archived: [...snapshot.archived, ...older.data.archived], archiveHasMore: older.data.archiveHasMore };
  }
  return { ...first, data: snapshot };
}

/**
 * The index, read again on `reload`, on the poll and on focus, so an orchestrator's write shows without a reload. The last
 * good index for the same owner stays on screen while a refresh loads, and while a further page of removed documents fails;
 * `olderFailure` says why that page did not load.
 */
function useKnowledgeIndex(source: KnowledgeSource, owner: KnowledgeOwner, enabled: boolean, pages: number) {
  const [nonce, setNonce] = useState(0);
  const loaded = useSurface(
    () =>
      enabled
        ? readIndex(source, owner, pages)
        : Promise.resolve(notOk<KnowledgeSnapshot>(source.provenance, "unsupported", "Nothing to read.", observation(Date.now()))),
    `knowledge:${owner.kind}:${owner.id}:${pages}#${nonce}`,
    source.provenance,
    enabled ? { pollMs: KNOWLEDGE_POLL_MS, onFocus: true } : undefined,
  );
  const lastGood = useRef<SurfaceState<KnowledgeSnapshot> | null>(null);
  if (loaded.status === "ok") lastGood.current = loaded;
  const good = lastGood.current;
  const kept = good?.status === "ok" && sameOwner(good.data, owner) ? good : null;
  let result: SurfaceState<KnowledgeSnapshot> = loaded;
  let olderFailure: string | null = null;
  if (loaded.status === "loading" && kept !== null) {
    result = kept;
  } else if (loaded.status !== "loading" && loaded.status !== "ok" && pages > 1 && kept !== null) {
    result = kept;
    olderFailure = loaded.reason;
  }
  return { result, olderFailure, loading: loaded.status === "loading", reload: () => setNonce((value) => value + 1) };
}

function sameOwner(snapshot: KnowledgeSnapshot, owner: KnowledgeOwner): boolean {
  return snapshot.owner.kind === owner.kind && snapshot.owner.id === owner.id;
}

/** One declared repository's documents on a workstream's Knowledge tab: read only, as the workers of that workstream see them. */
function InheritedRepository({ projectId, onOpen }: { projectId: string; onOpen?: (projectId: string) => void }) {
  const { surfaces } = useServices();
  const source = surfaces.knowledge;
  const owner = repositoryOwner(projectId);
  const name = basename(projectId);
  const loaded = useSurface(() => source.list(owner), `inherited-knowledge:${projectId}`, source.provenance);
  const [shown, setShown] = useState<KnowledgeDocument | null>(null);
  const rows = useKeyedActions<string>();

  const view = (key: string) => {
    if (shown?.key === key) {
      setShown(null);
      return;
    }
    void rows.run(key, "Opening…", async (): Promise<Outcome> => {
      const result = await source.get(owner, key);
      if (result.status !== "ok") throw new Error(`${key} could not be read. ${result.reason}`);
      setShown(result.data);
      return { kind: "saved", text: `Opened ${key}.` };
    });
  };

  return (
    <div className="ws-inherited-repository" data-repository={projectId}>
      <div className="ws-doc-head">
        <strong>{name}</strong>
        {onOpen && (
          <Button aria-label={`Open ${name} knowledge`} onClick={() => onOpen(projectId)}>
            Open Knowledge
          </Button>
        )}
      </div>
      {loaded.status === "loading" && <p className="ws-subtle">Loading {name} knowledge.</p>}
      {loaded.status !== "loading" && loaded.status !== "ok" && (
        <Notice tone="warn" role="status">
          {name} knowledge could not be read. {loaded.reason}
        </Notice>
      )}
      {loaded.status === "ok" && loaded.data.documents.length === 0 && (
        <p className="ws-subtle">No reference documents yet. Add them on the repository's Knowledge tab.</p>
      )}
      {loaded.status === "ok" && loaded.data.documents.length > 0 && (
        <ul className="ws-doc-list" aria-label={`${name} knowledge documents`}>
          {loaded.data.documents.map((doc) => (
            <li key={doc.key} className="ws-doc" data-kind="reference">
              <div className="ws-doc-head">
                <code>{doc.key}</code>
                <strong>{doc.title}</strong>
                {doc.stale && <Pill tone="warn">Stale</Pill>}
              </div>
              <p className="ws-doc-summary">{doc.summary}</p>
              <div className="ws-row">
                <Button
                  aria-label={`View document ${doc.key} of ${name}`}
                  aria-expanded={shown?.key === doc.key}
                  pending={rows.actionFor(doc.key).pending}
                  onClick={() => view(doc.key)}
                >
                  View
                </Button>
                {rows.actionFor(doc.key).state.phase === "idle" ? null : <ActionStatus action={rows.actionFor(doc.key)} />}
              </div>
              {shown?.key === doc.key && (
                <div className="ws-doc-body">
                  <Markdown text={shown.body} />
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function KnowledgeBody({
  owner,
  snapshot,
  access,
  live,
  reload,
  showOlder,
  olderLoading,
  olderFailure,
  declaredRepositories,
  onOpenRepositoryKnowledge,
}: {
  owner: KnowledgeOwner;
  snapshot: KnowledgeSnapshot;
  /** Why writes are off before this owner's own state is considered: no connection, no approver, or the page's lock. */
  access: string | null;
  live: boolean;
  reload: () => void;
  /** Shows the next page of removed documents. */
  showOlder: () => void;
  /** A further page of removed documents is loading. */
  olderLoading: boolean;
  /** Why a further page of removed documents did not load; the rows on screen are the last that did. */
  olderFailure: string | null;
  declaredRepositories: readonly string[];
  onOpenRepositoryKnowledge?: (projectId: string) => void;
}) {
  const { surfaces } = useServices();
  const source = surfaces.knowledge;
  // Save, Add and Remove share one result under the index, and one runs at a time.
  const action = useAction();
  // View, Edit, Confirm and Restore keep their own result beside their row.
  const rows = useKeyedActions<string>();
  const [target, setTarget] = useState<string | null>(null);
  const [status, setStatus] = useState<Status | null>(null);
  const [shown, setShown] = useState<KnowledgeDocument | null>(null);
  const [editing, setEditing] = useState<Edit | null>(null);
  const [addDraft, setAddDraft] = useState<Draft>(EMPTY_DRAFT);
  const { documents, archived, limits, budget, archiveHasMore } = snapshot;
  const workstream = owner.kind === "workstream";
  const blocked = access ?? (snapshot.ownerArchived ? (workstream ? ARCHIVED_REASON : ARCHIVED_REPOSITORY_REASON) : null);
  // A row's Confirm or Restore is a write too: while one runs, the other writes wait for it.
  const rowWriting =
    documents.some((doc) => rows.actionFor(`confirm:${doc.key}`).pending) || archived.some((row) => rows.actionFor(`restore:${row.id}`).pending);
  const busy = action.pending || rowWriting;
  const writeOff = blocked !== null || busy;
  const mine = (control: string) => action.pending && target === control;
  const waiting = (control: string) => busy && !mine(control);
  const instructions = documents.find((doc) => doc.kind === "instructions") ?? null;
  const references = documents.filter((doc) => doc.kind === "reference");
  // The form checks a draft before it is sent, and names the refusal the core would give it. Nothing is sent meanwhile.
  const addRefusal = draftRefusal(addDraft, snapshot);
  const addTyped = [addDraft.key, addDraft.title, addDraft.summary, addDraft.body].some((value) => value !== "");
  const addAfter = projectedBytes(snapshot, addDraft.key, documentBytes(addDraft.key, addDraft.title, addDraft.summary, addDraft.body));
  const addInUse = documents.some((doc) => doc.key === addDraft.key);
  const editRefusal = editing === null ? null : draftRefusal(editing, snapshot);
  const editAfter = editing === null ? 0 : projectedBytes(snapshot, editing.key, documentBytes(editing.key, editing.title, editing.summary, editing.body));

  // A listed document whose confirmed_at_ms moved is a new version: a body or draft read from the old one is dropped.
  useEffect(() => {
    const confirmedAt = new Map(documents.map((doc) => [doc.key, doc.confirmedAtMs] as const));
    setShown((doc) => (doc !== null && confirmedAt.get(doc.key) === doc.confirmedAtMs ? doc : null));
    setEditing((edit) => (edit !== null && confirmedAt.get(edit.key) === edit.confirmedAtMs ? edit : null));
  }, [documents]);

  /** Drops the open body and the edit draft of `key`, so neither shows text that a write has replaced. */
  const forgetDocument = (key: string) => {
    setShown((doc) => (doc?.key === key ? null : doc));
    setEditing((edit) => (edit?.key === key ? null : edit));
  };

  /** The result of one row's control, beside that row. Nothing shows while the control is idle. */
  const rowStatus = (key: string) => {
    const rowAction = rows.actionFor(key);
    if (rowAction.state.phase === "idle") return null;
    const isWrite = key.startsWith("confirm:") || key.startsWith("restore:");
    const guarded = isWrite ? { ...rowAction, retry: () => { if (!writeOff) rowAction.retry(); } } : rowAction;
    return <ActionStatus action={guarded} />;
  };

  /** A refusal in the core's words: the sentence, and the code and field a test or a support person can read. */
  const refused = (code: KnowledgeRefusalCode | null, field: KnowledgeField | null, bytes: number | null, budgetOf: number | null): Status => ({
    tone: "bad",
    text: refusalText(code ?? "", field, limits, bytes, budgetOf, owner.kind),
    refusal: { code: code ?? "", field },
  });

  /**
   * Sends one write under the action's pending state and shows its answer. A refusal keeps the open form and the typed
   * text; a failure reads as a plain sentence. `done` runs once the write is saved.
   */
  const perform = <T,>(
    control: string,
    label: string,
    send: () => Promise<KnowledgeReceipt<T>>,
    answer: (result: T) => Status,
    done?: () => void,
  ) => {
    setTarget(control);
    setStatus(null);
    void action.run(label, async () => {
      try {
        const receipt = await send();
        const next: Status = receipt.simulated ? { tone: "info", text: receipt.notice } : answer(receipt.result);
        setStatus(next);
        if (!receipt.simulated) reload();
        if (next.tone === "ok") done?.();
        return { kind: next.tone === "bad" ? "failed" : "saved", text: next.text };
      } catch (error) {
        setStatus({ tone: "bad", text: changeFailedText(asDaemonError(error), owner.kind) });
        return { kind: "failed", text: "" };
      }
    });
  };

  /**
   * Sends one row's write under that row's own result: pending on its button, the answer beside the row, and Retry on a
   * refusal or a failure. `done` runs once the write is saved.
   */
  const performRow = <T,>(
    key: string,
    label: string,
    send: () => Promise<KnowledgeReceipt<T>>,
    answer: (result: T) => Status,
    done?: () => void,
  ): Promise<void> => {
    const run = async (): Promise<Outcome> => {
      try {
        const receipt = await send();
        const next: Status = receipt.simulated ? { tone: "info", text: receipt.notice } : answer(receipt.result);
        if (!receipt.simulated) reload();
        if (next.tone === "ok") done?.();
        return { kind: next.tone === "bad" ? "failed" : "saved", text: next.text };
      } catch (error) {
        return { kind: "failed", text: changeFailedText(asDaemonError(error), owner.kind) };
      }
    };
    return rows.run(key, label, run);
  };

  const setAnswer = (result: KnowledgeSetResult): Status =>
    result.outcome === "refused"
      ? refused(result.refusal, result.field, result.bytes, result.budget)
      : { tone: "ok", text: savedText(result.outcome, result.key) };

  /** Reads one document with its body; a read that fails throws the sentence its row shows. */
  const read = async (key: string): Promise<KnowledgeDocument> => {
    const result = await source.get(owner, key);
    if (result.status === "ok") return result.data;
    throw new Error(`${key} could not be read. ${result.reason}`);
  };

  const view = (key: string) => {
    if (shown?.key === key) {
      setShown(null);
      return;
    }
    void rows.run(`view:${key}`, "Opening…", async (): Promise<Outcome> => {
      setShown(await read(key));
      return { kind: "saved", text: `Opened ${key}.` };
    });
  };

  const openEdit = (key: string) => {
    const open = async (): Promise<Outcome> => {
      const doc = await read(key);
      setEditing({ key, kind: doc.kind, title: doc.title, summary: doc.summary, body: doc.body, confirmedAtMs: doc.confirmedAtMs });
      return { kind: "saved", text: `Editing ${key}.` };
    };
    void rows.run(`open:${key}`, "Opening…", open);
  };

  const saveEdit = () => {
    if (editing === null || writeOff || editRefusal !== null) return;
    const draft = editing;
    perform(
      `edit:${draft.key}`,
      "Saving…",
      () => source.set(owner, { key: draft.key, kind: draft.kind, title: draft.title, summary: draft.summary, body: draft.body }),
      setAnswer,
      () => {
        setEditing(null);
        setShown(null);
      },
    );
  };

  const addDocument = () => {
    if (writeOff || addRefusal !== null) return;
    const draft = addDraft;
    perform(
      "add",
      "Adding…",
      () => source.set(owner, { ...draft }),
      setAnswer,
      () => {
        setAddDraft(EMPTY_DRAFT);
        forgetDocument(draft.key);
      },
    );
  };

  const confirm = (key: string) =>
    void performRow(
      `confirm:${key}`,
      "Confirming…",
      () => source.confirm(owner, key),
      (result) => (result.outcome === "refused" ? refused(result.refusal, null, null, null) : { tone: "ok", text: `Confirmed ${key}.` }),
    );

  const remove = (key: string) =>
    perform(
      `remove:${key}`,
      "Removing…",
      () => source.remove(owner, key),
      (result) =>
        result.outcome === "refused" ? refused(result.refusal, null, null, null) : { tone: "ok", text: `Removed ${key}. It is under Removed documents.` },
      () => forgetDocument(key),
    );

  const restore = (row: KnowledgeArchived) =>
    void performRow(
      `restore:${row.id}`,
      "Restoring…",
      () => source.restore(owner, row.id),
      (result) => (result.outcome === "refused" ? refused(result.refusal, null, result.bytes, result.budget) : { tone: "ok", text: `Restored ${row.key}.` }),
    );

  /** The sentence a refusal the form found shows, with the code and field it carries. */
  const refusalNotice = (refusal: DraftRefusal) => (
    <p className="ws-reason" role="status" data-refusal={refusal.code} data-field={refusal.field ?? undefined}>
      {refusalText(refusal.code, refusal.field, limits, refusal.bytes, refusal.budget, owner.kind)}
    </p>
  );

  /** One document as a list item: its markers, its controls, and its body or edit form when open. */
  const documentItem = (doc: KnowledgeEntry) => {
    const editingThis = editing?.key === doc.key;
    return (
      <>
        <div className="ws-doc-head">
          {doc.kind === "instructions" && <Pill tone="info">Instructions</Pill>}
          <code>{doc.key}</code>
          <strong>{doc.title}</strong>
          {doc.stale && <Pill tone="warn">Stale</Pill>}
        </div>
        <p className="ws-doc-summary">{doc.summary}</p>
        <p className="ws-subtle">
          {writtenByText(doc.writtenBy)}. Confirmed {dayText(doc.confirmedAtMs)}.
        </p>
        {editingThis && editing ? (
          <form
            noValidate
            className="ws-form ws-doc-edit"
            aria-label={`Edit document ${doc.key}`}
            onSubmit={(event) => {
              event.preventDefault();
              saveEdit();
            }}
          >
            <label>
              Title for {doc.key}
              <input type="text" autoComplete="off" value={editing.title} disabled={busy} onChange={(event) => setEditing({ ...editing, title: event.target.value })} />
            </label>
            <label>
              Summary for {doc.key}
              <input type="text" autoComplete="off" value={editing.summary} disabled={busy} onChange={(event) => setEditing({ ...editing, summary: event.target.value })} />
            </label>
            <label>
              Body for {doc.key}
              <textarea rows={8} value={editing.body} disabled={busy} onChange={(event) => setEditing({ ...editing, body: event.target.value })} />
            </label>
            <p className="ws-subtle">
              Body: {textBytes(editing.body)} of {editing.kind === "instructions" ? limits.maxInstructionsBytes : limits.maxBodyBytes} bytes. With this
              document: {bytesText(editAfter, budget)} used.
            </p>
            {editRefusal !== null && blocked === null && refusalNotice(editRefusal)}
            <div className="ws-row">
              <Button
                type="submit"
                variant="primary"
                aria-label={`Save document ${doc.key}`}
                pending={mine(`edit:${doc.key}`)}
                disabled={blocked !== null || waiting(`edit:${doc.key}`) || editRefusal !== null}
              >
                Save
              </Button>
              <Button disabled={busy} onClick={() => setEditing(null)}>
                Cancel
              </Button>
            </div>
          </form>
        ) : (
          <>
            <div className="ws-row">
              <Button
                aria-label={`View document ${doc.key}`}
                aria-expanded={shown?.key === doc.key}
                pending={rows.actionFor(`view:${doc.key}`).pending}
                onClick={() => view(doc.key)}
              >
                View
              </Button>
              <Button
                aria-label={`Edit document ${doc.key}`}
                pending={rows.actionFor(`open:${doc.key}`).pending}
                disabled={writeOff}
                onClick={() => openEdit(doc.key)}
              >
                Edit
              </Button>
              <Button
                aria-label={`Confirm document ${doc.key}`}
                pending={rows.actionFor(`confirm:${doc.key}`).pending}
                disabled={blocked !== null || (busy && !rows.actionFor(`confirm:${doc.key}`).pending)}
                onClick={() => void confirm(doc.key)}
              >
                Confirm
              </Button>
              <Button
                aria-label={`Remove document ${doc.key}`}
                pending={mine(`remove:${doc.key}`)}
                disabled={blocked !== null || waiting(`remove:${doc.key}`)}
                onClick={() => void remove(doc.key)}
              >
                Remove
              </Button>
            </div>
            {rowStatus(`view:${doc.key}`)}
            {rowStatus(`confirm:${doc.key}`)}
          </>
        )}
        {rowStatus(`open:${doc.key}`)}
        {shown?.key === doc.key && (
          <div className="ws-doc-body">
            <Markdown text={shown.body} />
          </div>
        )}
      </>
    );
  };

  return (
    <div className="ws-knowledge">
      {!live && <Badge tone="placeholder">Fixture data</Badge>}
      <p className="ws-subtle">
        {workstream
          ? "Reference material for this workstream. It never changes a gate, a bound or a grant."
          : "Reference material for this repository. It never changes a gate, a bound or a grant. Its instructions live in its AGENTS.md or CLAUDE.md."}
      </p>
      <p className="ws-subtle">{bytesText(snapshot.bytes, budget)} used.</p>
      {documents.some((doc) => doc.stale) && <p className="ws-subtle">{staleCaption(limits.staleAfterDays)}</p>}
      {blocked !== null && (
        <p className="ws-reason" role="status">
          {blocked}
        </p>
      )}

      <ul className="ws-doc-list" aria-label="Knowledge documents">
        {workstream && (
          <li className="ws-doc" data-slot="instructions">
            {instructions ? documentItem(instructions) : <p className="ws-subtle">{INSTRUCTIONS_EMPTY}</p>}
          </li>
        )}
        {references.length === 0 && <li className="ws-subtle">No reference documents yet.</li>}
        {references.map((doc) => (
          <li key={doc.key} className="ws-doc" data-kind="reference">
            {documentItem(doc)}
          </li>
        ))}
      </ul>

      <Disclosure summary="Add document">
        <form
          noValidate
          className="ws-form"
          aria-label="Add document"
          onSubmit={(event) => {
            event.preventDefault();
            addDocument();
          }}
        >
          {workstream && (
            <label>
              Kind
              <select
                value={addDraft.kind}
                disabled={writeOff}
                onChange={(event) => setAddDraft({ ...addDraft, kind: event.target.value === "instructions" ? "instructions" : "reference" })}
              >
                <option value="reference">Reference</option>
                <option value="instructions">Instructions</option>
              </select>
            </label>
          )}
          <label>
            New document key
            <input type="text" autoComplete="off" value={addDraft.key} disabled={writeOff} onChange={(event) => setAddDraft({ ...addDraft, key: event.target.value })} />
          </label>
          <p className="ws-subtle">
            {addInUse && addRefusal === null
              ? "This key is in use. Saving replaces its text, and the old text goes under Removed documents."
              : `Lowercase letters, digits and hyphens, at most ${limits.maxKeyBytes} bytes.`}
          </p>
          <label>
            New document title
            <input type="text" autoComplete="off" value={addDraft.title} disabled={writeOff} onChange={(event) => setAddDraft({ ...addDraft, title: event.target.value })} />
          </label>
          <label>
            New document summary
            <input type="text" autoComplete="off" value={addDraft.summary} disabled={writeOff} onChange={(event) => setAddDraft({ ...addDraft, summary: event.target.value })} />
          </label>
          <p className="ws-subtle">
            One line each: the title at most {limits.maxTitleChars} characters, the summary at most {limits.maxSummaryBytes} bytes.
          </p>
          <label>
            New document body
            <textarea rows={6} value={addDraft.body} disabled={writeOff} onChange={(event) => setAddDraft({ ...addDraft, body: event.target.value })} />
          </label>
          <p className="ws-subtle">
            Body: {textBytes(addDraft.body)} of {addDraft.kind === "instructions" ? limits.maxInstructionsBytes : limits.maxBodyBytes} bytes. With this
            document: {bytesText(addAfter, budget)} used.
          </p>
          <div className="ws-row">
            <Button type="submit" variant="primary" pending={mine("add")} disabled={blocked !== null || addRefusal !== null || waiting("add")}>
              Add document
            </Button>
          </div>
          {addTyped && addRefusal !== null && refusalNotice(addRefusal)}
        </form>
      </Disclosure>

      {archived.length > 0 && (
        <details>
          <summary>Removed documents ({archived.length})</summary>
          <ul className="ws-doc-list" aria-label="Removed documents">
            {archived.map((row) => (
              <li key={row.id} className="ws-doc" data-archive-id={row.id}>
                <div className="ws-doc-head">
                  <code>{row.key}</code>
                  <strong>{row.title}</strong>
                  <Pill tone="neutral">{row.reason === "removed" ? "Removed" : "Replaced"}</Pill>
                  {row.restored && <Pill tone="neutral">Restored</Pill>}
                </div>
                <p className="ws-subtle">
                  {writtenByText(row.writtenBy)}. {row.reason === "removed" ? "Removed" : "Replaced"} {dayText(row.archivedAtMs)}.
                </p>
                {!row.restored && (
                  <div className="ws-row">
                    <Button
                      aria-label={`Restore document ${row.key}`}
                      pending={rows.actionFor(`restore:${row.id}`).pending}
                      disabled={blocked !== null || (busy && !rows.actionFor(`restore:${row.id}`).pending)}
                      onClick={() => void restore(row)}
                    >
                      Restore
                    </Button>
                  </div>
                )}
                {rowStatus(`restore:${row.id}`)}
              </li>
            ))}
          </ul>
          {(archiveHasMore || olderFailure !== null) && (
            <div className="ws-row">
              {archiveHasMore && (
                <Button pending={olderLoading} onClick={showOlder}>
                  Show older removed documents
                </Button>
              )}
              {olderFailure !== null && (
                <Notice tone="bad" role="alert">
                  Older removed documents could not be read. {olderFailure}{" "}
                  <Button variant="quiet" onClick={reload}>
                    Retry
                  </Button>
                </Notice>
              )}
            </div>
          )}
        </details>
      )}

      {workstream && declaredRepositories.length > 0 && (
        <section aria-label="Inherited from declared repositories" className="ws-inherited">
          <h3>Inherited from declared repositories</h3>
          <p className="ws-subtle">Read only here. Each repository&apos;s documents change on its Knowledge tab, and workers on this workstream read them too.</p>
          {declaredRepositories.map((projectId) => (
            <InheritedRepository key={projectId} projectId={projectId} onOpen={onOpenRepositoryKnowledge} />
          ))}
        </section>
      )}

      <div className="ws-knowledge-result">
        <div role="status" aria-live="polite">
          {busy && action.state.phase === "pending" && <span className="ui-action-pending">{action.state.text}</span>}
          {status !== null && status.tone !== "bad" && <Notice tone={status.tone === "info" ? "info" : "ok"}>{status.text}</Notice>}
        </div>
        {status !== null && status.tone === "bad" && (
          <Notice tone="bad" role="alert" data-refusal={status.refusal?.code} data-field={status.refusal?.field ?? undefined}>
            {status.text}
          </Notice>
        )}
      </div>
    </div>
  );
}

/**
 * A workstream's or a repository's knowledge. Writes need a live connection and an approver, as the other user-only changes do; a page
 * lock (a stale connection, unread data, or an archived owner) turns them off with its reason. A workstream passes its declared
 * repositories, whose documents it lists read only, and a way to open each repository's Knowledge tab.
 */
export function KnowledgeSection({
  owner,
  locked = null,
  declaredRepositories = [],
  onOpenRepositoryKnowledge,
}: {
  owner: KnowledgeOwner;
  locked?: string | null;
  declaredRepositories?: readonly string[];
  onOpenRepositoryKnowledge?: (projectId: string) => void;
}) {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.knowledge;
  const live = source.provenance.kind === "daemon";
  // Read from the negotiated list, so the tab does not flicker while the connection restarts.
  const supported = !live || gate.connection.capabilities.includes("standing_approvals");
  const key = `${owner.kind}:${owner.id}`;
  // How many pages of removed documents the page shows, for the owner on screen.
  const [paging, setPaging] = useState({ key, pages: 1 });
  const pages = paging.key === key ? paging.pages : 1;
  const index = useKnowledgeIndex(source, owner, supported, pages);
  if (!supported) return <p className="ws-subtle">Knowledge is not available on this daemon.</p>;
  const access = live && !gate.connected ? notConnectedReason(owner.kind) : live && !gate.connection.approver ? APPROVER_REQUIRED_NOTICE : locked;
  const { result } = index;
  if (result.status === "loading") return <p className="ws-subtle" role="status">Loading knowledge.</p>;
  if (result.status !== "ok") {
    return (
      <Notice tone="warn" role="status">
        Knowledge could not be read. {result.reason}
      </Notice>
    );
  }
  return (
    <KnowledgeBody
      key={key}
      owner={owner}
      snapshot={result.data}
      access={access}
      live={live}
      reload={index.reload}
      showOlder={() => setPaging({ key, pages: pages + 1 })}
      olderLoading={index.loading && pages > 1}
      olderFailure={index.olderFailure}
      declaredRepositories={declaredRepositories}
      onOpenRepositoryKnowledge={onOpenRepositoryKnowledge}
    />
  );
}
