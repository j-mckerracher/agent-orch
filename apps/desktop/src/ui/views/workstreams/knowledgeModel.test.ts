import { describe, expect, it } from "vitest";
import { CORE_KNOWLEDGE_LIMITS, workstreamOwner } from "../../../sources/surfaces/knowledge";
import type { KnowledgeKind, KnowledgeSnapshot } from "../../../sources/surfaces/types";
import { draftRefusal, isRefusalCode, notConnectedReason, overBudget, projectedBytes, REFUSAL_CODES, refusalText } from "./knowledgeModel";

const GENERIC = "The app refused this document. Nothing was saved.";

const snapshotOf = (bytes: number, documents: Array<{ key: string; bytes: number; kind?: KnowledgeKind }>): KnowledgeSnapshot => ({
  owner: workstreamOwner("ws-1"),
  ownerArchived: false,
  documents: documents.map((doc) => ({
    key: doc.key,
    kind: doc.kind ?? "reference",
    title: doc.key,
    summary: doc.key,
    writtenBy: "user",
    createdAtMs: 0,
    confirmedAtMs: 0,
    stale: false,
    bytes: doc.bytes,
  })),
  bytes,
  budget: 262144,
  count: documents.length,
  maxDocuments: 50,
  archived: [],
  archiveHasMore: false,
  limits: CORE_KNOWLEDGE_LIMITS,
});

const EMPTY = snapshotOf(0, []);
const draft = (over: Partial<{ key: string; kind: KnowledgeKind; title: string; summary: string; body: string }> = {}) => ({
  key: "api-notes",
  kind: "reference" as const,
  title: "API notes",
  summary: "How the billing API pages",
  body: "Pages are cursor based.",
  ...over,
});

describe("knowledge refusals", () => {
  it("gives every refusal code its own sentence, and an unknown code the generic one", () => {
    for (const code of REFUSAL_CODES) {
      expect(refusalText(code, null, CORE_KNOWLEDGE_LIMITS, null, null)).not.toBe(GENERIC);
    }
    expect(refusalText("a_code_from_a_newer_daemon", null, CORE_KNOWLEDGE_LIMITS, null, null)).toBe(GENERIC);
    expect(isRefusalCode("looks_sensitive")).toBe(true);
    expect(isRefusalCode("a_code_from_a_newer_daemon")).toBe(false);
    expect(isRefusalCode(null)).toBe(false);
  });

  it("names the field a hidden character or a secret was found in", () => {
    expect(refusalText("control_character", "title", CORE_KNOWLEDGE_LIMITS, null, null)).toBe(
      "The title holds a hidden or control character, such as a zero-width space. Retype it without that character. Nothing was saved.",
    );
    expect(refusalText("looks_sensitive", "body", CORE_KNOWLEDGE_LIMITS, null, null)).toBe(
      "The body looks like a password, a token or another secret, so it was not saved. Remove the secret and try again. Nothing was saved.",
    );
  });

  it("says over the budget with the size the workstream would reach", () => {
    expect(refusalText("over_budget", null, CORE_KNOWLEDGE_LIMITS, 262162, 262144)).toBe(
      "Over the budget: 262162 of 262144 bytes. Shorten or remove a document. Nothing was saved.",
    );
  });

  it("words the repository refusals in repository terms", () => {
    expect(refusalText("instructions_not_allowed", null, CORE_KNOWLEDGE_LIMITS, null, null)).toBe(
      "Repositories hold reference documents only. Put instructions in the repository's AGENTS.md or CLAUDE.md.",
    );
    expect(refusalText("repository_archived", null, CORE_KNOWLEDGE_LIMITS, null, null)).toBe(
      "This repository is archived. Register it again before changing its knowledge.",
    );
    expect(refusalText("over_budget", null, CORE_KNOWLEDGE_LIMITS, null, null, "repository")).toBe(
      "This repository is over its byte budget. Shorten or remove a document. Nothing was saved.",
    );
    expect(refusalText("too_many_documents", null, CORE_KNOWLEDGE_LIMITS, null, null, "repository")).toBe(
      "This repository already holds the most documents it allows. Remove one first. Nothing was saved.",
    );
  });

  it("says the reason writes are off in the owner's own noun", () => {
    expect(notConnectedReason("workstream")).toBe("Reconnect to the daemon to change this workstream's knowledge.");
    expect(notConnectedReason("repository")).toBe("Reconnect to the daemon to change this repository's knowledge.");
  });
});

describe("knowledge form checks", () => {
  it("finds the refusal the core would give a bad key, before anything is sent", () => {
    expect(draftRefusal(draft({ key: "Bad Key" }), EMPTY)).toEqual({ code: "bad_key", field: "key", bytes: null, budget: null });
    expect(draftRefusal(draft({ key: "a".repeat(41) }), EMPTY)).toEqual({ code: "bad_key", field: "key", bytes: null, budget: null });
    expect(draftRefusal(draft(), EMPTY)).toBeNull();
  });

  it("finds a line break in a title or summary as a control character, and an empty body as empty", () => {
    expect(draftRefusal(draft({ title: "Two\nlines" }), EMPTY)).toEqual({ code: "control_character", field: "title", bytes: null, budget: null });
    expect(draftRefusal(draft({ body: "   " }), EMPTY)).toEqual({ code: "empty_body", field: "body", bytes: null, budget: null });
  });

  it("holds standing instructions to their own limit and to one document", () => {
    expect(draftRefusal(draft({ kind: "instructions", body: "x".repeat(4097) }), EMPTY)).toEqual({
      code: "instructions_too_long",
      field: "body",
      bytes: null,
      budget: null,
    });
    const taken = snapshotOf(10, [{ key: "standing-rules", bytes: 10, kind: "instructions" }]);
    expect(draftRefusal(draft({ key: "more-rules", kind: "instructions" }), taken)).toEqual({
      code: "instructions_exists",
      field: null,
      bytes: null,
      budget: null,
    });
    expect(draftRefusal(draft({ key: "standing-rules", kind: "instructions" }), taken)).toBeNull();
  });

  it("replaces the size of a document with the same key, and counts a new key on top", () => {
    const full = snapshotOf(262144, [{ key: "bulk", bytes: 262144 }]);
    expect(projectedBytes(full, "bulk", 100)).toBe(100);
    expect(projectedBytes(full, "over-1", 18)).toBe(262162);
    expect(draftRefusal(draft({ key: "over-1", title: "Over", summary: "Over", body: "Over" }), full)).toEqual({
      code: "over_budget",
      field: null,
      bytes: 262162,
      budget: 262144,
    });
  });

  it("allows a write that does not make an over-budget workstream larger", () => {
    const over = { ...snapshotOf(300, [{ key: "bulk", bytes: 300 }]), budget: 200 };
    expect(overBudget(over, 280)).toBe(false);
    expect(overBudget(over, 320)).toBe(true);
  });

  it("refuses a save that would change the kind of a live key, as the core does, before it is sent", () => {
    const held = snapshotOf(10, [{ key: "api-notes", bytes: 10 }]);
    expect(draftRefusal(draft({ kind: "instructions" }), held)).toEqual({ code: "key_in_use", field: null, bytes: null, budget: null });
    expect(draftRefusal(draft(), held)).toBeNull();
  });

  it("names both ways out of a key that a live document already has", () => {
    expect(refusalText("key_in_use", null, CORE_KNOWLEDGE_LIMITS, null, null)).toBe(
      "A live document already has this key, so nothing was changed. To save under this key, pick another key or remove the existing document first. To restore an archived document, remove the live document with this key first.",
    );
  });
});
