import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import App from "../../../App";
import { MAX_WORKSTREAM_REPOSITORIES } from "../../../daemon/types";
import { createFixtureSources } from "../../../sources/fixtures";
import { FakeDaemon, mkTask } from "../../../test/fakeDaemon";
import { installFakeWorkstreams, type FakeWorkstreams } from "../../../test/fakeWorkstreams";
import { connected } from "../../../test/render";
import { openWorkstream, type User } from "../../../test/workstreamsUi";
import { createServices } from "../../createServices";
import type { Route } from "../../router";
import type { Services } from "../../services";
import { workstreamsGlobalViews } from "./register";

const A = "/work/alpha";
const B = "/work/beta";
const GONE = "/work/gone";
const VIEW: Route = { name: "global", view: "workstreams" };
const CHANGED = "This workstream changed or already has that setting. The list is reloading.";
const NOT_REGISTERED = "That repository is no longer registered.";
const EMPTY = "No repositories declared yet. Add the repositories this workstream covers so its orchestrator knows where work goes.";
const ARCHIVED = "This workstream is archived, so its repositories cannot change.";
const FAILED = "The repository list could not be loaded.";
const STALE = "The repository list could not be refreshed, so it may be out of date.";
const LIMIT = "This workstream already declares 50 repositories, the most it can have.";
const EXTRA = "/work/extra";
const FULL = Array.from({ length: MAX_WORKSTREAM_REPOSITORIES }, (_, index) => `/work/r${index}`);

const streams = new WeakMap<FakeDaemon, FakeWorkstreams>();
const servicesOf = new WeakMap<FakeDaemon, Services>();

/** Alpha declares alpha, a removed folder and one the computer never registered; its tasks also touch beta. */
function daemon() {
  const fake = new FakeDaemon();
  fake.projects = [{ id: A }, { id: B }, { id: GONE, archived: true }];
  fake.tasks = [
    mkTask("a1", A, { state: "Succeeded", contract: { objective: "Ship the parser" } }),
    mkTask("a2", B, { state: "Queued", contract: { objective: "Cache downloads" } }),
    mkTask("b1", A, { state: "Queued", contract: { objective: "Write docs" } }),
  ];
  const state = installFakeWorkstreams(fake, {
    workstreams: [
      { id: "ws-a", title: "Alpha stream", summary: "Parser and CLI", state: "active", revision: 2, repositories: [A, GONE, "/work/old"] },
      { id: "ws-b", title: "Beta stream", summary: "", state: "active", revision: 1, repositories: [] },
      { id: "ws-c", title: "Gamma stream", summary: "", state: "archived", revision: 4, repositories: [A] },
    ],
    objectives: [],
    links: [
      { task_id: "a1", workstream_id: "ws-a", objective_id: null },
      { task_id: "a2", workstream_id: "ws-a", objective_id: null },
      { task_id: "b1", workstream_id: "ws-b", objective_id: null },
    ],
  });
  streams.set(fake, state);
  return fake;
}

/** Full stream declares the most repositories it can, and its task touches one more registered repository it does not declare. */
function fullDaemon() {
  const fake = new FakeDaemon();
  fake.projects = [...FULL, EXTRA].map((id) => ({ id }));
  fake.tasks = [mkTask("x1", EXTRA, { state: "Queued", contract: { objective: "Check the extra repository" } })];
  const state = installFakeWorkstreams(fake, {
    workstreams: [{ id: "ws-f", title: "Full stream", summary: "", state: "active", revision: 3, repositories: FULL }],
    objectives: [],
    links: [{ task_id: "x1", workstream_id: "ws-f", objective_id: null }],
  });
  streams.set(fake, state);
  return fake;
}

