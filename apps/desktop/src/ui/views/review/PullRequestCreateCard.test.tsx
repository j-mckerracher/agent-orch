import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { DaemonApi } from "../../../daemon/api";
import { DaemonSession } from "../../../daemon/session";
import { ALL_CAPABILITIES, type Approval } from "../../../daemon/types";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { PullRequestCreateCard } from "./PullRequestCreateCard";

const TASK = "task-1";
const APPROVAL = "approval-1";
const SHA = "a".repeat(40);
const OTHER = "b".repeat(40);
const BASE = "c".repeat(40);
const BRANCH = "cloud-review/run-1-a1";

function pullRequestApproval(commit = SHA): Approval {
  return {
    id: APPROVAL,
    action: {
      kind: { type: "delivery", kind: "PullRequestCreate" },
      parameter_digest: new Array<number>(32).fill(7),
      candidate_commit: commit,
      task_id: TASK,
    },
    state: { state: "requested" },
  };
}

// A `review.evidence` answer for the approval. The daemon computes `state` and `action` for review actions, so a pull
// request approval reads `stale` with a null action; the card does not use either.
function evidence(commit = SHA, overrides: Record<string, unknown> = {}) {
  return {
    task_id: TASK,
    project_id: "project-1",
    state: "stale",
    reasons: ["digest_mismatch"],
    review_state: "awaiting_decision",
    decision_ready: false,
    approval: { id: APPROVAL, state: "requested", kind: "delivery", task_id: TASK, candidate_commit: commit },
    action: null,
    digest_relationship: "mismatch",
    candidate: { commit, source: "approval", workspace_head: commit },
    workspace: { id: "workspace-1", branch: BRANCH, base_commit: BASE },
    verification: [
      { id: "run-1", status: "passed", commit, started_at_ms: 1, finished_at_ms: 2, matches_candidate: true, details: null, details_truncated: false },
    ],
    artifacts: [{ id: "artifact-1", kind: "log", checksum: "sha256:0123" }],
    snapshot: null,
    change_request: null,
    test_evidence: {
      run_id: "run-1",
      status: "passed",
      required: [["cargo", "test"]],
      ran: ["passed", "passed"],
      reason: null,
      decision: null,
      admitted: true,
      markdown: "## Tests\n- passed",
    },
    ...overrides,
  };
}

async function mount(fake: FakeDaemon, record: Approval = pullRequestApproval()) {
  const api = new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 }));
  render(<PullRequestCreateCard api={api} approval={record} newKey={() => "key-1"} />);
  return userEvent.setup();
}

const decided = (state: Approval["state"], commit = SHA): Approval => ({ ...pullRequestApproval(commit), state });

describe("pull request approval card (DPES-880 S6)", () => {
  it("renders the candidate, branch, checks and evidence of a pending approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    await mount(fake);

    expect(await screen.findByText(BRANCH)).toBeTruthy();
    expect(screen.getByText(SHA)).toBeTruthy();
    expect(screen.getByText("run-1: passed")).toBeTruthy();
    expect(screen.getByText("2 of 2 passed")).toBeTruthy();
    expect(screen.getByText(/Run run-1, admitted, 1 artifact\(s\)/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Approve pull request" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Deny" })).toBeTruthy();
    expect(fake.callsTo("review.evidence")).toEqual([
      { method: "review.evidence", params: { task_id: TASK, approval_id: APPROVAL } },
    ]);
  });

  it("approve sends the approval bound to the candidate commit and shows it approved", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    const user = await mount(fake);

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([
      {
        method: "approvals.resolve",
        params: { approval_id: APPROVAL, decision: "approve", idempotency_key: "key-1" },
      },
    ]);
    expect(screen.queryByRole("button", { name: "Approve pull request" })).toBeNull();
  });

  it("deny sends a reject decision and shows it denied", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.stub("approvals.resolve", decided({ state: "rejected" }));
    const user = await mount(fake);

    await user.click(await screen.findByRole("button", { name: "Deny" }));

    expect(await screen.findByText(/^Denied\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([
      { method: "approvals.resolve", params: { approval_id: APPROVAL, decision: "reject", idempotency_key: "key-1" } },
    ]);
  });

  it("a changed commit shows the approval as voided and sends no decision", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(OTHER));
    await mount(fake);

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve pull request" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Deny" })).toBeNull();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("a superseded approval shows as voided", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        approval: { id: APPROVAL, state: "superseded", kind: "delivery", task_id: TASK, candidate_commit: SHA },
      }),
    );
    await mount(fake);

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve pull request" })).toBeNull();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("renders no signed URL or secret-shaped text from the evidence", async () => {
    const signed = "https://storage.example.test/bucket/SENTINEL-SIGNED-URL";
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        workspace: { id: "workspace-1", branch: "not a branch: SENTINEL-SECRET", base_commit: BASE },
        verification: [
          {
            id: "run-1",
            status: signed,
            commit: SHA,
            started_at_ms: 1,
            finished_at_ms: 2,
            matches_candidate: true,
            details: { url: signed, token: "SENTINEL-SECRET" },
            details_truncated: false,
          },
        ],
        test_evidence: {
          run_id: "run-1",
          status: "passed",
          required: null,
          ran: ["passed"],
          reason: `fetch ${signed}`,
          decision: null,
          admitted: true,
          markdown: `## Tests\n${signed}`,
        },
        artifacts: [{ id: "artifact-1", kind: signed, checksum: "SENTINEL-SECRET" }],
      }),
    );
    await mount(fake);
    await screen.findByRole("button", { name: "Approve pull request" });

    const text = document.body.textContent ?? "";
    for (const secret of [signed, "SENTINEL-SIGNED-URL", "SENTINEL-SECRET", "storage.example.test"]) {
      expect(text).not.toContain(secret);
    }
    expect(screen.getByText("No branch is shown for this candidate.")).toBeTruthy();
  });
});
