import { describe, expect, it } from "vitest";
import { emptySubmitDraft } from "./drafts";
import { buildSubmission } from "./submission";

describe("buildSubmission permission", () => {
  it("sends the chosen level, and leaves it out when the daemon cannot take one", () => {
    const draft = { ...emptySubmitDraft(), objective: "Implement the task" };
    const chosen = buildSubmission("/repo", draft, "auto");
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
    expect(result).toEqual({ ok: false, errors: ["Agent must be codex, claude-code or github-copilot."] });
  });
});
