// The approvals behind the Review queue: the pending ones from `approvals.list` split into candidates this view can
// decide (delivery) and the rest, plus the decisions this client resolved (the daemon lists pending only).
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { asDaemonError, type DaemonError, type DaemonErrorKind } from "../../../daemon/errors";
import type { Approval } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import type { ReviewSession } from "../../../review/reviewSession";
import { holdsDecision } from "./PullRequestCreateCard";

export type ApprovalQueue =
  | { status: "loading" }
  | { status: "error"; kind: DaemonErrorKind; message: string }
  | { status: "ready"; candidates: Approval[]; other: Approval[] };

const LOADING: ApprovalQueue = { status: "loading" };

/** The last ready queue per review session. The session outlives the screen, so a revisit shows it at once. */
const listed = new WeakMap<ReviewSession, Extract<ApprovalQueue, { status: "ready" }>>();

/**
 * `refreshKey` changes when the shell's own lists change, so the queue is read again with them. `refresh` reads again
 * and resolves when the read ends; it rejects with the daemon's error, and the queue keeps showing that error too.
 * `reading` is true while a read is in flight, so a caller can tell a list it has read from one being read again.
 */
export function useApprovalQueue(client: ReviewClient, session: ReviewSession, refreshKey: string) {
  const { resolved, unsettled } = useSyncExternalStore(session.subscribe, session.state);
  const [queue, setQueue] = useState<ApprovalQueue>(() => listed.get(session) ?? LOADING);
  const [reading, setReading] = useState(true);
  // Only the newest read may set the queue, so an older answer that arrives late is dropped.
  const reads = useRef(0);

  const read = useCallback(async () => {
    const current = ++reads.current;
    setReading(true);
    try {
      const all = await client.call<Approval[]>("approvals.list", {});
      if (current === reads.current) {
        const ready: Extract<ApprovalQueue, { status: "ready" }> = {
          status: "ready",
          candidates: all.filter((a) => a.action.kind.type === "delivery"),
          other: all.filter((a) => a.action.kind.type !== "delivery"),
        };
        listed.set(session, ready);
        setQueue(ready);
      }
    } catch (error) {
      const e: DaemonError = asDaemonError(error);
      if (current === reads.current) {
        listed.delete(session);
        setQueue({ status: "error", kind: e.kind, message: e.message });
      }
      throw e;
    } finally {
      if (current === reads.current) setReading(false);
    }
  }, [client, session]);

  useEffect(() => {
    read().catch(() => undefined);
  }, [read, refreshKey]);

  // An unsettled approval whose decision still holds a key is listed as a recovery row beside the resolved ones; a
  // receipt for the same approval replaces it. An observed decision with no key stays with its task route.
  const recovering = Object.values(unsettled).filter((item) => holdsDecision(session, item.id) && resolved[item.id] === undefined);
  return { queue, resolved: [...recovering, ...Object.values(resolved)], reading, refresh: read };
}