async function mount(fake: FakeDaemon): Promise<User> {
  const services = createServices({
    connector: fake,
    initialRoute: VIEW,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  servicesOf.set(fake, services);
  const user = userEvent.setup();
  render(<App services={services} globalViews={workstreamsGlobalViews} />);
  await connected();
  return user;
}

async function openStream(fake: FakeDaemon, title: string): Promise<User> {
  const user = await mount(fake);
  await openWorkstream(user, title);
  await screen.findByRole("heading", { level: 2, name: "Repositories" });
  await waitFor(() => expect(within(picker()).queryByText("Repositories are loading")).not.toBeInTheDocument());
  return user;
}

const panel = () => screen.getByRole("heading", { level: 2, name: "Repositories" }).closest("section")!;
const picker = () => within(panel()).getByRole("combobox", { name: /Repository to add/ });
const declaredList = (title: string) => within(panel()).getByRole("list", { name: `Repositories of ${title}` });
const paramsOf = (fake: FakeDaemon, method: string) => fake.callsTo(method).map((call) => call.params as Record<string, unknown>);

describe("workstream Repositories panel", () => {
  it("names each declared repository by its folder and marks the ones the computer no longer registers", async () => {
    await openStream(daemon(), "Alpha stream");
    const declared = declaredList("Alpha stream");
    expect(within(declared).getByText("alpha")).toBeInTheDocument();
    expect(within(declared).getByText(A)).toBeInTheDocument();
    expect(within(declared).getByText("gone (removed from this computer)")).toBeInTheDocument();
    expect(within(declared).getByText("old (removed from this computer)")).toBeInTheDocument();
  });

  it("offers in the picker only registered repositories that are not declared yet", async () => {
    await openStream(daemon(), "Alpha stream");
    expect(within(picker()).getAllByRole("option").map((option) => option.getAttribute("value"))).toEqual(["", B]);
  });

  it("declares the picked repository with the revision on screen and lists it as declared", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    await user.selectOptions(picker(), B);
    await user.click(within(panel()).getByRole("button", { name: "Add repository" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.add_repository")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.add_repository")[0]).toEqual({
      workstream_id: "ws-a",
      project_id: B,
      expected_revision: 2,
      idempotency_key: expect.any(String),
    });
    await within(declaredList("Alpha stream")).findByText("beta");
  });

  it("removes a declared repository with the revision on screen and drops it from the list", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    await user.click(within(panel()).getByRole("button", { name: "Remove alpha" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.remove_repository")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.remove_repository")[0]).toEqual({
      workstream_id: "ws-a",
      project_id: A,
      expected_revision: 2,
      idempotency_key: expect.any(String),
    });
    await waitFor(() => expect(within(declaredList("Alpha stream")).queryByText("alpha")).not.toBeInTheDocument());
  });

  it("shows a removal's recorded result in the panel once its row has left the list", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    await user.click(within(panel()).getByRole("button", { name: "Remove alpha" }));
    await waitFor(() => expect(within(declaredList("Alpha stream")).queryByText("alpha")).not.toBeInTheDocument());
    expect(await within(panel()).findByText("Remove repository alpha: recorded by the daemon.")).toBeInTheDocument();
  });

  it("keeps a repository the computer no longer registers removable", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    await user.click(within(panel()).getByRole("button", { name: "Remove gone" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.remove_repository")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.remove_repository")[0]).toMatchObject({ project_id: GONE, expected_revision: 2 });
  });

  it("shows a running Remove as pending in its row, and holds the other repositories' Remove until it settles", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    const row = within(declaredList("Alpha stream")).getByText("alpha").closest("li")!;
    fake.delayNext("workstreams.remove_repository", 200);
    await user.click(within(row).getByRole("button", { name: "Remove alpha" }));
    expect(within(row).getByRole("button", { name: "Remove alpha" })).toHaveAttribute("aria-busy", "true");
    expect(within(row).getByText("Remove repository alpha…")).toBeInTheDocument();
    expect(within(panel()).getByRole("button", { name: "Remove gone" })).toBeDisabled();
    expect(await within(panel()).findByText("Remove repository alpha: recorded by the daemon.")).toBeInTheDocument();
    expect(within(panel()).getByRole("button", { name: "Remove gone" })).toBeEnabled();
  });

  it("lists repositories its tasks touch but it does not declare apart, and declares one from there", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    const touched = within(panel()).getByRole("list", { name: "Repositories touched by tasks of Alpha stream" });
    expect(within(touched).getByText("beta")).toBeInTheDocument();
    await user.click(within(touched).getByRole("button", { name: "Add to declared repositories" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.add_repository")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.add_repository")[0]).toMatchObject({ project_id: B, expected_revision: 2 });
  });

  it("says plainly that no repository is declared yet on a workstream without any", async () => {
    await openStream(daemon(), "Beta stream");
    expect(within(panel()).getByText(EMPTY)).toBeInTheDocument();
  });

  it("says every registered repository is declared already when the picker has nothing left to offer", async () => {
    const fake = daemon();
    streams.get(fake)!.workstreams[1]!.repositories = [A, B];
    await openStream(fake, "Beta stream");
    expect(picker()).toBeDisabled();
    expect(within(picker()).getAllByRole("option").map((option) => option.textContent)).toEqual([
      "Every registered repository is declared already",
    ]);
  });

  it("disables every repository change on an archived workstream and gives the plain reason", async () => {
    const fake = daemon();
    const user = await mount(fake);
    await user.click(within(await screen.findByTestId("ws-archived")).getByText("Archived", { selector: ".ui-disclosure-title" }));
    await openWorkstream(user, "Gamma stream");
    const remove = within(panel()).getByRole("button", { name: "Remove alpha" });
    expect(remove).toBeDisabled();
    expect(remove).toHaveAccessibleDescription(ARCHIVED);
    expect(picker()).toBeDisabled();
    expect(within(panel()).getByRole("button", { name: "Add repository" })).toBeDisabled();
  });

  it("shows the plain conflict text and reloads the workstream when a declaration is refused as stale", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    const reloads = fake.callsTo("workstreams.list").length;
    fake.failNext("workstreams.add_repository", { code: -32011, message: "stale revision: record changed since it was read" });
    await user.selectOptions(picker(), B);
    await user.click(within(panel()).getByRole("button", { name: "Add repository" }));
    expect(await within(panel()).findByText(CHANGED)).toBeInTheDocument();
    await waitFor(() => expect(fake.callsTo("workstreams.list").length).toBeGreaterThan(reloads));
    expect(within(declaredList("Alpha stream")).queryByText("beta")).not.toBeInTheDocument();
  });

  it("keeps a refused declaration in the row of the touched repository, with the conflict text and Retry", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    fake.failNext("workstreams.add_repository", { code: -32011, message: "stale revision: record changed since it was read" });
    const touched = within(panel()).getByRole("list", { name: "Repositories touched by tasks of Alpha stream" });
    await user.click(within(touched).getByRole("button", { name: "Add to declared repositories" }));
    const row = within(touched).getByText("beta").closest("li")!;
    const alert = await within(row).findByRole("alert");
    expect(within(alert).getByText(CHANGED)).toBeInTheDocument();
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("shows the plain not-registered text when a removal is refused because the repository is gone", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    fake.failNext("workstreams.remove_repository", { code: -32010, message: "project not found" });
    await user.click(within(panel()).getByRole("button", { name: "Remove alpha" }));
    expect(await within(panel()).findByText(NOT_REGISTERED)).toBeInTheDocument();
  });

  it("keeps a refused removal in its own row with Retry, and drops the row when Retry succeeds", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    fake.failNext("workstreams.remove_repository", { code: -32010, message: "project not found" });
    await user.click(within(panel()).getByRole("button", { name: "Remove alpha" }));
    const row = within(declaredList("Alpha stream")).getByText("alpha").closest("li")!;
    const alert = await within(row).findByRole("alert");
    expect(within(alert).getByText(NOT_REGISTERED)).toBeInTheDocument();
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(declaredList("Alpha stream")).queryByText("alpha")).not.toBeInTheDocument());
  });

  it("says the repository list could not be loaded, and Retry reads it again instead of saying it is loading", async () => {
    const fake = daemon();
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    const user = await openStream(fake, "Alpha stream");
    expect(await within(panel()).findByRole("alert")).toHaveTextContent(FAILED);
    expect(within(picker()).getAllByRole("option").map((option) => option.textContent)).toEqual(["Retry to load repositories"]);
    expect(picker()).toBeDisabled();
    await user.click(within(panel()).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(panel()).queryByRole("alert")).not.toBeInTheDocument());
    expect(within(picker()).getAllByRole("option").map((option) => option.getAttribute("value"))).toEqual(["", B]);
  });

  it("holds the Retry of an unread repository list pending until the list is read again", async () => {
    const fake = daemon();
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    const user = await openStream(fake, "Alpha stream");
    const alert = await within(panel()).findByRole("alert");
    expect(within(alert).getByText(FAILED)).toBeInTheDocument();
    fake.delayNext("projects.list", 200);
    const retry = within(alert).getByRole("button", { name: "Retry" });
    await user.click(retry);
    expect(retry).toHaveAttribute("aria-busy", "true");
    await waitFor(() => expect(within(panel()).queryByRole("alert")).not.toBeInTheDocument());
  });

  it("says the repository list may be out of date when a refresh fails after a read, and keeps the rows it had", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    await act(async () => servicesOf.get(fake)!.data.refreshAll());
    expect(await within(panel()).findByRole("alert")).toHaveTextContent(STALE);
    expect(within(picker()).getAllByRole("option").map((option) => option.getAttribute("value"))).toEqual(["", B]);
    await user.click(within(panel()).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(within(panel()).queryByRole("alert")).not.toBeInTheDocument());
  });

  it("disables both ways to add at the most repositories a workstream declares, says why, and keeps Remove on", async () => {
    const fake = fullDaemon();
    const user = await openStream(fake, "Full stream");
    const add = within(panel()).getByRole("button", { name: "Add repository" });
    expect(within(panel()).getByText(LIMIT)).toBeInTheDocument();
    expect(add).toBeDisabled();
    expect(add).toHaveAccessibleDescription(LIMIT);
    expect(picker()).toBeDisabled();
    const touched = within(panel()).getByRole("list", { name: "Repositories touched by tasks of Full stream" });
    expect(within(touched).getByRole("button", { name: "Add to declared repositories" })).toBeDisabled();
    const remove = within(panel()).getByRole("button", { name: "Remove r0" });
    expect(remove).toBeEnabled();
    await user.click(remove);
    await waitFor(() => expect(paramsOf(fake, "workstreams.remove_repository")).toHaveLength(1));
    await waitFor(() => expect(picker()).toBeEnabled());
    expect(within(panel()).queryByText(LIMIT)).not.toBeInTheDocument();
  });
});

