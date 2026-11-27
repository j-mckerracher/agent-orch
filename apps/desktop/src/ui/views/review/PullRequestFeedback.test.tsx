import { cleanup, render, screen, within } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import type { PullRequestFeedbackItemWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { PullRequestFeedback } from "./PullRequestFeedback";

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

function item(overrides: Partial<PullRequestFeedbackItemWire> = {}): PullRequestFeedbackItemWire {
  return {
    task_id: "task-1",
    project_id: "/project",
    number: 42,
    url: "https://github.com/acme/app/pull/42",
    fetched_at_ms: 1_700_000_000_000,
    next_poll_at_ms: 1_700_000_060_000,
    observed_at_ms: 1_700_000_000_000,
    fault: null,
    feedback: { reviews: [], comments: [], threads: [], complete: true },
    new_keys: [],
    ...overrides,
  };
}

async function setup(items: PullRequestFeedbackItemWire[], projectId?: string | null) {
  const fake = new FakeDaemon();
  fake.stub("pulls.feedback", { items });
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <PullRequestFeedback projectId={projectId} />
    </ServicesProvider>,
  );
  return fake;
}

const block = (number: number) => screen.findByRole("heading", { name: `PR #${number}` }).then((heading) => heading.closest("div")!);

describe("Pull request feedback", () => {
  it("shows each fault kind with its message, and the stale lists below it", async () => {
    const reset = 1_700_000_000_000;
    await setup([
      item({ task_id: "t1", number: 1, fault: { kind: "not_installed" } }),
      item({ task_id: "t2", number: 2, fault: { kind: "not_authenticated" } }),
      item({ task_id: "t3", number: 3, fault: { kind: "forbidden" } }),
      item({ task_id: "t4", number: 4, fault: { kind: "rate_limited", reset_at_ms: reset } }),
      item({ task_id: "t5", number: 5, fault: { kind: "rate_limited", reset_at_ms: null } }),
      item({ task_id: "t6", number: 6, fault: { kind: "other", message: "gh exploded: <b>raw</b>" } }),
      item({
        task_id: "t7",
        number: 7,
        fault: { kind: "forbidden" },
        feedback: { reviews: [], comments: [{ id: "c-stale", author: "octo", body: "Stale comment", url: "https://github.com/acme/app/pull/7#c", created_at: "2026-01-01T00:00:00Z" }], threads: [], complete: false },
      }),
    ]);
    expect(await screen.findByText("GitHub CLI (gh) is not installed on this machine. Install gh; the daemon reads review feedback through it.")).toBeTruthy();
    expect(screen.getByText('gh is not signed in to github.com. Run "gh auth login" on this machine.')).toBeTruthy();
    expect(screen.getAllByText("gh's sign-in cannot read this pull request. It needs read access to the repository.")).toHaveLength(2);
    expect(screen.getByText(`GitHub rate limit reached. Retrying after ${new Date(reset).toLocaleString()}.`)).toBeTruthy();
    expect(screen.getByText("GitHub rate limit reached. Retrying later.")).toBeTruthy();
    expect(screen.getByText("gh exploded: <b>raw</b>")).toBeTruthy();
    const stale = within(await block(7));
    expect(stale.getByRole("alert")).toHaveTextContent("gh's sign-in cannot read this pull request");
    expect(stale.getByText("Stale comment")).toBeTruthy();
  });

  it("shows a change request with its reviewer, state and link", async () => {
    await setup([
      item({
        feedback: {
          reviews: [{ id: "r1", reviewer: "octo", state: "changes_requested", body: "Please rename this.", url: "https://github.com/acme/app/pull/42#pullrequestreview-1", submitted_at: null }],
          comments: [],
          threads: [],
          complete: true,
        },
      }),
    ]);
    const section = within(await block(42)).getByRole("region", { name: "Change requests" });
    expect(within(section).getByText("octo")).toBeTruthy();
    expect(within(section).getByText("· Changes requested")).toBeTruthy();
    expect(within(section).getByText("Please rename this.")).toBeTruthy();
    expect(within(section).getByRole("link", { name: "Open review" })).toHaveAttribute("href", "https://github.com/acme/app/pull/42#pullrequestreview-1");
  });

  it("shows a bot comment as it is, and an unknown author as unknown", async () => {
    await setup([
      item({
        feedback: {
          reviews: [],
          comments: [
            { id: "c1", author: "github-actions[bot]", body: "Build artifacts are ready.", url: "https://github.com/acme/app/pull/42#issuecomment-1", created_at: "2026-01-01T00:00:00Z" },
            { id: "c2", author: null, body: "Anonymous note.", url: "javascript:alert(1)", created_at: "2026-01-01T00:00:00Z" },
          ],
          threads: [],
          complete: true,
        },
      }),
    ]);
    const section = within(await block(42)).getByRole("region", { name: "Comments" });
    expect(within(section).getByText("github-actions[bot]")).toBeTruthy();
    expect(within(section).getByText("Build artifacts are ready.")).toBeTruthy();
    expect(within(section).getByText("unknown author")).toBeTruthy();
    expect(within(section).getAllByRole("link")).toHaveLength(1);
  });

  it("shows exactly the unresolved threads given, with their line, outdated tag and comments", async () => {
    await setup([
      item({
        feedback: {
          reviews: [],
          comments: [],
          threads: [
            {
              id: "th1",
              path: "src/app.ts",
              line: 3,
              is_outdated: true,
              url: "https://github.com/acme/app/pull/42#discussion_r1",
              comments: [
                { id: "tc1", author: "octo", body: "Use a const.", url: "https://github.com/acme/app/pull/42#discussion_r1", created_at: "2026-01-01T00:00:00Z" },
                { id: "tc2", author: "hubot", body: "Agreed.", url: "https://github.com/acme/app/pull/42#discussion_r2", created_at: "2026-01-01T00:00:00Z" },
              ],
            },
            { id: "th2", path: "README.md", line: null, is_outdated: false, url: "https://github.com/acme/app/pull/42#discussion_r3", comments: [] },
          ],
          complete: true,
        },
      }),
    ]);
    const section = within(await block(42)).getByRole("region", { name: "Unresolved threads" });
    const threads = within(section).getAllByRole("listitem").filter((li) => li.classList.contains("rf-entry") && li.querySelector("code"));
    expect(threads.map((li) => li.querySelector("code")?.textContent)).toEqual(["src/app.ts:3", "README.md"]);
    expect(within(threads[0]!).getByText("outdated")).toBeTruthy();
    expect(within(threads[1]!).queryByText("outdated")).toBeNull();
    expect(within(threads[0]!).getByText("Use a const.")).toBeTruthy();
    expect(within(threads[0]!).getByText("Agreed.")).toBeTruthy();
    expect(within(threads[0]!).getAllByRole("link", { name: "Open comment" })).toHaveLength(2);
  });

  it("marks only the items whose keys are in new_keys as New", async () => {
    await setup([
      item({
        new_keys: ["review:r1", "thread_comment:tc2"],
        feedback: {
          reviews: [
            { id: "r1", reviewer: "octo", state: "commented", body: "New review.", url: "https://github.com/acme/app/pull/42#r1", submitted_at: null },
            { id: "r2", reviewer: "hubot", state: "commented", body: "Old review.", url: "https://github.com/acme/app/pull/42#r2", submitted_at: null },
          ],
          comments: [{ id: "c1", author: "octo", body: "Old comment.", url: "https://github.com/acme/app/pull/42#c1", created_at: "2026-01-01T00:00:00Z" }],
          threads: [
            {
              id: "th1",
              path: "src/app.ts",
              line: 1,
              is_outdated: false,
              url: "https://github.com/acme/app/pull/42#t1",
              comments: [{ id: "tc2", author: "hubot", body: "Reply.", url: "https://github.com/acme/app/pull/42#tc2", created_at: "2026-01-01T00:00:00Z" }],
            },
            { id: "th2", path: "src/other.ts", line: 9, is_outdated: false, url: "https://github.com/acme/app/pull/42#t2", comments: [] },
          ],
          complete: true,
        },
      }),
    ]);
    const root = await block(42);
    expect(within(within(root).getByRole("region", { name: "Change requests" })).getByText("octo").closest("li")).toHaveTextContent("New");
    expect(within(within(root).getByRole("region", { name: "Change requests" })).getByText("hubot").closest("li")).not.toHaveTextContent("New");
    expect(within(within(root).getByRole("region", { name: "Comments" })).getByText("octo").closest("li")).not.toHaveTextContent("New");
    expect(within(within(root).getByRole("region", { name: "Unresolved threads" })).getByText("src/app.ts:1").closest("li")).toHaveTextContent("New");
    expect(within(within(root).getByRole("region", { name: "Unresolved threads" })).getByText("src/other.ts:9").closest("li")).not.toHaveTextContent("New");
    expect(within(root).queryAllByText("New")).toHaveLength(2);
  });

  it("notes a partial list only when complete is false", async () => {
    await setup([
      item({ task_id: "t1", number: 1, feedback: { reviews: [], comments: [], threads: [], complete: false } }),
      item({ task_id: "t2", number: 2, feedback: { reviews: [], comments: [], threads: [], complete: true } }),
    ]);
    const partial = "Some feedback was not read (limits reached); the list is partial.";
    expect(await screen.findByRole("heading", { name: "PR #1" })).toBeTruthy();
    expect(screen.getAllByText(partial)).toHaveLength(1);
    expect(within(await block(1)).getByText(partial)).toBeTruthy();
    expect(within(await block(2)).queryByText(partial)).toBeNull();
  });

  it("says there is no feedback yet when there are no items, and no review feedback for an empty item", async () => {
    await setup([]);
    expect(await screen.findByText("No pull request feedback yet.")).toBeTruthy();
  });

  it("says there is no review feedback for an item with no fault and no lists", async () => {
    await setup([item({ number: 9 })]);
    expect(await screen.findByText("No review feedback on this pull request.")).toBeTruthy();
    expect(screen.queryByText("No pull request feedback yet.")).toBeNull();
  });

  it("shows only the pull requests of the project it is scoped to", async () => {
    await setup(
      [item({ task_id: "t1", number: 1, project_id: "/repos/alpha" }), item({ task_id: "t2", number: 2, project_id: "/repos/beta" })],
      "/repos/alpha",
    );
    expect(await block(1)).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "PR #2" })).toBeNull();
  });

  it("shows the pull requests of every project when no project is scoped", async () => {
    await setup(
      [item({ task_id: "t1", number: 1, project_id: "/repos/alpha" }), item({ task_id: "t2", number: 2, project_id: "/repos/beta" })],
      null,
    );
    expect(await block(1)).toBeTruthy();
    expect(await block(2)).toBeTruthy();
  });

  it("says there is no pull request feedback yet when the scoped project has none", async () => {
    await setup([item({ task_id: "t2", number: 2, project_id: "/repos/beta" })], "/repos/alpha");
    expect(await screen.findByText("No pull request feedback yet.")).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "PR #2" })).toBeNull();
  });
});
