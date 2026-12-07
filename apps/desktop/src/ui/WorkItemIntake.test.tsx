import { screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { WorkItemWire } from "../daemon/types";
import { FakeDaemon } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

const INTAKE = "Work item (optional)";
const READ = "Read work item";
const REVIEW = "Work item review";
const BLOCKED = "Confirm every acceptance criterion before submitting";

const CRITERIA = [
  { text: "Sign-in form validates the email", drafted: false, confirmed: false },
  { text: "Failed sign-in shows an error", drafted: true, confirmed: false },
];

/** What the daemon returns for pasted text: the first line is the title, and nothing is fetched. */
const PASTED: WorkItemWire = {
  source: { kind: "text", reference: null },
  title: "Add a login page",
  ask: "Users can sign in with an email and password.",
  acceptance_criteria: CRITERIA,
};

/** What the daemon returns for a bare Jira key: the key is recorded as the source and title. */
const JIRA_KEY: WorkItemWire = {
  source: { kind: "jira", reference: "DPES-673" },
  title: "DPES-673",
  ask: "Users can sign in with an email and password.",
  acceptance_criteria: CRITERIA,
};

async function openProject(fake: FakeDaemon) {
  fake.projects = [{ id: REPO }];
  const mounted = await mount(fake, { route: { name: "project", projectId: REPO }, daemonSources: true });
  await mounted.user.click(await screen.findByRole("button", { name: "New task" }));
  await screen.findByRole("dialog", { name: "New task" });
  return mounted;
}

describe("work item intake on the new task form", () => {
  it("keeps Submit disabled until every criterion is confirmed, then submits the confirmed work item", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", { work_item: PASTED });
    const { user } = await openProject(fake);

    await user.type(screen.getByLabelText(INTAKE), "Add a login page");
    await user.click(screen.getByRole("button", { name: READ }));
    const review = await screen.findByRole("region", { name: REVIEW });
    expect(fake.callsTo("intake.normalize")[0]!.params).toEqual({ input: "Add a login page" });
    expect(within(review).getByText("Source: Pasted text")).toBeInTheDocument();
    expect(within(review).getByText("Add a login page")).toBeInTheDocument();
    expect(within(review).getByRole("list").tagName).toBe("OL");

    const submit = screen.getByRole("button", { name: "Create task" });
    expect(submit).toBeDisabled();
    expect(screen.getByText(`${BLOCKED} (2 not confirmed).`)).toBeInTheDocument();

    await user.click(within(review).getByRole("checkbox", { name: /Sign-in form validates the email/ }));
    expect(submit).toBeDisabled();
    expect(screen.getByText(`${BLOCKED} (1 not confirmed).`)).toBeInTheDocument();

    await user.click(within(review).getByRole("checkbox", { name: /Failed sign-in shows an error/ }));
    expect(submit).toBeEnabled();
    expect(screen.queryByText(new RegExp(BLOCKED))).not.toBeInTheDocument();

    await user.type(screen.getByLabelText("Objective"), "Ship the login page");
    await user.click(submit);
    await waitFor(() => expect(fake.callsTo("tasks.submit")).toHaveLength(1));
    const { contract } = fake.callsTo("tasks.submit")[0]!.params as { contract: Record<string, unknown> };
    expect(contract.work_item).toEqual({
      ...PASTED,
      acceptance_criteria: [
        { text: "Sign-in form validates the email", drafted: false, confirmed: true },
        { text: "Failed sign-in shows an error", drafted: true, confirmed: true },
      ],
    });
  });

  it("discarding the work item lets the task submit without one", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", { work_item: PASTED });
    const { user } = await openProject(fake);

    await user.type(screen.getByLabelText(INTAKE), "Add a login page");
    await user.click(screen.getByRole("button", { name: READ }));
    await user.click(await screen.findByRole("button", { name: "Discard work item" }));
    expect(screen.queryByRole("region", { name: REVIEW })).not.toBeInTheDocument();

    await user.type(screen.getByLabelText("Objective"), "Ship the login page");
    await user.click(screen.getByRole("button", { name: "Create task" }));
    await waitFor(() => expect(fake.callsTo("tasks.submit")).toHaveLength(1));
    const { contract } = fake.callsTo("tasks.submit")[0]!.params as { contract: Record<string, unknown> };
    expect(contract).toMatchObject({ objective: "Ship the login page" });
    expect(contract).not.toHaveProperty("work_item");
  });

  it("explains a refused read and keeps the pasted text for another try", async () => {
    const fake = new FakeDaemon();
    fake.failNext("intake.normalize", { code: -32602, message: "input is larger than 20000 bytes" });
    const { user } = await openProject(fake);

    await user.type(screen.getByLabelText(INTAKE), "Add a login page");
    await user.click(screen.getByRole("button", { name: READ }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Reading the work item failed.");
    expect(screen.getByLabelText(INTAKE)).toHaveValue("Add a login page");
    expect(screen.queryByRole("region", { name: REVIEW })).not.toBeInTheDocument();
  });

  it("shows a bare Jira key as the recorded source and title", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", { work_item: JIRA_KEY });
    const { user } = await openProject(fake);

    await user.type(screen.getByLabelText(INTAKE), "DPES-673");
    await user.click(screen.getByRole("button", { name: READ }));

    const review = await screen.findByRole("region", { name: REVIEW });
    expect(within(review).getByText("Source: Jira DPES-673")).toBeInTheDocument();
    expect(within(review).getByText("DPES-673")).toBeInTheDocument();
  });

  it("shows the read as pending until it answers, and a second click makes no second call", async () => {
    const fake = new FakeDaemon();
    fake.stub("intake.normalize", { work_item: PASTED });
    const { services, user } = await openProject(fake);

    const answer = services.data.normalizeWorkItem.bind(services.data);
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    const normalize = vi.spyOn(services.data, "normalizeWorkItem").mockImplementation(async (input) => {
      await held;
      return answer(input);
    });

    await user.type(screen.getByLabelText(INTAKE), "Add a login page");
    await user.click(screen.getByRole("button", { name: READ }));
    await user.click(screen.getByRole("button", { name: READ }));

    expect(screen.getByRole("button", { name: READ })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("button", { name: READ })).toBeEnabled();
    expect(screen.getByText("Reading the work item…")).toHaveAttribute("role", "status");
    expect(normalize).toHaveBeenCalledTimes(1);

    release();
    await screen.findByRole("region", { name: REVIEW });
    expect(screen.getByRole("button", { name: READ })).not.toHaveAttribute("aria-busy");
    expect(screen.queryByText("Reading the work item…")).not.toBeInTheDocument();
  });
});