describe("New workstream dialog repositories", () => {
  it("creates a workstream with the repositories picked in the dialog", async () => {
    const fake = daemon();
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    await user.type(within(dialog).getByLabelText("Workstream title"), "Delta stream");
    await user.click(await within(dialog).findByRole("checkbox", { name: /alpha/ }));
    await user.click(within(dialog).getByRole("button", { name: "Create workstream" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.create")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.create")[0]).toEqual({ title: "Delta stream", repositories: [A], idempotency_key: expect.any(String) });
  });

  it("says the repository list could not be loaded in the dialog, and Retry offers its repositories", async () => {
    const fake = daemon();
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(FAILED);
    expect(within(dialog).queryByText("Repositories are loading.")).not.toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: "Retry" }));
    expect(await within(dialog).findByRole("checkbox", { name: /alpha/ })).toBeInTheDocument();
  });

  it("says the repository list may be out of date in the dialog when a refresh fails, and keeps the repositories it had", async () => {
    const fake = daemon();
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    await within(dialog).findByRole("checkbox", { name: /alpha/ });
    fake.failNext("projects.list", { code: -32603, message: "boom" });
    await act(async () => servicesOf.get(fake)!.data.refreshAll());
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(STALE);
    expect(within(dialog).getByRole("checkbox", { name: /alpha/ })).toBeInTheDocument();
  });

  it("leaves linked worktrees out of the repositories the dialog offers while keeping primary checkouts beneath a generic worktrees folder", async () => {
    const fake = daemon();
    fake.projects = [
      { id: A },
      { id: B },
      { id: "/code/worktrees/service" },
      { id: "/work/linked-one", root_state: "linked_worktree" },
      { id: "/work/alpha/.treehouse/slot-3" },
      { id: "/work/beta/.claude/worktrees/fix-parser" },
    ];
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    await within(dialog).findByRole("searchbox", { name: "Filter repositories" });
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(3);
    expect(within(dialog).getByRole("checkbox", { name: /alpha/ })).toBeInTheDocument();
    expect(within(dialog).getByRole("checkbox", { name: /beta/ })).toBeInTheDocument();
    expect(within(dialog).getByRole("checkbox", { name: /service/ })).toBeInTheDocument();
    expect(within(dialog).queryByRole("checkbox", { name: /linked-one/ })).not.toBeInTheDocument();
    expect(within(dialog).queryByRole("checkbox", { name: /slot-3/ })).not.toBeInTheDocument();
    expect(within(dialog).queryByRole("checkbox", { name: /fix-parser/ })).not.toBeInTheDocument();
  });

  it("narrows the repository checkboxes as the user types, by folder name or path and ignoring case", async () => {
    const fake = daemon();
    fake.projects = [{ id: A }, { id: B }, { id: "/code/Gamma-Service" }];
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    const filter = await within(dialog).findByRole("searchbox", { name: "Filter repositories" });
    await user.type(filter, "GAMMA");
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(1);
    expect(within(dialog).getByRole("checkbox", { name: /Gamma-Service/ })).toBeInTheDocument();
    await user.clear(filter);
    await user.type(filter, "/WORK/");
    expect(within(dialog).getAllByRole("checkbox")).toHaveLength(2);
    await user.clear(filter);
    await user.type(filter, "zzz");
    expect(within(dialog).queryByRole("checkbox")).not.toBeInTheDocument();
    expect(within(dialog).getByRole("status")).toHaveTextContent("No repositories match “zzz”.");
  });

  it("keeps a checked repository while the filter hides it, and creates the workstream with every checked repository", async () => {
    const fake = daemon();
    const user = await mount(fake);
    await screen.findAllByTestId("ws-row");
    await user.click(screen.getByRole("button", { name: "+ New workstream" }));
    const dialog = await screen.findByRole("dialog", { name: "New workstream" });
    await user.type(within(dialog).getByLabelText("Workstream title"), "Delta stream");
    await user.click(await within(dialog).findByRole("checkbox", { name: /alpha/ }));
    const filter = within(dialog).getByRole("searchbox", { name: "Filter repositories" });
    await user.type(filter, "beta{Enter}");
    expect(paramsOf(fake, "workstreams.create")).toHaveLength(0);
    expect(within(dialog).queryByRole("checkbox", { name: /alpha/ })).not.toBeInTheDocument();
    await user.click(within(dialog).getByRole("checkbox", { name: /beta/ }));
    await user.clear(filter);
    expect(within(dialog).getByRole("checkbox", { name: /alpha/ })).toBeChecked();
    expect(within(dialog).getByRole("checkbox", { name: /beta/ })).toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "Create workstream" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.create")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.create")[0]).toEqual({ title: "Delta stream", repositories: [A, B], idempotency_key: expect.any(String) });
  });
});
