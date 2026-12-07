/**
 * The MCP server pieces Settings and the MCP view share: the draft an Add dialog starts from, the configured list
 * with its switch and remove, and the status line a remove or an add leaves behind.
 */
import { useRef, useState } from "react";
import type { DiscoveredMcpServer, McpServer, McpServerTransport } from "../../../sources/surfaces/types";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { basename } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { projectCode } from "../settings/projectCode";
import "../settings/SettingsView.css";

export type Transport = McpServer["transport"]["kind"];

export const TRANSPORT_LABEL: Record<Transport, string> = { http: "HTTP", sse: "SSE", stdio: "Stdio" };

/** What an Add dialog starts from: a blank form, or a server another tool configures (names only, no values). */
export interface McpDraft {
  name: string;
  transport: Transport;
  url: string;
  command: string;
  args: string[];
  /** Header names (HTTP, SSE) or variable names (Stdio). Their values are asked for: no value is read back. */
  secretNames: string[];
}

export const blankMcpDraft = (): McpDraft => ({ name: "", transport: "http", url: "", command: "", args: [], secretNames: [] });

export function draftFromDiscovered(server: DiscoveredMcpServer): McpDraft {
  const { transport } = server;
  if (transport.kind === "stdio") {
    return {
      name: server.name,
      transport: "stdio",
      url: "",
      command: transport.command,
      args: transport.args,
      secretNames: transport.envNames,
    };
  }
  return { name: server.name, transport: transport.kind, url: transport.url, command: "", args: [], secretNames: transport.headerNames };
}

export function endpointOf(transport: McpServerTransport): string {
  return transport.kind === "stdio" ? [transport.command, ...transport.args].join(" ") : transport.url;
}

export function secretNamesOf(transport: McpServerTransport): string[] {
  return transport.kind === "stdio" ? transport.envNames : transport.headerNames;
}

export function secretLabelOf(transport: McpServerTransport): string {
  return transport.kind === "stdio" ? "Environment" : "Headers";
}

/** Whether the servers are the daemon's (not fixture data), and whether this app may change them. */
export function useMcpAccess(): { live: boolean; locked: boolean } {
  const { surfaces } = useServices();
  const gate = useGate();
  const live = surfaces.mcpServers.provenance.kind === "daemon";
  return { live, locked: live && !(gate.connected && gate.connection.approver) };
}

export interface McpAnnouncement {
  kind: "ok" | "bad";
  text: string;
}

