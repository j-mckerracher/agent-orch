import { render, screen, waitFor } from "@testing-library/react";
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

/** The approval as the daemon answers it inside `review.evidence`. */
function approvalAs(state: string, commit = SHA) {
  return { id: APPROVAL, state, kind: "delivery", task_id: TASK, candidate_commit: commit };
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
    approval: approvalAs("requested", commit),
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

/** A session in which an earlier decision on the approval was left unknown: its key and its approval are held. */
function unknownSession(decision: "approve" | "reject", key: string): ReviewSession {
  const session = createReviewSession();
  session.keys.set(decisionKey(APPROVAL, decision), key);
  session.update((state) => ({ ...state, unsettled: { [APPROVAL]: pullRequestApproval() } }));
  return session;
}

/** The idempotency keys the daemon was sent for `approvals.resolve`, in order. */
function keysOf(fake: FakeDaemon): unknown[] {
  return fake
    .callsTo("approvals.resolve")
    .map((call) =>
      typeof call.params === "object" && call.params !== null && "idempotency_key" in call.params
        ? call.params.idempotency_key
        : null,
    );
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
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("superseded") }));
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
      evidence(SHA, { approval: approvalAs("approved"), candidate: { commit: SHA, source: "approval", workspace_head: OTHER } }),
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
    expect(screen.getByText("The test record for the newest candidate run is not available here.")).toBeTruthy();
    expect(screen.getByText("No evidence record is shown for the newest candidate run.")).toBeTruthy();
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

  it("docs-only evidence says no tests were required", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        verification: [run("run-1", "not_run")],
        test_evidence: { run_id: "run-1", status: "not_run", required: null, ran: [], reason: "tests not required", decision: null, admitted: true, markdown: "" },
      }),
    );
    await mount(fake);

    expect(await screen.findByText("No tests ran: tests are not required for this docs-only task.")).toBeTruthy();
  });

  it("a run that ran no command and is not admitted says no admitted decision allows delivery", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        verification: [run("run-1", "not_run")],
        test_evidence: { run_id: "run-1", status: "not_run", required: null, ran: [], reason: null, decision: null, admitted: false, markdown: "" },
      }),
    );
    await mount(fake);

    expect(await screen.findByText("No tests ran, and no admitted decision allows delivery without them.")).toBeTruthy();
  });

  it("a legacy passed run that ran no command is labelled not_run", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { verification: [{ ...run("run-1", "passed"), details: { commands: [] } }] }));
    await mount(fake);

    expect(await screen.findByText("run-1: not_run")).toBeTruthy();
  });

  it("a newest run that did not pass says its test record is not shown", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { verification: [run("run-1", "passed"), run("run-2", "failed")] }));
    await mount(fake);

    expect(await screen.findByText("The newest candidate run did not pass, so its test record is not shown.")).toBeTruthy();
  });

  it("the phase is not announced before the evidence loads", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    fake.delayNext("review.evidence", 300);
    await mount(fake, { record: decided({ state: "approved", by: { kind: "user", id: "u1" } }) });

    expect(await screen.findByText("Loading the evidence.")).toBeTruthy();
    expect(screen.queryByText(/^Approved\./)).toBeNull();
    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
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

  it("Try again is pending while the evidence is read again, and the failure stays until the read answers", async () => {
    const fake = new FakeDaemon();
    fake.failNext("review.evidence", { code: -32000, message: "evidence unavailable" });
    fake.stub("review.evidence", evidence());
    const { user } = await mount(fake);

    await screen.findByText(/The evidence could not be read: evidence unavailable/);
    fake.delayNext("review.evidence", 300);
    const retry = screen.getByRole("button", { name: "Try again" });
    await user.click(retry);

    expect(retry).toHaveAttribute("aria-busy", "true");
    expect(screen.getByText(/The evidence could not be read: evidence unavailable/)).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Approve pull request" })).toBeTruthy();
  });

  it("Check again is pending while it reads the approval, then says it checked the approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    const { user } = await mount(fake, { session: unknownSession("approve", "saved-key") });

    const check = await screen.findByRole("button", { name: "Check again" });
    fake.delayNext("review.evidence", 300);
    await user.click(check);

    expect(check).toHaveAttribute("aria-busy", "true");
    expect(await screen.findByText("Checked the approval with the daemon.")).toBeTruthy();
    expect(check).not.toHaveAttribute("aria-busy");
  });

  it("Settle the earlier decision is pending while it replays the decision, then says it is confirmed", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    fake.failNext("approvals.resolve", "hang");
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    const { user } = await mount(fake, { session: unknownSession("approve", "saved-key") });

    expect(await screen.findByText(/not confirmed yet/, undefined, { timeout: 3000 })).toBeTruthy();
    const settle = screen.getByRole("button", { name: "Settle the earlier decision" });
    fake.delayNext("approvals.resolve", 300);
    await user.click(settle);

    expect(settle).toHaveAttribute("aria-busy", "true");
    expect(await screen.findByText("The earlier decision is confirmed.")).toBeTruthy();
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
    expect(keysOf(fake)).toEqual(["key-1", "key-1"]);
  });

  it("a failed read on a retry keeps the unknown wording while an earlier decision is unknown", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    const { user } = await mount(fake, { session: unknownSession("approve", "saved-key") });
    const approve = await screen.findByRole("button", { name: "Approve pull request" });

    fake.failNext("review.evidence", { code: -32000, message: "evidence unavailable" });
    await user.click(approve);

    expect(await screen.findByText(/An earlier decision is still unknown/)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("an unknown approve does not block a deny: the deny reads the approval, then the daemon decides", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.stub("approvals.resolve", decided({ state: "rejected" }));
    const { user, session } = await mount(fake, { session: unknownSession("approve", "saved-key") });

    await user.click(await screen.findByRole("button", { name: "Deny" }));

    expect(await screen.findByText(/^Denied\./)).toBeTruthy();
    expect(keysOf(fake)).toEqual(["key-1"]);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
  });

  it("a moved worktree keeps an unknown outcome unknown, and never replays approve", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { candidate: { commit: SHA, source: "approval", workspace_head: OTHER } }));
    const { session } = await mount(fake, { session: unknownSession("approve", "saved-key") });

    expect(await screen.findByText(/The outcome of an earlier decision is unknown/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Approve pull request" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Check again" })).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(true);
  });

  it("a worktree that moved at decision time voids the approval, and nothing is sent", async () => {
    const fake = new FakeDaemon();
    let reads = 0;
    fake.stub("review.evidence", () => {
      reads += 1;
      return reads === 1
        ? evidence()
        : evidence(SHA, { candidate: { commit: SHA, source: "approval", workspace_head: OTHER } });
    });
    const { user } = await mount(fake);

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(screen.queryByText(/can no longer be approved for this commit/)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
  });

  it("a removed approval releases its unknown outcome", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: null }));
    const { session } = await mount(fake, { session: unknownSession("approve", "saved-key") });

    expect(await screen.findByText(/^Voided\./)).toBeTruthy();
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
    expect(session.state().unsettled[APPROVAL]).toBeUndefined();
  });

  it("changes requested clears only the saved approve key", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { review_state: "changes_requested" }));
    const session = unknownSession("approve", "approve-key");
    session.keys.set(decisionKey(APPROVAL, "reject"), "reject-key");
    await mount(fake, { session });

    expect(await screen.findByText(/Changes were requested on this approval/)).toBeTruthy();
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
    expect(session.keys.has(decisionKey(APPROVAL, "reject"))).toBe(true);
    expect(screen.getByRole("button", { name: "Deny" }).hasAttribute("disabled")).toBe(false);
  });

  it("a decided approval settles an unknown outcome by replaying its saved key, and keeps the receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = unknownSession("approve", "saved-key");
    await mount(fake, { session });

    await until(() => session.state().resolved[APPROVAL] !== undefined);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(keysOf(fake)).toEqual(["saved-key"]);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
  });

  it("a superseded approval stays changed when replaying a recorded decision returns its old receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("superseded") }));
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = unknownSession("approve", "saved-key");
    await mount(fake, { session });

    expect(await screen.findByText(/^Changed\./)).toBeTruthy();
    await until(() => session.state().resolved[APPROVAL] !== undefined);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(screen.queryByText(/^Approved\./)).toBeNull();
  });

  it("a replay that times out leaves a settle action, which keeps the receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    fake.failNext("approvals.resolve", "hang");
    const receipt = decided({ state: "approved", by: { kind: "user", id: "u1" } });
    fake.stub("approvals.resolve", receipt);
    const session = unknownSession("approve", "saved-key");
    const { user } = await mount(fake, { session });

    expect(await screen.findByText(/not confirmed yet/, undefined, { timeout: 3000 })).toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Settle the earlier decision" }));

    await until(() => session.state().resolved[APPROVAL] !== undefined);
    expect(session.state().resolved[APPROVAL]).toEqual(receipt);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(false);
    expect(keysOf(fake)).toEqual(["saved-key", "saved-key"]);
  });

  it("a replay refused as a conflict releases its key", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    fake.failNext("approvals.resolve", { code: -32011, message: "already decided" });
    const session = unknownSession("approve", "saved-key");
    await mount(fake, { session });

    await until(() => !session.keys.has(decisionKey(APPROVAL, "approve")));
    expect(await screen.findByText(/^Approved\./)).toBeTruthy();
    expect(screen.queryByText(/not confirmed yet/)).toBeNull();
    // The approval is still decided on the daemon, so it stays listed until its receipt is stored.
    expect(session.state().unsettled[APPROVAL]).toBeDefined();
  });

  it("a session that is not the approver keeps a saved key, and replays nothing", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    const session = unknownSession("approve", "saved-key");
    await mount(fake, { session, approver: false });

    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeTruthy();
    expect(fake.callsTo("approvals.resolve")).toEqual([]);
    expect(session.keys.has(decisionKey(APPROVAL, "approve"))).toBe(true);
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

  it("a null command status is not counted as passed, and does not stop the card", async () => {
    const fake = new FakeDaemon();
    fake.stub(
      "review.evidence",
      evidence(SHA, {
        test_evidence: { run_id: "run-1", status: "passed", required: null, ran: [null, "Passed"], reason: null, decision: null, admitted: true, markdown: "" },
      }),
    );
    await mount(fake);

    expect(await screen.findByText("1 of 2 passed")).toBeTruthy();
  });

  it("a decision in flight says it is being sent, and hides the recovery controls", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", "hang");
    fake.stub("approvals.resolve", decided({ state: "approved", by: { kind: "user", id: "u1" } }));
    const { user } = await mount(fake);

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText("Sending your decision. The outcome is shown when the daemon answers.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Check again" })).toBeNull();
  });

  it("a decided approval observed without a receipt shows its outcome, with nothing to settle", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("rejected") }));
    const session = createReviewSession();
    session.update((state) => ({ ...state, unsettled: { [APPROVAL]: decided({ state: "rejected" }) } }));
    await mount(fake, { session });

    expect(await screen.findByText(/^Denied\./)).toBeTruthy();
    expect(session.keys.size).toBe(0);
    expect(screen.queryByRole("button", { name: "Settle the earlier decision" })).toBeNull();
  });

  it("a decision refused as forbidden before recording drops a fresh key, so nothing is shown as unknown", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", { code: -32012, message: "approver required" });
    const session = createReviewSession();
    const { user } = await mount(fake, { session });

    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));

    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeTruthy();
    expect(session.keys.size).toBe(0);
    expect(screen.queryByText(/The outcome of an earlier decision is unknown/)).toBeNull();
  });

  it("a decided approval whose receipt is already stored is not listed again as unsettled", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence(SHA, { approval: approvalAs("approved") }));
    const approval = pullRequestApproval();
    const session = createReviewSession();
    session.update((state) => ({ ...state, resolved: { [approval.id]: decided({ state: "approved", by: { kind: "user", id: "u1" } }) } }));
    await mount(fake, { session });

    await screen.findByRole("status");
    expect(session.state().unsettled[approval.id]).toBeUndefined();
  });

  it("a receipt that overtakes a card's first evidence read starts a fresh read, so the card is not left loading", async () => {
    const fake = new FakeDaemon();
    const session = createReviewSession();
    const approval = pullRequestApproval();
    let reads = 0;
    fake.stub("review.evidence", () => {
      reads += 1;
      // The receipt lands while the first read is in flight, so its reply is stale.
      if (reads === 1) {
        session.update((state) => ({ ...state, resolved: { [approval.id]: decided({ state: "approved", by: { kind: "user", id: "u1" } }) } }));
      }
      return evidence(SHA, { approval: approvalAs("approved") });
    });
    await mount(fake, { session });

    await screen.findByRole("status");
    expect(fake.callsTo("review.evidence")).toHaveLength(2);
  });

  it("while Approve sends, it keeps keyboard focus and stays enabled, and Deny is disabled", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", "hang");
    const { user } = await mount(fake);
    const approve = await screen.findByRole("button", { name: "Approve pull request" });

    approve.focus();
    await user.keyboard("{Enter}");

    expect(await screen.findByText("Sending your decision. The outcome is shown when the daemon answers.")).toBeTruthy();
    expect(document.activeElement).toBe(approve);
    expect(approve.hasAttribute("disabled")).toBe(false);
    expect(screen.getByRole("button", { name: "Deny" }).hasAttribute("disabled")).toBe(true);
  });

  it("Approve keeps keyboard focus when its request is refused", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", { code: -32012, message: "approver required" });
    const { user } = await mount(fake);
    const approve = await screen.findByRole("button", { name: "Approve pull request" });

    approve.focus();
    await user.keyboard("{Enter}");

    expect(await screen.findByText(APPROVER_REQUIRED_NOTICE)).toBeTruthy();
    expect(document.activeElement).toBe(approve);
  });

  it("another mount of the card disables both decisions while a send holds the approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", evidence());
    fake.failNext("approvals.resolve", "hang");
    const session = createReviewSession();
    const { user } = await mount(fake, { session });
    await user.click(await screen.findByRole("button", { name: "Approve pull request" }));
    expect(await screen.findByText("Sending your decision. The outcome is shown when the daemon answers.")).toBeTruthy();

    await mount(fake, { session });
    await waitFor(() => expect(screen.getAllByRole("button", { name: "Approve pull request" })).toHaveLength(2));
    const [, otherApprove] = screen.getAllByRole("button", { name: "Approve pull request" });
    const [, otherDeny] = screen.getAllByRole("button", { name: "Deny" });
    expect(otherApprove.hasAttribute("disabled")).toBe(true);
    expect(otherDeny.hasAttribute("disabled")).toBe(true);
  });
});
