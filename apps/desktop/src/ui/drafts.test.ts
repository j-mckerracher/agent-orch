import { describe, expect, it } from "vitest";
import { appendDraft } from "./drafts";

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
