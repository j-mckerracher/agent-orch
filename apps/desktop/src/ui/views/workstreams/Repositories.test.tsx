import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import App from "../../../App";
import { createFixtureSources } from "../../../sources/fixtures";
import { FakeDaemon, mkTask } from "../../../test/fakeDaemon";
import { installFakeWorkstreams, type FakeWorkstreams } from "../../../test/fakeWorkstreams";
import { connected } from "../../../test/render";
import { openWorkstream, type User } from "../../../test/workstreamsUi";
import { createServices } from "../../createServices";
import type { Route } from "../../router";
import { workstreamsGlobalViews } from "./register";

const A = "/work/alpha";
const B = "/work/beta";
const GONE = "/work/gone";
const VIEW: Route = { name: "global", view: "workstreams" };
const CHANGED = "This workstream changed or already has that setting. The list is reloading.";
const NOT_REGISTERED = "That repository is no longer registered.";
const EMPTY = "No repositories declared yet. Add the repositories this workstream covers so its orchestrator knows where work goes.";
const ARCHIVED = "This workstream is archived, so its repositories cannot change.";

const streams = new WeakMap<FakeDaemon, FakeWorkstreams>();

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

async function mount(fake: FakeDaemon): Promise<User> {
  const services = createServices({
    connector: fake,
    initialRoute: VIEW,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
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

  it("keeps a repository the computer no longer registers removable", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    await user.click(within(panel()).getByRole("button", { name: "Remove gone" }));
    await waitFor(() => expect(paramsOf(fake, "workstreams.remove_repository")).toHaveLength(1));
    expect(paramsOf(fake, "workstreams.remove_repository")[0]).toMatchObject({ project_id: GONE, expected_revision: 2 });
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

  it("shows the plain not-registered text when a removal is refused because the repository is gone", async () => {
    const fake = daemon();
    const user = await openStream(fake, "Alpha stream");
    fake.failNext("workstreams.remove_repository", { code: -32010, message: "project not found" });
    await user.click(within(panel()).getByRole("button", { name: "Remove alpha" }));
    expect(await within(panel()).findByText(NOT_REGISTERED)).toBeInTheDocument();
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
});
