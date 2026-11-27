import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { TaskAssignmentWire } from "../daemon/types";
import { AssignmentFacts } from "./AssignmentFacts";

afterEach(cleanup);

const assignment: TaskAssignmentWire = {
  profile: "high-risk",
  stage: "provisional",
  reason_codes: ["PROVISIONAL_ASSIGNMENT"],
  evidence_obligations: ["task-contract", "policy-source"],
  policy_version: "assignment-profile-policy-v1",
  policy_source: "docs/assignment-profile-policy-v1.md",
  policy_digest: `sha256:${"1".repeat(64)}`,
  contract_digest: `sha256:${"2".repeat(64)}`,
  base_commit: "a".repeat(40),
};

describe("AssignmentFacts", () => {
  it("shows the whole stored decision", () => {
    render(<dl><AssignmentFacts assignment={assignment} /></dl>);
    expect(screen.getByText(/^high-risk · provisional · reasons: PROVISIONAL_ASSIGNMENT/)).toBeTruthy();
    expect(screen.getByText("task-contract, policy-source")).toBeTruthy();
    expect(screen.getByText("assignment-profile-policy-v1")).toBeTruthy();
  });

  it("shortens each digest and keeps the full value in its title", () => {
    render(<dl><AssignmentFacts assignment={assignment} /></dl>);
    expect(screen.getByText(`sha256:${"1".repeat(12)}`).getAttribute("title")).toBe(assignment.policy_digest);
    expect(screen.getByText(`sha256:${"2".repeat(12)}`).getAttribute("title")).toBe(assignment.contract_digest);
  });
});
