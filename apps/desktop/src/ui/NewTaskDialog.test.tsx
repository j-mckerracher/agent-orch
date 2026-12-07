import { screen, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { FakeDaemon } from "../test/fakeDaemon";
import { REPO, mount } from "../test/render";

const SUBMISSION_HELP = "Submitting queues the task. An eligible task may start an agent automatically when the scheduler can run it.";

describe("New task form submission help", () => {
  it("tells the operator that submitting queues the task and may start an agent automatically", async () => {
    const fake = new FakeDaemon();
    fake.projects = [{ id: REPO }];
    const mounted = await mount(fake, { route: { name: "project", projectId: REPO }, daemonSources: true });
    await mounted.user.click(await screen.findByRole("button", { name: "New task" }));
    const dialog = await screen.findByRole("dialog", { name: "New task" });
    expect(within(dialog).getByText(SUBMISSION_HELP)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create task" })).toHaveAccessibleDescription(SUBMISSION_HELP);
  });
});
