/** Bounded, read-only polling of `sessions.output_tail` for one session. Never overlaps requests. */
import { useEffect } from "react";
import { EMPTY_OUTPUT_TAIL, timelineKey, type OutputTailState } from "../../../daemon/appData";
import { useGate, useServices, useStore } from "../../services";

export const OUTPUT_POLL_MS = 2000;

/** The state type lives in the AppData store; re-exported for the chat view that reads it. */
export type { OutputTailState };

/** `poll` keeps refreshing while true; otherwise the tail is read once (and once more when `poll` turns false). */
export function useOutputTail(taskId: string, sessionId: string, poll: boolean): OutputTailState {
  const { data } = useServices();
  const { connected } = useGate();
  const key = timelineKey(taskId, sessionId);
  const tail = useStore(data).outputTails[key] ?? EMPTY_OUTPUT_TAIL;

  useEffect(() => {
    if (!connected) return;
    let cancelled = false;
    let inFlight = false;
    let fetched = false;
    let timer: number | undefined;

    const tick = async () => {
      timer = undefined;
      if (cancelled || inFlight || document.visibilityState === "hidden") return;
      inFlight = true;
      await data.loadOutputTail(taskId, sessionId, fetched ? "more" : "reset");
      inFlight = false;
      if (cancelled) return;
      fetched = true;
      if (poll && data.getSnapshot().outputTails[key]?.ended !== true) {
        timer = window.setTimeout(() => void tick(), OUTPUT_POLL_MS);
      }
    };

    const onVisibility = () => {
      if (cancelled || inFlight || timer !== undefined || document.visibilityState === "hidden") return;
      if (!fetched || (poll && data.getSnapshot().outputTails[key]?.ended !== true)) void tick();
    };

    document.addEventListener("visibilitychange", onVisibility);
    void tick();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
      data.stopOutputTail(taskId, sessionId);
    };
  }, [data, connected, taskId, sessionId, key, poll]);

  return tail;
}
