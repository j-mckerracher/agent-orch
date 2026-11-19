import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { App } from "../App";
import { FakeDaemon, mkApproval, until } from "../test/fakeDaemon";
import { createServices } from "../ui/createServices";
import { parseRoute } from "../ui/router";
import { createReviewClient } from "./client";
import { ReviewRoute } from "./ReviewRoute";

/** Mounts the project review route on a connected client over the fake daemon (the live, non-fixture path). */
async function mountLiveProjectReview(fake: FakeDaemon) {
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    initialRoute: parseRoute("#/project/p1/review/t1"),
    renderReview: (props) => <ReviewRoute {...props} />,
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(<App services={services} />);
  return services;
}

describe("S6 integration with the M5-03 daemon stack", () => {
  it("requests the workspaces and delivery capabilities and routes review methods through DaemonApi", async () => {
    const fake = new FakeDaemon();
    fake.approvals = [mkApproval("a1", "t1")];
    const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 } });
    services.connection.start();
    await until(() => services.connection.getSnapshot().status === "connected", "connected");
    try {
      expect(services.connection.getSnapshot().capabilities).toEqual(expect.arrayContaining(["workspaces", "delivery"]));

      const client = createReviewClient(services.connection);
      expect(client.provenance).toBe("daemon");
      expect(await client.call("approvals.list")).toEqual(fake.approvals);
      await expect(client.call("workspaces.diff", { task_id: "t1", approval_id: "a1" })).rejects.toMatchObject({
        kind: "method-unavailable",
      });
      expect(fake.callsTo("workspaces.diff")).toHaveLength(1);
      await expect(client.call("sessions.list")).rejects.toMatchObject({ kind: "method-unavailable" });
    } finally {
      services.connection.stop();
    }
  });

  it("is reachable from the shell route and returns to the task or project route", async () => {
    const services = createServices({
      initialRoute: parseRoute("#/project/p1/review/fixture-task-1?fixture=1"),
      renderReview: (props) => <ReviewRoute {...props} />,
    });
    expect(services.router.getSnapshot()).toEqual({
      name: "review",
      projectId: "p1",
      taskId: "fixture-task-1",
      query: "fixture=1",
    });
    render(<App services={services} />);
    await userEvent.click(await screen.findByRole("button", { name: /Back to task fixture-task-1/ }));
    expect(services.router.getSnapshot()).toEqual({ name: "task", projectId: "p1", taskId: "fixture-task-1" });
  });

  it("shows the per-attempt receipts on the live project review route, one row per coverage state", async () => {
    const fake = new FakeDaemon();
    fake.approvals = [mkApproval("a1", "t1")];
    fake.answerReviewEvidence();
    const services = await mountLiveProjectReview(fake);
    try {
      const block = await screen.findByTestId("review-attempts");
      expect(within(block).getAllByRole("listitem")).toHaveLength(3);
      expect(within(block).getByText("Session s-reported (codex)")).toBeInTheDocument();
      expect(within(block).getByText("Usage reported")).toBeInTheDocument();
      expect(within(block).getByText("Usage partly reported")).toBeInTheDocument();
      expect(within(block).getByText("Usage unknown")).toBeInTheDocument();
      expect(within(block).getByText("Requested: model gpt-5, effort high")).toBeInTheDocument();
      expect(
        within(block).getByText("Tokens: input 1,200, cache read 300, cache write 40, output 500, reasoning 90"),
      ).toBeInTheDocument();
      expect(within(block).getByText("Cost: 2.50 USD (money, not tokens)")).toBeInTheDocument();
    } finally {
      services.connection.stop();
    }
  });

  it("omits the block when the daemon does not report attempts instead of claiming no sessions", async () => {
    const fake = new FakeDaemon();
    fake.approvals = [mkApproval("a1", "t1")];
    fake.answerReviewEvidence(null);
    const services = await mountLiveProjectReview(fake);
    try {
      expect(await screen.findByText("t1 / a1")).toBeInTheDocument();
      expect(screen.queryByTestId("review-attempts")).toBeNull();
    } finally {
      services.connection.stop();
    }
  });
});
