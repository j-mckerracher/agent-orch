/**
 * Attachments staged in the chat composer before a send. An image is previewed and sent as a picture. Any other
 * file is sent by name, and the agent reads it from its own folder. The limits mirror the daemon's, which stays
 * authoritative.
 */
import { useRef, useState } from "react";

export const CHAT_IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"] as const;
export const CHAT_IMAGE_MAX_COUNT = 3;
export const CHAT_IMAGE_MAX_BYTES = 4 * 1024 * 1024;
export const CHAT_FILE_MAX_COUNT = 3;
export const CHAT_FILE_MAX_BYTES = 8 * 1024 * 1024;
/** Images and files in one message share this budget, so their base64 text fits the daemon's IPC frame. */
export const CHAT_ATTACHMENT_MAX_TOTAL_BYTES = 8 * 1024 * 1024;
/** The longest file name, in UTF-8 bytes: the filesystem's limit for one name. */
export const CHAT_FILE_NAME_MAX_BYTES = 255;

/** The frame OMP reads for one RPC command, 1 MiB. Mirrors the daemon's `omp::FRAME_BYTES`. */
export const OMP_FRAME_BYTES = 1024 * 1024;
/** What a frame keeps for its envelope and text, so pictures cannot fill it. Mirrors the daemon's `omp::FRAME_ENVELOPE_BYTES`. */
export const OMP_FRAME_ENVELOPE_BYTES = 64 * 1024;
/** The base64 text the pictures of one message may take in OMP: a frame less its envelope. */
export const OMP_IMAGE_TEXT_BUDGET = OMP_FRAME_BYTES - OMP_FRAME_ENVELOPE_BYTES;

const MEBIBYTE = 1024 * 1024;

/** The base64 text a message's pictures may take, per agent whose frame limits them. An agent not listed has none the app knows. */
const IMAGE_TEXT_BUDGET_BY_AGENT: Readonly<Record<string, number>> = { omp: OMP_IMAGE_TEXT_BUDGET };

/**
 * The base64 text a message's pictures may take for `agent`. With no agent chosen, the message may reach any agent,
 * so the strictest known limit applies. Undefined when the agent has no frame limit the app knows.
 */
export function imageTextBudgetFor(agent: string | null | undefined): number | undefined {
  if (agent === null || agent === undefined) return Math.min(...Object.values(IMAGE_TEXT_BUDGET_BY_AGENT));
  return IMAGE_TEXT_BUDGET_BY_AGENT[agent];
}

/** What a composer's message may carry beyond the daemon's own caps, as set by the agent it goes to. */
export interface AttachmentLimits {
  /** Only pictures may join the message, for a message that carries no files. */
  imagesOnly?: boolean;
  /** The base64 text the message's pictures may take in all: the frame of the agent it goes to. */
  imageTextBudget?: number;
}

export interface PendingAttachment {
  id: string;
  kind: "image" | "file";
  name: string;
  /** The declared type. Empty when the browser does not know it. */
  mimeType: string;
  byteSize: number;
  /** An image's data: URL, which the CSP allows for images. Never a blob: URL. Absent for a file. */
  previewUrl?: string;
  /** The same bytes as standard base64, without the data: prefix. */
  base64: string;
}

/** The files on a paste or drop, of any type, so a copied file joins the message. Text on the clipboard is not a file. */
export function attachmentFilesFrom(data: DataTransfer | null | undefined): File[] {
  if (!data) return [];
  // Some engines fill only `items` for a pasted image and others only `files`, so items are read first.
  const fromItems: (File | null)[] = Array.from(data.items, (item) =>
    item.kind === "file" ? item.getAsFile() : null,
  );
  const candidates: (File | null)[] = fromItems.some((file) => file !== null) ? fromItems : Array.from(data.files);
  return candidates.filter((file): file is File => file !== null);
}

