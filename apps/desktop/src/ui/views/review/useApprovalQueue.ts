// The approvals behind the Review queue: the pending ones from `approvals.list` split into candidates this view can
// decide (delivery) and the rest, plus the decisions this client resolved (the daemon lists pending only).
import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";
import { asDaemonError, type DaemonError, type DaemonErrorKind } from "../../../daemon/errors";
import type { Approval } from "../../../daemon/types";
import type { ReviewClient } from "../../../review/client";
import type { ReviewSession } from "../../../review/reviewSession";

export type ApprovalQueue =
  | { status: "loading" }
  | { status: "error"; kind: DaemonErrorKind; message: string }
  | { status: "ready"; candidates: Approval[]; other: Approval[] };

const LOADING: ApprovalQueue = { status: "loading" };

/**
 * `refreshKey` changes when the shell's own lists change, so the queue is read again with them. `refresh` reads again
 * and resolves when the read ends; it rejects with the daemon's error, and the queue keeps showing that error too.
 * `reading` is true while a read is in flight, so a caller can tell a list it has read from one being read again.
 */
export function useApprovalQueue(client: ReviewClient, session: ReviewSession, refreshKey: string) {
  const { resolved, unsettled } = useSyncExternalStore(session.subscribe, session.state);
  const [queue, setQueue] = useState<ApprovalQueue>(LOADING);
  const [reading, setReading] = useState(true);
  // Only the newest read may set the queue, so an older answer that arrives late is dropped.
  const reads = useRef(0);

  const read = useCallback(async () => {
    const current = ++reads.current;
    setReading(true);
    try {
      const all = await client.call<Approval[]>("approvals.list", {});
      if (current === reads.current) {
        setQueue({
          status: "ready",
          candidates: all.filter((a) => a.action.kind.type === "delivery"),
          other: all.filter((a) => a.action.kind.type !== "delivery"),
        });
      }
    } catch (error) {
      const e: DaemonError = asDaemonError(error);
      if (current === reads.current) setQueue({ status: "error", kind: e.kind, message: e.message });
      throw e;
    } finally {
      if (current === reads.current) setReading(false);
    }
  }, [client]);

  useEffect(() => {
    read().catch(() => undefined);
  }, [read, refreshKey]);

  // An unsettled approval stays listed beside the resolved ones, so its recovery is reachable; a receipt replaces it.
  return { queue, resolved: Object.values({ ...unsettled, ...resolved }), reading, refresh: read };
}
