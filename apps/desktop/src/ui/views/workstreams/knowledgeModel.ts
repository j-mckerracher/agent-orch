/**
 * A workstream's or a repository's knowledge on its Knowledge tab (DPES-1108), as plain functions: the check the form
 * makes before it sends, the sizes it shows, and the plain sentence for each refusal code. No React: the section renders
 * these and the tests read them directly. A check that stops a save before it is sent names the same code the core would
 * refuse it with. A secret or a hidden character is the daemon's alone to decide.
 */
import { presentError, type DaemonError } from "../../../daemon/errors";
import type {
  KnowledgeAuthor,
  KnowledgeField,
  KnowledgeKind,
  KnowledgeLimits,
  KnowledgeOwner,
  KnowledgeRefusalCode,
  KnowledgeSnapshot,
} from "../../../sources/surfaces/types";
import { textBytes } from "../settings/preferencesModel";

export const INSTRUCTIONS_EMPTY = "Standing instructions for this workstream. At most one.";
export const ARCHIVED_REASON = "This workstream is archived, so its knowledge is read-only.";
export const ARCHIVED_REPOSITORY_REASON = "This repository is archived, so its knowledge is read-only.";
const KEY_PATTERN = /^[a-z0-9][a-z0-9-]*$/;

/** The reason writes are off when the app is not connected: the owner's own knowledge, in its own noun. */
export const notConnectedReason = (kind: KnowledgeOwner["kind"]): string => `Reconnect to the daemon to change this ${kind}'s knowledge.`;

export const REFUSAL_CODES: readonly KnowledgeRefusalCode[] = [
  "bad_key",
  "empty_title",
  "title_too_long",
  "empty_summary",
  "summary_too_long",
  "empty_body",
  "body_too_long",
  "instructions_too_long",
  "control_character",
  "looks_sensitive",
  "over_budget",
  "too_many_documents",
  "instructions_exists",
  "workstream_archived",
  "key_in_use",
  "already_restored",
  "instructions_not_allowed",
  "repository_archived",
];

export const isRefusalCode = (code: string | null): code is KnowledgeRefusalCode =>
  code !== null && (REFUSAL_CODES as readonly string[]).includes(code);

/** A document's size: its key, title, summary and body bytes, as the core counts them. */
export const documentBytes = (key: string, title: string, summary: string, body: string): number =>
  textBytes(key) + textBytes(title) + textBytes(summary) + textBytes(body);

/** The workstream's size once `size` bytes are written under `key`: a document with that key is replaced, not added. */
export function projectedBytes(snapshot: KnowledgeSnapshot, key: string, size: number): number {
  return snapshot.bytes - (snapshot.documents.find((doc) => doc.key === key)?.bytes ?? 0) + size;
}

/** A write that does not make an over-budget workstream larger is allowed, as the core allows it. */
export const overBudget = (snapshot: KnowledgeSnapshot, after: number): boolean => after > snapshot.budget && after > snapshot.bytes;

export interface DraftRefusal {
  code: KnowledgeRefusalCode;
  field: KnowledgeField | null;
  /** For `over_budget`: the size the workstream would reach, and its budget. */
  bytes: number | null;
  budget: number | null;
}

/** The refusal the core would give this draft, found before it is sent; null when it can be sent. Same rules as `knowledge.rs`. */
export function draftRefusal(
  draft: { key: string; kind: KnowledgeKind; title: string; summary: string; body: string },
  snapshot: KnowledgeSnapshot,
): DraftRefusal | null {
  const { limits, budget, documents } = snapshot;
  if (!KEY_PATTERN.test(draft.key) || textBytes(draft.key) > limits.maxKeyBytes) return { code: "bad_key", field: "key", bytes: null, budget: null };
  if (draft.title.trim() === "") return { code: "empty_title", field: "title", bytes: null, budget: null };
  if (/[\r\n]/.test(draft.title)) return { code: "control_character", field: "title", bytes: null, budget: null };
  if (Array.from(draft.title).length > limits.maxTitleChars) return { code: "title_too_long", field: "title", bytes: null, budget: null };
  if (draft.summary.trim() === "") return { code: "empty_summary", field: "summary", bytes: null, budget: null };
  if (/[\r\n]/.test(draft.summary)) return { code: "control_character", field: "summary", bytes: null, budget: null };
  if (textBytes(draft.summary) > limits.maxSummaryBytes) return { code: "summary_too_long", field: "summary", bytes: null, budget: null };
  if (draft.body.trim() === "") return { code: "empty_body", field: "body", bytes: null, budget: null };
  if (draft.kind === "instructions" && textBytes(draft.body) > limits.maxInstructionsBytes) {
    return { code: "instructions_too_long", field: "body", bytes: null, budget: null };
  }
  if (textBytes(draft.body) > limits.maxBodyBytes) return { code: "body_too_long", field: "body", bytes: null, budget: null };
  const current = documents.find((doc) => doc.key === draft.key);
  if (current !== undefined && current.kind !== draft.kind) return { code: "key_in_use", field: null, bytes: null, budget: null };
  if (draft.kind === "instructions" && documents.some((doc) => doc.kind === "instructions" && doc.key !== draft.key)) {
    return { code: "instructions_exists", field: null, bytes: null, budget: null };
  }
  const after = projectedBytes(snapshot, draft.key, documentBytes(draft.key, draft.title, draft.summary, draft.body));
  return overBudget(snapshot, after) ? { code: "over_budget", field: null, bytes: after, budget } : null;
}