/** A byte count for a file's chip, such as "622 KB". */
export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < MEBIBYTE) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / MEBIBYTE).toFixed(1)} MB`;
}

let fallbackIds = 0;
function newAttachmentId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  fallbackIds += 1;
  return `pending-attachment-${fallbackIds}`;
}

function readAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new TypeError("FileReader did not return a data URL"));
    };
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

/** The base64 text of `bytes` bytes of data, padding included. */
function base64Length(bytes: number): number {
  return Math.ceil(bytes / 3) * 4;
}

/** Why a file cannot join the message, given what is already staged. Null when it can. */
function refusalFor(
  kind: PendingAttachment["kind"],
  file: File,
  staged: { images: number; files: number },
  totalBytes: number,
  imageText: number,
  limits: AttachmentLimits,
): string | null {
  if (file.size === 0) return "the file is empty";
  if (limits.imagesOnly && kind !== "image") return "a task message takes only pictures";
  if (kind === "image") {
    if (file.size > CHAT_IMAGE_MAX_BYTES) return `it is over ${CHAT_IMAGE_MAX_BYTES / MEBIBYTE} MB`;
    if (staged.images >= CHAT_IMAGE_MAX_COUNT) return `a message takes at most ${CHAT_IMAGE_MAX_COUNT} images`;
    const budget = limits.imageTextBudget;
    if (budget !== undefined && imageText + base64Length(file.size) > budget) {
      return `with the pictures already in the message it would take more than the ${formatBytes(budget)} this agent reads in one message`;
    }
  } else {
    if (file.size > CHAT_FILE_MAX_BYTES) return `it is over ${CHAT_FILE_MAX_BYTES / MEBIBYTE} MB`;
    if (staged.files >= CHAT_FILE_MAX_COUNT) return `a message takes at most ${CHAT_FILE_MAX_COUNT} files`;
    if (new TextEncoder().encode(file.name).length > CHAT_FILE_NAME_MAX_BYTES) {
      return `its name is longer than ${CHAT_FILE_NAME_MAX_BYTES} bytes`;
    }
  }
  if (totalBytes + file.size > CHAT_ATTACHMENT_MAX_TOTAL_BYTES) {
    return `the images and files in a message take at most ${CHAT_ATTACHMENT_MAX_TOTAL_BYTES / MEBIBYTE} MB`;
  }
  return null;
}

/**
 * Checks each file against the limits in order and reads the ones that pass. Refused files are named in `error`.
 * Never rejects: a file the browser cannot read is refused like any other.
 */
export async function readPendingAttachments(
  files: readonly File[],
  existing: readonly PendingAttachment[],
  limits: AttachmentLimits = {},
): Promise<{ added: PendingAttachment[]; error: string | null }> {
  const added: PendingAttachment[] = [];
  const refused: string[] = [];
  const staged = {
    images: existing.filter((attachment) => attachment.kind === "image").length,
    files: existing.filter((attachment) => attachment.kind === "file").length,
  };
  let totalBytes = existing.reduce((sum, attachment) => sum + attachment.byteSize, 0);
  let imageText = existing.reduce(
    (sum, attachment) => sum + (attachment.kind === "image" ? attachment.base64.length : 0),
    0,
  );
  for (const file of files) {
    const kind: PendingAttachment["kind"] = CHAT_IMAGE_TYPES.some((allowed) => allowed === file.type) ? "image" : "file";
    const name = file.name || (kind === "image" ? "Pasted image" : "Pasted file");
    const reason = refusalFor(kind, file, staged, totalBytes, imageText, limits);
    if (reason !== null) {
      refused.push(`"${name}" was not added: ${reason}.`);
      continue;
    }
    try {
      const dataUrl = await readAsDataUrl(file);
      const base64 = dataUrl.slice(dataUrl.indexOf(",") + 1);
      added.push({
        id: newAttachmentId(),
        kind,
        name,
        mimeType: file.type,
        byteSize: file.size,
        ...(kind === "image" ? { previewUrl: dataUrl } : {}),
        base64,
      });
      staged[kind === "image" ? "images" : "files"] += 1;
      totalBytes += file.size;
      if (kind === "image") imageText += base64.length;
    } catch {
      refused.push(`"${name}" was not added: it could not be read.`);
    }
  }
  return { added, error: refused.length > 0 ? refused.join(" ") : null };
}

/** The attachments staged for one composer, and what its owner does with them. */
export interface PendingAttachments {
  attachments: PendingAttachment[];
  reading: boolean;
  addFiles: (files: readonly File[], limits?: AttachmentLimits) => Promise<void>;
  remove: (id: string) => void;
  clear: () => void;
  notice: string | null;
}

/**
 * The attachments staged for a composer. Adds run one at a time, so each one checks the list the previous add left.
 * `reading` is true from the moment an add is requested until its files are staged, so a send can wait for them.
 */
export function usePendingAttachments(): PendingAttachments {
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [reads, setReads] = useState(0);
  // Mirrors `attachments` so an add that finishes later builds on the newest list, not the one it started from.
  const latest = useRef<PendingAttachment[]>([]);
  // Bumped by clear(), so an add still reading when the target changes drops its files instead of staging them there.
  const generation = useRef(0);
  const queue = useRef<Promise<void>>(Promise.resolve());

  const commit = (next: PendingAttachment[]) => {
    latest.current = next;
    setAttachments(next);
  };

  return {
    attachments,
    reading: reads > 0,
    addFiles: (files, limits = {}) => {
      const started = generation.current;
      setReads((count) => count + 1);
      const run = queue.current.then(async () => {
        try {
          const result = await readPendingAttachments(files, latest.current, limits);
          if (started !== generation.current) return;
          commit([...latest.current, ...result.added]);
          setNotice(result.error);
        } finally {
          // clear() already zeroed the count, so a read it cancelled has nothing left to subtract.
          if (started === generation.current) setReads((count) => count - 1);
        }
      });
      queue.current = run;
      return run;
    },
    remove: (id) => commit(latest.current.filter((attachment) => attachment.id !== id)),
    clear: () => {
      generation.current += 1;
      commit([]);
      setNotice(null);
      setReads(0);
    },
    notice,
  };
}
