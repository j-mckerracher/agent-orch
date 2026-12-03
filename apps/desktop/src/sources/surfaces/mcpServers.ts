/**
 * Configured MCP servers (`mcp_servers.list`, `add`, `set_enabled`, `remove`) and the servers other AI tools configure (`mcp_servers.discover`).
 *
 * Live reads return `unsupported` when the daemon lacks `mcp_servers`; fixture data never calls a daemon or saves.
 * Header and environment values go to the daemon once, on add. The daemon returns only their names, so none is read back.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { DaemonError, asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type { McpServerTransportWire, McpServerWire } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type {
  DiscoveredMcpServer,
  McpDiscoverySnapshot,
  McpServer,
  McpServerInput,
  McpServerTransport,
  McpServerTransportInput,
  McpServersSnapshot,
  McpServersSurface,
  Provenance,
} from "./types";

export const MCP_SERVERS_METHODS = [
  "mcp_servers.list",
  "mcp_servers.add",
  "mcp_servers.set_enabled",
  "mcp_servers.remove",
  "mcp_servers.discover",
] as const;

export const FIXTURE_MCP_SERVER_NOTICE = "Fixture data: nothing was saved.";
const FIXTURE_MCP_SERVER_ID = "fixture:mcp-server-1";

function mapTransport(wire: McpServerTransportWire): McpServerTransport {
  if (wire.kind === "stdio") return { kind: "stdio", command: wire.command, args: wire.args, envNames: wire.env_names };
  return wire.kind === "sse"
    ? { kind: "sse", url: wire.url, headerNames: wire.header_names }
    : { kind: "http", url: wire.url, headerNames: wire.header_names };
}

export function mapMcpServer(wire: McpServerWire): McpServer {
  return {
    id: wire.id,
    name: wire.name,
    transport: mapTransport(wire.transport),
    scope: wire.scope.kind === "machine" ? { kind: "machine" } : { kind: "project", id: wire.scope.id },
    enabled: wire.enabled,
    createdAtMs: wire.created_at_ms,
    updatedAtMs: wire.updated_at_ms,
  };
}

// Names only: a fixture server never keeps a header or variable value.
function summarizeTransport(transport: McpServerTransportInput): McpServerTransport {
  if (transport.kind === "stdio") {
    return { kind: "stdio", command: transport.command, args: transport.args, envNames: transport.env.map((item) => item.name) };
  }
  const headerNames = transport.headers.map((item) => item.name);
  return transport.kind === "sse" ? { kind: "sse", url: transport.url, headerNames } : { kind: "http", url: transport.url, headerNames };
}

export function createLiveMcpServers(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker,
  now: () => number,
): McpServersSurface {
  async function write<T>(scope: string, fingerprint: string, send: (key: string) => Promise<T>): Promise<T> {
    const key = keys.keyFor(scope, fingerprint);
    try {
      const result = await send(key);
      keys.settle(scope, null);
      return result;
    } catch (error) {
      keys.settle(scope, asDaemonError(error));
      throw error;
    }
  }

  return {
    provenance,
    list: () =>
      liveRead(provenance, now, async (): Promise<McpServersSnapshot> => {
        const result = await connection.api().mcpServersList();
        return { servers: result.servers.map(mapMcpServer) };
      }),
    discover: () =>
      liveRead(provenance, now, async (): Promise<McpDiscoverySnapshot> => {
        const result = await connection.api().mcpServersDiscover();
        return {
          servers: result.servers.map((server) => ({
            name: server.name,
            source: server.source,
            sourceLabel: server.source_label,
            sourcePath: server.source_path,
            transport: mapTransport(server.transport),
          })),
          scannedSources: result.scanned_sources.map((source) => ({
            source: source.source,
            label: source.label,
            path: source.path,
            found: source.found,
            serverCount: source.server_count,
          })),
        };
      }),
    async add(input: McpServerInput) {
      const result = await write(`mcp_servers:add:${input.name}`, JSON.stringify(input), (key) =>
        connection.api().mcpServersAdd({
          idempotency_key: key,
          name: input.name,
          transport: input.transport,
          scope: input.scope,
          enabled: input.enabled,
        }),
      );
      return { simulated: false, provenance, notice: null, server: mapMcpServer(result.server) };
    },
    async setEnabled(serverId: string, enabled: boolean) {
      const result = await write(`mcp_servers:set_enabled:${serverId}`, String(enabled), (key) =>
        connection.api().mcpServersSetEnabled(serverId, enabled, key),
      );
      return { simulated: false, provenance, notice: null, server: mapMcpServer(result.server) };
    },
    async remove(serverId: string) {
      const result = await write(`mcp_servers:remove:${serverId}`, "remove", (key) =>
        connection.api().mcpServersRemove(serverId, key),
      );
      return { simulated: false, provenance, notice: null, serverId: result.server_id, removed: result.removed };
    },
  };
}

export function createFixtureMcpServers(scenario: SurfaceFixtureScenario, now: () => number): McpServersSurface {
  const provenance: Provenance = { kind: "fixture", id: "D17", fixture: "mcpServers" };
  const server: McpServer = {
    id: FIXTURE_MCP_SERVER_ID,
    name: "atlassian",
    transport: { kind: "http", url: "https://mcp.atlassian.com/v1/mcp", headerNames: ["Authorization"] },
    scope: { kind: "machine" },
    enabled: true,
    createdAtMs: now(),
    updatedAtMs: now(),
  };
  const notFound = new DaemonError("not-found", "Fixture data has no such MCP server.");

  return {
    provenance,
    list() {
      if (scenario === "loading") return new Promise(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: MCP servers are ${scenario}.`, observation(now())));
      }
      const servers = scenario === "empty" ? [] : [server];
      return Promise.resolve(okResult(provenance, { servers }, observation(now())));
    },
    discover() {
      if (scenario === "loading") return new Promise(() => undefined);
      if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
        return Promise.resolve(notOk(provenance, scenario, `Fixture scenario: MCP servers are ${scenario}.`, observation(now())));
      }
      const servers: DiscoveredMcpServer[] =
        scenario === "empty"
          ? []
          : [
              {
                name: "atlassian",
                source: "claude-code",
                sourceLabel: "Claude Code",
                sourcePath: "~/.claude.json",
                transport: { kind: "http", url: "https://mcp.atlassian.com/v1/mcp", headerNames: ["Authorization"] },
              },
              {
                name: "github",
                source: "codex",
                sourceLabel: "Codex",
                sourcePath: "~/.codex/config.toml",
                transport: { kind: "stdio", command: "npx", args: ["-y", "@modelcontextprotocol/server-github"], envNames: ["GITHUB_TOKEN"] },
              },
            ];
      const scannedSources = [
        { source: "claude-code", label: "Claude Code", path: "~/.claude.json" },
        { source: "codex", label: "Codex", path: "~/.codex/config.toml" },
      ].map((item) => ({ ...item, found: true, serverCount: servers.filter((server) => server.source === item.source).length }));
      return Promise.resolve(okResult(provenance, { servers, scannedSources }, observation(now())));
    },
    add(input: McpServerInput) {
      const at = now();
      const created: McpServer = {
        id: "fixture:mcp-server-new",
        name: input.name,
        transport: summarizeTransport(input.transport),
        scope: input.scope,
        enabled: input.enabled,
        createdAtMs: at,
        updatedAtMs: at,
      };
      return Promise.resolve({ simulated: true, provenance, notice: FIXTURE_MCP_SERVER_NOTICE, server: created });
    },
    setEnabled(serverId: string, enabled: boolean) {
      if (serverId !== FIXTURE_MCP_SERVER_ID) return Promise.reject(notFound);
      return Promise.resolve({
        simulated: true,
        provenance,
        notice: FIXTURE_MCP_SERVER_NOTICE,
        server: { ...server, enabled, updatedAtMs: now() },
      });
    },
    remove(serverId: string) {
      if (serverId !== FIXTURE_MCP_SERVER_ID) return Promise.reject(notFound);
      return Promise.resolve({ simulated: true, provenance, notice: FIXTURE_MCP_SERVER_NOTICE, serverId, removed: true });
    },
  };
}
