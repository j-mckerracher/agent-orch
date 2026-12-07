import { describe, expect, it } from "vitest";
import type { PlacementReason } from "../daemon/placement";
import {
  REASON_NOT_RECORDED,
  UNKNOWN_REASON_BODY,
  UNREPORTED_AGENT,
  cloudAgentLine,
  cloudRunningLine,
  dataBoundarySentence,
  heldDuration,
  placementReasonLine,
  reasonBody,
} from "./cloudOverflowCopy";

const reason = (overrides: Partial<PlacementReason>): PlacementReason => ({
  source: "load",
  reasonCode: "cpu_over_threshold",
  observed: 96,
  limit: 90,
  heldMs: 130_000,
  ...overrides,
});

describe("reasonBody", () => {
  it("words cpu, memory and disk as a percent over its limit", () => {
    expect(reasonBody(reason({ reasonCode: "cpu_over_threshold", observed: 96, limit: 90 }))).toBe("CPU 96% is over the 90% limit");
    expect(reasonBody(reason({ reasonCode: "memory_over_threshold", observed: 88, limit: 80 }))).toBe("memory 88% is over the 80% limit");
    expect(reasonBody(reason({ reasonCode: "disk_over_threshold", observed: 97, limit: 95 }))).toBe("disk 97% is over the 95% limit");
  });

  it("words running agents at the limit as a count", () => {
    expect(reasonBody(reason({ reasonCode: "running_agents_at_limit", observed: 4, limit: 4 }))).toBe(
      "running agents are at the limit of 4 (4 running)",
    );
  });

  it("rounds a fractional percent to the nearest whole number", () => {
    expect(reasonBody(reason({ observed: 96.4, limit: 90 }))).toBe("CPU 96% is over the 90% limit");
    expect(reasonBody(reason({ observed: 96.6, limit: 90 }))).toBe("CPU 97% is over the 90% limit");
  });

  it("degrades an unknown reason code to the generic body", () => {
    expect(reasonBody(reason({ reasonCode: "gpu_over_threshold" }))).toBe(UNKNOWN_REASON_BODY);
    expect(UNKNOWN_REASON_BODY).toBe("this machine is over its limits");
  });
});

describe("heldDuration", () => {
  it("shows whole seconds, floored, under a minute", () => {
    expect(heldDuration(0)).toBe("0s");
    expect(heldDuration(45_000)).toBe("45s");
    expect(heldDuration(59_999)).toBe("59s");
  });

  it("shows minutes with seconds always shown from a minute on, and no hours unit", () => {
    expect(heldDuration(60_000)).toBe("1m 0s");
    expect(heldDuration(130_000)).toBe("2m 10s");
    expect(heldDuration(3_599_000)).toBe("59m 59s");
    expect(heldDuration(3_600_000)).toBe("60m 0s");
  });
});

describe("placementReasonLine", () => {
  it("states a running placement with the contract example wording and the held time", () => {
    expect(placementReasonLine(reason({ observed: 96.4, limit: 90, heldMs: 130_000 }), "running")).toBe(
      "Running in the cloud because CPU 96% is over the 90% limit. Held 2m 10s.",
    );
  });

  it("states a queued placement with the queued prefix", () => {
    expect(placementReasonLine(reason({ heldMs: 45_000 }), "queued")).toBe("Queued for the cloud because CPU 96% is over the 90% limit. Held 45s.");
  });

  it("states a placement after the run ended with the placed prefix", () => {
    expect(placementReasonLine(reason({ heldMs: 45_000 }), "other")).toBe("Placed on the cloud because CPU 96% is over the 90% limit. Held 45s.");
  });

  it("uses the generic body for an unknown reason code", () => {
    expect(placementReasonLine(reason({ reasonCode: "future_code", heldMs: 45_000 }), "running")).toBe(
      "Running in the cloud because this machine is over its limits. Held 45s.",
    );
  });

  it("says the reason was not recorded, with no invented numbers, when the reason is missing", () => {
    expect(placementReasonLine(null, "running")).toBe(REASON_NOT_RECORDED);
    expect(placementReasonLine(null, "queued")).toBe("Placed on the cloud; the reason was not recorded.");
    expect(placementReasonLine(null, "other")).toBe("Placed on the cloud; the reason was not recorded.");
  });
});

describe("dataBoundarySentence", () => {
  it("names the agent and model and says what is and is not sent", () => {
    expect(dataBoundarySentence("omp", "gpt-5")).toBe(
      "Overflowed tasks run on omp (gpt-5). What is sent: the repository reference, the pushed base commit, the task's objective and identifiers, and the run settings. The requester is named only when cloud attribution is on. No file content and no secrets.",
    );
  });

  it("leaves the model out when none is named", () => {
    expect(dataBoundarySentence("claude-code", null)).toBe(
      "Overflowed tasks run on claude-code. What is sent: the repository reference, the pushed base commit, the task's objective and identifiers, and the run settings. The requester is named only when cloud attribution is on. No file content and no secrets.",
    );
  });

  it("does not invent an agent when none is named", () => {
    expect(dataBoundarySentence(null, null)).toBe(
      "Overflowed tasks run on a cloud agent the daemon did not name. What is sent: the repository reference, the pushed base commit, the task's objective and identifiers, and the run settings. The requester is named only when cloud attribution is on. No file content and no secrets.",
    );
  });
});

describe("cloudAgentLine", () => {
  it("names the agent, model and thinking", () => {
    expect(cloudAgentLine({ agent: "claude-code", model: "sonnet", thinking: "high" })).toBe("Cloud agent: claude-code, model sonnet, thinking high.");
  });

  it("leaves out a name the daemon did not send", () => {
    expect(cloudAgentLine({ agent: "omp", model: null, thinking: null })).toBe("Cloud agent: omp.");
  });

  it("says the agent is not reported when none is named", () => {
    expect(cloudAgentLine({ agent: null, model: "sonnet", thinking: "high" })).toBe(UNREPORTED_AGENT);
  });
});

describe("cloudRunningLine", () => {
  it("counts the cloud runs in words the activity panel can show", () => {
    expect(cloudRunningLine(2)).toBe("2 running in the cloud");
  });

  it("carries no cost or budget wording", () => {
    for (const text of [cloudRunningLine(1), placementReasonLine(reason({}), "queued"), dataBoundarySentence("omp", "gpt-5")]) {
      expect(text.toLowerCase()).not.toMatch(/cost|budget|\$/);
    }
  });
});
