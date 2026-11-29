import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { DaemonApi } from "../../../daemon/api";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { DaemonSession } from "../../../daemon/session";
import { ALL_CAPABILITIES, type Approval } from "../../../daemon/types";
import { createReviewSession, type ReviewSession } from "../../../review/reviewSession";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { decisionKey, PullRequestCreateCard } from "./PullRequestCreateCard";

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

const decided = (state: Approval["state"], commit = SHA): Approval => ({ ...pullRequestApproval(commit), state });

function run(id: string, status: string) {
  return { id, status, commit: SHA, started_at_ms: 1, finished_at_ms: 2, matches_candidate: true, details: null };
}

// A `review.evidence` answer for the approval. The daemon computes `state`, `reasons` and `action` for review actions,
// so for a pull request approval they read `stale` and null. The card uses none of them.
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
    verification: [run("run-1", "passed")],
    artifacts: [{ id: "artifact-1", kind: "log", checksum: "sha256:0123" }],
    snapshot: null,
    change_request: null,
    test_evidence: {
      run_id: "run-1",
      status: "passed",
      required: [["cargo", "test"]],
      ran: ["Passed", "Passed"],
      reason: null,
      decision: null,
      admitted: true,
      markdown: "## Tests\n- passed",
    },
    ...overrides,
  };
}

interface MountOptions {
  record?: Approval;
  approver?: boolean;
  newKey?: () => string;
  session?: ReviewSession;
}

async function mount(fake: FakeDaemon, options: MountOptions = {}) {
  const session = options.session ?? createReviewSession();
  const api = new DaemonApi(new DaemonSession(await fake.open(ALL_CAPABILITIES), { requestTimeoutMs: 1000 }));
  render(
    <PullRequestCreateCard
      api={api}
      session={session}
      approval={options.record ?? pullRequestApproval()}
      approver={options.approver ?? true}
      newKey={options.newKey ?? (() => "key-1")}
    />,
  );
  return { user: userEvent.setup(), session };
}

