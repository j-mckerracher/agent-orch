/**
 * The MCP view: the servers other AI tools on this computer configure, and the servers this app runs for chats and
 * tasks. Adding a found server opens the same dialog Settings uses, with its names filled in.
 */
import { useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { McpDiscoverySnapshot, McpServersSnapshot } from "../../../sources/surfaces/types";
import { type SurfaceState, useGate, useServices, useSurface } from "../../services";
import { Badge, Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { MCP_SERVERS_POLL_MS } from "../settings/McpServersSection";
import { AddMcpServerDialog } from "./AddMcpServerDialog";
import {
  type McpDraft,
  McpServerList,
  McpServerResult,
  TRANSPORT_LABEL,
  blankMcpDraft,
  draftFromDiscovered,
  endpointOf,
  secretLabelOf,
  secretNamesOf,
  useMcpAccess,
  useMcpServerActions,
} from "./McpServerControls";
import "./McpView.css";

type Tab = "discovered" | "configured";

/** The last answer stays on screen while a reload is in flight. */
function useKept<T>(state: SurfaceState<T>): SurfaceState<T> {
  const last = useRef<SurfaceState<T> | null>(null);
  if (state.status !== "loading") last.current = state;
  return state.status === "loading" && last.current !== null ? last.current : state;
}

export function McpView() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.mcpServers;
  const { live, locked } = useMcpAccess();
  const supported = !live || !gate.connected || gate.connection.capabilities.includes("mcp_servers");
  // Finding servers on this computer is user-only: the daemon refuses it unless this app is the approver.
  const canFind = !live || (gate.connected && gate.connection.approver);
  const [nonce, setNonce] = useState(0);
  const [tab, setTab] = useState<Tab>("discovered");
  const [query, setQuery] = useState("");
  const [draft, setDraft] = useState<McpDraft | null>(null);
  const reload = () => setNonce((value) => value + 1);
  const { busy, announcement, finish, toggle, remove } = useMcpServerActions(reload);
  const ids = { tabs: { discovered: useId(), configured: useId() }, panel: useId(), search: useId() };

  const configuredState = useSurface(
    () =>
      supported
        ? source.list()
        : Promise.resolve(
            notOk<McpServersSnapshot>(source.provenance, "unsupported", "This daemon has no MCP servers.", observation(Date.now())),
          ),
    `mcp-view-configured#${nonce}`,
    source.provenance,
    supported ? { pollMs: MCP_SERVERS_POLL_MS, onFocus: true } : undefined,
  );
  const foundState = useSurface(
    () => {
      if (!supported) {
        return Promise.resolve(
          notOk<McpDiscoverySnapshot>(source.provenance, "unsupported", "This daemon has no MCP servers.", observation(Date.now())),
        );
      }
      if (!canFind) {
        return Promise.resolve(notOk<McpDiscoverySnapshot>(source.provenance, "unavailable", APPROVER_REQUIRED_NOTICE, observation(Date.now())));
      }
      return source.discover();
    },
    `mcp-view-discovered#${nonce}`,
    source.provenance,
  );
  const configured = useKept(configuredState);
  const found = useKept(foundState);

  const configuredServers = configured.status === "ok" ? configured.data.servers : [];
  const configuredNames = new Set(configuredServers.map((server) => server.name.toLowerCase()));
  const needle = query.trim().toLowerCase();
  const foundServers =
    found.status === "ok"
      ? found.data.servers.filter((server) =>
          `${server.name} ${server.sourceLabel} ${endpointOf(server.transport)} ${TRANSPORT_LABEL[server.transport.kind]}`
            .toLowerCase()
            .includes(needle),
        )
      : [];
  const shownConfigured = configuredServers.filter((server) =>
    `${server.name} ${endpointOf(server.transport)} ${TRANSPORT_LABEL[server.transport.kind]}`.toLowerCase().includes(needle),
  );
  const foundCount = found.status === "ok" ? found.data.servers.length : null;
  const configuredCount = configured.status === "ok" ? configuredServers.length : null;

  const foundPanel =
    found.status === "loading" ? (
      <p className="settings-hint">Looking for servers on this computer…</p>
    ) : found.status !== "ok" ? (
      <Notice tone="warn" role="status">
        Servers on this computer could not be read. {found.reason}
      </Notice>
    ) : (
      <>
        <p className="settings-hint">
          Looked in: {found.data.scannedSources.map((item) => `${item.label} (${item.found ? item.serverCount : "no file"})`).join(", ")}
        </p>
        {found.data.servers.length === 0 ? (
          <p className="settings-hint">No MCP servers found on this computer.</p>
        ) : foundServers.length === 0 ? (
          <p className="settings-hint">No servers match your search.</p>
        ) : (
          <ul className="settings-grants" aria-label="Servers on this machine">
            {foundServers.map((server) => {
              const names = secretNamesOf(server.transport);
              const known = configuredNames.has(server.name.toLowerCase());
              return (
                <li key={`${server.source}:${server.name}`} className="settings-grant">
                  <div className="settings-grant-title">
                    <code>{server.name}</code>
                    <Badge>{server.sourceLabel}</Badge>
                    <Badge tone="info">{TRANSPORT_LABEL[server.transport.kind]}</Badge>
                    {known && <Pill tone="ok">Configured</Pill>}
                  </div>
                  <span className="settings-hint">{endpointOf(server.transport)}</span>
                  {names.length > 0 && (
                    <span className="settings-hint">
                      {secretLabelOf(server.transport)}: {names.join(", ")}
                    </span>
                  )}
                  <span className="settings-hint">{server.sourcePath}</span>
                  {!known && (
                    <div className="settings-grant-actions">
                      <Button
                        aria-label={`Add ${server.name} to MCAO`}
                        disabled={locked}
                        onClick={() => setDraft(draftFromDiscovered(server))}
                      >
                        + Add
                      </Button>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </>
    );

  const configuredPanel =
    configured.status === "loading" ? (
      <p className="settings-hint">Reading configured servers…</p>
    ) : configured.status !== "ok" ? (
      <Notice tone="warn" role="status">
        MCP servers could not be read. {configured.reason}
      </Notice>
    ) : configuredServers.length === 0 ? (
      <p className="settings-hint">No MCP servers configured.</p>
    ) : shownConfigured.length === 0 ? (
      <p className="settings-hint">No servers match your search.</p>
    ) : (
      <McpServerList
        label="Configured MCP servers"
        servers={shownConfigured}
        locked={locked}
        busy={busy}
        onToggle={toggle}
        onRemove={remove}
      />
    );

  return (
    <div className="mcp-view">
      <header className="mcp-head">
        <div>
          <h1>MCP</h1>
          {!live && <Badge tone="placeholder">Fixture data</Badge>}
        </div>
        <Button variant="primary" disabled={locked || !supported} onClick={() => setDraft(blankMcpDraft())}>
          Add MCP server
        </Button>
      </header>
      <p className="settings-hint">
        Servers other AI tools on this computer configure. Add one to run it for chats and tasks; its secret values are never read
        from the other tool, so enter them again.
      </p>
      <div role="tablist" aria-label="MCP server sources" className="mcp-tabs">
        <button
          type="button"
          role="tab"
          id={ids.tabs.discovered}
          aria-selected={tab === "discovered"}
          className="mcp-tab"
          onClick={() => setTab("discovered")}
        >
          On this machine
          {foundCount !== null && (
            <span aria-hidden="true" className="mcp-count">
              {foundCount}
            </span>
          )}
        </button>
        <button
          type="button"
          role="tab"
          id={ids.tabs.configured}
          aria-selected={tab === "configured"}
          className="mcp-tab"
          onClick={() => setTab("configured")}
        >
          Configured
          {configuredCount !== null && (
            <span aria-hidden="true" className="mcp-count">
              {configuredCount}
            </span>
          )}
        </button>
      </div>
      <input
        id={ids.search}
        type="search"
        className="mcp-search"
        aria-label="Search MCP servers"
        placeholder="Search by name, source, address or transport"
        value={query}
        onChange={(event) => setQuery(event.target.value)}
      />
      <div role="tabpanel" id={ids.panel} aria-labelledby={ids.tabs[tab]}>
        {tab === "discovered" ? foundPanel : configuredPanel}
      </div>
      <McpServerResult busy={busy} announcement={announcement} />
      {draft !== null && (
        <AddMcpServerDialog
          draft={draft}
          onClose={() => setDraft(null)}
          onSaved={(receipt) => {
            setDraft(null);
            finish("ok", `Added ${receipt.server.name}.`, receipt.simulated ? receipt.notice : null);
            reload();
          }}
        />
      )}
    </div>
  );
}
