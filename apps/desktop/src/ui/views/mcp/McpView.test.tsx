import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { McpServerWire } from "../../../daemon/types";
import type { McpServersSurface } from "../../../sources/surfaces/types";
import { FakeDaemon, StubRpcError, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { McpView } from "./McpView";

const NOW = Date.now();

const ATLASSIAN: McpServerWire = {
  id: "mcp-1",
  name: "atlassian",
  transport: { kind: "http", url: "https://mcp.atlassian.com/v1/mcp", header_names: ["Authorization"] },
  scope: { kind: "machine" },
  enabled: true,
  created_at_ms: NOW,
  updated_at_ms: NOW,
};

// What `mcp_servers.discover` returns: names only, from the config files of two other tools.
const FOUND = {
  servers: [
    {
      name: "atlassian",
      source: "claude-code",
      source_label: "Claude Code",
      source_path: "~/.claude.json",
      transport: { kind: "http", url: "https://mcp.atlassian.com/v1/mcp", header_names: ["Authorization"] },
    },
    {
      name: "github",
      source: "codex",
      source_label: "Codex",
      source_path: "~/.codex/config.toml",
      transport: {
        kind: "stdio",
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-github"],
        env_names: ["GITHUB_TOKEN"],
      },
    },
  ],
  scanned_sources: [
    { source: "claude-code", label: "Claude Code", path: "~/.claude.json", found: true, server_count: 1 },
    { source: "codex", label: "Codex", path: "~/.codex/config.toml", found: true, server_count: 1 },
  ],
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

/** The daemon fake answers at once; this holds `setEnabled` until `gate` resolves, so a change can stay pending. */
function gatedSetEnabled(base: McpServersSurface, gate: Promise<void>): McpServersSurface {
  return {
    ...base,
    setEnabled: async (serverId, enabled) => {
      await gate;
      return base.setEnabled(serverId, enabled);
    },
  };
}

interface Options {
  configured?: McpServerWire[];
  configure?: (fake: FakeDaemon) => void;
  /** Holds the Enabled switch's change until this resolves, so a test can see it pending. */
  switchGate?: Promise<void>;
}

async function renderView({ configured = [], configure, switchGate }: Options = {}) {
  const fake = new FakeDaemon();
  fake.approver = true;
  const current = configured.map((item) => ({ ...item }));

  fake.stub("mcp_servers.discover", FOUND);
  fake.stub("mcp_servers.list", () => ({ servers: current.map((item) => ({ ...item })) }));
  fake.stub("mcp_servers.add", (params: Record<string, unknown>) => {
    const transport = params.transport as { kind: string; url?: string; headers?: Array<{ name: string }> };
    const created: McpServerWire = {
      id: `mcp-${current.length + 1}`,
      name: String(params.name),
      transport: { kind: "http", url: transport.url ?? "", header_names: (transport.headers ?? []).map((item) => item.name) },
      scope: params.scope as McpServerWire["scope"],
      enabled: params.enabled !== false,
      created_at_ms: NOW,
      updated_at_ms: NOW,
    };
    current.push(created);
    return { server: created, created: true };
  });
  fake.stub("mcp_servers.set_enabled", (params: Record<string, unknown>) => {
    const target = current.find((item) => item.id === params.server_id)!;
    target.enabled = params.enabled === true;
    return { server: { ...target } };
  });
  fake.stub("mcp_servers.remove", (params: Record<string, unknown>) => {
    const index = current.findIndex((item) => item.id === params.server_id);
    if (index >= 0) current.splice(index, 1);
    return { removed: index >= 0, server_id: String(params.server_id) };
  });

  configure?.(fake);
  const services = createServices({
    connector: fake,
    connection: { backoffMs: [5], requestTimeoutMs: 250 },
    data: { coalesceMs: 10 },
  });
  if (switchGate) services.surfaces.mcpServers = gatedSetEnabled(services.surfaces.mcpServers, switchGate);
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <McpView />
    </ServicesProvider>,
  );
  return { fake, user: userEvent.setup() };
}

describe("McpView", () => {
  it("lists the servers other tools configure, and marks the ones already configured", async () => {
    await renderView({ configured: [ATLASSIAN] });
    const found = await screen.findByRole("list", { name: "Servers on this machine" });
    expect(within(found).getByText("Claude Code")).toBeInTheDocument();
    expect(within(found).getByText("Environment: GITHUB_TOKEN")).toBeInTheDocument();
    expect(within(found).getByText("Configured")).toBeInTheDocument();
    expect(within(found).getByRole("button", { name: "Add github to MCAO" })).toBeEnabled();
    expect(within(found).queryByRole("button", { name: "Add atlassian to MCAO" })).not.toBeInTheDocument();
  });

  it("searches by name, source and transport", async () => {
    const { user } = await renderView();
    const search = await screen.findByRole("searchbox", { name: "Search MCP servers" });
    await user.type(search, "codex");
    expect(within(screen.getByRole("list", { name: "Servers on this machine" })).getAllByRole("listitem")).toHaveLength(1);
    await user.clear(search);
    await user.type(search, "http");
    const found = screen.getByRole("list", { name: "Servers on this machine" });
    expect(within(found).getAllByRole("listitem")).toHaveLength(1);
    expect(within(found).getByText("atlassian")).toBeInTheDocument();
    await user.clear(search);
    await user.type(search, "zzz");
    expect(screen.getByText("No servers match your search.")).toBeInTheDocument();
  });

  it("fills the Add form from a found server and saves once its secret value is typed", async () => {
    const { fake, user } = await renderView();
    await user.click(await screen.findByRole("button", { name: "Add github to MCAO" }));
    const dialog = screen.getByRole("dialog", { name: "Add MCP server" });
    expect(within(dialog).getByLabelText("Name")).toHaveValue("github");
    expect(within(dialog).getByLabelText("Transport")).toHaveValue("stdio");
    expect(within(dialog).getByLabelText("Command")).toHaveValue("npx");
    expect(within(dialog).getByLabelText("Argument 2")).toHaveValue("@modelcontextprotocol/server-github");
    expect(within(dialog).getByLabelText("Variable 1 name")).toHaveValue("GITHUB_TOKEN");
    const save = within(dialog).getByRole("button", { name: "Save server" });
    expect(save).toBeDisabled();
    await user.type(within(dialog).getByLabelText("Variable 1 value"), "ghp_secret");
    await user.click(save);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(fake.calls.find((c) => c.method === "mcp_servers.add")?.params).toMatchObject({
      name: "github",
      transport: {
        kind: "stdio",
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-github"],
        env: [{ name: "GITHUB_TOKEN", value: "ghp_secret" }],
      },
      scope: { kind: "machine" },
      enabled: true,
    });
    expect(await screen.findByText("Added github.")).toBeInTheDocument();
  });

  it("says why the servers on this computer could not be read", async () => {
    await renderView({
      configure: (fake) =>
        fake.stub("mcp_servers.discover", () => {
          throw new StubRpcError(-32603, "config file is locked");
        }),
    });
    expect(await screen.findByText(/could not be read.*config file is locked/)).toBeInTheDocument();
  });

  it("reads nothing on this computer without the approver, and disables Add", async () => {
    const { fake } = await renderView({ configure: (daemon) => (daemon.approver = false) });
    expect(await screen.findByText(/This app did not start the orchestrator service/)).toBeInTheDocument();
    expect(fake.calls.some((c) => c.method === "mcp_servers.discover")).toBe(false);
    expect(screen.getByRole("button", { name: "Add MCP server" })).toBeDisabled();
  });

  it("switches and removes a configured server from the Configured tab", async () => {
    const { fake, user } = await renderView({ configured: [ATLASSIAN] });
    await user.click(await screen.findByRole("tab", { name: "Configured" }));
    await user.click(await screen.findByRole("switch", { name: "Enabled: atlassian" }));
    await waitFor(() => expect(screen.getByRole("switch", { name: "Enabled: atlassian" })).not.toBeChecked());
    expect(fake.calls.find((c) => c.method === "mcp_servers.set_enabled")?.params).toMatchObject({
      server_id: "mcp-1",
      enabled: false,
    });
    await user.click(screen.getByRole("button", { name: "Remove MCP server: atlassian" }));
    expect(await screen.findByText("Removed atlassian.")).toBeInTheDocument();
  });

  it("holds a switch while its change is saved, and says so in its row", async () => {
    let open!: () => void;
    const switchGate = new Promise<void>((resolve) => (open = resolve));
    const { user } = await renderView({ configured: [ATLASSIAN], switchGate });
    await user.click(await screen.findByRole("tab", { name: "Configured" }));
    const row = within(await screen.findByRole("list", { name: "Configured MCP servers" })).getByRole("listitem");
    await user.click(within(row).getByRole("switch", { name: "Enabled: atlassian" }));
    expect(within(row).getByRole("switch", { name: "Enabled: atlassian" })).toBeDisabled();
    expect(within(row).getByRole("status")).toHaveTextContent("Turning off…");
    open();
    await waitFor(() => expect(within(row).getByRole("switch", { name: "Enabled: atlassian" })).not.toBeChecked());
  });

  it("says in its row that a switch change was saved", async () => {
    const { fake, user } = await renderView({ configured: [ATLASSIAN] });
    await user.click(await screen.findByRole("tab", { name: "Configured" }));
    const row = within(await screen.findByRole("list", { name: "Configured MCP servers" })).getByRole("listitem");
    await user.click(within(row).getByRole("switch", { name: "Enabled: atlassian" }));
    expect(await within(row).findByText("Disabled atlassian.")).toBeInTheDocument();
    expect(fake.callsTo("mcp_servers.set_enabled")).toHaveLength(1);
  });

  it("says in its row when a switch change fails, and retries it", async () => {
    const { fake, user } = await renderView({
      configured: [ATLASSIAN],
      configure: (daemon) => daemon.failNext("mcp_servers.set_enabled", { code: -32603, message: "config file is locked" }),
    });
    await user.click(await screen.findByRole("tab", { name: "Configured" }));
    const row = within(await screen.findByRole("list", { name: "Configured MCP servers" })).getByRole("listitem");
    await user.click(within(row).getByRole("switch", { name: "Enabled: atlassian" }));
    const failed = await within(row).findByRole("alert");
    expect(failed).toHaveTextContent("Could not change atlassian.");
    await user.click(within(failed).getByRole("button", { name: "Retry" }));
    expect(await within(row).findByText("Disabled atlassian.")).toBeInTheDocument();
    expect(fake.callsTo("mcp_servers.set_enabled")).toHaveLength(2);
  });
});
