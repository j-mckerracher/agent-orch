/** Per-target sent message history; survives navigation and disconnects, and window reload when storage is given. */
import { Store } from "../daemon/store";
import { isRemovedTargetKey, type DraftStorage } from "./drafts";

export const HISTORY_STORAGE_KEY = "agent-orch.history.v1";
export const MAX_HISTORY_PER_TARGET = 100;

export interface HistorySnapshot {
  byTarget: Record<string, string[]>;
}

const EMPTY_HISTORY: readonly string[] = [];

function loadHistory(storage: DraftStorage): HistorySnapshot | null {
  try {
    const raw = storage.getItem(HISTORY_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed) || !("byTarget" in parsed)) return null;
    const rawTargets = parsed.byTarget;
    if (typeof rawTargets !== "object" || rawTargets === null || Array.isArray(rawTargets)) return null;
    const byTarget: Record<string, string[]> = {};
    for (const [key, list] of Object.entries(rawTargets)) {
      if (!Array.isArray(list) || isRemovedTargetKey(key)) continue;
      const items = list.filter((item): item is string => typeof item === "string" && item.trim() !== "");
      if (items.length > 0) byTarget[key] = items.slice(-MAX_HISTORY_PER_TARGET);
    }
    return { byTarget };
  } catch {
    return null;
  }
}

export class HistoryStore extends Store<HistorySnapshot> {
  constructor(storage?: DraftStorage) {
    super((storage && loadHistory(storage)) || { byTarget: {} });
    if (storage) {
      this.subscribe(() => {
        try {
          storage.setItem(HISTORY_STORAGE_KEY, JSON.stringify(this.getSnapshot()));
        } catch {
          // Persistence is best effort; in-memory history stays intact.
        }
      });
    }
  }

  push(targetKey: string, text: string): void {
    if (text.trim() === "") return;
    const prev = this.getSnapshot().byTarget[targetKey] ?? [];
    if (prev[prev.length - 1] === text) return;
    const next = [...prev, text].slice(-MAX_HISTORY_PER_TARGET);
    this.update({ byTarget: { ...this.getSnapshot().byTarget, [targetKey]: next } });
  }

  entries(targetKey: string): readonly string[] {
    return this.getSnapshot().byTarget[targetKey] ?? EMPTY_HISTORY;
  }
}