const SUBJECT: Record<KnowledgeField, string> = { key: "The key", title: "The title", summary: "The summary", body: "The body" };

/**
 * The plain sentence for a refused write. The core names the code and, for a content refusal, the field; the sentence
 * never holds the text that was refused. `kind` names the owner in the sentences about its size and its count. An unknown
 * code gets the generic sentence.
 */
export function refusalText(
  code: string,
  field: KnowledgeField | null,
  limits: KnowledgeLimits,
  bytes: number | null,
  budget: number | null,
  kind: KnowledgeOwner["kind"] = "workstream",
): string {
  const subject = field === null ? "The text" : SUBJECT[field];
  switch (code) {
    case "bad_key":
      return `The key is not allowed. Use lowercase letters, digits and hyphens, at most ${limits.maxKeyBytes} bytes, and start with a letter or a digit. Nothing was saved.`;
    case "empty_title":
      return "The title is empty. Write one and save again. Nothing was saved.";
    case "title_too_long":
      return `The title is longer than ${limits.maxTitleChars} characters. Shorten it. Nothing was saved.`;
    case "empty_summary":
      return "The summary is empty. Write one and save again. Nothing was saved.";
    case "summary_too_long":
      return `The summary is longer than ${limits.maxSummaryBytes} bytes. Shorten it. Nothing was saved.`;
    case "empty_body":
      return "The body is empty. Write it and save again. Nothing was saved.";
    case "body_too_long":
      return `The body is longer than ${limits.maxBodyBytes} bytes. Shorten it. Nothing was saved.`;
    case "instructions_too_long":
      return `Standing instructions are longer than ${limits.maxInstructionsBytes} bytes. Shorten them. Nothing was saved.`;
    case "control_character":
      return `${subject} holds a hidden or control character, such as a zero-width space. Retype it without that character. Nothing was saved.`;
    case "looks_sensitive":
      return `${subject} looks like a password, a token or another secret, so it was not saved. Remove the secret and try again. Nothing was saved.`;
    case "over_budget":
      return bytes === null || budget === null
        ? `This ${kind} is over its byte budget. Shorten or remove a document. Nothing was saved.`
        : `Over the budget: ${bytes} of ${budget} bytes. Shorten or remove a document. Nothing was saved.`;
    case "too_many_documents":
      return `This ${kind} already holds the most documents it allows. Remove one first. Nothing was saved.`;
    case "instructions_exists":
      return "This workstream already has standing instructions, and it allows one. Edit them, or remove them first. Nothing was saved.";
    case "workstream_archived":
      return "This workstream is archived, so its knowledge cannot change. Nothing was changed.";
    case "repository_archived":
      return "This repository is archived. Register it again before changing its knowledge.";
    case "instructions_not_allowed":
      return "Repositories hold reference documents only. Put instructions in the repository's AGENTS.md or CLAUDE.md.";
    case "key_in_use":
      return "A live document already has this key, so nothing was changed. To save under this key, pick another key or remove the existing document first. To restore an archived document, remove the live document with this key first.";
    case "already_restored":
      return "This document was already restored. Nothing was changed.";
    default:
      return "The app refused this document. Nothing was saved.";
  }
}

/** The sentence after a saved write, by what the core did. */
export function savedText(outcome: "created" | "updated" | "confirmed", key: string): string {
  if (outcome === "created") return `Added ${key}.`;
  if (outcome === "updated") return `Changed ${key}. The old text is under Removed documents.`;
  return `Confirmed ${key}.`;
}

/** The polite sentence after a write that failed before the core answered; a refusal never reaches here. */
export function changeFailedText(error: DaemonError, kind: KnowledgeOwner["kind"] = "workstream"): string {
  switch (error.kind) {
    case "forbidden":
      return `Only the app that started the service can change this ${kind}'s knowledge. Nothing was changed.`;
    case "invalid-params":
      return "The daemon refused this document. Nothing was saved.";
    case "not-found":
      return `This ${kind} or document is gone. Nothing was changed.`;
    case "timeout":
      return "The daemon did not answer. The change may or may not be saved. Check the list.";
    default: {
      const { reason, nextStep } = presentError(error);
      return `${reason} ${nextStep}`;
    }
  }
}

export const writtenByText = (author: KnowledgeAuthor): string => (author === "user" ? "Written by the user" : "Written by the orchestrator");

export const staleCaption = (days: number): string =>
  `A document nobody confirmed for ${days} days is marked stale. Confirm it if it is still true, or remove it.`;
