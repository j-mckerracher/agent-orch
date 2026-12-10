import { renderHook, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import type { Approval } from "../../../daemon/types";
import { createReviewSession } from "../../../review/reviewSession";
import { makeClient } from "../../../review/testing";
import { decisionKey } from "./PullRequestCreateCard";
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
  it("lists an unsettled approval whose decision still holds its key, and reports when a read is done", async () => {
    const session = createReviewSession();
    session.update((state) => ({ ...state, unsettled: { [approval.id]: approval } }));
    session.keys.set(decisionKey(approval.id, "approve"), "saved-key");
    const client = makeClient({ "approvals.list": () => [] });
    const { result } = renderHook(() => useApprovalQueue(client, session, "key"));

    await waitFor(() => expect(result.current.queue.status).toBe("ready"));
    expect(result.current.reading).toBe(false);
    expect(result.current.resolved.map((item) => item.id)).toEqual([approval.id]);
  });

  it("leaves an observed decision with no key to its task route, and does not list it", async () => {
    const session = createReviewSession();
    session.update((state) => ({ ...state, unsettled: { [approval.id]: approval } }));
    const client = makeClient({ "approvals.list": () => [] });
    const { result } = renderHook(() => useApprovalQueue(client, session, "key"));

    await waitFor(() => expect(result.current.queue.status).toBe("ready"));
    expect(result.current.resolved).toEqual([]);
  });

  it("shows the list this session read before, while a revisited screen's first read is pending", async () => {
    const session = createReviewSession();
    const listing = makeClient({ "approvals.list": () => [approval] });
    const first = renderHook(() => useApprovalQueue(listing, session, "key"));
    await waitFor(() => expect(first.result.current.queue.status).toBe("ready"));
    first.unmount();
    const pending = makeClient({ "approvals.list": () => new Promise(() => undefined) });
    const { result } = renderHook(() => useApprovalQueue(pending, session, "key"));
    expect(result.current.queue).toMatchObject({ status: "ready", candidates: [approval], other: [] });
  });

  it("drops the kept list once a read fails, so a revisit shows loading instead", async () => {
    const session = createReviewSession();
    const listing = makeClient({ "approvals.list": () => [approval] });
    const first = renderHook(() => useApprovalQueue(listing, session, "key"));
    await waitFor(() => expect(first.result.current.queue.status).toBe("ready"));
    first.unmount();
    const failing = makeClient({
      "approvals.list": () => {
        throw new Error("kaput");
      },
    });
    const failed = renderHook(() => useApprovalQueue(failing, session, "key"));
    await waitFor(() => expect(failed.result.current.queue.status).toBe("error"));
    failed.unmount();
    const pending = makeClient({ "approvals.list": () => new Promise(() => undefined) });
    const { result } = renderHook(() => useApprovalQueue(pending, session, "key"));
    expect(result.current.queue.status).toBe("loading");
  });
});
