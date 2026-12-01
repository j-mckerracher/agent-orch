import { describe, expect, it } from "vitest";
import { TASK_AGENT_IDS, agentDisplayName } from "./agentDisplayNames";

describe("agentDisplayName (DPES-1105)", () => {
  it("labels omp, and keeps the retired label on pi only", () => {
    expect(agentDisplayName("omp")).toBe("OMP");
    expect(agentDisplayName("codex")).toBe("Codex");
    expect(agentDisplayName("claude-code")).toBe("Claude Code");
    expect(agentDisplayName("github-copilot")).toBe("GitHub Copilot");
    expect(agentDisplayName("pi")).toBe("Pi (retired)");
  });

  it("shows an unknown id as-is rather than inventing a label", () => {
    expect(agentDisplayName("some-future-agent")).toBe("some-future-agent");
    expect(agentDisplayName("fixture:codex")).toBe("fixture:codex");
  });

  it("does not resolve inherited object keys to a label", () => {
    expect(agentDisplayName("constructor")).toBe("constructor");
    expect(agentDisplayName("__proto__")).toBe("__proto__");
    expect(agentDisplayName("toString")).toBe("toString");
  });

  it("offers only agents the daemon can run a task on to a project default", () => {
    expect(TASK_AGENT_IDS).toEqual(["omp"]);
  });
});
