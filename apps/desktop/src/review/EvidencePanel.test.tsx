import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { EvidencePanel } from "./EvidencePanel";
import type { ReviewEvidence, ReviewTestEvidence } from "./sources";

const evidence: ReviewEvidence = {
  provenance: "daemon",
  taskId: "task-1",
  approvalId: "approval-1",
  workspaceId: "ws-1",
  candidate: { commit: "c".repeat(40), baseCommit: "b".repeat(40) },
  action: {
    kind: "LocalReviewMerge",
    label: "Create a local review ref",
    target: "refs/heads/review/task-1",
    parameters: {},
    digestHex: "ab".repeat(32),
  },
  verification: {
    runId: "run-1",
    commit: "c".repeat(40),
    outcome: "passed",
    summary: 'Verification run run-1 reported "passed".',
    checks: [],
    escalation: null,
  },
};

function renderWith(testEvidence: ReviewTestEvidence) {
  return render(
    <EvidencePanel evidence={{ state: "available", evidence: { ...evidence, testEvidence } }} loading={false} />,
  );
}

describe("EvidencePanel zero-test evidence", () => {
  it("shows an admitted docs-only run as no tests ran, never as a pass, with its PR-body section", () => {
    renderWith({
      runId: "run-1",
      ran: [],
      admitted: true,
      reason: "tests not required",
      markdown: "## Verification\n\n- Required: none\n- Reason: tests not required\n",
    });
    expect(screen.getByText("No tests ran: tests are not required for this docs-only task.")).toBeTruthy();
    expect(screen.queryByText(/^passed:/)).toBeNull();
    expect(screen.getByText(/- Reason: tests not required/)).toBeTruthy();
  });

  it("refuses zero-run evidence that no admitted decision covers", () => {
    renderWith({ runId: "run-1", ran: [], admitted: false, reason: "full command set", markdown: "- Delivery: refused\n" });
    expect(screen.getByText("No tests ran, and no admitted decision allows delivery without them.")).toBeTruthy();
  });

  it("keeps a failed run failed when it executed no command", () => {
    const failed = {
      ...evidence,
      verification: { ...evidence.verification, outcome: "failed" as const, summary: "protected path changed" },
    };
    render(
      <EvidencePanel
        evidence={{
          state: "available",
          evidence: {
            ...failed,
            testEvidence: { runId: "run-1", ran: [], admitted: false, reason: "full command set", markdown: "- Delivery: refused\n" },
          },
        }}
        loading={false}
      />,
    );
    expect(screen.getByText("failed: protected path changed")).toBeTruthy();
    expect(screen.queryByText(/No tests ran/)).toBeNull();
  });
});
