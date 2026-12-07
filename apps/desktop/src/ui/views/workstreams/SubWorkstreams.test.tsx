import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import App from "../../../App";
import { createFixtureSources } from "../../../sources/fixtures";
import { FakeDaemon, mkTask } from "../../../test/fakeDaemon";
import { installFakeWorkstreams } from "../../../test/fakeWorkstreams";
import { connected } from "../../../test/render";
import { openWorkstream } from "../../../test/workstreamsUi";
import { createServices } from "../../createServices";
import type { Route } from "../../router";
import type { WsGroup } from "./model";
import { workstreamsGlobalViews } from "./register";
import { SubWorkstreamsPanel } from "./SubWorkstreams";
import { countStates } from "../../../sources/surfaces/result";

const A = "/work/alpha";
const VIEW: Route = { name: "global", view: "workstreams" };

const wire = (id: string, title: string, parent: string | null = null) => ({
  id,
  title,
  summary: "",
  state: "active" as const,
  revision: 1,
  repositories: [],
  ...(parent === null ? {} : { parent_id: parent }),
});

/** Platform splits into Export fixes and Docs sweep; Solo stands alone. Export fixes has work, a request and a report. */
function daemon(capHits: { depth: number; breadth: number } | null = null) {
  const fake = new FakeDaemon();
  fake.projects = [{ id: A }];
  fake.tasks = [
    mkTask("t-run", A, { state: "Running", contract: { objective: "Repair the nightly export" } }),
    mkTask("t-done", A, { state: "Succeeded", contract: { objective: "Write the export test" } }),
  ];
  installFakeWorkstreams(fake, {
    workstreams: [
      wire("ws-p", "Platform"),
      wire("ws-c1", "Export fixes", "ws-p"),
      wire("ws-c2", "Docs sweep", "ws-p"),
      wire("ws-t", "Solo"),
    ],
    links: [
      { task_id: "t-run", workstream_id: "ws-c1", objective_id: null },
      { task_id: "t-done", workstream_id: "ws-c1", objective_id: null },
    ],
    coordination: {
      "ws-c1": {
        scope_sentence: null,
        open_tasks: 1,
        open_requests: 1,
        routed_requests: [{ id: "r-0123456789abcdef", work: "Fix the nightly export.", answered: false, created_at: "2026-12-04T10:00:00Z" }],
        reports: [
          { id: "rep-2", author: "coordinator", verb: "blocked", request_id: null, task_id: null, key: null, note: "Waiting on a review", created_at: "2026-12-04T11:00:00Z" },
          { id: "rep-1", author: "daemon", verb: "task_done", request_id: null, task_id: "t-done", key: null, note: null, created_at: "2026-12-04T10:30:00Z" },
        ],
      },
      "ws-t": {
        scope_sentence: null,
        open_tasks: 0,
        open_requests: 0,
        routed_requests: [{ id: "r-solo", work: "Retain the old request.", answered: false, created_at: "2026-12-04T10:00:00Z" }],
        reports: [],
      },
    },
    capHits: capHits === null ? {} : { "ws-p": { ...capHits, last_hit_at_ms: Date.parse("2026-12-04T12:00:00Z") } },
  });
  return fake;
}

