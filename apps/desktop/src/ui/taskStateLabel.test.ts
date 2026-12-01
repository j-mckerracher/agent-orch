import { describe, expect, it } from "vitest";
import { taskStateLabel } from "./format";

describe("taskStateLabel", () => {
  it("names the pull request a waiting task waits for by its number", () => {
    expect(taskStateLabel("Waiting", { kind: "pull_request", number: 7 })).toBe("Waiting on PR #7");
  });

  it("names the pull request without a number until MCAO has adopted it", () => {
    expect(taskStateLabel("Waiting", { kind: "pull_request", number: null })).toBe("Waiting on its pull request");
  });

  it("keeps the reply wording for a waiting task that names no pull request", () => {
    expect(taskStateLabel("Waiting", null)).toBe("Waiting for a reply");
    expect(taskStateLabel("Waiting")).toBe("Waiting for a reply");
  });

  it("leaves every other state as its own label", () => {
    expect(taskStateLabel("Running", { kind: "pull_request", number: 7 })).toBe("Running");
    expect(taskStateLabel("Cancelled", null)).toBe("Canceled");
  });
});
