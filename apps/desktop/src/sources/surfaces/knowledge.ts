/**
 * Workstream and repository knowledge (DPES-1108): `knowledge.list`, `knowledge.get`, `knowledge.set`, `knowledge.confirm`,
 * `knowledge.remove` and `knowledge.restore`. An owner is a workstream or a repository; each keeps its own index, budget and archive.
 *
 * Rules (as `memory.ts`):
 * - the live source never imports fixtures. A failed read is `unavailable`, `unsupported` when the daemon has no
 *   `standing_approvals` capability or no knowledge methods; it never answers fixture data.
 * - the four writes are user-only. Each idempotency key is reused only while the previous outcome is unknown.
 * - a refusal is the outcome of a write, not a failure: the app shows its code and nothing is saved.
 * - the fixture source never calls the daemon and never saves anything. Its receipts say so.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type { KnowledgeGetWire, KnowledgeListWire, KnowledgeOwner } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type {
  KnowledgeConfirmResult,
  KnowledgeDocument,
  KnowledgeKind,
  KnowledgeLimits,
  KnowledgeReceipt,
  KnowledgeRemoveResult,
  KnowledgeRestoreResult,
  KnowledgeSetResult,
  KnowledgeSnapshot,
  KnowledgeSource,
  Provenance,
} from "./types";

export const KNOWLEDGE_METHODS = [
  "knowledge.list",
  "knowledge.get",
  "knowledge.set",
  "knowledge.confirm",
  "knowledge.remove",
  "knowledge.restore",
] as const;

export const FIXTURE_KNOWLEDGE_NOTICE = "Fixture data: nothing was saved.";

/** A workstream's knowledge, by the workstream's id. */
export const workstreamOwner = (id: string): KnowledgeOwner => ({ kind: "workstream", id });
/** A repository's knowledge, by the repository's project id (its root path). */
export const repositoryOwner = (id: string): KnowledgeOwner => ({ kind: "repository", id });

export function mapKnowledgeList(wire: KnowledgeListWire): KnowledgeSnapshot {
  return {
    owner: "workstream_id" in wire ? workstreamOwner(wire.workstream_id) : repositoryOwner(wire.project_id),
    ownerArchived: "workstream_id" in wire ? wire.workstream_archived : wire.repository_archived,
    documents: wire.documents.map((doc) => ({
      key: doc.key,
      kind: doc.kind,
      title: doc.title,
      summary: doc.summary,
      writtenBy: doc.written_by,
      createdAtMs: doc.created_at_ms,
      confirmedAtMs: doc.confirmed_at_ms,
      stale: doc.stale,
      bytes: doc.bytes,
    })),
    bytes: wire.bytes,
    budget: wire.budget,
    count: wire.count,
    maxDocuments: wire.max_documents,
    archived: wire.archived.map((row) => ({
      id: row.id,
      key: row.key,
      kind: row.kind,
      title: row.title,
      summary: row.summary,
      writtenBy: row.written_by,
      archivedAtMs: row.archived_at_ms,
      reason: row.reason,
      archivedBy: row.archived_by,
      restored: row.restored,
      bytes: row.bytes,
    })),
    archiveHasMore: wire.archive_has_more,
    limits: {
      maxKeyBytes: wire.limits.max_key_bytes,
      maxTitleChars: wire.limits.max_title_chars,
      maxSummaryBytes: wire.limits.max_summary_bytes,
      maxBodyBytes: wire.limits.max_body_bytes,
      maxInstructionsBytes: wire.limits.max_instructions_bytes,
      staleAfterDays: wire.limits.stale_after_days,
    },
  };
}

export function mapKnowledgeGet(wire: KnowledgeGetWire): KnowledgeDocument {
  return {
    owner: "workstream_id" in wire ? workstreamOwner(wire.workstream_id) : repositoryOwner(wire.project_id),
    key: wire.key,
    kind: wire.kind,
    title: wire.title,
    summary: wire.summary,
    body: wire.body,
    writtenBy: wire.written_by,
    createdAtMs: wire.created_at_ms,
    confirmedAtMs: wire.confirmed_at_ms,
    stale: wire.stale,
  };
}

export function createLiveKnowledge(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker,
  now: () => number,
): KnowledgeSource {
  /** Sends one write under its tracked key; the key survives only an answer that leaves the outcome unknown. */
  const change = async <T>(tracked: string, fingerprint: string, send: (key: string) => Promise<T>): Promise<KnowledgeReceipt<T>> => {
    const key = keys.keyFor(tracked, fingerprint);
    try {
      const result = await send(key);
      keys.settle(tracked, null);
      return { simulated: false, provenance, notice: null, result };
    } catch (error) {
      keys.settle(tracked, asDaemonError(error));
      throw error;
    }
  };
  return {
    provenance,
    list: (owner, archiveBeforeId) =>
      liveRead(provenance, now, async () => mapKnowledgeList(await connection.api().knowledgeList(owner, archiveBeforeId))),
    get: (owner, key) => liveRead(provenance, now, async () => mapKnowledgeGet(await connection.api().knowledgeGet(owner, key))),
    set: (owner, input) =>
      change(`knowledge:set:${owner.kind}:${owner.id}:${input.key}`, JSON.stringify(input), async (idempotencyKey) => {
        const wire = await connection.api().knowledgeSet(owner, input, idempotencyKey);
        return { key: wire.key, outcome: wire.outcome, refusal: wire.refusal ?? null, field: wire.field ?? null, bytes: wire.bytes, budget: wire.budget };
      }),
    confirm: (owner, key) =>
      change(`knowledge:confirm:${owner.kind}:${owner.id}:${key}`, "", async (idempotencyKey) => {
        const wire = await connection.api().knowledgeConfirm(owner, key, idempotencyKey);
        return { key: wire.key, outcome: wire.outcome, refusal: wire.refusal ?? null };
      }),
    remove: (owner, key) =>
      change(`knowledge:remove:${owner.kind}:${owner.id}:${key}`, "", async (idempotencyKey) => {
        const wire = await connection.api().knowledgeRemove(owner, key, idempotencyKey);
        return { key: wire.key, outcome: wire.outcome, refusal: wire.refusal ?? null };
      }),
    restore: (owner, archiveId) =>
      change(`knowledge:restore:${owner.kind}:${owner.id}:${archiveId}`, "", async (idempotencyKey) => {
        const wire = await connection.api().knowledgeRestore(archiveId, idempotencyKey, owner);
        return { archiveId: wire.archive_id, outcome: wire.outcome, refusal: wire.refusal ?? null, bytes: wire.bytes ?? null, budget: wire.budget ?? null };
      }),
  };
}

