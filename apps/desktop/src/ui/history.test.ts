import { describe, expect, it } from "vitest";
import type { DraftStorage } from "./drafts";
import { HISTORY_STORAGE_KEY, HistoryStore, MAX_HISTORY_PER_TARGET } from "./history";

function memoryStorage(): DraftStorage & { data: Map<string, string> } {
  const data = new Map<string, string>();
  return {
    data,
    getItem: (key) => data.get(key) ?? null,
    setItem: (key, value) => void data.set(key, value),
  };
}

describe("HistoryStore", () => {
  it("records messages oldest-to-newest and ignores blank text", () => {
    const store = new HistoryStore();
    store.push("global", "first");
    store.push("global", "   ");
    store.push("global", "\n\t");
    store.push("global", "second");
    expect(store.entries("global")).toEqual(["first", "second"]);
  });

  it("dedupes consecutive identical entries but allows non-consecutive repeats", () => {
    const store = new HistoryStore();
    store.push("global", "hello");
    store.push("global", "hello");
    store.push("global", "world");
    store.push("global", "hello");
    expect(store.entries("global")).toEqual(["hello", "world", "hello"]);
  });

  it("caps each target at 100 entries with FIFO eviction", () => {
    const store = new HistoryStore();
    for (let i = 1; i <= MAX_HISTORY_PER_TARGET + 25; i++) {
      store.push("global", `msg-${i}`);
    }
    const items = store.entries("global");
    expect(items).toHaveLength(MAX_HISTORY_PER_TARGET);
    expect(items[0]).toBe("msg-26");
    expect(items[items.length - 1]).toBe("msg-125");
  });

  it("isolates history per target", () => {
    const store = new HistoryStore();
    store.push("global", "g1");
    store.push("workstream:ws-1", "w1");
    store.push("task:t-1", "t1");
    expect(store.entries("global")).toEqual(["g1"]);
    expect(store.entries("workstream:ws-1")).toEqual(["w1"]);
    expect(store.entries("task:t-1")).toEqual(["t1"]);
    expect(store.entries("unknown")).toEqual([]);
  });

  it("persists to storage and reloads across instances", () => {
    const storage = memoryStorage();
    const first = new HistoryStore(storage);
    first.push("global", "one");
    first.push("task:t-9", "two");
    expect(storage.data.has(HISTORY_STORAGE_KEY)).toBe(true);

    const reloaded = new HistoryStore(storage);
    expect(reloaded.entries("global")).toEqual(["one"]);
    expect(reloaded.entries("task:t-9")).toEqual(["two"]);
  });

  it("recovers cleanly from corrupt or throwing storage", () => {
    const corrupt = memoryStorage();
    corrupt.setItem(HISTORY_STORAGE_KEY, "{not-json");
    expect(new HistoryStore(corrupt).entries("global")).toEqual([]);

    const wrongShape = memoryStorage();
    wrongShape.setItem(HISTORY_STORAGE_KEY, JSON.stringify({ byTarget: { global: [1, "ok", "", null] } }));
    expect(new HistoryStore(wrongShape).entries("global")).toEqual(["ok"]);

    const throwing: DraftStorage = {
      getItem: () => {
        throw new Error("denied");
      },
      setItem: () => {
        throw new Error("quota");
      },
    };
    const store = new HistoryStore(throwing);
    store.push("global", "still works");
    expect(store.entries("global")).toEqual(["still works"]);
  });

  it("drops the history of a removed repository chat when it loads, and keeps the rest", () => {
    const storage = memoryStorage();
    storage.setItem(HISTORY_STORAGE_KEY, JSON.stringify({ byTarget: { global: ["g"], "project:/repo": ["old"], "workstream:ws-1": ["w"] } }));
    const store = new HistoryStore(storage);
    expect(store.entries("project:/repo")).toEqual([]);
    expect(store.entries("global")).toEqual(["g"]);
    expect(store.entries("workstream:ws-1")).toEqual(["w"]);
  });
});
