import { describe, expect, it } from "vitest";
import { emptySubmitDraft, type SubmitDraft } from "./drafts";
import { TASK_STATES, assignmentText, canArchive, canCancel, decisionCountText, evidenceText, forceStopMessage, matchesFilter, pendingDecisionCount, pendingProposals, shortDigest, taskBucket } from "./format";
import { RouterStore, formatRoute, parseRoute, type Route } from "./router";
import { buildSubmission } from "./submission";
import { NO_HELD } from "../sources/surfaces/holds";
import { mkApproval, mkTask } from "../test/fakeDaemon";
import type { ForceStopOutcome, TaskAssignmentWire } from "../daemon/types";

const draft = (patch: Partial<SubmitDraft> = {}): SubmitDraft => ({
  ...emptySubmitDraft(),
  objective: "  Fix it  ",
  agent: " codex ",
  ...patch,
});

describe("buildSubmission", () => {
  it("trims, applies defaults and builds a contract without an id", () => {
    const result = buildSubmission("/repo", draft());
    expect(result).toEqual({
      ok: true,
      submission: {
        project_id: "/repo",
        parent_id: null,
        objective: "Fix it",
        kind: "Implement",
        profile: "standard",
        agent: "codex",
        dependencies: [],
        autonomy: "ApprovalRequired",
        max_retries: 1,
        max_repairs: 1,
      },
    });
  });

  it("requires an objective but leaves a blank agent for saved dispatch defaults", () => {
    const result = buildSubmission("/repo", draft({ objective: " ", agent: "" }));
    expect(result.ok).toBe(false);
    expect(!result.ok && result.errors).toEqual(["Objective is required."]);
  });

  it("splits verification commands on whitespace, one argv per line", () => {
    const result = buildSubmission("/repo", draft({ verification: "Commands", commands: "cargo test\n\n npm  run build " }));
    expect(result.ok && result.submission.verification).toEqual({
      Commands: { commands: [["cargo", "test"], ["npm", "run", "build"]] },
    });
  });

  it("rejects Commands with no command", () => {
    expect(buildSubmission("/repo", draft({ verification: "Commands", commands: "  \n" })).ok).toBe(false);
  });

  it("accepts the daemon's cap of 10 retries and repairs and no more", () => {
    expect(buildSubmission("/repo", draft({ maxRetries: "10", maxRepairs: "10" })).ok).toBe(true);
    expect(buildSubmission("/repo", draft({ maxRetries: "11" })).ok).toBe(false);
  });

  it("rejects bad limits, duplicate dependencies and placeholder ids", () => {
    for (const patch of [
      { maxRetries: "-1" },
      { maxRepairs: "1.5" },
      { maxRetries: "" },
      { maxRepairs: "11" },
      { maxRetries: "101" },
      { dependencies: "a, a" },
      { dependencies: "fixture:task-queued" },
      { parentId: "fixture:task-queued" },
    ]) {
      expect(buildSubmission("/repo", draft(patch)).ok, JSON.stringify(patch)).toBe(false);
    }
  });

  it("accepts comma or space separated dependencies and a parent", () => {
    const result = buildSubmission("/repo", draft({ dependencies: "a, b  c", parentId: " p " }));
    expect(result.ok && result.submission.dependencies).toEqual(["a", "b", "c"]);
    expect(result.ok && result.submission.parent_id).toBe("p");
  });
});

describe("router", () => {
  const routes: Route[] = [
    { name: "projects" },
    { name: "project", projectId: "/a b/repo" },
    { name: "tasks", projectId: "/repo", filter: "done" },
    { name: "task", projectId: "/repo", taskId: "task-1" },
    { name: "fixture-task", projectId: "/repo", id: "fixture:task-queued" },
    { name: "global", view: "review", taskId: "task-1" },
    { name: "global", view: "review", projectId: "/repo" },
  ];

  it.each(routes)("round-trips %j through the hash", (route) => {
    expect(parseRoute(formatRoute(route))).toEqual(route);
  });

  it("falls back to the workspace for an empty or unknown hash", () => {
    expect(parseRoute("#/nonsense")).toEqual({ name: "global", view: "workspace" });
    expect(parseRoute("")).toEqual({ name: "global", view: "workspace" });
  });

  it("falls back to the project list for a malformed percent-escape instead of throwing", () => {
    expect(parseRoute("#/project/%E0%A4%A")).toEqual({ name: "projects" });
    expect(parseRoute("#/project/%E0%A4%A/tasks/all")).toEqual({ name: "projects" });
  });

  it("navigation only changes local state", () => {
    const router = new RouterStore();
    let notified = 0;
    router.subscribe(() => notified++);
    router.navigate({ name: "project", projectId: "/repo" });
    expect(router.getSnapshot()).toEqual({ name: "project", projectId: "/repo" });
    expect(notified).toBe(1);
  });
});

