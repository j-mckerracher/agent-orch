/** The images on a sent message. Bytes are fetched one attachment at a time by id, since history reads carry metadata only. */
import { useEffect, useState } from "react";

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

// Module-level, so a remount or re-render never fetches the same bytes twice. A failed fetch is evicted, so the next render retries it.
const cache = new Map<string, Promise<string>>();

function loadAttachment(id: string, fetchAttachment: (id: string) => Promise<string>): Promise<string> {
  const cached = cache.get(id);
  if (cached) return cached;
  // Deferring the call through then turns a synchronous throw from fetchAttachment into a rejection.
  const loading = Promise.resolve().then(() => fetchAttachment(id));
  cache.set(id, loading);
  loading.catch(() => {
    if (cache.get(id) === loading) cache.delete(id);
  });
  return loading;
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

  useEffect(() => {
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
  }, [attachment.id, fetchAttachment]);

  return (
    <figure className="ws-chat-image">
      {load.status === "loaded" ? (
        <img src={`data:${attachment.mimeType};base64,${load.base64}`} alt={alt} />
      ) : (
        <span className="ws-chat-image-state">{load.status === "loading" ? "Loading image…" : "Image unavailable"}</span>
      )}
    </figure>
  );
}
