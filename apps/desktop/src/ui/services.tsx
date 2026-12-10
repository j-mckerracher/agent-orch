import { createContext, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from "react";
import type { AppData } from "../daemon/appData";
import type { ConnectionManager, ConnectionSnapshot } from "../daemon/connection";
import type { Store } from "../daemon/store";
import type { Capability } from "../daemon/types";
import type { Provenance, SourceResult, Sources } from "../sources/types";
import type { SurfaceResult, SurfaceSources } from "../sources/surfaces/types";
import type { DraftsStore } from "./drafts";
import type { CloudRunsStore } from "./cloudRuns";
import type { GithubAccountClient } from "./githubAccount";
import type { HistoryStore } from "./history";
import type { RouterStore } from "./router";
import type { DecisionNotificationsClient } from "../native/decisionNotifications";

export interface Services {
  connection: ConnectionManager;
  data: AppData;
  sources: Sources;
  /** D9-D16 operator-experience sources (M7-03): derived when a connector is bound, fixtures otherwise. */
  surfaces: SurfaceSources;
  router: RouterStore;
  drafts: DraftsStore;
  history: HistoryStore;
  /** DPES-881 cloud runs: the runs this session submitted or opened, the submit form's text, and one run's log. */
  cloudRuns: CloudRunsStore;
  /** DPES-1292 S7: the GitHub account cloud agents act as. Demo mode has fixtures; a test passes a fake. */
  githubAccount: GithubAccountClient;
  /** False in explicit fixture demo mode: no connector, sample data only. */
  bridgeBound: boolean;
  /** The desktop host's reminder settings. A test passes a stub, as it does for `surfaces`. */
  notifications: DecisionNotificationsClient;
}

const ServicesContext = createContext<Services | null>(null);

export function ServicesProvider({ services, children }: { services: Services; children: ReactNode }) {
  return <ServicesContext.Provider value={services}>{children}</ServicesContext.Provider>;
}

export function useServices(): Services {
  const services = useContext(ServicesContext);
  if (!services) throw new Error("ServicesProvider is missing");
  return services;
}

export function useStore<T>(store: Store<T>): T {
  return useSyncExternalStore(store.subscribe, store.getSnapshot);
}

export interface Gate {
  connection: ConnectionSnapshot;
  connected: boolean;
  /**
   * A first daemon answer can still arrive: the first connection is being opened. False once a connection
   * attempt has failed (reconnecting with an error included), when the state is unavailable, and with no
   * bridge; those states report unavailable, never loading.
   */
  settling: boolean;
  /** Mutations need a live connection and the negotiated capability. */
  can(capability: Capability): boolean;
}

export function useGate(): Gate {
  const { connection, bridgeBound } = useServices();
  const snapshot = useStore(connection);
  return useMemo(() => {
    const connected = snapshot.status === "connected";
    const settling = (snapshot.status === "idle" && bridgeBound) || snapshot.status === "connecting";
    return {
      connection: snapshot,
      connected,
      settling,
      can: (capability: Capability) => connected && snapshot.capabilities.includes(capability),
    };
  }, [snapshot, bridgeBound]);
}

/** Answers kept per connection for the next mount. Past this many, the oldest is dropped. */
const MAX_CACHED = 200;

interface CacheBucket {
  surfaces: Map<string, SurfaceResult<unknown>>;
  sources: Map<string, SourceResult<unknown>>;
  values: Map<string, unknown>;
}

// Keyed by connection: one connection never sees another's answers, and a dropped connection frees its cache.
const caches = new WeakMap<ConnectionManager, CacheBucket>();

function cacheOf(connection: ConnectionManager): CacheBucket {
  let cache = caches.get(connection);
  if (!cache) {
    cache = { surfaces: new Map(), sources: new Map(), values: new Map() };
    caches.set(connection, cache);
  }
  return cache;
}

/** Makes `value` the newest entry under `key`. An undefined value only drops the key. */
function remember<V>(entries: Map<string, V>, key: string, value: V | undefined): void {
  entries.delete(key);
  if (value === undefined) return;
  entries.set(key, value);
  if (entries.size > MAX_CACHED) entries.delete(entries.keys().next().value!);
}

/** The value a hook kept under `key` on this connection, if any. */
export function getCachedValue<T>(connection: ConnectionManager, key: string): T | undefined {
  return cacheOf(connection).values.get(key) as T | undefined;
}

/** Keeps `value` under `key` on this connection, so a later mount can show it before its own read answers. */
export function setCachedValue<T>(connection: ConnectionManager, key: string, value: T): void {
  remember(cacheOf(connection).values, key, value);
}

export type SourceState<T> = { state: "loading" } | SourceResult<T>;

/**
 * Loads a D1-D6 source result; `key` changes re-run the loader. A daemon source
 * (`provenance.kind === "daemon"`) also re-runs when the connection is
 * re-established or its status changes, because its answers depend on it.
 */
export function useSource<T>(
  load: () => Promise<SourceResult<T>>,
  key: string,
  provenance?: Provenance,
): SourceState<T> {
  const { connection } = useServices();
  const snapshot = useStore(connection);
  const fullKey =
    provenance?.kind === "daemon"
      ? `${key}@${snapshot.generation}:${snapshot.status}:${snapshot.history.reason ?? ""}`
      : key;
  const cacheBase = key.replace(/#\d+$/, "");
  const cacheKey =
    provenance?.kind === "daemon"
      ? `${cacheBase}@${snapshot.generation}:${snapshot.status}:${snapshot.history.reason ?? ""}`
      : cacheBase;
  const mountKey = useRef(fullKey);
  const [result, setResult] = useState<{ key: string; value: SourceResult<T> } | null>(null);
  useEffect(() => {
    let live = true;
    const settle = (value: SourceResult<T>) => {
      if (!live) return;
      remember(cacheOf(connection).sources, cacheKey, value.state === "ready" ? value : undefined);
      setResult({ key: fullKey, value });
    };
    load().then(settle, (error: unknown) =>
      settle({ state: "error", message: error instanceof Error ? error.message : "source failed" }),
    );
    return () => {
      live = false;
    };
    // The loader closes over `key`; re-running on key is the contract.
  }, [fullKey]);
  if (result && result.key === fullKey) return result.value;
  if (fullKey === mountKey.current) {
    return (cacheOf(connection).sources.get(cacheKey) as SourceResult<T> | undefined) ?? { state: "loading" };
  }
  return { state: "loading" };
}

export type SurfaceState<T> = { status: "loading" } | SurfaceResult<T>;

export interface SurfaceRefresh {
  /** Re-load on this interval. */
  pollMs?: number;
  /** Re-load when the window regains focus or the page becomes visible. */
  onFocus?: boolean;
  /** Re-load just after each local midnight, for figures scoped to the local day. */
  atLocalMidnight?: boolean;
  /** Re-load in place whenever this value changes (compared with `Object.is`), such as a signature of related state. */
  reloadOn?: unknown;
}

function msUntilLocalMidnight(): number {
  const now = new Date();
  const next = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1).getTime();
  return Math.max(next - now.getTime(), 0) + 1_000;
}

/**
 * Loads a D9-D16 result. Same re-run rule as `useSource`: a daemon-provenance
 * surface also re-runs when the connection generation or status changes. A
 * rejected load becomes `unavailable` with the source's own provenance.
 *
 * `refresh` re-loads in place: the previous answer stays on screen until the new one
 * arrives, a slower earlier answer never overwrites a later one, and every timer and
 * listener is released on unmount or when the key changes. Change `key` only when the
 * previous answer no longer applies; use `refresh.reloadOn` to re-load without a loading state.
 *
 * A remount on the same connection shows the last ok answer at once while it reads again. A failed read drops it.
 */
export function useSurface<T>(
  load: (signal: AbortSignal) => Promise<SurfaceResult<T>>,
  key: string,
  provenance: Provenance,
  refresh?: SurfaceRefresh,
): SurfaceState<T> {
  const { connection } = useServices();
  const snapshot = useStore(connection);
  const fullKey =
    provenance.kind === "daemon"
      ? `${key}@${snapshot.generation}:${snapshot.status}:${snapshot.history.reason ?? ""}`
      : key;
  // Strip trailing `#nonce` reload counters so post-mutation reads overwrite the base cache entry instead of leaving `#0` stale on remount.
  const cacheBase = key.replace(/#\d+$/, "");
  const cacheKey =
    provenance.kind === "daemon"
      ? `${cacheBase}@${snapshot.generation}:${snapshot.status}:${snapshot.history.reason ?? ""}`
      : cacheBase;
  const mountKey = useRef(fullKey);
  const [result, setResult] = useState<{ key: string; value: SurfaceResult<T> } | null>(null);
  const { pollMs, onFocus, atLocalMidnight, reloadOn } = refresh ?? {};
  useEffect(() => {
    let live = true;
    let latest = 0;
    let active: AbortController | null = null;
    const run = () => {
      active?.abort();
      const controller = new AbortController();
      active = controller;
      const seq = ++latest;
      const apply = (value: SurfaceResult<T>) => {
        if (!live || controller.signal.aborted || seq !== latest) return;
        remember(cacheOf(connection).surfaces, cacheKey, value.status === "ok" ? value : undefined);
        setResult({ key: fullKey, value });
      };
      load(controller.signal).then(
        apply,
        (error: unknown) => {
          if (controller.signal.aborted) return;
          apply({
            observedAt: new Date().toISOString(),
            ageMs: 0,
            status: "unavailable",
            reason: error instanceof Error ? error.message : "source failed",
            provenance,
          });
        },
      );
    };
    run();
    const cleanups: Array<() => void> = [];
    if (pollMs) {
      const id = setInterval(run, pollMs);
      cleanups.push(() => clearInterval(id));
    }
    if (onFocus) {
      const onVisible = () => document.visibilityState !== "hidden" && run();
      window.addEventListener("focus", run);
      document.addEventListener("visibilitychange", onVisible);
      cleanups.push(() => {
        window.removeEventListener("focus", run);
        document.removeEventListener("visibilitychange", onVisible);
      });
    }
    if (atLocalMidnight) {
      let timer: ReturnType<typeof setTimeout>;
      const schedule = () => {
        timer = setTimeout(() => {
          run();
          schedule();
        }, msUntilLocalMidnight());
      };
      schedule();
      cleanups.push(() => clearTimeout(timer));
    }
    return () => {
      live = false;
      active?.abort();
      cleanups.forEach((cleanup) => cleanup());
    };
    // The loader closes over `key`; re-running on key is the contract.
  }, [fullKey, pollMs, onFocus, atLocalMidnight, reloadOn]);
  if (result && result.key === fullKey) return result.value;
  if (fullKey === mountKey.current) {
    return (cacheOf(connection).surfaces.get(cacheKey) as SurfaceResult<T> | undefined) ?? { status: "loading" };
  }
  return { status: "loading" };
}
