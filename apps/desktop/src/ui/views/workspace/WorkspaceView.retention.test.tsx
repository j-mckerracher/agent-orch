import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent, { type UserEvent } from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { createFixtureSources } from "../../../sources/fixtures";
import { populate } from "../../../sources/surfaces/testkit";
import { FakeDaemon } from "../../../test/fakeDaemon";
import { stubConversation } from "../../../test/m724Stubs";
import { createServices } from "../../createServices";
import { ServicesProvider, type Services } from "../../services";
import { WorkspaceView } from "./WorkspaceView";

const created: Services[] = [];
afterEach(() => {
  cleanup();
  for (const services of created.splice(0)) services.connection.stop();
});

async function pickGlobal(user: UserEvent) {
  const button = screen.getByRole("button", { name: /Choose conversation target/ });
  if (button.getAttribute("aria-expanded") !== "true") await user.click(button);
  await user.click(screen.getByRole("radio", { name: /Global orchestrator/ }));
}

/** The Global conversation on a live daemon whose `conversations.get` carries `retention_notice` as given. */
async function openGlobal(retentionNotice: { pruned_count: number; retention_days: number | null } | null) {
  const fake = populate(new FakeDaemon());
  const state = stubConversation(fake, "completed");
  state.retentionNotice = retentionNotice;
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
    sources: createFixtureSources(),
  });
  created.push(services);
  render(
    <ServicesProvider services={services}>
      <WorkspaceView />
    </ServicesProvider>,
  );
  services.connection.start();
  await waitFor(() => expect(services.connection.getSnapshot().status).toBe("connected"));
  const user = userEvent.setup();
  await pickGlobal(user);
  return user;
}

describe("retention notice in the conversation", () => {
  it("says_older_messages_were_removed_and_for_how_many_days_they_were_kept", async () => {
    await openGlobal({ pruned_count: 12, retention_days: 90 });
    expect(await screen.findByText("Older messages were removed (kept for 90 days).")).toBeInTheDocument();
  });

  it("says_older_messages_were_removed_without_a_period_when_they_are_kept_forever", async () => {
    await openGlobal({ pruned_count: 1, retention_days: null });
    expect(await screen.findByText("Older messages were removed.")).toBeInTheDocument();
  });

  it("shows_no_line_when_nothing_was_removed", async () => {
    await openGlobal({ pruned_count: 0, retention_days: 90 });
    expect(await screen.findByText("No messages yet")).toBeInTheDocument();
    expect(screen.queryByText(/Older messages were removed/)).not.toBeInTheDocument();
  });
});
