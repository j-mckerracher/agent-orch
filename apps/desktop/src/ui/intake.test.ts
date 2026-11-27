import { describe, expect, it } from "vitest";
import type { WorkItemWire } from "../daemon/types";
import { emptySubmitDraft } from "./drafts";
import { confirmCriterion, intakeBlock, sourceLabel } from "./intake";
import { buildSubmission } from "./submission";

const ITEM: WorkItemWire = {
  source: { kind: "text", reference: null },
  title: "Add a login page",
  ask: "Users sign in with an email and password.",
  acceptance_criteria: [
    { text: "Email is validated", drafted: false, confirmed: false },
    { text: "Failed sign-in shows an error", drafted: true, confirmed: false },
  ],
};

describe("intakeBlock", () => {
  it("lets a task without a work item through", () => {
    expect(intakeBlock(null)).toBeNull();
  });

  it("counts every criterion still unconfirmed, drafted ones included", () => {
    expect(intakeBlock(ITEM)).toBe("Confirm every acceptance criterion before submitting (2 not confirmed).");
    expect(intakeBlock(confirmCriterion(ITEM, 0, true))).toBe(
      "Confirm every acceptance criterion before submitting (1 not confirmed).",
    );
  });

  it("lets the item through once every criterion is confirmed", () => {
    expect(intakeBlock(confirmCriterion(confirmCriterion(ITEM, 0, true), 1, true))).toBeNull();
  });

  it("blocks an item with no criteria", () => {
    expect(intakeBlock({ ...ITEM, acceptance_criteria: [] })).toBe(
      "The work item has no acceptance criteria; discard it to submit without one.",
    );
  });
});

describe("confirmCriterion", () => {
  it("changes only the named criterion and leaves the draft untouched", () => {
    const next = confirmCriterion(ITEM, 1, true);
    expect(next.acceptance_criteria).toEqual([
      { text: "Email is validated", drafted: false, confirmed: false },
      { text: "Failed sign-in shows an error", drafted: true, confirmed: true },
    ]);
    expect(ITEM.acceptance_criteria[1]!.confirmed).toBe(false);
  });
});

describe("sourceLabel", () => {
  it("shows each source kind with the reference the user gave", () => {
    expect(sourceLabel(ITEM)).toBe("Pasted text");
    expect(sourceLabel({ ...ITEM, source: { kind: "jira", reference: "DPES-673" } })).toBe("Jira DPES-673");
    expect(sourceLabel({ ...ITEM, source: { kind: "github_issue", reference: "owner/repo#12" } })).toBe(
      "GitHub issue owner/repo#12",
    );
  });
});

describe("buildSubmission with a work item", () => {
  it("refuses to build a submission while a criterion is unconfirmed", () => {
    expect(buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Ship it" }, ITEM)).toEqual({
      ok: false,
      errors: ["Confirm every acceptance criterion before submitting (2 not confirmed)."],
    });
  });

  it("attaches the confirmed work item to the submission", () => {
    const confirmed = confirmCriterion(confirmCriterion(ITEM, 0, true), 1, true);
    expect(buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Ship it" }, confirmed)).toMatchObject({
      ok: true,
      submission: { work_item: confirmed },
    });
  });
});
