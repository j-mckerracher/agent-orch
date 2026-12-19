import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { DaemonError } from "../../../daemon/errors";
import type { ActionProposal } from "../../../sources/surfaces/types";
import { ActionCard, type ActionCardProps } from "./ActionCard";

const at = "2026-11-10T21:00:00Z";
const NAMES = new Map([["ws-1", "Alpha stream"]]);
const FOLDERS = new Map([["p-3fa9c1d2", "/work/alpha"]]);
const REASON = "This workstream does not declare alpha. Approve to run it once, or declare the repository first.";
const DECLARE = "Declare repository alpha on Alpha stream";

function waitingRetry(): ActionProposal {
  return {
    id: "proposal-1",
    turnId: "turn-1",
    index: 0,
    kind: "task.retry",
    params: { task_id: "task-1" },
    digest: "digest-1",
    dependsOn: null,
    state: "pending",
    resultRef: null,
    errorCode: null,
    denial: null,
    target: { taskTitle: "Retry the parser", taskState: "Failed" },
    updatedAt: at,
    cardReasonCode: "undeclared_repository",
    undeclaredRepository: { workstreamId: "ws-1", workstreamTitle: "Alpha stream", workstreamRevision: 2, projectCode: "p-3fa9c1d2", projectName: "alpha" },
  };
}

function renderCard(over: Partial<ActionCardProps> = {}) {
  const onDecide = vi.fn();
  const onDeclareRepository = vi.fn(async () => undefined);
  render(
    <ActionCard
      proposal={waitingRetry()}
      parent={null}
      names={NAMES}
      projectFolders={FOLDERS}
      scope={null}
      taskRoute={() => null}
      live
      canDecide
      connected
      approver
      deciding={false}
      notice={null}
      error={null}
      onDecide={onDecide}
      onDeclareRepository={onDeclareRepository}
      {...over}
    />,
  );
  return { onDecide, onDeclareRepository };
}

describe("ActionCard for a registration", () => {
  const registration = {
    ...waitingRetry(),
    kind: "project.register",
    state: "executed",
    params: { path: "/work/alpha" },
    target: { registered: true, projectName: "alpha" },
    resultRef: "p-3fa9c1d2",
    cardReasonCode: undefined,
    undeclaredRepository: undefined,
  };

  it("does not show Added before projects.list confirms the repository", () => {
    renderCard({ proposal: registration, projectFolders: new Map() });
    expect(screen.getByRole("article")).not.toHaveTextContent("Added");
    expect(screen.getByRole("article")).toHaveTextContent("Repositories");
  });

  it("shows the folder from projects.list for a card with no display metadata", () => {
    renderCard({ proposal: { ...registration, target: null, params: {} } });
    expect(screen.getByRole("article")).toHaveTextContent("Added the repository “alpha”.");
  });
});

describe("ActionCard for a repository its workstream does not declare", () => {
  it("names the repository and the workstream, warns with the reason, and keeps Approve and Declare repository on", () => {
    renderCard();
    const facts = screen.getByRole("article").querySelector("dl") as HTMLElement;
    expect(within(facts).getByText("Repository")).toBeInTheDocument();
    expect(within(facts).getByText("alpha")).toBeInTheDocument();
    expect(within(facts).getByText("Workstream")).toBeInTheDocument();
    expect(within(facts).getByText("Alpha stream")).toBeInTheDocument();
    expect(screen.getByText(REASON)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /^Approve:/ })).toBeEnabled();
    expect(screen.getByRole("button", { name: DECLARE })).toBeEnabled();
  });

  it("asks for the repository to be declared, and never decides the card", async () => {
    const user = userEvent.setup();
    const { onDecide, onDeclareRepository } = renderCard();
    await user.click(screen.getByRole("button", { name: DECLARE }));
    expect(onDeclareRepository).toHaveBeenCalledWith("ws-1", 2, "/work/alpha");
    expect(onDecide).not.toHaveBeenCalled();
  });

  it("decides the card with Approve, and never declares the repository", async () => {
    const user = userEvent.setup();
    const { onDecide, onDeclareRepository } = renderCard();
    await user.click(screen.getByRole("button", { name: /^Approve:/ }));
    expect(onDecide).toHaveBeenCalledWith("approve");
    expect(onDeclareRepository).not.toHaveBeenCalled();
  });

  it("says why a declare was refused, beside the card", async () => {
    const user = userEvent.setup();
    renderCard({
      onDeclareRepository: vi.fn(async () => {
        throw new DaemonError("conflict", "stale revision");
      }),
    });
    await user.click(screen.getByRole("button", { name: DECLARE }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The record is not in a state that allows this action.");
  });

  it("says the repository was declared, beside the card", async () => {
    const user = userEvent.setup();
    renderCard();
    await user.click(screen.getByRole("button", { name: DECLARE }));
    expect(await screen.findByText(/Declared repository/)).toBeInTheDocument();
  });

  it("offers no Declare repository button when the daemon sent no folder for the repository", () => {
    renderCard({ projectFolders: new Map() });
    expect(screen.queryByRole("button", { name: DECLARE })).toBeNull();
    expect(screen.getByRole("button", { name: /^Approve:/ })).toBeEnabled();
  });
});
