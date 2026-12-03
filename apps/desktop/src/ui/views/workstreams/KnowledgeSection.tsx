/**
 * A workstream's knowledge on its Knowledge tab (DPES-1108): the Instructions slot first, then the index of reference
 * documents. A document's body opens on request; its edit, confirm and remove controls send one write each. Below the
 * index: the add form and the removed documents, which can be restored. A refusal is named by its plain sentence, keeps
 * the typed text, and saves nothing.
 */
import { useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type {
  KnowledgeArchived,
  KnowledgeDocument,
  KnowledgeEntry,
  KnowledgeField,
  KnowledgeKind,
  KnowledgeReceipt,
  KnowledgeRefusalCode,
  KnowledgeSetResult,
  KnowledgeSnapshot,
  KnowledgeSource,
} from "../../../sources/surfaces/types";
import { useAction } from "../../action";
import { useGate, useServices, useSurface, type SurfaceState } from "../../services";
import { Badge, Button, Disclosure, Markdown, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { bytesText, dayText, textBytes } from "../settings/preferencesModel";
import {
  ARCHIVED_REASON,
  INSTRUCTIONS_EMPTY,
  NOT_CONNECTED_REASON,
  changeFailedText,
  documentBytes,
  draftRefusal,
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

/** What a finished write says: the sentence, and for a refusal the code and field the core named. */
interface Status {
  tone: "ok" | "info" | "bad";
  text: string;
  refusal?: { code: string; field: KnowledgeField | null };
}

/** The index, read again on `reload`. The last answer for the same workstream stays on screen while a refresh loads. */
function useKnowledgeIndex(source: KnowledgeSource, workstreamId: string, enabled: boolean) {
  const [nonce, setNonce] = useState(0);
  const loaded = useSurface(
    () =>
      enabled
        ? source.list(workstreamId)
        : Promise.resolve(notOk<KnowledgeSnapshot>(source.provenance, "unsupported", "Nothing to read.", observation(Date.now()))),
    `knowledge:${workstreamId}#${nonce}`,
    source.provenance,
  );
  const last = useRef<SurfaceState<KnowledgeSnapshot> | null>(null);
  if (loaded.status !== "loading") last.current = loaded;
  const kept = last.current;
  const result = loaded.status === "loading" && kept?.status === "ok" && kept.data.workstreamId === workstreamId ? kept : loaded;
  return { result, reload: () => setNonce((value) => value + 1) };
}

function KnowledgeBody({
  workstreamId,
  snapshot,
  access,
  live,
  reload,
}: {
  workstreamId: string;
  snapshot: KnowledgeSnapshot;
  /** Why writes are off before this workstream's own state is considered: no connection, no approver, or the page's lock. */
  access: string | null;
  live: boolean;
  reload: () => void;
}) {
  const { surfaces } = useServices();
  const source = surfaces.knowledge;
  const action = useAction();
  const [target, setTarget] = useState<string | null>(null);
  const [status, setStatus] = useState<Status | null>(null);
  const [shown, setShown] = useState<KnowledgeDocument | null>(null);
  const [editing, setEditing] = useState<Draft | null>(null);
  const [addDraft, setAddDraft] = useState<Draft>(EMPTY_DRAFT);
  const { documents, archived, limits, budget } = snapshot;
  const blocked = access ?? (snapshot.workstreamArchived ? ARCHIVED_REASON : null);
  const busy = action.pending;
  const writeOff = blocked !== null || busy;
  const mine = (control: string) => busy && target === control;
  const waiting = (control: string) => busy && target !== control;
  const instructions = documents.find((doc) => doc.kind === "instructions") ?? null;
  const references = documents.filter((doc) => doc.kind === "reference");
  // The form checks a draft before it is sent, and names the refusal the core would give it. Nothing is sent meanwhile.
  const addRefusal = draftRefusal(addDraft, snapshot);
  const addTyped = [addDraft.key, addDraft.title, addDraft.summary, addDraft.body].some((value) => value !== "");
  const addAfter = projectedBytes(snapshot, addDraft.key, documentBytes(addDraft.key, addDraft.title, addDraft.summary, addDraft.body));
  const addInUse = documents.some((doc) => doc.key === addDraft.key);
  const editRefusal = editing === null ? null : draftRefusal(editing, snapshot);
  const editAfter = editing === null ? 0 : projectedBytes(snapshot, editing.key, documentBytes(editing.key, editing.title, editing.summary, editing.body));

  /** A refusal in the core's words: the sentence, and the code and field a test or a support person can read. */
  const refused = (code: KnowledgeRefusalCode | null, field: KnowledgeField | null, bytes: number | null, budgetOf: number | null): Status => ({
    tone: "bad",
    text: refusalText(code ?? "", field, limits, bytes, budgetOf),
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
        setStatus({ tone: "bad", text: changeFailedText(asDaemonError(error)) });
        return { kind: "failed", text: "" };
      }
    });
  };

  const setAnswer = (result: KnowledgeSetResult): Status =>
    result.outcome === "refused"
      ? refused(result.refusal, result.field, result.bytes, result.budget)
      : { tone: "ok", text: savedText(result.outcome, result.key) };

  /** Reads one document with its body, or says why it could not be read. */
  const read = async (key: string): Promise<KnowledgeDocument | null> => {
    const result = await source.get(workstreamId, key);
    if (result.status === "ok") return result.data;
    setStatus({ tone: "bad", text: `${key} could not be read. ${result.reason}` });
    return null;
  };

  const view = async (key: string) => {
    if (shown?.key === key) {
      setShown(null);
      return;
    }
    const doc = await read(key);
    if (doc) setShown(doc);
  };

  const openEdit = async (key: string) => {
    const doc = await read(key);
    if (doc) setEditing({ key, kind: doc.kind, title: doc.title, summary: doc.summary, body: doc.body });
  };

  const saveEdit = () => {
    if (editing === null || writeOff || editRefusal !== null) return;
    const draft = editing;
    perform(
      `edit:${draft.key}`,
      "Saving…",
      () => source.set(workstreamId, { ...draft }),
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
      () => source.set(workstreamId, { ...draft }),
      setAnswer,
      () => setAddDraft(EMPTY_DRAFT),
    );
  };

  const confirm = (key: string) =>
    perform(
      `confirm:${key}`,
      "Confirming…",
      () => source.confirm(workstreamId, key),
      (result) => (result.outcome === "refused" ? refused(result.refusal, null, null, null) : { tone: "ok", text: `Confirmed ${key}.` }),
    );

  const remove = (key: string) =>
    perform(
      `remove:${key}`,
      "Removing…",
      () => source.remove(workstreamId, key),
      (result) =>
        result.outcome === "refused" ? refused(result.refusal, null, null, null) : { tone: "ok", text: `Removed ${key}. It is under Removed documents.` },
      () => {
        if (shown?.key === key) setShown(null);
        if (editing?.key === key) setEditing(null);
      },
    );

  const restore = (row: KnowledgeArchived) =>
    perform(
      `restore:${row.id}`,
      "Restoring…",
      () => source.restore(row.id),
      (result) => (result.outcome === "refused" ? refused(result.refusal, null, result.bytes, result.budget) : { tone: "ok", text: `Restored ${row.key}.` }),
    );

  /** The sentence a refusal the form found shows, with the code and field it carries. */
  const refusalNotice = (refusal: DraftRefusal) => (
    <p className="ws-reason" role="status" data-refusal={refusal.code} data-field={refusal.field ?? undefined}>
      {refusalText(refusal.code, refusal.field, limits, refusal.bytes, refusal.budget)}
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
                disabled={waiting(`edit:${doc.key}`) || writeOff || editRefusal !== null}
              >
                Save
              </Button>
              <Button disabled={busy} onClick={() => setEditing(null)}>
                Cancel
              </Button>
            </div>
          </form>
        ) : (
          <div className="ws-row">
            <Button aria-label={`View document ${doc.key}`} aria-expanded={shown?.key === doc.key} onClick={() => void view(doc.key)}>
              View
            </Button>
            <Button aria-label={`Edit document ${doc.key}`} disabled={writeOff} onClick={() => void openEdit(doc.key)}>
              Edit
            </Button>
            <Button
              aria-label={`Confirm document ${doc.key}`}
              pending={mine(`confirm:${doc.key}`)}
              disabled={writeOff || waiting(`confirm:${doc.key}`)}
              onClick={() => void confirm(doc.key)}
            >
              Confirm
            </Button>
            <Button
              aria-label={`Remove document ${doc.key}`}
              pending={mine(`remove:${doc.key}`)}
              disabled={writeOff || waiting(`remove:${doc.key}`)}
              onClick={() => void remove(doc.key)}
            >
              Remove
            </Button>
          </div>
        )}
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
      <p className="ws-subtle">Reference material for this workstream. It never changes a gate, a bound or a grant.</p>
      <p className="ws-subtle">{bytesText(snapshot.bytes, budget)} used.</p>
      {documents.some((doc) => doc.stale) && <p className="ws-subtle">{staleCaption(limits.staleAfterDays)}</p>}
      {blocked !== null && (
        <p className="ws-reason" role="status">
          {blocked}
        </p>
      )}

      <ul className="ws-doc-list" aria-label="Knowledge documents">
        <li className="ws-doc" data-slot="instructions">
          {instructions ? documentItem(instructions) : <p className="ws-subtle">{INSTRUCTIONS_EMPTY}</p>}
        </li>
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
          <label>
            New document key
            <input type="text" autoComplete="off" value={addDraft.key} disabled={writeOff} onChange={(event) => setAddDraft({ ...addDraft, key: event.target.value })} />
          </label>
          <p className="ws-subtle">
            {addInUse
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
            <Button type="submit" variant="primary" pending={mine("add")} disabled={writeOff || addRefusal !== null || waiting("add")}>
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
                      pending={mine(`restore:${row.id}`)}
                      disabled={writeOff || waiting(`restore:${row.id}`)}
                      onClick={() => void restore(row)}
                    >
                      Restore
                    </Button>
                  </div>
                )}
              </li>
            ))}
          </ul>
        </details>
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
 * A workstream's knowledge. Writes need a live connection and an approver, as the other user-only changes do; a page
 * lock (a stale connection, unread data, or an archived workstream) turns them off with its reason.
 */
export function KnowledgeSection({ workstreamId, locked }: { workstreamId: string; locked: string | null }) {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.knowledge;
  const live = source.provenance.kind === "daemon";
  // Read from the negotiated list, so the tab does not flicker while the connection restarts.
  const supported = !live || gate.connection.capabilities.includes("standing_approvals");
  const index = useKnowledgeIndex(source, workstreamId, supported);
  if (!supported) return <p className="ws-subtle">Knowledge is not available on this daemon.</p>;
  const access = live && !gate.connected ? NOT_CONNECTED_REASON : live && !gate.connection.approver ? APPROVER_REQUIRED_NOTICE : locked;
  const { result } = index;
  if (result.status === "loading") return <p className="ws-subtle" role="status">Loading knowledge.</p>;
  if (result.status !== "ok") {
    return (
      <Notice tone="warn" role="status">
        Knowledge could not be read. {result.reason}
      </Notice>
    );
  }
  return <KnowledgeBody key={workstreamId} workstreamId={workstreamId} snapshot={result.data} access={access} live={live} reload={index.reload} />;
}