const DAY_MS = 86_400_000;
const encoder = new TextEncoder();
const documentBytes = (doc: { key: string; title: string; summary: string; body?: string }): number =>
  encoder.encode(doc.key + doc.title + doc.summary + (doc.body ?? "")).length;

/** The core's budget and limits (`knowledge.rs`); the daemon-less fixture source and the refusal copy use them. */
export const KNOWLEDGE_BUDGET = 262_144;
export const CORE_KNOWLEDGE_LIMITS: KnowledgeLimits = {
  maxKeyBytes: 40,
  maxTitleChars: 200,
  maxSummaryBytes: 200,
  maxBodyBytes: 32_768,
  maxInstructionsBytes: 4_096,
  staleAfterDays: 180,
};

function fixtureDocuments(owner: KnowledgeOwner, now: number): KnowledgeDocument[] {
  const doc = (
    key: string,
    kind: KnowledgeKind,
    title: string,
    summary: string,
    body: string,
    writtenBy: KnowledgeDocument["writtenBy"],
    ageDays: number,
    stale = false,
  ): KnowledgeDocument => ({
    owner,
    key,
    kind,
    title,
    summary,
    body,
    writtenBy,
    createdAtMs: now - (ageDays + 10) * DAY_MS,
    confirmedAtMs: now - ageDays * DAY_MS,
    stale,
  });
  const references = [
    doc("api-notes", "reference", "API notes", "How the billing API pages", "Pages are cursor based. Follow next_cursor.", "user", 5),
    doc("release-freeze", "reference", "Release freeze", "Releases freeze on Fridays after noon.", "No releases after noon on Fridays.", "orchestrator", 200, true),
  ];
  // A repository holds reference documents only: its instructions live in its AGENTS.md or CLAUDE.md.
  return owner.kind === "workstream"
    ? [doc("standing-rules", "instructions", "Standing rules", "Rules for this workstream", "Keep changes small and reviewable.", "user", 3), ...references]
    : references;
}

export function createFixtureKnowledge(scenario: SurfaceFixtureScenario, now: () => number): KnowledgeSource {
  const provenance: Provenance = { kind: "fixture", id: "D9", fixture: "knowledge" };
  const simulated = <T>(): Promise<KnowledgeReceipt<T>> => Promise.resolve({ simulated: true, provenance, notice: FIXTURE_KNOWLEDGE_NOTICE });
  return {
    provenance,
    list(owner) {
      if (scenario === "loading") return new Promise(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: knowledge is ${scenario}.`, observation(now())));
      }
      const documents = scenario === "empty" ? [] : fixtureDocuments(owner, now());
      const snapshot: KnowledgeSnapshot = {
        owner,
        ownerArchived: false,
        documents: documents.map((doc) => ({
          key: doc.key,
          kind: doc.kind,
          title: doc.title,
          summary: doc.summary,
          writtenBy: doc.writtenBy,
          createdAtMs: doc.createdAtMs,
          confirmedAtMs: doc.confirmedAtMs,
          stale: doc.stale,
          bytes: documentBytes(doc),
        })),
        bytes: documents.reduce((sum, doc) => sum + documentBytes(doc), 0),
        budget: KNOWLEDGE_BUDGET,
        count: documents.length,
        maxDocuments: 50,
        archived:
          scenario === "empty"
            ? []
            : [
                {
                  id: 1,
                  key: "old-branch",
                  kind: "reference",
                  title: "Old branch",
                  summary: "Branch from develop",
                  writtenBy: "user",
                  archivedAtMs: now() - 2 * DAY_MS,
                  reason: "removed",
                  archivedBy: "user",
                  restored: false,
                  bytes: documentBytes({ key: "old-branch", title: "Old branch", summary: "Branch from develop" }),
                },
              ],
        archiveHasMore: false,
        limits: CORE_KNOWLEDGE_LIMITS,
      };
      return Promise.resolve(okResult(provenance, snapshot, observation(now())));
    },
    get(owner, key) {
      if (scenario === "loading") return new Promise(() => undefined);
      const found = (scenario === "empty" ? [] : fixtureDocuments(owner, now())).find((doc) => doc.key === key);
      return Promise.resolve(
        found
          ? okResult(provenance, found, observation(now()))
          : notOk(provenance, "unavailable", "Fixture data: there is no document with this key.", observation(now())),
      );
    },
    set: () => simulated<KnowledgeSetResult>(),
    confirm: () => simulated<KnowledgeConfirmResult>(),
    remove: () => simulated<KnowledgeRemoveResult>(),
    restore: () => simulated<KnowledgeRestoreResult>(),
  };
}
