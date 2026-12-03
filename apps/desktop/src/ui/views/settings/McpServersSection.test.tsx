import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import type { McpServerWire } from "../../../daemon/types";
import { FakeDaemon, until } from "../../../test/fakeDaemon";
import { createServices } from "../../createServices";
import { ServicesProvider } from "../../services";
import { McpServersSection } from "./McpServersSection";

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

const GIT: McpServerWire = {
  id: "mcp-2",
  name: "git",
  transport: {
    kind: "stdio",
    command: "npx",
    args: ["-y", "@modelcontextprotocol/server-git"],
    env_names: ["GITHUB_TOKEN"],
  },
  scope: { kind: "machine" },
  enabled: false,
  created_at_ms: NOW,
  updated_at_ms: NOW,
};

const stops: Array<() => void> = [];
afterEach(() => {
  cleanup();
  while (stops.length) stops.pop()!();
});

interface TransportInput {
  kind: "http" | "sse" | "stdio";
  url?: string;
  command?: string;
  args?: string[];
  headers?: Array<{ name: string }>;
  env?: Array<{ name: string }>;
}

// The daemon keeps names only, so the fake stores what the real daemon would return.
function storedTransport(input: TransportInput): McpServerWire["transport"] {
  if (input.kind === "stdio") {
    return {
      kind: "stdio",
      command: input.command ?? "",
      args: input.args ?? [],
      env_names: (input.env ?? []).map((item) => item.name),
    };
  }
  const headerNames = (input.headers ?? []).map((item) => item.name);
  return input.kind === "sse"
    ? { kind: "sse", url: input.url ?? "", header_names: headerNames }
    : { kind: "http", url: input.url ?? "", header_names: headerNames };
}

interface Options {
  servers?: McpServerWire[];
  configure?: (fake: FakeDaemon) => void;
}

