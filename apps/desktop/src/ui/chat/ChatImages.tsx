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
const MAX_CONCURRENT_FETCHES = 3;
/** Decoded payloads kept for reuse. The least recently used one is dropped past this, so a long session holds a bounded number. */
const MAX_CACHED_ATTACHMENTS = 24;
/** How far outside the viewport an image still counts as near enough to fetch. */
const NEAR_VIEWPORT_MARGIN = "200px";

// Module-level, so a remount or re-render never fetches the same bytes twice. A failed fetch is evicted, so a retry fetches it again.
const cache = new Map<string, Promise<string>>();

let fetchesInFlight = 0;
const waitingFetches: Array<() => void> = [];

function runWithinLimit<T>(task: () => Promise<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const start = () => {
      fetchesInFlight += 1;
      // Deferring the call through then turns a synchronous throw from the task into a rejection.
      Promise.resolve()
        .then(task)
        .then(resolve, reject)
        .finally(() => {
          fetchesInFlight -= 1;
          waitingFetches.shift()?.();
        });
    };
    if (fetchesInFlight < MAX_CONCURRENT_FETCHES) start();
    else waitingFetches.push(start);
  });
}

function loadAttachment(id: string, fetchAttachment: (id: string) => Promise<string>): Promise<string> {
  const cached = cache.get(id);
  if (cached) {
    // Re-inserting moves the entry to the newest end of the map's insertion order.
    cache.delete(id);
    cache.set(id, cached);
    return cached;
  }
  const loading = runWithinLimit(() => fetchAttachment(id));
  cache.set(id, loading);
  if (cache.size > MAX_CACHED_ATTACHMENTS) {
    const oldest = cache.keys().next().value;
    if (oldest !== undefined) cache.delete(oldest);
  }
  loading.catch(() => {
    if (cache.get(id) === loading) cache.delete(id);
  });
  return loading;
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
      { rootMargin: NEAR_VIEWPORT_MARGIN },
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
    setLoad({ status: "loading" });
    setAttempt((count) => count + 1);
  };

  useEffect(() => {
    if (!near) return;
    let active = true;
    loadAttachment(attachment.id, fetchAttachment).then(
      (base64) => {
        if (active) setLoad({ status: "loaded", base64 });
      },
      () => {
        if (active) setLoad({ status: "failed" });
      },
    );
    return () => {
      active = false;
    };
  }, [attachment.id, fetchAttachment, near, attempt]);

  return (
    <figure ref={figureRef} className="ws-chat-image">
      {load.status === "loaded" ? (
        <img src={`data:${attachment.mimeType};base64,${load.base64}`} alt={alt} />
      ) : (
        <span className="ws-chat-image-state">
          {load.status === "loading" ? (
            "Loading image…"
          ) : (
            <>
              <span>Image unavailable</span>
              <button type="button" className="ws-chat-image-retry" onClick={retry}>
                Retry
              </button>
            </>
          )}
        </span>
      )}
    </figure>
  );
}
