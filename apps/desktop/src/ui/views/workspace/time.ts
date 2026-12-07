import { parseInstant } from "../../../sources/surfaces/instant";

// One formatter per resolved zone, built on first use: a transcript formats a timestamp for every turn.
const clocks = new Map<string, Intl.DateTimeFormat>();

function clockIn(timeZone: string | undefined): Intl.DateTimeFormat {
  const zone = timeZone ?? Intl.DateTimeFormat().resolvedOptions().timeZone;
  let clock = clocks.get(zone);
  if (clock === undefined) {
    clock = new Intl.DateTimeFormat(undefined, { hour: "2-digit", minute: "2-digit", timeZone: zone, timeZoneName: "short" });
    clocks.set(zone, clock);
  }
  return clock;
}

/** Format a daemon instant on the device's clock, or in `timeZone`, with that zone's short name. */
export function formatAt(at: string, timeZone?: string): string {
  const ms = parseInstant(at);
  if (Number.isNaN(ms)) return "Unrecognized time";
  return clockIn(timeZone).format(new Date(ms));
}

/** The instant as full UTC ISO 8601, or null when the text is not a daemon instant. */
export function utcIsoAt(at: string): string | null {
  const ms = parseInstant(at);
  return Number.isNaN(ms) ? null : new Date(ms).toISOString();
}
