/*
 * A stateful in-memory `knowledge.*` daemon for tests. It follows the core's rules (crates/orchestrator-core/src/
 * knowledge.rs): the key rule, one instructions document per workstream, the budget and the document count, the
 * archive with one restore per row, and archived owners refusing every write. A repository holds reference documents
 * only, and a repository's requests name it by `project_id`. It does not detect secrets or hidden characters: a test
 * answers those refusals with `fake.stub`. It is test-only and never imported by app code.
 */
import type { KnowledgeAuthorWire, KnowledgeFieldWire, KnowledgeKindWire, KnowledgeOwnerIdWire, KnowledgeRefusalWire } from "../daemon/types";
import { StubRpcError, type FakeDaemon } from "./fakeDaemon";

const NOT_FOUND = -32010;
const INVALID = -32602;
const IDEMPOTENCY_CONFLICT = -32013;
const BUDGET = 262_144;
const MAX_DOCUMENTS = 50;
const ARCHIVE_PAGE = 50;
const KEY = /^[a-z0-9][a-z0-9-]*$/;
const DAY_MS = 86_400_000;
const LIMITS = {
  max_key_bytes: 40,
  max_title_chars: 200,
  max_summary_bytes: 200,
  max_body_bytes: 32_768,
  max_instructions_bytes: 4_096,
  stale_after_days: 180,
};

const encoder = new TextEncoder();
const bytesOf = (...parts: string[]) => parts.reduce((sum, part) => sum + encoder.encode(part).length, 0);

export interface FakeKnowledgeDocument {
  key: string;
  kind: KnowledgeKindWire;
  title: string;
  summary: string;
  body: string;
  written_by: KnowledgeAuthorWire;
  created_at_ms: number;
  confirmed_at_ms: number;
}

/** An archived row. It carries the `workstream_id` or `project_id` of the owner whose archive it is in. */
export type FakeKnowledgeArchived = FakeKnowledgeDocument &
  KnowledgeOwnerIdWire & {
    id: number;
    reason: "removed" | "replaced";
    archived_at_ms: number;
    archived_by: KnowledgeAuthorWire;
    restored: boolean;
  };

export interface FakeKnowledge {
  /** Live documents by workstream id. Each list is kept in the daemon's order when it is read. */
  documents: Record<string, FakeKnowledgeDocument[]>;
  /** Live reference documents by repository (project) id. */
  repositories: Record<string, FakeKnowledgeDocument[]>;
  /** Archived documents of every owner, oldest first. */
  archive: FakeKnowledgeArchived[];
  /** Archived workstreams: their documents stay readable and every write to them is refused. */
  archived: Set<string>;
  /** Archived repositories: the same rule, for their documents. */
  archivedRepositories: Set<string>;
}

export interface KnowledgeSeed {
  documents?: Record<string, FakeKnowledgeDocument[]>;
  repositories?: Record<string, FakeKnowledgeDocument[]>;
  archive?: FakeKnowledgeArchived[];
  archived?: string[];
  archivedRepositories?: string[];
}

type Params = Record<string, unknown>;
type Refusal = { refusal: KnowledgeRefusalWire; field?: KnowledgeFieldWire };

const sizeOf = (doc: Pick<FakeKnowledgeDocument, "key" | "title" | "summary" | "body">) => bytesOf(doc.key, doc.title, doc.summary, doc.body);
const totalOf = (docs: FakeKnowledgeDocument[]) => docs.reduce((sum, doc) => sum + sizeOf(doc), 0);
const byOrder = (a: FakeKnowledgeDocument, b: FakeKnowledgeDocument) =>
  (a.kind === b.kind ? 0 : a.kind === "instructions" ? -1 : 1) || b.confirmed_at_ms - a.confirmed_at_ms;

/** The core's content rules, in the order a refused save names its field. */
function contentRefusal(doc: Pick<FakeKnowledgeDocument, "key" | "kind" | "title" | "summary" | "body">): Refusal | null {
  if (!KEY.test(doc.key) || bytesOf(doc.key) > LIMITS.max_key_bytes) return { refusal: "bad_key", field: "key" };
  if (doc.title === "") return { refusal: "empty_title", field: "title" };
  if ([...doc.title].length > LIMITS.max_title_chars) return { refusal: "title_too_long", field: "title" };
  if (doc.summary === "") return { refusal: "empty_summary", field: "summary" };
  if (bytesOf(doc.summary) > LIMITS.max_summary_bytes) return { refusal: "summary_too_long", field: "summary" };
  if (doc.body === "") return { refusal: "empty_body", field: "body" };
  if (bytesOf(doc.body) > LIMITS.max_body_bytes) return { refusal: "body_too_long", field: "body" };
  if (doc.kind === "instructions" && bytesOf(doc.body) > LIMITS.max_instructions_bytes) return { refusal: "instructions_too_long", field: "body" };
  return null;
}

/** The owner a request names: its `project_id` for a repository, else its `workstream_id`. */
const ownerOf = (params: Params): KnowledgeOwnerIdWire =>
  typeof params.project_id === "string" ? { project_id: params.project_id } : { workstream_id: String(params.workstream_id) };

