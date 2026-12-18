import { useEffect, useRef, useState } from "react";
import { exportDebugLogs } from "../../native/debugLogs";
import { CLEAR_MS } from "../action";

type ExportState =
  | { kind: "idle" }
  | { kind: "pending" }
  | { kind: "saved"; filename: string }
  | { kind: "failed"; message: string };

const IDLE: ExportState = { kind: "idle" };

/**
 * Top-bar icon button that exports a diagnostic log archive to the user's Desktop.
 * Visible button content is strictly the bug glyph; status and errors render beside it.
 */
export function DebugLogsButton() {
  const [state, setState] = useState<ExportState>(IDLE);
  const pendingRef = useRef(false);
  const mountedRef = useRef(true);
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, []);

  async function handleClick() {
    if (pendingRef.current) return;
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    pendingRef.current = true;
    setState({ kind: "pending" });
    try {
      const result = await exportDebugLogs();
      if (!mountedRef.current) return;
      setState({ kind: "saved", filename: result.filename });
      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        if (mountedRef.current) setState(IDLE);
      }, CLEAR_MS);
    } catch (error) {
      if (!mountedRef.current) return;
      const message = error instanceof Error && error.message ? error.message : "Failed to export debug logs.";
      setState({ kind: "failed", message });
    } finally {
      pendingRef.current = false;
    }
  }

  return (
    <div className="top-debug">
      <button
        type="button"
        className="top-debug-button"
        aria-label="Export debug logs"
        title="Export debug logs to Desktop"
        data-testid="debug-logs-button"
        aria-busy={state.kind === "pending" ? true : undefined}
        onClick={() => void handleClick()}
      >
        🐛
      </button>
      {state.kind === "failed" ? (
        <span className="top-debug-status top-debug-status-error" role="alert">
          {state.message}
        </span>
      ) : (
        <span className="top-debug-status" role="status" aria-live="polite">
          {state.kind === "saved" ? `Saved ${state.filename} to Desktop` : ""}
        </span>
      )}
    </div>
  );
}
