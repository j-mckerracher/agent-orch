import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { FakeDaemon, until } from "../test/fakeDaemon";
import { installFakeKnowledge, type FakeKnowledgeDocument } from "../test/fakeKnowledge";
import { createServices } from "./createServices";
import { ProjectDetail, type ProjectTab } from "./ProjectDetail";
import { ServicesProvider } from "./services";

const PROJECT = "/work/api";
const NOW = Date.UTC(2026, 10, 19);
const DAY = 86_400_000;

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

const apiNotes: FakeKnowledgeDocument = {
  key: "api-notes",
  kind: "reference",
  title: "API notes",
  summary: "How the API pages",
  body: "Pages are cursor based.",
  written_by: "user",
  created_at_ms: NOW - 10 * DAY,
  confirmed_at_ms: NOW - DAY,
};

/** A repository page against a daemon that holds the repository's reference documents. */
async function page(tab: ProjectTab) {
  const fake = new FakeDaemon();
  fake.approver = true;
  fake.projects = [{ id: PROJECT }];
  installFakeKnowledge(fake, { repositories: { [PROJECT]: [apiNotes] } }, () => NOW);
  const services = createServices({ connector: fake, connection: { backoffMs: [5], requestTimeoutMs: 250 }, data: { coalesceMs: 10 } });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <ProjectDetail projectId={PROJECT} tab={tab} />
    </ServicesProvider>,
  );
  return { fake, services, user: userEvent.setup() };
}

describe("repository Knowledge tab", () => {
  it("shows the repository's reference documents and no Instructions slot", async () => {
    const { fake } = await page("knowledge");
    const list = await screen.findByRole("list", { name: "Knowledge documents" });
    expect(within(list).getByText("API notes")).toBeInTheDocument();
    expect(list.querySelector('[data-slot="instructions"]')).toBeNull();
    expect(fake.callsTo("knowledge.list")[0]!.params).toEqual({ project_id: PROJECT });
    expect(screen.getByRole("tab", { name: "Knowledge", selected: true })).toBeInTheDocument();
  });

  it("switches to the Knowledge route from the tab bar", async () => {
    const { services, user } = await page("tasks");
    await user.click(screen.getByRole("tab", { name: "Knowledge" }));
    expect(services.router.getSnapshot()).toEqual({ name: "knowledge", projectId: PROJECT });
  });
});