describe("matchesFilter", () => {
  const dep = mkTask("dep", "/r", { state: "Running" });
  const done = mkTask("done", "/r", { state: "Succeeded" });
  const blocked = mkTask("blocked", "/r", { contract: { dependencies: ["dep"] } });
  const unblocked = mkTask("ok", "/r", { contract: { dependencies: ["done"] } });
  const unknownDep = mkTask("unk", "/r", { contract: { dependencies: ["missing"] } });
  const all = [dep, done, blocked, unblocked, unknownDep];
  const approvals = [mkApproval("a1", "ok"), mkApproval("a2", "done", "approved")];
  const ids = (filter: Parameters<typeof matchesFilter>[1]) =>
    all.filter((t) => matchesFilter(t, filter, all, approvals)).map((t) => t.contract.id);

  it("applies the documented local semantics", () => {
    expect(ids("queued")).toEqual(["blocked", "ok", "unk"]);
    expect(ids("running")).toEqual(["dep"]);
    expect(ids("terminal")).toEqual(["done"]);
    expect(ids("blocked")).toEqual(["blocked", "unk"]);
    expect(ids("review")).toEqual(["ok"]);
    expect(ids("state:Succeeded")).toEqual(["done"]);
    expect(ids("all")).toHaveLength(5);
  });
});

describe("taskBucket", () => {
  const approvals = [mkApproval("a1", "review-me"), mkApproval("a2", "done-one", "approved")];
  it("splits tasks into Open, Awaiting review and Done with no overlap", () => {
    const bucket = (id: string, state: Parameters<typeof mkTask>[2] extends infer O ? O : never) =>
      taskBucket(mkTask(id, "/r", state), approvals);
    expect(bucket("run", { state: "Running" })).toBe("open");
    expect(bucket("wait", { state: "Waiting" })).toBe("open");
    expect(bucket("review-me", { state: "Running" })).toBe("review");
    expect(bucket("done-one", { state: "Succeeded" })).toBe("done");
    expect(bucket("failed", { state: "Failed" })).toBe("done");
  });
});

describe("canCancel", () => {
  it("allows cancel only in the states the daemon accepts it from", () => {
    expect(TASK_STATES.filter(canCancel)).toEqual(["Created", "Queued", "Running", "Waiting", "Verifying"]);
  });
});

describe("canArchive", () => {
  it("allows archive only for finished tasks", () => {
    expect(TASK_STATES.filter(canArchive)).toEqual(["Succeeded", "VerificationFailed", "Failed", "Cancelled"]);
  });
});

describe("pendingDecisionCount", () => {
  const approvals = [mkApproval("a1", "t1"), mkApproval("a2", "t2", "approved"), mkApproval("a3", "t3")];
  const proposals = [{ state: "pending" }, { state: "executed" }, { state: "pending" }, { state: "failed" }, { state: "rejected" }];

  it("adds_pending_approvals_to_pending_proposed_actions_and_leaves_decided_ones_out", () => {
    expect(pendingProposals(proposals)).toHaveLength(2);
    expect(pendingDecisionCount(approvals, proposals)).toBe(4);
  });

  it("counts_each_list_alone_and_zero_for_two_empty_lists", () => {
    expect(pendingDecisionCount(approvals, [])).toBe(2);
    expect(pendingDecisionCount([], proposals)).toBe(2);
    expect(pendingDecisionCount([], [])).toBe(0);
  });

  it("a_held_approval_is_not_counted_in_the_decision_count", () => {
    const held = { tasks: new Set(["t1"]), proposals: new Set<string>() };
    expect(pendingDecisionCount(approvals, [], held)).toBe(1);
    expect(pendingDecisionCount(approvals, [], NO_HELD)).toBe(2);
  });

  it("a_held_proposal_is_not_counted_in_the_decision_count", () => {
    const withIds = [{ id: "p1", state: "pending" }, { id: "p2", state: "pending" }, { id: "p3", state: "executed" }];
    const held = { tasks: new Set<string>(), proposals: new Set(["p1", "p3"]) };
    expect(pendingDecisionCount([], withIds, held)).toBe(1);
    expect(pendingDecisionCount(approvals, withIds, held)).toBe(3);
  });

  it("decision_count_text_is_the_bare_number_and_gets_a_plus_only_when_more_are_waiting", () => {
    expect(decisionCountText(3, false)).toBe("3");
    expect(decisionCountText(0, false)).toBe("0");
    expect(decisionCountText(101, true)).toBe("101+");
  });
});