async function renderSection({ servers = [ATLASSIAN, GIT], configure }: Options = {}) {
  const fake = new FakeDaemon();
  fake.approver = true;
  const current = servers.map((item) => ({ ...item }));

  fake.stub("mcp_servers.list", () => ({ servers: current.map((item) => ({ ...item })) }));
  fake.stub("mcp_servers.add", (params: Record<string, unknown>) => {
    const created: McpServerWire = {
      id: `mcp-${current.length + 1}`,
      name: String(params.name),
      transport: storedTransport(params.transport as TransportInput),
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
  stops.push(() => {
    services.connection.stop();
    services.data.dispose();
  });
  services.connection.start();
  await until(() => services.connection.getSnapshot().status === "connected", "connected");
  render(
    <ServicesProvider services={services}>
      <McpServersSection />
    </ServicesProvider>,
  );
  const user = userEvent.setup();
  return { fake, user };
}

describe("McpServersSection", () => {
  it("hides quietly when daemon lacks mcp_servers capability", async () => {
    const { fake } = await renderSection({ configure: (daemon) => (daemon.unknownCapabilities = ["mcp_servers"]) });
    expect(screen.queryByRole("region", { name: "MCP servers" })).not.toBeInTheDocument();
    expect(fake.calls.some((c) => c.method === "mcp_servers.list")).toBe(false);
  });

  it("lists configured servers with header and variable names but never their values", async () => {
    await renderSection();
    const list = await screen.findByRole("list", { name: "MCP servers" });
    expect(within(list).getByText("https://mcp.atlassian.com/v1/mcp")).toBeInTheDocument();
    expect(within(list).getByText("Headers: Authorization")).toBeInTheDocument();
    expect(within(list).getByText("Environment: GITHUB_TOKEN")).toBeInTheDocument();
    expect(screen.getByRole("switch", { name: "Enabled: atlassian" })).toBeChecked();
    expect(screen.getByRole("switch", { name: "Enabled: git" })).not.toBeChecked();
  });

  it("adds an HTTP server with an Authorization header, sends the value once, and never shows it again", async () => {
    const { fake, user } = await renderSection({ servers: [] });
    await user.click(await screen.findByRole("button", { name: "Add MCP server" }));
    const dialog = screen.getByRole("dialog", { name: "Add MCP server" });
    await user.type(within(dialog).getByLabelText("Name"), "atlassian");
    await user.type(within(dialog).getByLabelText("Address"), "https://mcp.atlassian.com/v1/mcp");
    await user.click(within(dialog).getByRole("button", { name: "Add header" }));
    await user.type(within(dialog).getByLabelText("Header 1 name"), "Authorization");
    await user.type(within(dialog).getByLabelText("Header 1 value"), "Bearer secret-token");
    await user.click(within(dialog).getByRole("button", { name: "Save server" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(fake.calls.find((c) => c.method === "mcp_servers.add")?.params).toMatchObject({
      name: "atlassian",
      transport: {
        kind: "http",
        url: "https://mcp.atlassian.com/v1/mcp",
        headers: [{ name: "Authorization", value: "Bearer secret-token" }],
      },
      scope: { kind: "machine" },
      enabled: true,
    });
    expect(await screen.findByText("Added atlassian.")).toBeInTheDocument();
    const list = await screen.findByRole("list", { name: "MCP servers" });
    expect(within(list).getByText("Headers: Authorization")).toBeInTheDocument();
    expect(document.body).not.toHaveTextContent("Bearer secret-token");
  });

  it("adds a stdio server with verbatim arguments and environment variables including empty values", async () => {
    const { fake, user } = await renderSection({ servers: [] });
    await user.click(await screen.findByRole("button", { name: "Add MCP server" }));
    const dialog = screen.getByRole("dialog", { name: "Add MCP server" });
    await user.type(within(dialog).getByLabelText("Name"), "git");
    await user.selectOptions(within(dialog).getByLabelText("Transport"), "stdio");
    await user.type(within(dialog).getByLabelText("Command"), "npx");
    await user.click(within(dialog).getByRole("button", { name: "Add argument" }));
    await user.type(within(dialog).getByLabelText("Argument 1"), "-y");
    await user.click(within(dialog).getByRole("button", { name: "Add argument" }));
    await user.type(within(dialog).getByLabelText("Argument 2"), "@modelcontextprotocol/server-git");
    await user.click(within(dialog).getByRole("button", { name: "Add argument" }));
    await user.click(within(dialog).getByRole("button", { name: "Add variable" }));
    await user.type(within(dialog).getByLabelText("Variable 1 name"), "GITHUB_TOKEN");
    await user.type(within(dialog).getByLabelText("Variable 1 value"), " ghp_secret ");
    await user.click(within(dialog).getByRole("button", { name: "Add variable" }));
    await user.type(within(dialog).getByLabelText("Variable 2 name"), "NO_COLOR");
    await user.click(within(dialog).getByRole("button", { name: "Save server" }));

    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(fake.calls.find((c) => c.method === "mcp_servers.add")?.params).toMatchObject({
      name: "git",
      transport: {
        kind: "stdio",
        command: "npx",
        args: ["-y", "@modelcontextprotocol/server-git", ""],
        env: [
          { name: "GITHUB_TOKEN", value: " ghp_secret " },
          { name: "NO_COLOR", value: "" },
        ],
      },
    });
    expect(await screen.findByText("Added git.")).toBeInTheDocument();
  });

  it("turns a server off from its switch", async () => {
    const { fake, user } = await renderSection();
    await user.click(await screen.findByRole("switch", { name: "Enabled: atlassian" }));
    await waitFor(() => expect(screen.getByRole("switch", { name: "Enabled: atlassian" })).not.toBeChecked());
    expect(fake.calls.find((c) => c.method === "mcp_servers.set_enabled")?.params).toMatchObject({
      server_id: "mcp-1",
      enabled: false,
    });
  });

  it("removes a server", async () => {
    const { fake, user } = await renderSection();
    await user.click(await screen.findByRole("button", { name: "Remove MCP server: atlassian" }));
    expect(await screen.findByText("Removed atlassian.")).toBeInTheDocument();
    expect(fake.calls.find((c) => c.method === "mcp_servers.remove")?.params).toMatchObject({ server_id: "mcp-1" });
    await waitFor(() => expect(screen.queryByRole("switch", { name: "Enabled: atlassian" })).not.toBeInTheDocument());
  });
});