async function mountList(capHits: { depth: number; breadth: number } | null = null) {
  const services = createServices({
    connector: daemon(capHits),
    initialRoute: VIEW,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  const user = userEvent.setup();
  render(<App services={services} globalViews={workstreamsGlobalViews} />);
  await connected();
  await screen.findAllByTestId("ws-row");
  return { user };
}

/** The title of each listed row, in order, with its nesting. */
const listed = () =>
  screen.getAllByTestId("ws-row").map((row) => {
    const title = row.querySelector(".ws-row-name")?.childNodes[0]?.textContent ?? "";
    return row.closest("li")?.dataset.nested === "true" ? `> ${title}` : title;
  });

describe("workstreams list as a two-level tree", () => {
  it("lists each sub-workstream under its parent with a badge, and counts them on the parent", async () => {
    await mountList();
    await screen.findAllByTestId("ws-row");
    expect(listed()).toEqual(["Platform", "> Export fixes", "> Docs sweep", "Solo"]);
    expect(screen.getAllByTestId("ws-child-badge")).toHaveLength(2);
    expect(within(screen.getAllByTestId("ws-row")[0]!).getByText(/2 sub-workstreams/)).toBeVisible();
    expect(within(screen.getAllByTestId("ws-row")[3]!).queryByText(/sub-workstream/)).toBeNull();
  });

  it("keeps the parent row visible when a search matches only a sub-workstream", async () => {
    const { user } = await mountList();
    await user.type(screen.getByRole("searchbox", { name: "Search workstreams" }), "docs");
    expect(listed()).toEqual(["Platform", "> Docs sweep"]);
  });

  it("shows every sub-workstream of a parent that matches the search", async () => {
    const { user } = await mountList();
    await user.type(screen.getByRole("searchbox", { name: "Search workstreams" }), "platform");
    expect(listed()).toEqual(["Platform", "> Export fixes", "> Docs sweep"]);
  });
});

describe("parent and sub-workstream details", () => {
  it("shows N / 8 active and one row per sub-workstream with its status, open work and newest report", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Platform");
    const panel = await screen.findByTestId("ws-subs");
    expect(within(panel).getByTestId("ws-subs-count")).toHaveTextContent("2 / 8 active");
    const [exportRow, docsRow] = within(panel).getAllByTestId("ws-sub-row");
    expect(exportRow).toHaveTextContent("Export fixes");
    expect(within(exportRow!).getByTestId("ws-sub-open-tasks")).toHaveTextContent("1");
    expect(within(exportRow!).getByTestId("ws-sub-open-requests")).toHaveTextContent("1");
    expect(within(exportRow!).getByTestId("ws-sub-report")).toHaveTextContent("Blocked: Waiting on a review");
    // A sub-workstream that has not reported says so, and its zeros are real zeros.
    expect(docsRow).toHaveTextContent("Docs sweep");
    expect(within(docsRow!).getByTestId("ws-sub-open-tasks")).toHaveTextContent("0");
    expect(within(docsRow!).getByTestId("ws-sub-open-requests")).toHaveTextContent("0");
    expect(within(docsRow!).getByTestId("ws-sub-report")).toHaveTextContent("No report yet");
  });

  it("offers no sub-workstreams panel on a workstream that has none", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Solo");
    expect(screen.queryByTestId("ws-subs")).toBeNull();
    expect(screen.queryByTestId("ws-parent")).toBeNull();
    expect(screen.queryByTestId("ws-parent-reporting")).toBeNull();
  });

  it("opens a sub-workstream from its parent's panel, names the parent in a breadcrumb, and goes back up", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Platform");
    await user.click(within(await screen.findByTestId("ws-subs")).getByRole("button", { name: "Export fixes" }));
    await screen.findByRole("heading", { level: 1, name: "Export fixes" });
    expect(screen.queryByTestId("ws-subs")).toBeNull();
    await user.click(within(screen.getByTestId("ws-parent")).getByRole("button", { name: "Parent: Platform" }));
    await screen.findByRole("heading", { level: 1, name: "Platform" });
    expect(screen.getByTestId("ws-subs")).toBeVisible();
  });

  it("shows what the parent routed to a sub-workstream and what it reported back, as plain text", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Export fixes");
    const section = await screen.findByTestId("ws-parent-reporting");
    expect(within(section).getByRole("heading", { name: "Requests from Platform" })).toBeVisible();
    expect(within(section).getByTestId("ws-routed-requests")).toHaveTextContent("Fix the nightly export. (Open,");
    expect(within(section).getByRole("heading", { name: "Reports to Platform" })).toBeVisible();
    const reports = within(section).getAllByRole("listitem").filter((item) => item.closest("[data-testid=ws-parent-reports]"));
    expect(reports.map((item) => item.textContent)).toEqual([
      expect.stringContaining("Coordinator: Blocked · Waiting on a review"),
      expect.stringContaining("App: Task done"),
    ]);
    expect(section).not.toHaveTextContent("r-0123456789abcdef");

    await user.click(screen.getByRole("button", { name: /^Workstream actions$/ }));
    await user.click(screen.getByRole("menuitem", { name: "Archive workstream" }));
    await user.click(screen.getByRole("button", { name: /Confirm archive/ }));
    expect(await screen.findByText(/Archived unanswered,/)).toBeVisible();
  });

  it("keeps routed request history visible after archiving a top-level workstream", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Solo");
    await user.click(screen.getByRole("button", { name: /^Workstream actions$/ }));
    await user.click(screen.getByRole("menuitem", { name: "Archive workstream" }));
    await user.click(screen.getByRole("button", { name: /Confirm archive/ }));
    const history = await screen.findByTestId("ws-coordinator-history");
    expect(within(history).getByTestId("ws-routed-requests")).toHaveTextContent("Retain the old request. (Archived unanswered,");
  });
});

describe("cap hits", () => {
  it("shows the quiet Overview note and the Technical details line only once a cap has refused a split", async () => {
    const { user } = await mountList({ depth: 0, breadth: 2 });
    await openWorkstream(user, "Platform");
    expect(await screen.findByTestId("ws-cap-hit-note")).toHaveTextContent("refused a sub-workstream 2 times (2 at the limit of 8 active sub-workstreams)");
    expect(screen.getByTestId("ws-cap-hits")).toHaveTextContent("depth 0, breadth 2, last");
  });

  it("shows no Overview note while the count is 0, but still lists the zero in Technical details", async () => {
    const { user } = await mountList();
    await openWorkstream(user, "Platform");
    await screen.findByTestId("ws-subs");
    expect(screen.queryByTestId("ws-cap-hit-note")).toBeNull();
    expect(screen.getByTestId("ws-cap-hits")).toHaveTextContent("depth 0, breadth 0");
  });
});

describe("an unknown sub-workstream count", () => {
  const OBSERVED = { observedAt: "2026-01-01T00:00:00.000Z", ageMs: 0 };
  const parent: WsGroup = {
    id: "ws-p",
    title: "Platform",
    summary: "",
    state: "active",
    revision: 1,
    projectIds: [],
    repositories: [],
    tasks: [],
    counts: { status: "ok", value: countStates([]), ...OBSERVED },
    objectives: { status: "ok", value: [], ...OBSERVED },
    unreadReason: null,
    parentId: null,
    activeChildren: null,
    capHits: { status: "unsupported", reason: "Not under test." },
    coordination: null,
  };

  it("keeps the panel and reads Unknown / 8 active, rather than inferring a number from the rows it has", () => {
    render(<SubWorkstreamsPanel group={parent} subWorkstreams={[]} onOpen={() => undefined} />);
    expect(screen.getByTestId("ws-subs-count")).toHaveTextContent("Unknown / 8 active");
  });

  it("is hidden only when the daemon says there are none", () => {
    render(<SubWorkstreamsPanel group={{ ...parent, activeChildren: 0 }} subWorkstreams={[]} onOpen={() => undefined} />);
    expect(screen.queryByTestId("ws-subs")).toBeNull();
  });
});
