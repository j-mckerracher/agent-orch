import { afterEach, describe, expect, it, vi } from "vitest";
import { DaemonSession } from "../../daemon/session";
import { FakeDaemon } from "../../test/fakeDaemon";
import { connect } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  vi.restoreAllMocks();
  while (stops.length) stops.pop()!();
});

describe("live skills review", () => {
  it("runs the review on a connection of its own, so the main connection keeps its events", async () => {
    const fake = new FakeDaemon();
    const { surfaces, stop } = await connect(fake);
    stops.push(stop);
    const opened = fake.openRequests.length;
    await surfaces.skills.stage({ kind: "folder", path: "/Users/you/pdf-tools" }, ["root-agents"]);
    expect(fake.openRequests).toHaveLength(opened + 1);
    expect(fake.callsTo("skills.stage")).toHaveLength(1);
  });

  it("gives a git review more time than the daemon's worst case of a fetch and four git steps", async () => {
    const fake = new FakeDaemon();
    const { surfaces, stop } = await connect(fake);
    stops.push(stop);
    const request = vi.spyOn(DaemonSession.prototype, "request");
    await surfaces.skills.stage({ kind: "git", url: "https://example.test/skills.git" }, ["root-agents"]);
    // The daemon fetches for up to 120 s, then runs four git steps of 30 s each before it answers.
    const stageCall = request.mock.calls.find(([method]) => method === "skills.stage");
    expect(stageCall?.[2]).toBeGreaterThan(120_000 + 4 * 30_000);
  });
});
