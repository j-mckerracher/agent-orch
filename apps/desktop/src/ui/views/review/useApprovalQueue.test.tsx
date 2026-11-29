import { renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Approval } from "../../../daemon/types";
import { createReviewSession } from "../../../review/reviewSession";
import { makeClient } from "../../../review/testing";
import { useApprovalQueue } from "./useApprovalQueue";

const approval: Approval = {
  id: "approval-pr",
  action: {
    kind: { type: "delivery", kind: "PullRequestCreate" },
    parameter_digest: new Array<number>(32).fill(7),
    candidate_commit: "a".repeat(40),
    task_id: "task-1",
  },
  state: { state: "requested" },
};

describe("useApprovalQueue", () => {
  it("lists an unsettled approval beside the resolved ones, and reports when a read is done", async () => {
    const session = createReviewSession();
    session.update((state) => ({ ...state, unsettled: { [approval.id]: approval } }));
    const client = makeClient({ "approvals.list": () => [] });
    const { result } = renderHook(() => useApprovalQueue(client, session, "key"));

    await waitFor(() => expect(result.current.queue.status).toBe("ready"));
    expect(result.current.reading).toBe(false);
    expect(result.current.resolved.map((item) => item.id)).toEqual([approval.id]);
  });
});
