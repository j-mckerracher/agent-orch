/**
 * The images on a sent message. Bytes are fetched one attachment at a time by id, since history reads carry metadata only.
 * An image is fetched once it nears the viewport, a few at a time, so a long image-heavy transcript never queues them all.
 */
import { useEffect, useRef, useState, type RefObject } from "react";

export interface ChatImageAttachment {
  id: string;
  mimeType: string;
  byteSize: number;
}

export interface ChatImagesProps {
  attachments: readonly ChatImageAttachment[];
  /** Resolves to the attachment's bytes as standard base64. */
  fetchAttachment: (id: string) => Promise<string>;
}

/** Fetches in flight at once. The rest wait, so a burst of visible images does not fill the daemon connection. */
export const MAX_CONCURRENT_IMAGE_FETCHES = 3;
/** Decoded payloads kept for reuse. The least recently used one is dropped past this, so a long session holds a bounded number. */
export const MAX_CACHED_IMAGES = 24;
/** How far outside the viewport an image still counts as near enough to fetch. */
const NEAR_VIEWPORT_MARGIN = "200px";
/** The transcript's scrolling element (`.ws-log` in chat.css). Outside one, the viewport is the root. */
const TRANSCRIPT_SCROLLER = ".ws-log";

// Module-level, so a remount or re-render never fetches the same bytes twice.
/** Finished payloads, least recently used first. Fetches still queued or in flight are not here, so the limit never evicts one. */
const loaded = new Map<string, string>();

/** Forgets every fetched picture, as a fresh app start does. Only a test that simulates a restart calls it. */
export function forgetFetchedImages(): void {
  loaded.clear();
}

interface QueuedFetch {
  promise: Promise<string>;
  /** Images waiting on or holding this fetch. A queued fetch nobody holds is dropped before it starts. */
  subscribers: number;
  started: boolean;
  start: () => void;
}

/** Fetches waiting for a slot, or in flight, by attachment id. A failed fetch leaves the map, so a retry fetches again. */
const fetches = new Map<string, QueuedFetch>();
let fetchesInFlight = 0;
const waitingFetches: QueuedFetch[] = [];

function remember(id: string, base64: string): void {
  loaded.delete(id);
  loaded.set(id, base64);
  while (loaded.size > MAX_CACHED_IMAGES) {
    const oldest = loaded.keys().next().value;
    if (oldest === undefined) break;
    loaded.delete(oldest);
  }
}

function startWaitingFetches(): void {
  while (fetchesInFlight < MAX_CONCURRENT_IMAGE_FETCHES) {
    const next = waitingFetches.shift();
    if (next === undefined) return;
    next.start();
  }
}

function queueFetch(id: string, fetchAttachment: (id: string) => Promise<string>): QueuedFetch {
  let start = () => {};
  const promise = new Promise<string>((resolve, reject) => {
    start = () => {
      queued.started = true;
      fetchesInFlight += 1;
      // Deferring the call through then turns a synchronous throw from the fetch into a rejection.
      Promise.resolve()
        .then(() => fetchAttachment(id))
        .then((base64) => {
          remember(id, base64);
          resolve(base64);
        }, reject)
        .finally(() => {
          fetchesInFlight -= 1;
          if (fetches.get(id) === queued) fetches.delete(id);
          startWaitingFetches();
        });
    };
  });
  // A fetch whose images all unmounted still runs and may fail with no one listening.
  promise.catch(() => {});
  const queued: QueuedFetch = { promise, subscribers: 0, started: false, start };
  return queued;
}

interface AttachmentLoad {
  promise: Promise<string>;
  /** Called when the image stops waiting. A fetch still in the queue with no one left is dropped. */
  release: () => void;
}

function loadAttachment(id: string, fetchAttachment: (id: string) => Promise<string>): AttachmentLoad {
  const finished = loaded.get(id);
  if (finished !== undefined) {
    remember(id, finished);
    return { promise: Promise.resolve(finished), release: () => {} };
  }
  let queued = fetches.get(id);
  if (queued === undefined) {
    queued = queueFetch(id, fetchAttachment);
    fetches.set(id, queued);
    waitingFetches.push(queued);
    startWaitingFetches();
  }
  queued.subscribers += 1;
  const joined = queued;
  let released = false;
  return {
    promise: joined.promise,
    release: () => {
      if (released) return;
      released = true;
      joined.subscribers -= 1;
      if (joined.subscribers > 0 || joined.started) return;
      const position = waitingFetches.indexOf(joined);
      if (position >= 0) waitingFetches.splice(position, 1);
      if (fetches.get(id) === joined) fetches.delete(id);
    },
  };
}

/** True once the element is near the viewport, and stays true. Without IntersectionObserver the element counts as visible. */
function useNearViewport<T extends Element>(): [RefObject<T | null>, boolean] {
  const ref = useRef<T | null>(null);
  const [near, setNear] = useState(() => typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const element = ref.current;
    if (near || element === null) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setNear(true);
          observer.disconnect();
        }
      },
      // The margin grows the root's box, and an element inside a scrolling log is clipped by that log, so the log is the root.
      { root: element.closest(TRANSCRIPT_SCROLLER), rootMargin: NEAR_VIEWPORT_MARGIN },
    );
    observer.observe(element);
    return () => observer.disconnect();
  }, [near]);
  return [ref, near];
}

type ImageLoad = { status: "loading" } | { status: "loaded"; base64: string } | { status: "failed" };

export function ChatImages({ attachments, fetchAttachment }: ChatImagesProps) {
  return (
    <div className="ws-chat-images">
      {attachments.map((attachment, index) => (
        <AttachedImage
          key={attachment.id}
          attachment={attachment}
          alt={`Attached image ${index + 1}`}
          fetchAttachment={fetchAttachment}
        />
      ))}
    </div>
  );
}

function AttachedImage({
  attachment,
  alt,
  fetchAttachment,
}: {
  attachment: ChatImageAttachment;
  alt: string;
  fetchAttachment: ChatImagesProps["fetchAttachment"];
}) {
  const [load, setLoad] = useState<ImageLoad>({ status: "loading" });
  const [figureRef, near] = useNearViewport<HTMLElement>();
  const [attempt, setAttempt] = useState(0);
  const retry = () => {
    // The Retry button is replaced by the loading text, so focus moves to the image's figure first.
    figureRef.current?.focus();
    setLoad({ status: "loading" });
    setAttempt((count) => count + 1);
  };

  useEffect(() => {
    if (!near) return;
    let active = true;
    const load = loadAttachment(attachment.id, fetchAttachment);
    load.promise.then(
      (base64) => {
        if (active) setLoad({ status: "loaded", base64 });
      },
      () => {
        if (active) setLoad({ status: "failed" });
      },
    );
    return () => {
      active = false;
      load.release();
    };
  }, [attachment.id, fetchAttachment, near, attempt]);

  return (
    <figure ref={figureRef} className="ws-chat-image" tabIndex={-1} aria-label={alt}>
      {load.status === "loaded" ? (
        <img src={`data:${attachment.mimeType};base64,${load.base64}`} alt={alt} />
      ) : (
        <span className="ws-chat-image-state">
          {load.status === "loading" ? (
            "Loading image…"
          ) : (
            <>
              <span>Image unavailable</span>
              <button type="button" className="ws-chat-image-retry" aria-label={`Retry ${alt}`} onClick={retry}>
                Retry
              </button>
            </>
          )}
        </span>
      )}
    </figure>
  );
}
