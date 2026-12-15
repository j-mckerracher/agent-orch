import { useCallback, useEffect, useRef, useState } from "react";
import type { CloudLogsWire } from "../../../daemon/types";
import { ActionStatus, useAction } from "../../action";
import { EMPTY_LOG_WINDOW, LOG_PAGE_LIMIT, appendLogPage, type LogWindow } from "../../cloudRuns";
import { useServices } from "../../services";
import { Button } from "../../theme";
import { cloudFailureText } from "./cloudFailure";
import type { VisibleCloudRow } from "./model";
import { isTerminalRunState } from "./useCloudStatus";

export const LOG_POLL_INTERVAL_MS = 5_000;
const BOTTOM_STICK_PX = 24;

export function CloudRunLogs({ row, enabled }: { row: VisibleCloudRow; enabled: boolean }) {
  const { data } = useServices();
  const logs = useAction();
  const { run: runLogAction } = logs;
  const [log, setLog] = useState<LogWindow>(EMPTY_LOG_WINDOW);
  const [pollError, setPollError] = useState<string | null>(null);
  const logRef = useRef<LogWindow>(EMPTY_LOG_WINDOW);
  const logAttemptRef = useRef<number | null>(null);
  const inFlightRef = useRef(false);
  const aliveRef = useRef(true);
  const preRef = useRef<HTMLPreElement | null>(null);
  const stickToBottomRef = useRef(true);

  const { runId, state } = row;
  const isTerminal = state !== null && isTerminalRunState(state);
  const isTerminalRef = useRef(isTerminal);
  isTerminalRef.current = isTerminal;

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
    };
  }, []);

  const applyPage = useCallback((page: CloudLogsWire): LogWindow => {
    const base = logAttemptRef.current !== null && logAttemptRef.current !== page.attempt
      ? EMPTY_LOG_WINDOW
      : logRef.current;
    const pre = preRef.current;
    if (pre === null || logRef.current.lines.length === 0) {
      stickToBottomRef.current = true;
    } else {
      stickToBottomRef.current = pre.scrollHeight - pre.scrollTop - pre.clientHeight <= BOTTOM_STICK_PX;
    }
    const next = appendLogPage(base, page);
    logRef.current = next;
    logAttemptRef.current = page.attempt > 0 ? page.attempt : null;
    if (aliveRef.current) {
      setLog(next);
      setPollError(null);
    }
    return next;
  }, []);

  useEffect(() => {
    if (stickToBottomRef.current && preRef.current !== null) {
      preRef.current.scrollTop = preRef.current.scrollHeight;
    }
  }, [log.lines]);

  const fetchNextPage = useCallback(async (manual: boolean): Promise<LogWindow | null> => {
    if (runId === null || !enabled || inFlightRef.current) return null;
    inFlightRef.current = true;
    try {
      const showAction = manual || logRef.current.cursor === null;
      if (showAction) {
        let updated: LogWindow | null = null;
        await runLogAction("Reading log…", async () => {
          const result = await data.cloudRunLogs(runId, logRef.current.cursor ?? undefined, LOG_PAGE_LIMIT);
          if (!result.ok) return { kind: "failed", text: cloudFailureText("Read log", result.error) };
          updated = applyPage(result.value);
          const count = result.value.entries.length;
          return { kind: "saved", text: `Read ${count} log ${count === 1 ? "entry" : "entries"}.` };
        });
        return updated;
      }
      const result = await data.cloudRunLogs(runId, logRef.current.cursor ?? undefined, LOG_PAGE_LIMIT);
      if (!result.ok) {
        if (aliveRef.current) setPollError(cloudFailureText("Read log", result.error));
        return null;
      }
      if (aliveRef.current) logs.clear();
      return applyPage(result.value);
    } finally {
      inFlightRef.current = false;
    }
  }, [applyPage, data, enabled, runId, runLogAction, logs.clear]);

  useEffect(() => {
    if (runId === null || !enabled) return;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const poll = async () => {
      const page = await fetchNextPage(false);
      if (active && (!isTerminalRef.current || page === null || !page.caughtUp)) {
        timer = setTimeout(() => void poll(), LOG_POLL_INTERVAL_MS);
      }
    };

    void poll();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [enabled, fetchNextPage, runId]);

  const logButton = log.cursor === null ? "Read log" : log.caughtUp ? "Check for new lines" : "Load more log";
  const pollingLabel = runId === null
    ? null
    : !enabled
      ? "Log polling unavailable"
      : isTerminal && log.caughtUp
        ? "Log complete"
        : `Auto-refresh every ${LOG_POLL_INTERVAL_MS / 1_000} s`;

  return (
    <section className="cloud-logs-pane" aria-label="Run logs">
      <header className="cloud-logs-head">
        <div className="cloud-logs-title">
          <h2>Logs</h2>
          <span className="cloud-logs-run">{row.title}</span>
        </div>
        {runId !== null && (
          <div className="cloud-logs-meta">
            {pollingLabel !== null && <span>{pollingLabel}</span>}
            <Button pending={logs.pending} onClick={() => void fetchNextPage(true)}>{logButton}</Button>
          </div>
        )}
      </header>
      <ActionStatus action={{ ...logs, retry: () => void fetchNextPage(true) }} />
      {pollError !== null && logs.state.phase !== "done" && (
        <p className="cloud-muted" role="alert">{pollError}</p>
      )}
      {log.dropped > 0 && <p className="cloud-muted">{log.dropped} earlier lines are not kept in this window.</p>}
      {log.gaps > 0 && <p className="cloud-muted">The service reports {log.gaps} gap(s) in this log.</p>}
      {log.cursor !== null && log.caughtUp && <p className="cloud-muted">Caught up with the log.</p>}
      {runId === null ? (
        <p className="cloud-muted">Logs unavailable without a run ID.</p>
      ) : log.lines.length === 0 ? (
        <p className="cloud-muted">{logs.pending ? "Reading log…" : "No log lines available."}</p>
      ) : (
        <pre ref={preRef} className="cloud-log" aria-label="Run log" tabIndex={0}>
          {log.lines.join("\n")}
        </pre>
      )}
    </section>
  );
}