describe("pull request approval card (DPES-880 S6)", () => {
  it("renders the candidate, branch, checks and evidence of a pending approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    await mount(fake);

    expect(await screen.findByText(BRANCH)).toBeTruthy();
    expect(screen.getByRole("heading", { level: 1, name: "Create pull request" })).toBeTruthy();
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

  it("approve sends the approval bound to the candidate commit and records the decision in the session", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    const { user, session } = await mount(fake);

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([
      { method: "approvals.resolve", params: { approval_id: APPROVAL, decision: "approve", idempotency_key: "key-1" } },
    ]);
    expect(session.state().resolved[APPROVAL]?.state).toEqual({ state: "approved", by: { kind: "user", id: "u1" } });
  });

  it("deny sends a reject decision and shows it denied", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.stub("approvals.resolve", decided({ state: "rejected" }));
    const { user } = await mount(fake);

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

  it("a superseded approval is reported as changed, without claiming nothing was opened", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, { approval: { id: APPROVAL, state: "superseded", kind: "delivery", task_id: TASK, candidate_commit: SHA } }),
    );
    await mount(fake);

    expect(await screen.findByText(/^Changed\./)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve pull request" })).toBeNull();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("a worktree whose HEAD moved away from the commit voids a pending approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { candidate: { commit: SHA, source: "approval", workspace_head: OTHER } }));
    await mount(fake);

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Approve pull request" })).toBeNull();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("an approval moved after it was granted is reported as changed, not voided", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        approval: { id: APPROVAL, state: "approved", kind: "delivery", task_id: TASK, candidate_commit: SHA },
        candidate: { commit: SHA, source: "approval", workspace_head: OTHER },
      }),
    );
    await mount(fake);

    expect(await screen.findByText(/^Changed\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("changes requested disables approve and keeps deny", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { review_state: "changes_requested" }));
    await mount(fake);

    expect(await screen.findByText(/Changes were requested on this approval/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Approve pull request" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Deny" }).hasAttribute("disabled")).toBe(false);
  });

  it("a session that is not the approver cannot decide", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    await mount(fake, { approver: false });

    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Approve pull request" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Deny" }).hasAttribute("disabled")).toBe(true);
  });

  it("commands and evidence come only from the newest candidate run, and only when that run is the one cited", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { verification: [run("run-1", "passed"), run("run-2", "passed")] }));
    await mount(fake);

    expect(await screen.findByText("run-1: passed")).toBeTruthy();
    expect(screen.getByText("No test record for the newest candidate run.")).toBeTruthy();
    expect(screen.getByText("No evidence record for the newest candidate run.")).toBeTruthy();
  });

  it("shows a daemon-shaped verification id by name, not as an unnamed run", async () => {
    const longId = `verification-${"a".repeat(90)}`;
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        verification: [run(longId, "passed")],
        test_evidence: {
          run_id: longId,
          status: "passed",
          required: null,
          ran: ["Passed"],
          reason: null,
          decision: null,
          admitted: true,
          markdown: "",
        },
      }),
    );
    await mount(fake);

    expect(await screen.findByText(`${longId}: passed`)).toBeTruthy();
    expect(screen.getByText(new RegExp(`Run ${longId}, admitted`))).toBeTruthy();
  });

  it("a failed evidence read says so and can be tried again", async () => {
    const fake = new FakeDaemon();
    fake.failNext("review.evidence", { code: -32000, message: "evidence unavailable" });
    fake.stub("review.evidence", evidence());
    const { user } = await mount(fake);

    expect(await screen.findByText(/The evidence could not be read: evidence unavailable/)).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByRole("button", { name: "Approve pull request" })).toBeTruthy();
  });

  it("an unknown outcome keeps its key, reads the approval again, and retries with the same key", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", "hang");
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    let issued = 0;
    const { user } = await mount(fake, { newKey: () => `key-${++issued}` });

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));
    // The held request only times out after the 1s request timeout, so this wait is longer than the default.
    expect(await screen.findByText(/The outcome is unknown/, undefined, { timeout: 3000 })).toBeTruthy();

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));
    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
    const keys = fake
      .callsTo("approvals.resolve")
      .map((call) => (typeof call.params === "object" && call.params !== null && "idempotency_key" in call.params ? call.params.idempotency_key : null));
    expect(keys).toEqual(["key-1", "key-1"]);
  });

  it("a decision left unknown is settled by replaying its saved key, and the receipt is kept", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: { id: APPROVAL, state: "approved", kind: "delivery", task_id: TASK, candidate_commit: SHA } }));
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    await mount(fake, { session });

    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([
      { method: "approvals.resolve", params: { approval_id: APPROVAL, decision: "approve", idempotency_key: "saved-key" } },
    ]);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
  });

  it("an unknown outcome blocks the opposite decision until it is settled", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    const { user } = await mount(fake, { session });

    await user.click(await screen.findByRole("button", { name: "Deny" }));

    expect(await screen.findByText(/The other decision's outcome is unknown/)).toBeTruthy();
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
          { ...run("run-1", signed), details: { url: signed, token: "SENTINEL-SECRET" }, details_truncated: false },
        ],
        test_evidence: {
          run_id: "run-1",
          status: "passed",
          required: null,
          ran: ["Passed"],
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

  it("a worktree that moved at decision time voids the approval, and the saved request is not sent", async () => {
    const fake = new FakeDaemon();
    let reads = 0;
    fake.stub("review.evidence", () => {
      reads += 1;
      return reads === 1 ? evidence() : evidence(SHA, { candidate: { commit: SHA, source: "approval", workspace_head: OTHER } });
    });
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    const { user } = await mount(fake, { session });

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("a voided approval forgets an unknown outcome, so the other decision is not blocked", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(OTHER));
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    await mount(fake, { session });

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
  });

  it("a failed read on a retry keeps the unknown wording while an earlier decision is unknown", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    const { user } = await mount(fake, { session });
    const approve = await screen.findByRole("button", { name: "Approve pull request" });

    fake.failNext("review.evidence", { code: -32000, message: "evidence unavailable" });
    await user.click(approve);

    expect(await screen.findByText(/The earlier decision is still unknown/)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("a superseded approval stays changed when replaying a recorded decision returns its old receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, { approval: { id: APPROVAL, state: "superseded", kind: "delivery", task_id: TASK, candidate_commit: SHA } }),
    );
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    await mount(fake, { session });

    expect(await screen.findByText(/^Changed\./)).toBeTruthy();
    await until(() => session.state().resolved[APPROVAL] !== undefined);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(screen.queryByText(/^Approved\./)).toBeNull();
  });

  it("a replay that times out leaves a settle action, which keeps the receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, { approval: { id: APPROVAL, state: "approved", kind: "delivery", task_id: TASK, candidate_commit: SHA } }),
    );
    fake.failNext("approvals.resolve", "hang");
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = createReviewSession();
    session.keys.set(decisionKey(APPROVAL, "approve"), "saved-key");
    const { user } = await mount(fake, { session });

    expect(await screen.findByText(/not confirmed yet/, undefined, { timeout: 3000 })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Settle the earlier decision" }));

    await until(() => session.state().resolved[APPROVAL] !== undefined);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
    const keys = fake
      .callsTo("approvals.resolve")
      .map((call) => (typeof call.params === "object" && call.params !== null && "idempotency_key" in call.params ? call.params.idempotency_key : null));
    expect(keys).toEqual(["saved-key", "saved-key"]);
  });
});
