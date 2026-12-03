import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { CliGrantWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { CliPermissionsSection } from "./CliPermissionsSection";
import { projectCode } from "./projectCode";

const PROJECT = "/work/repo";
const CODE = projectCode(PROJECT);
const NOW = Date.now();

const POLICY = {
  guarded_clis: ["gh", "az", "gcloud", "aws", "kubectl", "terraform"],
  durations: ["1h", "1d", "30d", "6m", "1y", "forever"],
};

const ACTIVE_GRANT: CliGrantWire = {
  id: "cli-grant-1",
  cli: "gh",
  scope: { kind: "machine" },
  duration: "30d",
  created_at_ms: NOW,
  expires_at_ms: NOW + 30 * 24 * 3600_000,
  revoked_at_ms: null,
  status: "active",
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

interface Options {
  approver?: boolean | null;
  grants?: CliGrantWire[];
  configure?: (fake: FakeDaemon) => void;
}

async function renderSection({ approver = true, grants = [ACTIVE_GRANT], configure }: Options = {}) {
  const fake = new FakeDaemon();
  fake.approver = approver;
  fake.projects = [{ id: PROJECT }];
  const current = [...grants];

  fake.stub("cli_permissions.list", () => ({ grants: current, more: false, policy: POLICY }));
  fake.stub("cli_permissions.grant", (params: Record<string, unknown>) => {
    const scope = params.scope as { kind: "machine" } | { kind: "project"; id: string };
    const duration = params.duration as string;
    const created: CliGrantWire = {
      id: `cli-grant-${current.length + 1}`,
      cli: String(params.cli),
      scope: scope.kind === "project" ? { kind: "project", id: scope.id, label: "repo" } : { kind: "machine" },
      duration,
      created_at_ms: NOW,
      expires_at_ms: duration === "forever" ? null : NOW + 3600_000,
      revoked_at_ms: null,
      status: "active",
    };
    current.push(created);
    return { grant: created };
  });
  fake.stub("cli_permissions.revoke", (params: Record<string, unknown>) => {
    const target = current.find((item) => item.id === params.grant_id) ?? ACTIVE_GRANT;
    target.status = "revoked";
    target.revoked_at_ms = NOW;
    return { grant: { ...target } };
  });

  configure?.(fake);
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
  render(
    <ServicesProvider services={services}>
      <CliPermissionsSection />
    </ServicesProvider>,
  );
  const user = userEvent.setup();
  return { fake, user };
}

describe("CliPermissionsSection", () => {
  it("hides quietly when daemon lacks cli_permissions capability", async () => {
    await renderSection({ configure: (daemon) => (daemon.unknownCapabilities = ["cli_permissions"]) });
    await new Promise((resolve) => setTimeout(resolve, 60));
    expect(screen.queryByRole("region", { name: "CLI permissions" })).not.toBeInTheDocument();
  });

  it("lists active CLI permissions with scope, expiry, status, and stance notes", async () => {
    await renderSection();
    const list = await screen.findByRole("list", { name: "CLI permissions" });
    expect(within(list).getByText("gh")).toBeInTheDocument();
    expect(within(list).getByText("All repositories")).toBeInTheDocument();
    expect(within(list).getByText("Active")).toBeInTheDocument();
    expect(screen.getByText(/Codex does not enforce per-CLI blocks/i)).toBeInTheDocument();
  });

  it("grants a timed machine-wide CLI permission and a forever project-scoped permission", async () => {
    const { fake, user } = await renderSection({ grants: [] });
    await user.click(await screen.findByRole("button", { name: "Allow CLI" }));
    const dialog = screen.getByRole("dialog", { name: "Allow CLI" });

    await user.type(within(dialog).getByLabelText("CLI"), "aws");
    await user.selectOptions(within(dialog).getByLabelText("Duration"), "1d");
    await user.click(within(dialog).getByRole("button", { name: "Save permission" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    const grantCall1 = fake.calls.find((c) => c.method === "cli_permissions.grant");
    expect(grantCall1?.params).toMatchObject({
      cli: "aws",
      scope: { kind: "machine" },
      duration: "1d",
    });

    await user.click(screen.getByRole("button", { name: "Allow CLI" }));
    const dialog2 = screen.getByRole("dialog", { name: "Allow CLI" });
    expect(within(dialog2).getByLabelText("CLI")).toHaveValue("");
    await user.type(within(dialog2).getByLabelText("CLI"), "kubectl");
    await user.selectOptions(within(dialog2).getByLabelText("Duration"), "forever");
    await user.click(within(dialog2).getByRole("radio", { name: "One repository" }));
    await waitFor(() => expect(within(dialog2).getAllByRole("option", { name: "repo" })).toHaveLength(1));
    await user.selectOptions(within(dialog2).getByLabelText("Repository"), CODE);
    await user.click(within(dialog2).getByRole("button", { name: "Save permission" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    const grantCalls = fake.calls.filter((c) => c.method === "cli_permissions.grant");
    expect(grantCalls[1]?.params).toMatchObject({
      cli: "kubectl",
      scope: { kind: "project", id: CODE },
      duration: "forever",
    });
  });

  it("allows a CLI outside the guarded list by name", async () => {
    const { fake, user } = await renderSection({ grants: [] });
    await user.click(await screen.findByRole("button", { name: "Allow CLI" }));
    const dialog = screen.getByRole("dialog", { name: "Allow CLI" });

    await user.type(within(dialog).getByLabelText("CLI"), " docker ");
    await user.click(within(dialog).getByRole("button", { name: "Save permission" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(fake.calls.find((c) => c.method === "cli_permissions.grant")?.params).toMatchObject({
      cli: "docker",
      scope: { kind: "machine" },
    });
  });

  it("blocks Save for a name that is not a valid CLI name", async () => {
    const { fake, user } = await renderSection({ grants: [] });
    await user.click(await screen.findByRole("button", { name: "Allow CLI" }));
    const dialog = screen.getByRole("dialog", { name: "Allow CLI" });

    await user.type(within(dialog).getByLabelText("CLI"), "gh pr");

    expect(within(dialog).getByRole("button", { name: "Save permission" })).toBeDisabled();
    expect(within(dialog).getByText("Enter a CLI name using letters, digits, - or _.")).toBeInTheDocument();
    expect(fake.calls.some((c) => c.method === "cli_permissions.grant")).toBe(false);
  });

  it("revokes an active CLI permission", async () => {
    const { fake, user } = await renderSection();
    const revokeBtn = await screen.findByRole("button", { name: /Revoke CLI permission: gh/ });
    await user.click(revokeBtn);
    await waitFor(() =>
      expect(screen.getByRole("status", { name: "CLI permissions result" })).toHaveTextContent("Revoked gh."),
    );
    const revokeCall = fake.calls.find((c) => c.method === "cli_permissions.revoke");
    expect(revokeCall?.params).toMatchObject({ grant_id: "cli-grant-1" });
  });
});
