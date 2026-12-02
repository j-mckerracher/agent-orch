/** Images staged in the chat composer before a send. The limits mirror the daemon's, which stays authoritative. */
import { useRef, useState } from "react";

export const CHAT_IMAGE_TYPES = ["image/png", "image/jpeg", "image/gif", "image/webp"] as const;
export const CHAT_IMAGE_MAX_COUNT = 3;
export const CHAT_IMAGE_MAX_BYTES = 4 * 1024 * 1024;
export const CHAT_IMAGE_MAX_TOTAL_BYTES = 8 * 1024 * 1024;

const MEBIBYTE = 1024 * 1024;

export interface PendingImage {
  id: string;
  name: string;
  mimeType: string;
  byteSize: number;
  /** A data: URL, which the CSP allows for images. Never a blob: URL. */
  previewUrl: string;
  /** The same bytes as standard base64, without the data: prefix. */
  base64: string;
}

/**
 * The image files on a paste or drop. Every image/* type is kept, so readPendingImages can name the ones it
 * refuses instead of a paste silently doing nothing.
 */
export function imageFilesFrom(data: DataTransfer | null | undefined): File[] {
  if (!data) return [];
  // Some engines fill only `items` for a pasted image and others only `files`, so items are read first.
  const fromItems: (File | null)[] = Array.from(data.items, (item) =>
    item.kind === "file" ? item.getAsFile() : null,
  );
  const candidates: (File | null)[] = fromItems.some((file) => file !== null) ? fromItems : Array.from(data.files);
  return candidates.filter((file): file is File => file !== null && file.type.startsWith("image/"));
}

let fallbackIds = 0;
function newImageId(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  fallbackIds += 1;
  return `pending-image-${fallbackIds}`;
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

/** Why a file cannot join the message, given what is already staged. Null when it can. */
function refusalFor(file: File, count: number, totalBytes: number): string | null {
  if (!CHAT_IMAGE_TYPES.some((allowed) => allowed === file.type)) {
    return "only PNG, JPEG, GIF, and WebP images can be attached";
  }
  if (file.size === 0) return "the file is empty";
  if (file.size > CHAT_IMAGE_MAX_BYTES) return `it is over ${CHAT_IMAGE_MAX_BYTES / MEBIBYTE} MB`;
  if (count >= CHAT_IMAGE_MAX_COUNT) return `a message takes at most ${CHAT_IMAGE_MAX_COUNT} images`;
  if (totalBytes + file.size > CHAT_IMAGE_MAX_TOTAL_BYTES) {
    return `the images in a message take at most ${CHAT_IMAGE_MAX_TOTAL_BYTES / MEBIBYTE} MB`;
  }
  return null;
}

/**
 * Checks each file against the limits in order and reads the ones that pass. Refused files are named in `error`.
 * Never rejects: a file the browser cannot read is refused like any other.
 */
export async function readPendingImages(
  files: readonly File[],
  existing: readonly PendingImage[],
): Promise<{ added: PendingImage[]; error: string | null }> {
  const added: PendingImage[] = [];
  const refused: string[] = [];
  let count = existing.length;
  let totalBytes = existing.reduce((sum, image) => sum + image.byteSize, 0);
  for (const file of files) {
    const name = file.name || "Pasted image";
    const reason = refusalFor(file, count, totalBytes);
    if (reason !== null) {
      refused.push(`"${name}" was not added: ${reason}.`);
      continue;
    }
    try {
      const previewUrl = await readAsDataUrl(file);
      added.push({
        id: newImageId(),
        name,
        mimeType: file.type,
        byteSize: file.size,
        previewUrl,
        base64: previewUrl.slice(previewUrl.indexOf(",") + 1),
      });
      count += 1;
      totalBytes += file.size;
    } catch {
      refused.push(`"${name}" was not added: it could not be read.`);
    }
  }
  return { added, error: refused.length > 0 ? refused.join(" ") : null };
}

/**
 * The images staged for a composer. Adds run one at a time, so each one checks the list the previous add left.
 * `reading` is true from the moment an add is requested until its files are staged, so a send can wait for them.
 */
export function usePendingImages(): {
  images: PendingImage[];
  reading: boolean;
  addFiles: (files: readonly File[]) => Promise<void>;
  remove: (id: string) => void;
  clear: () => void;
  notice: string | null;
} {
  const [images, setImages] = useState<PendingImage[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [reads, setReads] = useState(0);
  // Mirrors `images` so an add that finishes later builds on the newest list, not the one it started from.
  const latest = useRef<PendingImage[]>([]);
  // Bumped by clear(), so an add still reading when the target changes drops its images instead of staging them there.
  const generation = useRef(0);
  const queue = useRef<Promise<void>>(Promise.resolve());

  const commit = (next: PendingImage[]) => {
    latest.current = next;
    setImages(next);
  };

  return {
    images,
    reading: reads > 0,
    addFiles: (files) => {
      const started = generation.current;
      setReads((count) => count + 1);
      const run = queue.current.then(async () => {
        try {
          const result = await readPendingImages(files, latest.current);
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
    remove: (id) => commit(latest.current.filter((image) => image.id !== id)),
    clear: () => {
      generation.current += 1;
      commit([]);
      setNotice(null);
      setReads(0);
    },
    notice,
  };
}
