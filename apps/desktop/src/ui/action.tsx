/**
 * The one feedback pattern for a button that does something (DPES-1170; Nielsen H1, H4, H9).
 * idle → pending → saved | fixture | failed, shown beside the control:
 *
 *   const action = useAction();
 *   <Button pending={action.pending} onClick={() => void action.run("Saving…", save)}>Save</Button>
 *   <ActionStatus action={action} />
 *
 * `save` resolves with what to tell the person (an Outcome) and may throw: a thrown error is shown as the failure.
 * Pending stays on screen at least MIN_PENDING_MS so a fast save still registers; a success clears itself after
 * CLEAR_MS; a failure stays, with Retry, until the next run or `clear()` (call it when the person edits the control).
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "./theme";
import { Notice } from "./widgets";

/** What one action tells the person when it ends. */
export interface Outcome {
  kind: "saved" | "fixture" | "committed" | "failed";
  text: string;
  retryable?: false;
  followUp?: { label: string; run: () => void };
}

type ActionState = { phase: "idle" } | { phase: "pending"; text: string } | { phase: "done"; outcome: Outcome };

export const MIN_PENDING_MS = 400;
export const CLEAR_MS = 6000;
const IDLE: ActionState = { phase: "idle" };

export function useAction() {
  const [state, setState] = useState<ActionState>(IDLE);
  const running = useRef(false);
  const last = useRef<{ text: string; fn: () => Promise<Outcome> } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      clearTimeout(timer.current);
    };
  }, []);

  const clear = useCallback(() => {
    if (running.current) return;
    clearTimeout(timer.current);
    setState(IDLE);
  }, []);

  const run = useCallback(async (text: string, fn: () => Promise<Outcome>) => {
    if (running.current) return;
    running.current = true;
    last.current = { text, fn };
    clearTimeout(timer.current);
    setState({ phase: "pending", text });
    const started = Date.now();
    let outcome: Outcome;
    try {
      outcome = await fn();
    } catch (error) {
      outcome = { kind: "failed", text: error instanceof Error && error.message ? error.message : "That did not work. Try again." };
    }
    const wait = MIN_PENDING_MS - (Date.now() - started);
    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
    running.current = false;
    if (!mounted.current) return;
    setState({ phase: "done", outcome });
    if (outcome.kind !== "failed" && outcome.kind !== "committed") timer.current = setTimeout(() => setState(IDLE), CLEAR_MS);
  }, []);

  /** Runs the last action again with the values it had. */
  const retry = useCallback(() => {
    if (last.current) void run(last.current.text, last.current.fn);
  }, [run]);

  return { state, pending: state.phase === "pending", run, retry, clear };
}

export type Action = ReturnType<typeof useAction>;

/** What `useKeyedActions` returns: one run per key, and a per-key Action for `ActionStatus`. */
export interface KeyedActions<K> {
  keys: Iterable<K>;
  run: (key: K, text: string, fn: () => Promise<Outcome>) => Promise<void>;
  retry: (key: K) => void;
  clear: (key: K) => void;
  actionFor: (key: K) => Action;
}

/**
 * useAction for a list: each key (a row id) has its own pending and result, and rows run in parallel. The rules are
 * useAction's, applied per key. `actionFor(key)` gives the Action that `ActionStatus` takes, so the status sits in
 * the row:
 *
 *   const rows = useKeyedActions<string>();
 *   <Button pending={rows.actionFor(id).pending} onClick={() => void rows.run(id, "Unlinking…", () => unlink(id))}>
 *   <ActionStatus action={rows.actionFor(id)} />
 */
export function useKeyedActions<K>({ lasting = false } = {}): KeyedActions<K> {
  const [states, setStates] = useState<ReadonlyMap<K, ActionState>>(() => new Map());
  const running = useRef(new Set<K>());
  const last = useRef(new Map<K, { text: string; fn: () => Promise<Outcome> }>());
  const timers = useRef(new Map<K, ReturnType<typeof setTimeout>>());
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    const pendingTimers = timers.current;
    return () => {
      mounted.current = false;
      for (const timer of pendingTimers.values()) clearTimeout(timer);
      pendingTimers.clear();
    };
  }, []);

  const setRow = useCallback((key: K, next: ActionState) => {
    setStates((prev) => new Map(prev).set(key, next));
  }, []);

  const forget = useCallback((key: K) => {
    clearTimeout(timers.current.get(key));
    timers.current.delete(key);
    last.current.delete(key);
    setStates((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Map(prev);
      next.delete(key);
      return next;
    });
  }, []);

  const clear = useCallback((key: K) => {
    if (!running.current.has(key)) forget(key);
  }, [forget]);

  const run = useCallback(async (key: K, text: string, fn: () => Promise<Outcome>) => {
    if (running.current.has(key)) return;
    running.current.add(key);
    last.current.set(key, { text, fn });
    clearTimeout(timers.current.get(key));
    setRow(key, { phase: "pending", text });
    const started = Date.now();
    let outcome: Outcome;
    try {
      outcome = await fn();
    } catch (error) {
      const message = error instanceof Error && error.message ? error.message : "That did not work. Try again.";
      outcome = { kind: "failed", text: message };
    }
    const wait = MIN_PENDING_MS - (Date.now() - started);
    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
    running.current.delete(key);
    if (!mounted.current) return;
    setRow(key, { phase: "done", outcome });
    if (!lasting && outcome.kind !== "failed" && outcome.kind !== "committed") {
      timers.current.set(key, setTimeout(() => forget(key), CLEAR_MS));
    }
  }, [setRow, forget, lasting]);

  /** Runs the key's last action again with the values it had. */
  const retry = useCallback((key: K) => {
    const previous = last.current.get(key);
    if (previous) void run(key, previous.text, previous.fn);
  }, [run]);

  const actionFor = useCallback((key: K): Action => {
    const state = states.get(key) ?? IDLE;
    return {
      state,
      pending: state.phase === "pending",
      run: (text, fn) => run(key, text, fn),
      retry: () => retry(key),
      clear: () => clear(key),
    };
  }, [states, run, retry, clear]);

  return { keys: states.keys(), run, retry, clear, actionFor };
}

/**
 * The result of an action, right beside its control. The polite status region is always mounted, so a result that
 * appears is announced; a failure is an alert with Retry. The glyph and the words carry the meaning, not the color.
 */
export function ActionStatus({ action, className }: { action: Action; className?: string }) {
  const { state } = action;
  const failed = state.phase === "done" && state.outcome.kind === "failed" ? state.outcome : null;
  const committed = state.phase === "done" && state.outcome.kind === "committed" ? state.outcome : null;
  return (
    <div className={`ui-action-status${className ? ` ${className}` : ""}`}>
      <div role="status">
        {state.phase === "pending" && <span className="ui-action-pending">{state.text}</span>}
        {state.phase === "done" && !failed && !committed && (
          <Notice tone={state.outcome.kind === "fixture" ? "info" : "ok"}>{state.outcome.text}</Notice>
        )}
      </div>
      {committed && (
        <Notice tone="warn" role="status">
          {committed.text}
          {committed.followUp && (
            <> <Button variant="quiet" onClick={committed.followUp.run}>{committed.followUp.label}</Button></>
          )}
        </Notice>
      )}
      {failed && (
        <Notice tone="bad" role="alert">
          {failed.text}{" "}
          {failed.retryable !== false && (
            <Button variant="quiet" onClick={action.retry}>Retry</Button>
          )}{" "}
          <Button variant="quiet" onClick={action.clear}>
            Dismiss
          </Button>
        </Notice>
      )}
    </div>
  );
}
