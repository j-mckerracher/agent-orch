import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { Approval } from "../../../daemon/types";
import { sessionFor } from "../../../review/reviewSession";
import { createFixtureChangeRequestSource } from "../../../review/sources";
import { evidenceSource, makeClient } from "../../../review/testing";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { decisionKey } from "./PullRequestCreateCard";
import { ReviewDecisionsView } from "./ReviewDecisionsView";

afterEach(cleanup);

const TASK = "task-1";
const SHA = "a".repeat(40);

const pullRequest: Approval = {
  id: "approval-pr",
  action: {
    kind: { type: "delivery", kind: "PullRequestCreate" },
    parameter_digest: new Array<number>(32).fill(7),
    candidate_commit: SHA,
    task_id: TASK,
  },
  state: { state: "requested" },
};

// The card reads the evidence of the approval it shows: a requested approval, with no verification yet.
function reviewEvidence() {
  return {
    approval: { id: "approval-pr", state: "requested", kind: "delivery", task_id: TASK, candidate_commit: SHA },
    candidate: { commit: SHA, source: "approval", workspace_head: null },
    workspace: null,
    verification: [],
    artifacts: [],
    test_evidence: null,
  };
}

/** Renders the review view over a FakeDaemon connection with the given approval list, and opens the task on request. */
function setup(list: () => unknown) {
  const fake = new FakeDaemon();
  fake.stub("review.evidence", reviewEvidence());
  const client = makeClient({ "approvals.list": list });
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 } });
  render(
    <ServicesProvider services={services}>
      <ReviewDecisionsView
        client={client}
        evidenceSource={evidenceSource("daemon", () => ({ state: "missing", provenance: "daemon", reason: "none" }), [])}
        changeRequestSource={createFixtureChangeRequestSource()}
      />
    </ServicesProvider>,
  );
  services.connection.start();
  return {
    client,
    openTask: async () => {
      await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
      act(() => services.router.navigate({ name: "global", view: "review", taskId: TASK }));
    },
  };
}

describe("pull request approval on the review route (DPES-880 S6)", () => {
  it("shows the card above the review of the task that holds the approval", async () => {
    const { openTask } = setup(() => [pullRequest]);
    await openTask();

    expect(await screen.findByRole("region", { name: "Pull request approval" })).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Approve pull request" })).toBeTruthy();
  });

  it("keeps the card for a decision whose reply was lost, after the approval leaves the list", async () => {
    const { client, openTask } = setup(() => []);
    const session = sessionFor(client);
    session.update((state) => ({ ...state, unsettled: { [pullRequest.id]: pullRequest } }));
    session.keys.set(decisionKey(pullRequest.id, "approve"), "saved-key");
    await openTask();

    expect(await screen.findByRole("region", { name: "Pull request approval" })).toBeTruthy();
  });

  it("a failed approval list says so and offers a check again, and no card", async () => {
    const { openTask } = setup(() => {
      throw new Error("list unavailable");
    });
    await openTask();

    expect(await screen.findByText(/could not be checked/)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Check again" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Pull request approval" })).toBeNull();
  });

  it("keeps the card for an approval decided without a receipt, after the list no longer shows it", async () => {
    const decidedApproval: Approval = { ...pullRequest, state: { state: "approved", by: { kind: "user", id: "u1" } } };
    const { client, openTask } = setup(() => []);
    sessionFor(client).update((state) => ({ ...state, unsettled: { [pullRequest.id]: decidedApproval } }));
    await openTask();

    expect(await screen.findByRole("region", { name: "Pull request approval" })).toBeTruthy();
  });

  it("a failing approval list still lets the user pick the second of two unsettled approvals", async () => {
    const second: Approval = { ...pullRequest, id: "approval-pr-2", action: { ...pullRequest.action, candidate_commit: "b".repeat(40) } };
    const { client, openTask } = setup(() => {
      throw new Error("list unavailable");
    });
    sessionFor(client).update((state) => ({ ...state, unsettled: { [pullRequest.id]: pullRequest, [second.id]: second } }));
    await openTask();

    await userEvent.click(await screen.findByRole("button", { name: /Approval 2/ }));

    expect(await screen.findByText("b".repeat(40))).toBeTruthy();
    expect(screen.getByRole("button", { name: /Approval 2/ }).getAttribute("aria-pressed")).toBe("true");
  });

  it("a card on screen stays when a receipt removes its approval from the unsettled list before any list read succeeds", async () => {
    const { client, openTask } = setup(() => {
      throw new Error("list unavailable");
    });
    sessionFor(client).update((state) => ({ ...state, unsettled: { [pullRequest.id]: pullRequest } }));
    await openTask();
    expect(await screen.findByRole("region", { name: "Pull request approval" })).toBeTruthy();

    act(() => {
      sessionFor(client).update((state) => ({
        ...state,
        unsettled: {},
        resolved: { [pullRequest.id]: { ...pullRequest, state: { state: "approved", by: { kind: "user", id: "u1" } } } },
      }));
    });

    expect(screen.getByRole("region", { name: "Pull request approval" })).toBeTruthy();
  });

  it("Check again is pending while the approvals are read, and a refused check says why with Retry", async () => {
    let refusing = true;
    let hold: Promise<void> = Promise.resolve();
    const { openTask } = setup(async () => {
      await hold;
      if (refusing) throw new Error("list unavailable");
      return [];
    });
    await openTask();

    const check = await screen.findByRole("button", { name: "Check again" });
    let release: () => void = () => undefined;
    hold = new Promise<void>((resolve) => {
      release = () => resolve();
    });
    await userEvent.click(check);
    expect(check).toHaveAttribute("aria-busy", "true");
    release();

    const retry = await screen.findByRole("button", { name: "Retry" });
    const alert = retry.closest('[role="alert"]')!;
    expect(alert.textContent).toContain("list unavailable");
    refusing = false;
    await userEvent.click(retry);
    expect(await screen.findByText("Checked the pull request approvals for this task.")).toBeTruthy();
  });
});