describe("assignmentText", () => {
  const assignment = (base_commit: string | null): TaskAssignmentWire => ({
    profile: "standard",
    stage: "provisional",
    reason_codes: [],
    evidence_obligations: [],
    policy_version: "assignment-profile-policy-v1",
    policy_source: "docs/assignment-profile-policy-v1.md",
    policy_digest: "sha256:0",
    contract_digest: "sha256:0",
    base_commit,
  });

  it("shortens the base commit to 12 characters", () => {
    expect(assignmentText(assignment("0123456789abcdef0123"))).toBe("standard · provisional · reasons: none · base 0123456789ab");
  });

  it("shows an in-place task as having no base", () => {
    expect(assignmentText(assignment(null))).toBe("standard · provisional · reasons: none · in place, no base");
  });
});

describe("evidenceText and shortDigest", () => {
  const assignment = (evidence_obligations: string[]): TaskAssignmentWire => ({
    profile: "standard",
    stage: "provisional",
    reason_codes: [],
    evidence_obligations,
    policy_version: "assignment-profile-policy-v1",
    policy_source: "docs/assignment-profile-policy-v1.md",
    policy_digest: "sha256:0",
    contract_digest: "sha256:0",
    base_commit: null,
  });

  it("lists the obliged evidence kinds", () => {
    expect(evidenceText(assignment(["task-contract", "policy-source"]))).toBe("task-contract, policy-source");
  });

  it("says none when no evidence is obliged", () => {
    expect(evidenceText(assignment([]))).toBe("none");
  });

  it("keeps the algorithm and the first 12 hex characters of a digest", () => {
    expect(shortDigest(`sha256:${"ab".repeat(32)}`)).toBe("sha256:abababababab");
  });

  it("leaves a value without an algorithm prefix whole", () => {
    expect(shortDigest("abcdef")).toBe("abcdef");
  });
});

describe("forceStopMessage", () => {
  const unconfirmed: ForceStopOutcome[] = (
    ["identity_unverifiable", "kill_survivors", "owner_not_live", "cloud_stop_pending", "cloud_unreachable"] as const
  ).map((reason) => ({ proof: "unconfirmed", reason }));

  it.each(unconfirmed.map((outcome) => [outcome.proof === "unconfirmed" ? outcome.reason : "", outcome] as const))(
    "never claims the task stopped when %s",
    (_reason, outcome) => {
      const text = forceStopMessage(outcome, "Running");
      expect(text).toMatch(/not confirmed/);
      expect(text).not.toMatch(/stopped/i);
      expect(text).toContain("The task is Running.");
    },
  );

  it("shows the observed cloud status", () => {
    expect(forceStopMessage({ proof: "unconfirmed", reason: "cloud_stop_pending", detail: "cancel_requested" }, "Running")).toContain(
      "The service reports: cancel_requested.",
    );
  });

  it("does not mistake an unavailable cancellation owner for an absent agent", () => {
    const text = forceStopMessage({ proof: "unconfirmed", reason: "owner_not_live" }, "Running");
    expect(text).toContain("cancellation owner");
    expect(text).not.toContain("Nothing is running");
  });

  it("says the service confirmed the run cancelled", () => {
    expect(forceStopMessage({ proof: "cloud_cancelled" }, "Cancelled")).toMatch(/^The cloud service confirmed the run cancelled\./);
  });

  it("reports local termination as unconfirmed even when the task state is Canceled", () => {
    const text = forceStopMessage({ proof: "unconfirmed", reason: "local_stop_unverified" }, "Cancelled");
    expect(text).toContain("Some may still be running.");
    expect(text).toContain("The task is Canceled.");
  });
});
