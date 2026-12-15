// In-memory fixture daemon for explicit demo mode (never selected automatically).
// It serves PLACEHOLDER DATA behind the same ReviewClient interface and mimics
// the M5-02 behaviors the screen depends on, including the daemon's refusal to
// scope a diff to a path that no longer exists in the worktree.
import demo from "../fixtures/ui/review-demo-daemon.json";
import { DaemonError } from "../daemon/errors";
import type { Approval, TaskRecord } from "../daemon/types";
import type { ReviewClient, ReviewConnection, ReviewNotice } from "./client";
import { isSafeRelativePath, parseUnifiedDiff } from "./diff";

export function createFixtureDaemonClient(scenario?: string): ReviewClient {
  const approvals = structuredClone(demo.approvals) as Approval[];
  const cloudCheck: Approval = {
    id: "fixture-cloud-check",
    action: { ...approvals[0].action, kind: { type: "candidate_check" } },
    state: { state: "requested" },
  };
  const manyFiles = scenario === "candidate-check-many-files";
  const candidateCheck = scenario === "candidate-check" || manyFiles;
  if (candidateCheck) approvals.splice(0, approvals.length, cloudCheck);
  const tasks = demo.tasks as unknown as TaskRecord[];
  const receipts = new Map<string, unknown>();
  const connection: ReviewConnection = { status: "connected", historyIncomplete: false, approver: true };

  function call(method: string, params: Record<string, unknown> = {}): unknown {
    switch (method) {
      case "tasks.list":
        return tasks;
      case "tasks.get": {
        const task = tasks.find((t) => t.contract.id === params.task_id);
        if (!task) throw new DaemonError("not-found", "task not found", -32010);
        return task;
      }
      case "approvals.list":
        return approvals.filter((a) => a.state.state === "requested");
      case "review.evidence":
        if (!candidateCheck || params.approval_id !== cloudCheck.id || params.task_id !== cloudCheck.action.task_id) {
          throw new DaemonError("not-found", "approval not found", -32010);
        }
        return {
          approval: {
            id: cloudCheck.id,
            candidate_commit: cloudCheck.action.candidate_commit,
            state: cloudCheck.state.state,
          },
          candidate_check: {
            objective: "Keep the greeting polite",
            branch: "cloud-review/fixture-run-a1",
            run_id: "fixture-run",
            base_commit: "2222222222222222222222222222222222222222",
            verification: { Commands: { commands: [["cargo", "test", "--locked"]] } },
          },
          snapshot: {
            base_commit: "2222222222222222222222222222222222222222",
            candidate_commit: cloudCheck.action.candidate_commit,
            files: manyFiles
              ? Array.from({ length: 60 }, (_, index) => `src/generated-${index}.ts`)
              : ["src/lib.rs", "docs/notes.md", "old.txt"],
            files_truncated: false,
            diff_state: manyFiles ? "too_large" : "complete",
            diff: manyFiles ? null : demo.diff,
          },
        };
      case "approvals.resolve": {
        const key = String(params.idempotency_key);
        if (receipts.has(key)) return receipts.get(key);
        const approval = approvals.find((a) => a.id === params.approval_id);
        if (!approval) throw new DaemonError("not-found", "approval not found", -32010);
        if (approval.state.state !== "requested") throw new DaemonError("conflict", "not pending", -32011);
        approval.state =
          params.decision === "approve"
            ? { state: "approved", by: { kind: "user", id: "fixture-user" } }
            : { state: "rejected" };
        const receipt = structuredClone(approval);
        receipts.set(key, receipt);
        return receipt;
      }
      case "workspaces.diff": {
        if (!tasks.some((t) => t.contract.id === params.task_id)) {
          throw new DaemonError("not-found", "task not found", -32010);
        }
        const path = params.path as string | undefined;
        if (path === undefined) {
          return { task_id: params.task_id, workspace_id: demo.workspaceId, diff: demo.diff };
        }
        const file = isSafeRelativePath(path)
          ? parseUnifiedDiff(demo.diff).find((f) => f.path === path && f.status !== "deleted")
          : undefined;
        if (!file) throw new DaemonError("invalid-params", "path is not valid", -32602);
        return { task_id: params.task_id, workspace_id: demo.workspaceId, diff: file.text };
      }
      default:
        throw new DaemonError("forbidden", "fixture daemon does not support this method", -32012);
    }
  }

  return {
    provenance: "fixture",
    async call<T>(method: string, params?: Record<string, unknown>) {
      return call(method, params) as T;
    },
    connection: () => connection,
    subscribe: (_listener: (notice: ReviewNotice) => void) => () => undefined,
  };
}
