import { describe, expect, it } from "vitest";
import { emptySubmitDraft } from "./drafts";
import { buildSubmission } from "./submission";
import type { AssignmentProfile } from "../daemon/types";

describe("buildSubmission permission", () => {
  it("sends the chosen level, and leaves it out when the daemon cannot take one", () => {
    const draft = { ...emptySubmitDraft(), objective: "Implement the task" };
    const chosen = buildSubmission("/repo", draft, null, "auto");
    expect(chosen.ok && chosen.submission.permission).toBe("auto");
    const older = buildSubmission("/repo", draft);
    expect(older.ok && older.submission).not.toHaveProperty("permission");
  });
});

describe("buildSubmission agent identifiers", () => {
  it("omits a blank agent so the daemon resolves saved dispatch defaults", () => {
    const result = buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Use defaults" });
    expect(result.ok).toBe(true);
    if (result.ok) expect(result.submission).not.toHaveProperty("agent");
  });

  it.each([
    ["omp", "omp"],
    ["OMP", "omp"],
    ["codex", "codex"],
    ["Codex", "codex"],
    ["CLAUDE-CODE", "claude-code"],
    ["Claude Code", "claude-code"],
    ["github-copilot", "github-copilot"],
    ["GitHub Copilot", "github-copilot"],
  ])("normalizes %s to %s", (input, expected) => {
    const result = buildSubmission("/repo", {
      ...emptySubmitDraft(),
      objective: "Implement the task",
      agent: input,
    });
    expect(result.ok && result.submission.agent).toBe(expected);
  });

  it("rejects the bare copilot alias, which the daemon also refuses", () => {
    const result = buildSubmission("/repo", {
      ...emptySubmitDraft(),
      objective: "Implement the task",
      agent: "copilot",
    });
    expect(result.ok).toBe(false);
  });

  it("rejects an agent without a daemon launcher", () => {
    const result = buildSubmission("/repo", {
      ...emptySubmitDraft(),
      objective: "Implement the task",
      agent: "Pi",
    });
    expect(result).toEqual({ ok: false, errors: ["Agent must be omp, codex, claude-code or github-copilot."] });
  });
});

describe("buildSubmission policy picks", () => {
  it("leaves out delivery and verification the form left on Inherit", () => {
    const result = buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Use defaults" });
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.submission).not.toHaveProperty("delivery");
      expect(result.submission).not.toHaveProperty("verification");
    }
  });

  it("sends a delivery and a verification the user picked", () => {
    const result = buildSubmission("/repo", {
      ...emptySubmitDraft(),
      objective: "Implement the task",
      delivery: "PullRequest",
      verification: "Commands",
      commands: "cargo test --locked",
    });
    expect(result).toMatchObject({
      ok: true,
      submission: { delivery: "PullRequest", verification: { Commands: { commands: [["cargo", "test", "--locked"]] } } },
    });
  });

  it("refuses a Commands pick with no command, as before", () => {
    const result = buildSubmission("/repo", {
      ...emptySubmitDraft(),
      objective: "Implement the task",
      verification: "Commands",
      commands: "  ",
    });
    expect(result).toEqual({ ok: false, errors: ["Add at least one verification command, or choose None."] });
  });
});

describe("buildSubmission profile", () => {
  it("defaults the form to standard and sends the profile the form holds", () => {
    expect(emptySubmitDraft().profile).toBe("standard");
    const result = buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Use profile", profile: "docs-only" });
    expect(result.ok && result.submission.profile).toBe("docs-only");
  });

  it("refuses a profile the daemon does not know", () => {
    const result = buildSubmission("/repo", { ...emptySubmitDraft(), objective: "Use profile", profile: "huge" as AssignmentProfile });
    expect(result).toEqual({ ok: false, errors: ["Profile must be docs-only, small, standard or high-risk."] });
  });
});
