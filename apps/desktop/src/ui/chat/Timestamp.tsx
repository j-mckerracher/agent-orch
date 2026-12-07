import { formatAt, utcIsoAt } from "../views/workspace/time";

/** The time a chat turn was said, on the device's clock with its zone name. The title and datetime carry the UTC instant. */
export function Timestamp({ at }: { at: string }) {
  const utc = utcIsoAt(at);
  return (
    <time className="ws-time" dateTime={utc ?? undefined} title={utc ?? undefined}>
      {formatAt(at)}
    </time>
  );
}
