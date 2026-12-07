import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { AddMcpServerDialog } from "./AddMcpServerDialog";
import type { McpDraft } from "./McpServerControls";

const NOW = Date.now();
const DRAFT: McpDraft = {
  name: "atlassian",
  transport: "http",
  url: "https://mcp.atlassian.com/v1/mcp",
  command: "",
  args: [],
  secretNames: [],
};
const SAVE_FAILED = "Could not add the MCP server. Check the details and try again.";
// A save shows its result at least 400 ms after it starts, so waits for that result outlast the default 1 s.
const SAVE_WAIT = { timeout: 3000 };

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

async function renderDialog() {
  const fake = new FakeDaemon();
  fake.approver = true;
  fake.stub("mcp_servers.add", (params: Record<string, unknown>) => ({
    server: {
      id: "mcp-1",
      name: String(params.name),
      transport: { kind: "http", url: DRAFT.url, header_names: [] },
      scope: { kind: "machine" },
      enabled: true,
      created_at_ms: NOW,
      updated_at_ms: NOW,
    },
    created: true,
  }));
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
  });
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");

  // Bound before the spy replaces `add`, so a call that goes through is counted once.
  const surface = services.surfaces.mcpServers;
  const answer = surface.add.bind(surface);
  const add = vi.spyOn(surface, "add");
  const onClose = vi.fn();
  const onSaved = vi.fn();
  render(
    <ServicesProvider services={services}>
      <AddMcpServerDialog draft={DRAFT} onClose={onClose} onSaved={onSaved} />
    </ServicesProvider>,
  );
  return {
    add,
    onClose,
    onSaved,
    dialog: screen.getByRole("dialog", { name: "Add MCP server" }),
    user: userEvent.setup(),
    /** The next add waits until the returned function runs, then reaches the fake daemon. */
    holdNextAdd() {
      let release!: () => void;
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      add.mockImplementationOnce(async (input) => {
        await held;
        return answer(input);
      });
      return release;
    },
    /** The next add rejects. */
    refuseNextAdd() {
      add.mockRejectedValueOnce(new Error("refused"));
    },
  };
}

describe("AddMcpServerDialog save", () => {
  it("marks Save server busy and says Saving… in the footer while the add runs", async () => {
    const { add, onSaved, dialog, user, holdNextAdd } = await renderDialog();
    const saveButton = () => within(dialog).getByRole("button", { name: "Save server" });
    const release = holdNextAdd();

    await user.click(saveButton());

    expect(saveButton()).toHaveAttribute("aria-busy", "true");
    expect(within(dialog).getByRole("status")).toHaveTextContent("Saving…");
    release();
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1), SAVE_WAIT);
    await waitFor(() => expect(saveButton()).not.toHaveAttribute("aria-busy"), SAVE_WAIT);
    expect(add).toHaveBeenCalledTimes(1);
  });

  it("shows a refused save with Retry, and Retry adds the server again", async () => {
    const { add, onSaved, dialog, user, refuseNextAdd } = await renderDialog();
    const saveButton = () => within(dialog).getByRole("button", { name: "Save server" });
    refuseNextAdd();

    await user.click(saveButton());

    const alert = await within(dialog).findByRole("alert", {}, SAVE_WAIT);
    expect(alert).toHaveTextContent(SAVE_FAILED);
    await user.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1), SAVE_WAIT);
    await waitFor(() => expect(saveButton()).not.toHaveAttribute("aria-busy"), SAVE_WAIT);
    expect(add).toHaveBeenCalledTimes(2);
  });

  it("removes a refused result once a field is edited, so Retry cannot send the old values", async () => {
    const { dialog, user, refuseNextAdd } = await renderDialog();
    refuseNextAdd();
    await user.click(within(dialog).getByRole("button", { name: "Save server" }));
    await within(dialog).findByRole("alert", {}, SAVE_WAIT);

    await user.type(within(dialog).getByLabelText("Name"), "2");

    await waitFor(() => expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument());
  });

  it("saves once when Enter is pressed in a field, keeps focus in the dialog for Escape, and uses the same pending as Save server", async () => {
    const { add, onClose, onSaved, dialog, user, holdNextAdd } = await renderDialog();
    const saveButton = () => within(dialog).getByRole("button", { name: "Save server" });
    const release = holdNextAdd();

    await user.click(within(dialog).getByLabelText("Name"));
    await user.keyboard("{Enter}");

    expect(add).toHaveBeenCalledTimes(1);
    expect(saveButton()).toHaveAttribute("aria-busy", "true");
    expect(within(dialog).getByRole("status")).toHaveTextContent("Saving…");
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
    release();
    await waitFor(() => expect(onSaved).toHaveBeenCalledTimes(1), SAVE_WAIT);
    await waitFor(() => expect(saveButton()).not.toHaveAttribute("aria-busy"), SAVE_WAIT);
  });
});
