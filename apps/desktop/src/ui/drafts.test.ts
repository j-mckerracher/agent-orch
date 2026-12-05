import { describe, expect, it } from "vitest";
import { DRAFTS_STORAGE_KEY, DraftsStore, appendDraft, emptySubmitDraft, type DraftStorage, type DraftsSnapshot } from "./drafts";

describe("appendDraft", () => {
  it.each(["", "   ", "\n\t "])("replaces the blank draft %j with the text", (existing) => {
    expect(appendDraft(existing, "About your card")).toBe("About your card");
  });

  it("keeps a written draft and adds the text after a blank line", () => {
    expect(appendDraft("Why is this here?", "About your card")).toBe("Why is this here?\n\nAbout your card");
  });

  it("keeps the trailing spaces of a written draft", () => {
    expect(appendDraft("Why?  ", "About")).toBe("Why?  \n\nAbout");
  });
});

function memoryStorage(): DraftStorage {
  const data = new Map<string, string>();
  return { getItem: (key) => data.get(key) ?? null, setItem: (key, value) => void data.set(key, value) };
}

/** What a DraftsStore loads from a snapshot saved as `saved`. */
function loadedFrom(saved: object): DraftsSnapshot {
  const storage = memoryStorage();
  storage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(saved));
  return new DraftsStore(storage).getSnapshot();
}

describe("DraftsStore loading a snapshot saved before the repository coordinators were removed", () => {
  const saved = {
    registerPath: "/r",
    submit: { "/repo": { objective: "obj" } },
    workspace: { target: "workstream:ws-1", drafts: { global: "hello", "project:/repo": "old chat", "workstream:ws-1": "to ws" } },
    task: { "t-1": "reply" },
  };
  const loaded = {
    registerPath: "/r",
    submit: { "/repo": { ...emptySubmitDraft(), objective: "obj" } },
    workspace: { target: "workstream:ws-1", drafts: { global: "hello", "workstream:ws-1": "to ws" } },
    task: { "t-1": "reply" },
  };

  it("keeps every draft but the removed chat's, and does not read the old coordinator map", () => {
    expect(loadedFrom({ ...saved, coordinator: { "/repo": "old chat" } })).toEqual(loaded);
  });

  it("loads a snapshot that has no coordinator map", () => {
    expect(loadedFrom(saved)).toEqual(loaded);
  });
});