/** Enable and remove for a list of configured servers. A switch reports in its row; remove reports in the status line. */
export function useMcpServerActions(reload: () => void) {
  const { surfaces } = useServices();
  const { locked } = useMcpAccess();
  const [busy, setBusy] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<McpAnnouncement | null>(null);
  const working = useRef(false);

  const finish = (kind: McpAnnouncement["kind"], text: string, notice: string | null = null) =>
    setAnnouncement({ kind, text: notice === null ? text : `${text} ${notice}` });

  const toggle = async (server: McpServer): Promise<Outcome> => {
    if (locked || working.current) {
      throw new Error("Another MCP server change is already running. Try again.");
    }
    working.current = true;
    setBusy(`toggle:${server.id}`);
    try {
      const receipt = await surfaces.mcpServers.setEnabled(server.id, !server.enabled);
      reload();
      const text = `${receipt.server.enabled ? "Enabled" : "Disabled"} ${server.name}.`;
      const notice = receipt.simulated ? receipt.notice : null;
      return { kind: "saved", text: notice === null ? text : `${text} ${notice}` };
    } catch {
      throw new Error(`Could not change ${server.name}.`);
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  const remove = async (server: McpServer) => {
    if (locked || working.current) return;
    working.current = true;
    setBusy(`remove:${server.id}`);
    setAnnouncement(null);
    try {
      const receipt = await surfaces.mcpServers.remove(server.id);
      finish("ok", `Removed ${server.name}.`, receipt.simulated ? receipt.notice : null);
      reload();
    } catch {
      finish("bad", `Could not remove ${server.name}.`);
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  return { busy, announcement, finish, toggle, remove };
}

/** Progress, then the last change: a success is read out, a failure needs attention. */
export function McpServerResult({ busy, announcement }: { busy: string | null; announcement: McpAnnouncement | null }) {
  return (
    <div className="settings-result">
      <div role="status" aria-live="polite" aria-label="MCP servers result">
        {busy !== null && <p className="ui-action-pending">Working…</p>}
        {announcement?.kind === "ok" && <p>{announcement.text}</p>}
      </div>
      {announcement?.kind === "bad" && (
        <Notice tone="bad" role="alert">
          {announcement.text}
        </Notice>
      )}
    </div>
  );
}

/** One configured server. A switch change reports in its row, not in the list's status line. */
function McpServerRow({
  server,
  scopeText,
  locked,
  busy,
  onToggle,
  onRemove,
}: {
  server: McpServer;
  scopeText: string;
  locked: boolean;
  busy: string | null;
  onToggle: (server: McpServer) => Promise<Outcome>;
  onRemove: (server: McpServer) => void;
}) {
  const toggle = useAction();
  const secretNames = secretNamesOf(server.transport);
  return (
    <li className="settings-grant">
      <div className="settings-grant-title">
        <code>{server.name}</code>
        <span>{TRANSPORT_LABEL[server.transport.kind]}</span>
        <span>{scopeText}</span>
        <Pill tone={server.enabled ? "ok" : "neutral"}>{server.enabled ? "Enabled" : "Disabled"}</Pill>
      </div>
      <span className="settings-hint">{endpointOf(server.transport)}</span>
      {secretNames.length > 0 && (
        <span className="settings-hint">
          {secretLabelOf(server.transport)}: {secretNames.join(", ")}
        </span>
      )}
      <div className="settings-grant-actions">
        <div className="settings-switch">
          <input
            id={`mcp-enabled-${server.id}`}
            type="checkbox"
            role="switch"
            aria-label={`Enabled: ${server.name}`}
            checked={server.enabled}
            disabled={locked || busy !== null || toggle.pending}
            onChange={() => void toggle.run(server.enabled ? "Turning off…" : "Turning on…", () => onToggle(server))}
          />
          <label htmlFor={`mcp-enabled-${server.id}`}>{server.enabled ? "On" : "Off"}</label>
        </div>
        <Button
          aria-label={`Remove MCP server: ${server.name}`}
          disabled={locked || (busy !== null && busy !== `remove:${server.id}`)}
          pending={busy === `remove:${server.id}`}
          onClick={() => onRemove(server)}
        >
          Remove
        </Button>
        <ActionStatus action={toggle} />
      </div>
    </li>
  );
}

/** The configured servers, each with its switch and remove. Callers show their own empty state. */
export function McpServerList({
  label,
  servers,
  locked,
  busy,
  onToggle,
  onRemove,
}: {
  label: string;
  servers: McpServer[];
  locked: boolean;
  busy: string | null;
  onToggle: (server: McpServer) => Promise<Outcome>;
  onRemove: (server: McpServer) => void;
}) {
  const { data } = useServices();
  const { projects } = useStore(data);
  const projectNames = new Map((projects.data ?? []).map((row) => [projectCode(row.id), basename(row.id)] as const));

  return (
    <ul className="settings-grants" aria-label={label}>
      {servers.map((server) => {
        const scopeText =
          server.scope.kind === "machine" ? "All projects" : `Project ${projectNames.get(server.scope.id) ?? server.scope.id}`;
        return (
          <McpServerRow
            key={server.id}
            server={server}
            scopeText={scopeText}
            locked={locked}
            busy={busy}
            onToggle={onToggle}
            onRemove={onRemove}
          />
        );
      })}
    </ul>
  );
}
