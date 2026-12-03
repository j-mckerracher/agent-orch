/** The images on a sent message. Bytes are fetched one attachment at a time by id, since history reads carry metadata only. */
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

/** An image is fetched once it scrolls into view, and at most this many fetches run at a time. */
export const MAX_CONCURRENT_IMAGE_FETCHES = 3;
/** Decoded images kept for reuse. The oldest-used one is dropped past this, so a long transcript cannot hold every image. */
export const MAX_CACHED_IMAGES = 24;

// Module-level, so a remount or re-render never fetches the same bytes twice. Map order is use order: a hit moves its entry last.
// Only finished images are kept here, so the size limit never drops a fetch that is still queued or running.
const cache = new Map<string, string>();
// Fetches queued or running, by id. An entry leaves when its fetch settles, so a failed fetch is fetched again by a Retry.
const pending = new Map<string, FetchJob>();

interface FetchJob {
  promise: Promise<string>;
  /** Mounted images waiting on this fetch. A fetch nobody waits on is dropped from the queue before it starts. */
  consumers: number;
  running: boolean;
  start: () => void;
}

let activeFetches = 0;
const waitingJobs: FetchJob[] = [];

function startWaitingJobs(): void {
  while (activeFetches < MAX_CONCURRENT_IMAGE_FETCHES && waitingJobs.length > 0) waitingJobs.shift()?.start();
}

function createJob(id: string, fetchAttachment: (id: string) => Promise<string>): FetchJob {
  const job = { consumers: 0, running: false } as FetchJob;
  job.promise = new Promise<string>((resolve, reject) => {
    const finish = () => {
      pending.delete(id);
      activeFetches -= 1;
      startWaitingJobs();
    };
    job.start = () => {
      job.running = true;
      activeFetches += 1;
      // Deferring the call through then turns a synchronous throw from the task into a rejection.
      Promise.resolve()
        .then(() => fetchAttachment(id))
        .then(
          (base64) => {
            remember(id, base64);
            finish();
            resolve(base64);
          },
          (error: unknown) => {
            finish();
            reject(error);
          },
        );
    };
  });
  return job;
}

function remember(id: string, base64: string): void {
  cache.set(id, base64);
  for (const oldest of cache.keys()) {
    if (cache.size <= MAX_CACHED_IMAGES) break;
    cache.delete(oldest);
  }
}

interface AttachmentRequest {
  result: Promise<string>;
  /** Tells the queue this image no longer needs the bytes. Safe to call more than once. */
  release: () => void;
}

function requestAttachment(id: string, fetchAttachment: (id: string) => Promise<string>): AttachmentRequest {
  const cached = cache.get(id);
  if (cached !== undefined) {
    cache.delete(id);
    cache.set(id, cached);
    return { result: Promise.resolve(cached), release: () => {} };
  }
  let job = pending.get(id);
  if (!job) {
    job = createJob(id, fetchAttachment);
    pending.set(id, job);
    waitingJobs.push(job);
    startWaitingJobs();
  }
  const requested = job;
  requested.consumers += 1;
  let released = false;
  return {
    result: requested.promise,
    release: () => {
      if (released) return;
      released = true;
      requested.consumers -= 1;
      if (requested.consumers > 0 || requested.running) return;
      waitingJobs.splice(waitingJobs.indexOf(requested), 1);
      if (pending.get(id) === requested) pending.delete(id);
    },
  };
}

/** True once the element has been on screen. Stays true, so scrolling away never unloads an image. Without IntersectionObserver the element counts as visible. */
function useSeen(ref: RefObject<Element | null>): boolean {
  const [seen, setSeen] = useState(() => typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const element = ref.current;
    if (seen || !element) return;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) setSeen(true);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [seen, ref]);
  return seen;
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
  const figure = useRef<HTMLElement>(null);
  const seen = useSeen(figure);
  // Bumped by Retry. The failed fetch is already evicted from the cache, so rerunning the effect fetches it again.
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (!seen) return;
    let active = true;
    const request = requestAttachment(attachment.id, fetchAttachment);
    request.result.then(
      (base64) => {
        if (active) setLoad({ status: "loaded", base64 });
      },
      () => {
        if (active) setLoad({ status: "failed" });
      },
    );
    return () => {
      active = false;
      request.release();
    };
  }, [seen, attachment.id, fetchAttachment, attempt]);

  const retry = () => {
    setLoad({ status: "loading" });
    setAttempt((count) => count + 1);
  };

  return (
    <figure ref={figure} className="ws-chat-image">
      {load.status === "loaded" ? (
        <img src={`data:${attachment.mimeType};base64,${load.base64}`} alt={alt} />
      ) : load.status === "loading" ? (
        <span className="ws-chat-image-state">Loading image…</span>
      ) : (
        <>
          <span className="ws-chat-image-state">Image unavailable</span>
          <button type="button" className="ws-chat-image-retry" onClick={retry}>
            Retry
          </button>
        </>
      )}
    </figure>
  );
}
