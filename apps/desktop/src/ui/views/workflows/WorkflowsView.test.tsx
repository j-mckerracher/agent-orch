import { cleanup, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { resetWorkflowsViewStateForTests, WorkflowsView } from "./WorkflowsView";

afterEach(() => {
  cleanup();
  resetWorkflowsViewStateForTests();
});

function mountWorkflows() {
  const services = createServices({ initialRoute: { name: "global", view: "workflows" } });
  const user = userEvent.setup();
  render(
    <ServicesProvider services={services}>
      <WorkflowsView />
    </ServicesProvider>,
  );
  return { services, user };
}

describe("WorkflowsView", () => {
  it("renders all three built-in workflow cards", async () => {
    mountWorkflows();
    expect(screen.getByRole("heading", { level: 1, name: "Workflows" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Create Jira work items" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Capture lessons" })).toBeInTheDocument();
    expect(screen.getByRole("heading", { level: 2, name: "Audit saved lessons" })).toBeInTheDocument();
    expect(await screen.findByRole("option", { name: /DPES/ })).toBeInTheDocument();
  });

  it("keeps draft text and clears approval when switching Jira projects", async () => {
    const { user } = mountWorkflows();
    const projectSelect = await screen.findByRole("combobox", { name: "Jira project" });
    await screen.findByRole("option", { name: /MCAO/ });

    const notes = screen.getByRole("textbox", { name: "Rough notes" });
    await user.type(notes, "Add sidebar workflows launcher");

    const summary = screen.getByRole("textbox", { name: "Item 1 summary" });
    await user.type(summary, "Workflows sidebar");

    const approveBox = screen.getByRole("checkbox", { name: /Approve creating this exact batch/i });
    await user.click(approveBox);
    expect(approveBox).toBeChecked();

    await user.selectOptions(projectSelect, "MCAO");
    expect(notes).toHaveValue("Add sidebar workflows launcher");
    expect(summary).toHaveValue("Workflows sidebar");
    expect(approveBox).not.toBeChecked();
  });

  it("highlights Blocked pending clarification and numbered open questions in the approval preview", async () => {
    const { user } = mountWorkflows();
    await screen.findByRole("option", { name: /DPES/ });

    await user.type(screen.getByRole("textbox", { name: "Item 1 summary" }), "Clarify transport");
    await user.selectOptions(screen.getByRole("combobox", { name: "Item 1 readiness" }), "blocked_pending_clarification");
    await user.type(
      screen.getByRole("textbox", { name: "Item 1 open questions" }),
      "Which Jira site?\nShould Epics be allowed?",
    );

    const preview = screen.getByTestId("jira-approval-preview");
    expect(within(preview).getAllByText("Blocked pending clarification").length).toBeGreaterThan(0);
    expect(within(preview).getByText("Which Jira site?")).toBeInTheDocument();
    expect(within(preview).getByText("Should Epics be allowed?")).toBeInTheDocument();
  });

  it("runs Capture lessons sweep and Audit saved lessons actions", async () => {
    const { user, services } = mountWorkflows();

    await user.click(screen.getByRole("button", { name: "Run fleet-wide sweep" }));
    const captureOut = await screen.findByTestId("capture-lessons-result");
    expect(within(captureOut).getByText(/No new activity since last checkpoint/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Start fleet-wide audit" }));
    const auditOut = await screen.findByTestId("audit-lessons-result");
    expect(within(auditOut).getByText(/Still valid: 1/)).toBeInTheDocument();
    expect(within(auditOut).getByText(/Outdated \/ replaced: 1/)).toBeInTheDocument();
    expect(within(auditOut).getByText(/Unverified: 1/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Open in Review" }));
    expect(services.router.getSnapshot()).toEqual({ name: "global", view: "review" });
  });

  it("preserves Jira draft and code context across unmount and remount", async () => {
    const services = createServices({ initialRoute: { name: "global", view: "workflows" } });
    const user = userEvent.setup();
    const first = render(
      <ServicesProvider services={services}>
        <WorkflowsView />
      </ServicesProvider>,
    );
    await screen.findByRole("option", { name: /DPES/ });
    await user.type(screen.getByRole("textbox", { name: "Rough notes" }), "Draft survives navigation");
    await user.type(screen.getByRole("textbox", { name: "Item 1 summary" }), "Persistent summary");
    first.unmount();

    render(
      <ServicesProvider services={services}>
        <WorkflowsView />
      </ServicesProvider>,
    );
    expect(screen.getByRole("textbox", { name: "Rough notes" })).toHaveValue("Draft survives navigation");
    expect(screen.getByRole("textbox", { name: "Item 1 summary" })).toHaveValue("Persistent summary");
  });

  it("clears already-created drafts after publishing so retries do not duplicate them", async () => {
    const { user } = mountWorkflows();
    await screen.findByRole("option", { name: /DPES/ });

    const summary = screen.getByRole("textbox", { name: "Item 1 summary" });
    await user.type(summary, "Create once");
    await user.click(screen.getByRole("checkbox", { name: /Approve creating this exact batch/i }));
    await user.click(screen.getByRole("button", { name: "Create in Jira" }));

    expect(await screen.findByTestId("jira-publish-results")).toBeInTheDocument();
    expect(screen.getByRole("textbox", { name: "Item 1 summary" })).toHaveValue("");
  });
});
