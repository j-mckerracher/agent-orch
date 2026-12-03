/** Settings > Agent Permissions: MCP servers section. Hidden quietly when the daemon lacks `mcp_servers`. */
import { useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import { notOk, observation } from "../../../sources/surfaces/result";
import type { McpServer, McpServerScope, McpServerTransportInput, McpServersSnapshot } from "../../../sources/surfaces/types";
import { Dialog } from "../../Dialog";
import { basename } from "../../format";
import { useGate, useServices, useStore, useSurface } from "../../services";
import { Badge, Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { projectCode } from "./projectCode";

export const MCP_SERVERS_POLL_MS = 15_000;

const MCP_SECTION_TITLE = "MCP servers";
const MCP_STANCE_TEXT =
  "Configured MCP servers are wired into Auto and Full chats and tasks for Claude Code, Codex, and GitHub Copilot. Secret header and variable values are never displayed again after you save them.";
const MCP_NOT_CONNECTED_REASON = "Reconnect to the daemon to change MCP servers.";
const MCP_NAME_REASON = "Use 1 to 64 letters, digits, - or _, starting with a letter or digit.";
const MCP_NAME_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;
const TRANSPORT_LABEL: Record<McpServer["transport"]["kind"], string> = { http: "HTTP", sse: "SSE", stdio: "Stdio" };

type Transport = McpServer["transport"]["kind"];

interface PairDraft {
  key: number;
  name: string;
  value: string;
}

function isWebAddress(text: string): boolean {
  try {
    const { protocol } = new URL(text);
    return protocol === "http:" || protocol === "https:";
  } catch {
    return false;
  }
}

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
  const { surfaces, data } = useServices();
  const gate = useGate();
  const source = surfaces.mcpServers;
  const { projects } = useStore(data);
  const live = !fixture;
  const locked = live && !(gate.connected && gate.connection.approver);
  const projectNames = new Map((projects.data ?? []).map((row) => [projectCode(row.id), basename(row.id)] as const));
  const projectOptions = (projects.data ?? [])
    .filter((row) => row.archived !== true)
    .map((row) => ({ value: projectCode(row.id), label: basename(row.id) }));

  const [adding, setAdding] = useState(false);
  const [name, setName] = useState("");
  const [transport, setTransport] = useState<Transport>("http");
  const [url, setUrl] = useState("");
  const [command, setCommand] = useState("");
  const [args, setArgs] = useState<Array<{ key: number; value: string }>>([]);
  const [pairs, setPairs] = useState<PairDraft[]>([]);
  const [scopeKind, setScopeKind] = useState<"machine" | "project">("machine");
  const [projectId, setProjectId] = useState("");
  const [busy, setBusy] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState<{ kind: "ok" | "bad"; text: string } | null>(null);

  const working = useRef(false);
  const pairSeq = useRef(0);
  const argSeq = useRef(0);
  const ids = {
    name: useId(),
    transport: useId(),
    url: useId(),
    command: useId(),
    args: useId(),
    scope: useId(),
    project: useId(),
  };

  const trimmedName = name.trim();
  const pairNoun = transport === "stdio" ? "Variable" : "Header";
  const pairIncomplete = pairs.some((pair) => pair.name.trim() === "" && pair.value !== "");
  const endpointOk = transport === "stdio" ? command.trim() !== "" : isWebAddress(url.trim());
  const endpointReason = transport === "stdio" ? "Enter the command that starts the server." : "Enter an http or https address.";
  const reasons = [
    live && !gate.connected ? MCP_NOT_CONNECTED_REASON : null,
    locked ? APPROVER_REQUIRED_NOTICE : null,
    MCP_NAME_PATTERN.test(trimmedName) ? null : MCP_NAME_REASON,
    endpointOk ? null : endpointReason,
    pairIncomplete ? `Each ${pairNoun.toLowerCase()} needs a name.` : null,
    scopeKind === "project" && projectId === "" ? "Choose a project." : null,
  ];
  const formBlocked = reasons.find((reason) => reason !== null) ?? null;

  const finish = (kind: "ok" | "bad", text: string, notice: string | null = null) =>
    setAnnouncement({ kind, text: notice === null ? text : `${text} ${notice}` });

  const saveServer = async () => {
    if (formBlocked !== null || working.current) return;
    working.current = true;
    setBusy("add");
    setAnnouncement(null);
    const entries = pairs
      .filter((pair) => pair.name.trim() !== "")
      .map((pair) => ({ name: pair.name.trim(), value: pair.value }));
    const transportInput: McpServerTransportInput =
      transport === "stdio"
        ? {
            kind: "stdio",
            command: command.trim(),
            args: args.map((arg) => arg.value),
            env: entries,
          }
        : transport === "sse"
          ? { kind: "sse", url: url.trim(), headers: entries }
          : { kind: "http", url: url.trim(), headers: entries };
    const scope: McpServerScope = scopeKind === "machine" ? { kind: "machine" } : { kind: "project", id: projectId };
    try {
      const receipt = await source.add({ name: trimmedName, transport: transportInput, scope, enabled: true });
      setAdding(false);
      setName("");
      setTransport("http");
      setUrl("");
      setCommand("");
      setArgs([]);
      setPairs([]);
      setScopeKind("machine");
      setProjectId("");
      finish("ok", `Added ${receipt.server.name}.`, receipt.simulated ? receipt.notice : null);
      reload();
    } catch {
      finish("bad", "Could not add the MCP server. Check the details and try again.");
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  const toggle = async (server: McpServer) => {
    if (locked || working.current) return;
    working.current = true;
    setBusy(`toggle:${server.id}`);
    setAnnouncement(null);
    try {
      const receipt = await source.setEnabled(server.id, !server.enabled);
      finish("ok", `${receipt.server.enabled ? "Enabled" : "Disabled"} ${server.name}.`, receipt.simulated ? receipt.notice : null);
      reload();
    } catch {
      finish("bad", `Could not change ${server.name}.`);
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
      const receipt = await source.remove(server.id);
      finish("ok", `Removed ${server.name}.`, receipt.simulated ? receipt.notice : null);
      reload();
    } catch {
      finish("bad", `Could not remove ${server.name}.`);
    } finally {
      working.current = false;
      setBusy(null);
    }
  };

  const announced = (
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
        <Dialog
          title="Add MCP server"
          onClose={() => setAdding(false)}
          footer={
            <>
              <Button onClick={() => setAdding(false)}>Cancel</Button>
              <Button
                variant="primary"
                disabled={formBlocked !== null || busy !== null}
                pending={busy === "add"}
                onClick={() => void saveServer()}
              >
                Save server
              </Button>
            </>
          }
        >
          <form
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              void saveServer();
            }}
          >
            <fieldset className="settings-fieldset" disabled={locked || busy !== null}>
              <div className="settings-row">
                <label htmlFor={ids.name} className="settings-label">
                  Name
                </label>
                <input
                  id={ids.name}
                  type="text"
                  value={name}
                  placeholder="atlassian"
                  autoComplete="off"
                  onChange={(event) => setName(event.target.value)}
                />
              </div>
              <div className="settings-row">
                <label htmlFor={ids.transport} className="settings-label">
                  Transport
                </label>
                <select
                  id={ids.transport}
                  value={transport}
                  onChange={(event) => {
                    setTransport(event.target.value as Transport);
                    setPairs([]);
                  }}
                >
                  <option value="http">HTTP</option>
                  <option value="sse">SSE</option>
                  <option value="stdio">Stdio (local command)</option>
                </select>
              </div>
              {transport === "stdio" ? (
                <>
                  <div className="settings-row">
                    <label htmlFor={ids.command} className="settings-label">
                      Command
                    </label>
                    <input
                      id={ids.command}
                      type="text"
                      value={command}
                      placeholder="npx"
                      autoComplete="off"
                      onChange={(event) => setCommand(event.target.value)}
                    />
                  </div>
                  <div className="settings-row">
                    <span id={ids.args} className="settings-label">
                      Arguments
                    </span>
                    <div className="settings-field">
                      {args.map((arg, index) => (
                        <div key={arg.key} className="settings-grant-actions">
                          <input
                            type="text"
                            aria-label={`Argument ${index + 1}`}
                            value={arg.value}
                            placeholder="-y"
                            autoComplete="off"
                            onChange={(event) =>
                              setArgs((prev) =>
                                prev.map((item) => (item.key === arg.key ? { ...item, value: event.target.value } : item)),
                              )
                            }
                          />
                          <Button
                            variant="quiet"
                            aria-label={`Remove argument ${index + 1}`}
                            onClick={() => setArgs((prev) => prev.filter((item) => item.key !== arg.key))}
                          >
                            Remove
                          </Button>
                        </div>
                      ))}
                      <Button
                        variant="quiet"
                        onClick={() => {
                          const key = ++argSeq.current;
                          setArgs((prev) => [...prev, { key, value: "" }]);
                        }}
                      >
                        Add argument
                      </Button>
                    </div>
                  </div>
                </>
              ) : (
                <div className="settings-row">
                  <label htmlFor={ids.url} className="settings-label">
                    Address
                  </label>
                  <input
                    id={ids.url}
                    type="url"
                    value={url}
                    placeholder="https://mcp.atlassian.com/v1/mcp"
                    autoComplete="off"
                    onChange={(event) => setUrl(event.target.value)}
                  />
                </div>
              )}
              <div className="settings-row">
                <span className="settings-label">{transport === "stdio" ? "Environment" : "Headers"}</span>
                <div className="settings-field">
                  {pairs.map((pair, index) => (
                    <div key={pair.key} className="settings-grant-actions">
                      <input
                        type="text"
                        aria-label={`${pairNoun} ${index + 1} name`}
                        value={pair.name}
                        placeholder={transport === "stdio" ? "GIT_TOKEN" : "Authorization"}
                        autoComplete="off"
                        onChange={(event) =>
                          setPairs((prev) => prev.map((item) => (item.key === pair.key ? { ...item, name: event.target.value } : item)))
                        }
                      />
                      <input
                        type="password"
                        aria-label={`${pairNoun} ${index + 1} value`}
                        value={pair.value}
                        autoComplete="new-password"
                        onChange={(event) =>
                          setPairs((prev) => prev.map((item) => (item.key === pair.key ? { ...item, value: event.target.value } : item)))
                        }
                      />
                      <Button
                        variant="quiet"
                        aria-label={`Remove ${pairNoun} ${index + 1}`}
                        onClick={() => setPairs((prev) => prev.filter((item) => item.key !== pair.key))}
                      >
                        Remove
                      </Button>
                    </div>
                  ))}
                  <Button
                    variant="quiet"
                    onClick={() => {
                      const key = ++pairSeq.current;
                      setPairs((prev) => [...prev, { key, name: "", value: "" }]);
                    }}
                  >
                    {transport === "stdio" ? "Add variable" : "Add header"}
                  </Button>
                </div>
              </div>
              <div className="settings-row" role="radiogroup" aria-labelledby={ids.scope}>
                <span id={ids.scope} className="settings-label">
                  Scope
                </span>
                <div className="settings-field">
                  <label className="settings-choice">
                    <input
                      type="radio"
                      name={`${ids.scope}-kind`}
                      value="machine"
                      checked={scopeKind === "machine"}
                      onChange={() => {
                        setScopeKind("machine");
                        setProjectId("");
                      }}
                    />
                    All projects (machine)
                  </label>
                  <label className="settings-choice">
                    <input
                      type="radio"
                      name={`${ids.scope}-kind`}
                      value="project"
                      checked={scopeKind === "project"}
                      onChange={() => setScopeKind("project")}
                    />
                    One project
                  </label>
                </div>
              </div>
              {scopeKind === "project" && (
                <div className="settings-row">
                  <label htmlFor={ids.project} className="settings-label">
                    Project
                  </label>
                  <select id={ids.project} value={projectId} onChange={(event) => setProjectId(event.target.value)}>
                    <option value="">{projectOptions.length === 0 ? "No projects to choose" : "Choose a project"}</option>
                    {projectOptions.map((option) => (
                      <option key={option.value} value={option.value}>
                        {option.label}
                      </option>
                    ))}
                  </select>
                </div>
              )}
            </fieldset>
            {formBlocked !== null && <p className="settings-reason">{formBlocked}</p>}
          </form>
          {announced}
        </Dialog>
      )}

      {servers.length === 0 ? (
        <p className="settings-hint">No MCP servers configured.</p>
      ) : (
        <ul className="settings-grants" aria-label={MCP_SECTION_TITLE}>
          {servers.map((server) => {
            const scopeText =
              server.scope.kind === "machine" ? "All projects" : `Project ${projectNames.get(server.scope.id) ?? server.scope.id}`;
            const endpoint =
              server.transport.kind === "stdio" ? [server.transport.command, ...server.transport.args].join(" ") : server.transport.url;
            const secretNames = server.transport.kind === "stdio" ? server.transport.envNames : server.transport.headerNames;
            return (
              <li key={server.id} className="settings-grant">
                <div className="settings-grant-title">
                  <code>{server.name}</code>
                  <span>{TRANSPORT_LABEL[server.transport.kind]}</span>
                  <span>{scopeText}</span>
                  <Pill tone={server.enabled ? "ok" : "neutral"}>{server.enabled ? "Enabled" : "Disabled"}</Pill>
                </div>
                <span className="settings-hint">{endpoint}</span>
                {secretNames.length > 0 && (
                  <span className="settings-hint">
                    {server.transport.kind === "stdio" ? "Environment" : "Headers"}: {secretNames.join(", ")}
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
                      disabled={locked || busy !== null}
                      onChange={() => void toggle(server)}
                    />
                    <label htmlFor={`mcp-enabled-${server.id}`}>{server.enabled ? "On" : "Off"}</label>
                  </div>
                  <Button
                    aria-label={`Remove MCP server: ${server.name}`}
                    disabled={locked || (busy !== null && busy !== `remove:${server.id}`)}
                    pending={busy === `remove:${server.id}`}
                    onClick={() => void remove(server)}
                  >
                    Remove
                  </Button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {!adding && announced}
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