/** Installs the `knowledge.*` methods on `fake`, answering from one in-memory state, which is returned for inspection. */
export function installFakeKnowledge(fake: FakeDaemon, seed: KnowledgeSeed = {}, now: () => number = Date.now): FakeKnowledge {
  const state: FakeKnowledge = {
    documents: Object.fromEntries(Object.entries(seed.documents ?? {}).map(([id, docs]) => [id, [...docs]])),
    repositories: Object.fromEntries(Object.entries(seed.repositories ?? {}).map(([id, docs]) => [id, [...docs]])),
    archive: [...(seed.archive ?? [])],
    archived: new Set(seed.archived ?? []),
    archivedRepositories: new Set(seed.archivedRepositories ?? []),
  };
  const seen = new Map<string, { fingerprint: string; result: unknown }>();
  let nextArchiveId = 1 + Math.max(0, ...state.archive.map((row) => row.id));

  const docsOf = (owner: KnowledgeOwnerIdWire) => {
    const table = "workstream_id" in owner ? state.documents : state.repositories;
    const id = "workstream_id" in owner ? owner.workstream_id : owner.project_id;
    table[id] ??= [];
    return table[id];
  };
  const archivedOf = (owner: KnowledgeOwnerIdWire): boolean =>
    "workstream_id" in owner ? state.archived.has(owner.workstream_id) : state.archivedRepositories.has(owner.project_id);
  const archivedRefusal = (owner: KnowledgeOwnerIdWire): KnowledgeRefusalWire =>
    "workstream_id" in owner ? "workstream_archived" : "repository_archived";
  const isStale = (doc: FakeKnowledgeDocument) => now() - doc.confirmed_at_ms > LIMITS.stale_after_days * DAY_MS;

  /** Applies a write once per idempotency key; a replay returns the first answer. */
  const mutation = (method: string, apply: (params: Params) => unknown) => {
    fake.stub(method, (params: Params) => {
      const { idempotency_key: key, ...rest } = params;
      if (typeof key !== "string" || key === "") throw new StubRpcError(INVALID, "idempotency_key is required");
      const fingerprint = JSON.stringify([method, rest]);
      const prior = seen.get(key);
      if (prior) {
        if (prior.fingerprint !== fingerprint) throw new StubRpcError(IDEMPOTENCY_CONFLICT, "idempotency key reused with different parameters");
        return prior.result;
      }
      const result = apply(rest);
      seen.set(key, { fingerprint, result });
      return result;
    });
  };

  fake.stub("knowledge.list", (params: Params) => {
    const owner = ownerOf(params);
    // A page is the removed rows below `archive_before_id`, newest first; without one it is the newest page.
    const before = typeof params.archive_before_id === "number" ? params.archive_before_id : Number.POSITIVE_INFINITY;
    const removed = state.archive
      .filter(
        (row) =>
          row.id < before &&
          ("project_id" in owner ? "project_id" in row && row.project_id === owner.project_id : "workstream_id" in row && row.workstream_id === owner.workstream_id),
      )
      .sort((a, b) => b.id - a.id);
    const docs = [...docsOf(owner)].sort(byOrder);
    return {
      ...("workstream_id" in owner
        ? { workstream_id: owner.workstream_id, workstream_archived: archivedOf(owner) }
        : { project_id: owner.project_id, repository_archived: archivedOf(owner) }),
      documents: docs.map((doc) => ({
        key: doc.key,
        kind: doc.kind,
        title: doc.title,
        summary: doc.summary,
        written_by: doc.written_by,
        created_at_ms: doc.created_at_ms,
        confirmed_at_ms: doc.confirmed_at_ms,
        stale: isStale(doc),
        bytes: sizeOf(doc),
      })),
      bytes: totalOf(docs),
      budget: BUDGET,
      count: docs.length,
      max_documents: MAX_DOCUMENTS,
      archived: removed
        .slice(0, ARCHIVE_PAGE)
        .map((row) => ({
          id: row.id,
          key: row.key,
          kind: row.kind,
          title: row.title,
          summary: row.summary,
          written_by: row.written_by,
          archived_at_ms: row.archived_at_ms,
          reason: row.reason,
          archived_by: row.archived_by,
          restored: row.restored,
          bytes: sizeOf(row),
        })),
      archive_has_more: removed.length > ARCHIVE_PAGE,
      limits: LIMITS,
    };
  });

  fake.stub("knowledge.get", (params: Params) => {
    const owner = ownerOf(params);
    const doc = docsOf(owner).find((item) => item.key === params.key);
    if (!doc) throw new StubRpcError(NOT_FOUND, "document not found");
    return {
      ...owner,
      key: doc.key,
      kind: doc.kind,
      title: doc.title,
      summary: doc.summary,
      body: doc.body,
      written_by: doc.written_by,
      created_at_ms: doc.created_at_ms,
      confirmed_at_ms: doc.confirmed_at_ms,
      stale: isStale(doc),
    };
  });

  mutation("knowledge.set", (params) => {
    const owner = ownerOf(params);
    const kind: KnowledgeKindWire = params.kind === "instructions" ? "instructions" : "reference";
    const next = { key: String(params.key), kind, title: String(params.title), summary: String(params.summary), body: String(params.body) };
    const docs = docsOf(owner);
    const existing = docs.find((doc) => doc.key === next.key);
    const current = totalOf(docs);
    const projected = totalOf(docs.filter((doc) => doc !== existing)) + sizeOf(next);
    const answer = (outcome: string, extra: object = {}) => ({ ...owner, key: next.key, outcome, bytes: current, budget: BUDGET, ...extra });
    if (archivedOf(owner)) return answer("refused", { refusal: archivedRefusal(owner) });
    if ("project_id" in owner && kind === "instructions") return answer("refused", { refusal: "instructions_not_allowed" });
    const content = contentRefusal(next);
    if (content) return answer("refused", { refusal: content.refusal, ...(content.field ? { field: content.field } : {}) });
    if (existing && existing.kind !== kind) return answer("refused", { refusal: "key_in_use" });
    if (kind === "instructions" && docs.some((doc) => doc.kind === "instructions" && doc.key !== next.key)) {
      return answer("refused", { refusal: "instructions_exists" });
    }
    if (!existing && docs.length >= MAX_DOCUMENTS) return answer("refused", { refusal: "too_many_documents" });
    if (projected > BUDGET && projected > current) return answer("refused", { refusal: "over_budget", bytes: projected });
    const at = now();
    if (existing && existing.kind === next.kind && existing.title === next.title && existing.summary === next.summary && existing.body === next.body) {
      existing.confirmed_at_ms = at;
      return answer("confirmed", { bytes: totalOf(docs) });
    }
    if (existing) {
      state.archive.push({ ...existing, id: nextArchiveId++, ...owner, reason: "replaced", archived_at_ms: at, archived_by: "user", restored: false });
      docs.splice(docs.indexOf(existing), 1);
    }
    docs.push({ ...next, written_by: "user", created_at_ms: at, confirmed_at_ms: at });
    return answer(existing ? "updated" : "created", { bytes: totalOf(docs) });
  });

  mutation("knowledge.confirm", (params) => {
    const owner = ownerOf(params);
    if (archivedOf(owner)) return { ...owner, key: params.key, outcome: "refused", refusal: archivedRefusal(owner) };
    const doc = docsOf(owner).find((item) => item.key === params.key);
    if (!doc) throw new StubRpcError(NOT_FOUND, "document not found");
    doc.confirmed_at_ms = now();
    return { ...owner, key: doc.key, outcome: "confirmed" };
  });

  mutation("knowledge.remove", (params) => {
    const owner = ownerOf(params);
    if (archivedOf(owner)) return { ...owner, key: params.key, outcome: "refused", refusal: archivedRefusal(owner) };
    const docs = docsOf(owner);
    const doc = docs.find((item) => item.key === params.key);
    if (!doc) throw new StubRpcError(NOT_FOUND, "document not found");
    state.archive.push({ ...doc, id: nextArchiveId++, ...owner, reason: "removed", archived_at_ms: now(), archived_by: "user", restored: false });
    docs.splice(docs.indexOf(doc), 1);
    return { ...owner, key: doc.key, outcome: "removed" };
  });

  mutation("knowledge.restore", (params) => {
    // The archive is named by `project_id` for a repository. A workstream's needs none, so its rows are the ones left.
    const repository = typeof params.project_id === "string";
    const row = state.archive.find((item) => item.id === params.archive_id && ("project_id" in item) === repository);
    if (!row) throw new StubRpcError(NOT_FOUND, "archive row not found");
    const owner: KnowledgeOwnerIdWire = "project_id" in row ? { project_id: row.project_id } : { workstream_id: row.workstream_id };
    const refuse = (refusal: KnowledgeRefusalWire, extra: object = {}) => ({ archive_id: row.id, outcome: "refused", refusal, ...extra });
    if (row.restored) return refuse("already_restored");
    if (archivedOf(owner)) return refuse(archivedRefusal(owner));
    const docs = docsOf(owner);
    if (docs.some((doc) => doc.key === row.key)) return refuse("key_in_use");
    if (row.kind === "instructions" && docs.some((doc) => doc.kind === "instructions")) return refuse("instructions_exists");
    if (docs.length >= MAX_DOCUMENTS) return refuse("too_many_documents");
    const projected = totalOf(docs) + sizeOf(row);
    if (projected > BUDGET) return refuse("over_budget", { bytes: projected, budget: BUDGET });
    docs.push({
      key: row.key,
      kind: row.kind,
      title: row.title,
      summary: row.summary,
      body: row.body,
      written_by: row.written_by,
      created_at_ms: row.created_at_ms,
      confirmed_at_ms: now(),
    });
    row.restored = true;
    return { archive_id: row.id, outcome: "restored" };
  });

  return state;
}
