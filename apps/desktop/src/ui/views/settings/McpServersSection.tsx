/** Settings > Agent Permissions: MCP servers section. Hidden quietly when the daemon lacks `mcp_servers`. */
import { useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { McpServer, McpServersSnapshot } from "../../../sources/surfaces/types";
import { useGate, useServices, useSurface } from "../../services";
import { Badge, Button } from "../../theme";
import { Notice } from "../../widgets";
import { AddMcpServerDialog } from "../mcp/AddMcpServerDialog";
import { McpServerList, McpServerResult, blankMcpDraft, useMcpAccess, useMcpServerActions } from "../mcp/McpServerControls";

export const MCP_SERVERS_POLL_MS = 15_000;

const MCP_SECTION_TITLE = "MCP servers";
const MCP_STANCE_TEXT =
  "Configured MCP servers are wired into Auto and Full chats and tasks for Claude Code, Codex, and GitHub Copilot. Secret header and variable values are never displayed again after you save them.";

function McpServersBody({
  servers,
  fixture,
  reload,
  headingId,
}: {
  servers: McpServer[];
  fixture: boolean;
  reload: () => void;
  headingId: string;
}) {
  const { locked } = useMcpAccess();
  const { busy, announcement, finish, toggle, remove } = useMcpServerActions(reload);
  const [adding, setAdding] = useState(false);

  return (
    <>
      <div className="settings-head-row">
        <h3 id={headingId}>
          {MCP_SECTION_TITLE}
          {fixture && (
            <>
              {" "}
              <Badge tone="placeholder">Fixture data</Badge>
            </>
          )}
        </h3>
        <Button onClick={() => setAdding(true)}>Add MCP server</Button>
      </div>
      <p className="settings-hint">{MCP_STANCE_TEXT}</p>
      {locked && <p className="settings-reason">{APPROVER_REQUIRED_NOTICE}</p>}

      {adding && (
        <AddMcpServerDialog
          draft={blankMcpDraft()}
          onClose={() => setAdding(false)}
          onSaved={(receipt) => {
            setAdding(false);
            finish("ok", `Added ${receipt.server.name}.`, receipt.simulated ? receipt.notice : null);
            reload();
          }}
        />
      )}

      {servers.length === 0 ? (
        <p className="settings-hint">No MCP servers configured.</p>
      ) : (
        <McpServerList
          label={MCP_SECTION_TITLE}
          servers={servers}
          locked={locked}
          busy={busy}
          onToggle={toggle}
          onRemove={remove}
        />
      )}
      <McpServerResult busy={busy} announcement={announcement} />
    </>
  );
}

export function McpServersSection() {
  const { surfaces } = useServices();
  const gate = useGate();
  const source = surfaces.mcpServers;
  const live = source.provenance.kind === "daemon";
  const supported = !live || gate.connection.capabilities.includes("mcp_servers");
  const [nonce, setNonce] = useState(0);
  const headingId = useId();

  const loaded = useSurface(
    () =>
      supported
        ? source.list()
        : Promise.resolve(
            notOk<McpServersSnapshot>(source.provenance, "unsupported", "This daemon has no MCP servers.", observation(Date.now())),
          ),
    `mcp-servers#${nonce}`,
    source.provenance,
    supported ? { pollMs: MCP_SERVERS_POLL_MS, onFocus: true } : undefined,
  );

  const last = useRef<typeof loaded | null>(null);
  if (loaded.status !== "loading") last.current = loaded;
  const result = loaded.status === "loading" && last.current !== null ? last.current : loaded;

  if (!supported || result.status === "unsupported" || result.status === "loading") return null;
  if (gate.settling && result.status !== "ok") return null;

  return (
    <section aria-labelledby={headingId} className="settings-section">
      {result.status !== "ok" ? (
        <>
          <h3 id={headingId}>{MCP_SECTION_TITLE}</h3>
          <Notice tone="warn" role="status">
            MCP servers could not be read. {result.reason}
          </Notice>
        </>
      ) : (
        <McpServersBody
          servers={result.data.servers}
          fixture={!live}
          headingId={headingId}
          reload={() => setNonce((value) => value + 1)}
        />
      )}
    </section>
  );
}
