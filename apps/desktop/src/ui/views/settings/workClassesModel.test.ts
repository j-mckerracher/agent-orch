import { describe, expect, it } from "vitest";
import type { WorkClassRefusal } from "../../../sources/surfaces/types";
import { classesOf, draftError, refusalText, rowsOf, withAgent, withModel } from "./workClassesModel";

describe("work class draft rows", () => {
  it("round-trips null and unset fields through the rows", () => {
    const classes = [
      { name: "review", agent: "codex", model: "gpt-a", effort: "high" },
      { name: "docs", agent: null, model: null, effort: null },
      { name: "triage", agent: "claude-code", model: null, effort: null },
    ];
    expect(classesOf(rowsOf(classes))).toEqual(classes);
  });
});

describe("draftError", () => {
  it("accepts distinct valid names", () => {
    expect(draftError(rowsOf([{ name: "review", agent: null, model: null, effort: null }, { name: "fix-2", agent: null, model: null, effort: null }]))).toBeNull();
  });

  it("names the duplicate", () => {
    const rows = rowsOf([
      { name: "review", agent: null, model: null, effort: null },
      { name: "review", agent: null, model: null, effort: null },
    ]);
    expect(draftError(rows)).toBe('Work class name "review" is used more than once.');
  });

  it("rejects a blank name", () => {
    expect(draftError([{ name: "", agent: "", model: "", effort: "" }])).toBe("Every work class needs a name.");
  });

  it("rejects an uppercase name and a name with a space", () => {
    expect(draftError([{ name: "Review", agent: "", model: "", effort: "" }])).toMatch(/^Work class name "Review" is not valid\./);
    expect(draftError([{ name: "my class", agent: "", model: "", effort: "" }])).toMatch(/^Work class name "my class" is not valid\./);
  });
});

describe("row changes", () => {
  const row = { name: "review", agent: "codex", model: "gpt-a", effort: "high" };

  it("clears a stale model and effort when the agent changes", () => {
    expect(withAgent(row, "claude-code")).toEqual({ name: "review", agent: "claude-code", model: "", effort: "" });
  });

  it("clears the effort when the model changes", () => {
    expect(withModel(row, "gpt-b")).toEqual({ name: "review", agent: "codex", model: "gpt-b", effort: "" });
  });
});

describe("refusalText", () => {
  it("names the class when the daemon names one", () => {
    const refusal: WorkClassRefusal = { class: "review", field: "model", reason: "unknown_model", detail: "model is not in the catalog" };
    expect(refusalText(refusal)).toBe('Not saved. Work class "review": model is not in the catalog');
  });

  it("omits the class when the set as a whole is at fault", () => {
    const refusal: WorkClassRefusal = { class: null, field: "classes", reason: "too_many", detail: "at most 16 classes" };
    expect(refusalText(refusal)).toBe("Not saved. at most 16 classes");
  });
});
