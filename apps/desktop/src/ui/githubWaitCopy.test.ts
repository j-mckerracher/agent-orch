import { describe, expect, it } from "vitest";
import { deliveryCheckLine, githubWaitLine } from "./githubWaitCopy";

describe("GitHub wait and pushed-commit copy (DPES-1292)", () => {
  it("names GitHub for each wait code the daemon sends", () => {
    expect(githubWaitLine("github_not_connected")).toMatch(/Connect your GitHub account/);
    expect(githubWaitLine("github_authorization_expired")).toMatch(/has expired/);
  });

  it("says a wait code it does not recognise is unrecognised, and never reads as a known cause", () => {
    const line = githubWaitLine("a_future_code");
    expect(line).toMatch(/does not recognise/);
    expect(line).not.toMatch(/expired|Connect your GitHub account/);
  });

  it("words each delivery state, and reads an unknown state as unchecked, never as verified", () => {
    expect(deliveryCheckLine("verified")).toBe("Pushed commit verified on origin.");
    expect(deliveryCheckLine("not_found")).toBe("Pushed commit not found on origin.");
    const unknown = deliveryCheckLine("mystery");
    expect(unknown).toMatch(/could not be checked/);
    expect(unknown).not.toMatch(/verified/);
  });
});
