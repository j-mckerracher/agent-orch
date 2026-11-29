import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { Approval } from "../../../daemon/types";
import { createFixtureChangeRequestSource } from "../../../review/sources";
import { evidenceSource, makeClient } from "../../../review/testing";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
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

describe("pull request approval on the review route (DPES-880 S6)", () => {
  it("shows the card above the review of the task that holds the approval", async () => {
    const fake = new FakeDaemon();
    fake.stub("review.evidence", {
      approval: { id: "approval-pr", state: "requested", kind: "delivery", task_id: TASK, candidate_commit: SHA },
      candidate: { commit: SHA, source: "approval", workspace_head: null },
      workspace: null,
      verification: [],
      artifacts: [],
      test_evidence: null,
    });
    const client = makeClient({ "approvals.list": () => [pullRequest] });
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
    await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));

    act(() => services.router.navigate({ name: "global", view: "review", taskId: TASK }));

    expect(await screen.findByRole("region", { name: "Pull request approval" })).toBeTruthy();
    expect(await screen.findByRole("button", { name: "Approve pull request" })).toBeTruthy();
  });
});
