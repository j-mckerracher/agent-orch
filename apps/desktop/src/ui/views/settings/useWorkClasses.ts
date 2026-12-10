/** DPES-677. Data for the Work classes section: the saved set from `settings.workClasses.get` and the whole-set save. */
import { useCallback, useEffect, useRef, useState } from "react";
import { asDaemonError } from "../../../daemon/errors";
import { notOk } from "../../../sources/surfaces/result";
import type { SurfaceResult, WorkClass, WorkClassesSnapshot } from "../../../sources/surfaces/types";
import { getCachedValue, setCachedValue, useGate, useServices } from "../../services";
import { saveFailureText } from "./settingsModel";
import { refusalText } from "./workClassesModel";
import type { SaveResult } from "./useSettings";

export type WorkClassesLoad =
  | { status: "loading" }
  /** An older daemon without the `agents` capability: nothing to read, nothing wrong. */
  | { status: "unsupported" }
  | { status: "failed"; reason: string }
  | { status: "ready"; snapshot: WorkClassesSnapshot; refreshFailed: boolean };

export interface WorkClassesModel {
  /** True when the source is daemon-backed; fixture classes never appear then. */
  live: boolean;
  load: WorkClassesLoad;
  saving: boolean;
  reload: () => Promise<void>;
  /** Resolves null when a save is already running. A saved set replaces `load` with the daemon's snapshot. */
  save: (classes: WorkClass[]) => Promise<SaveResult | null>;
}

function settle(previous: WorkClassesLoad, next: SurfaceResult<WorkClassesSnapshot>): WorkClassesLoad {
  if (next.status === "ok") return { status: "ready", snapshot: next.data, refreshFailed: false };
  if (next.status === "unsupported") return { status: "unsupported" };
  // A failed refresh keeps what is on screen and says so, rather than blanking the section.
  return previous.status === "ready" ? { ...previous, refreshFailed: true } : { status: "failed", reason: next.reason };
}

export function useWorkClasses(): WorkClassesModel {
  const { connection: connectionManager, surfaces } = useServices();
  const { connection } = useGate();
  const source = surfaces.settings;
  const live = source.provenance.kind === "daemon";
  const cacheKey = `workClasses@${connection.generation}:${connection.status}`;
  const [load, setLoad] = useState<WorkClassesLoad>(() => {
    if (!live) return { status: "loading" };
    const cached = getCachedValue<WorkClassesSnapshot>(connectionManager, cacheKey);
    return cached ? { status: "ready", snapshot: cached, refreshFailed: false } : { status: "loading" };
  });
  const [saving, setSaving] = useState(false);
  // Only the newest answer is applied: a slow read never overwrites a later read or a save reply.
  const latest = useRef(0);
  const busy = useRef(false);

  const read = useCallback(() => {
    const seq = ++latest.current;
    const apply = (next: SurfaceResult<WorkClassesSnapshot>) => {
      if (seq !== latest.current) return;
      if (live && next.status === "ok") setCachedValue(connectionManager, cacheKey, next.data);
      setLoad((previous) => settle(previous, next));
    };
    return source.workClasses().then(apply, (error: unknown) =>
      apply(notOk(source.provenance, "unavailable", error instanceof Error ? error.message : "work classes read failed")),
    );
  }, [source, live, connectionManager, cacheKey]);
  // Read now and again after every reconnect. There is no polling: the section reads again through Retry.
  useEffect(() => {
    read();
    return () => {
      latest.current += 1;
    };
  }, [read, connection.generation, connection.status]);

  const save = useCallback(
    async (classes: WorkClass[]): Promise<SaveResult | null> => {
      if (busy.current) return null;
      busy.current = true;
      setSaving(true);
      try {
        const receipt = await source.setWorkClasses(classes);
        if (receipt.kind === "fixture") return { kind: "fixture" };
        if (receipt.kind === "refused") return { kind: "failed", message: refusalText(receipt.refusal) };
        latest.current += 1;
        if (live) setCachedValue(connectionManager, cacheKey, receipt.snapshot);
        setLoad({ status: "ready", snapshot: receipt.snapshot, refreshFailed: false });
        return { kind: "saved" };
      } catch (error) {
        return { kind: "failed", message: saveFailureText(asDaemonError(error)) };
      } finally {
        busy.current = false;
        setSaving(false);
      }
    },
    [source, live, connectionManager, cacheKey],
  );

  return { live, load, saving, reload: read, save };
}
