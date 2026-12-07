/**
 * The Add MCP server dialog, shared by Settings and the MCP view. It opens blank, or from a server another tool
 * configures: the names come across, and each header or variable value is asked for before Save unlocks.
 */
import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE } from "../../../daemon/errors";
import type { McpServerReceipt, McpServerScope, McpServerTransportInput } from "../../../sources/surfaces/types";
import { ActionStatus, useAction } from "../../action";
import { Dialog } from "../../Dialog";
import { basename } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Button } from "../../theme";
import { projectCode } from "../settings/projectCode";
import { type McpDraft, type Transport, useMcpAccess } from "./McpServerControls";

const MCP_NAME_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$/;
const MCP_NAME_REASON = "Use 1 to 64 letters, digits, - or _, starting with a letter or digit.";
const MCP_NOT_CONNECTED_REASON = "Reconnect to the daemon to change MCP servers.";

function isWebAddress(text: string): boolean {
  try {
    const { protocol } = new URL(text);
    return protocol === "http:" || protocol === "https:";
  } catch {
    return false;
  }
}

interface PairDraft {
  key: number;
  name: string;
  value: string;
  /** A header or variable named by another tool: its value must be typed before the server can be saved. */
  required: boolean;
}

export function AddMcpServerDialog({
  draft,
  onClose,
  onSaved,
}: {
  draft: McpDraft;
  onClose: () => void;
  onSaved: (receipt: McpServerReceipt) => void;
}) {
  const { surfaces, data } = useServices();
  const gate = useGate();
  const { live, locked } = useMcpAccess();
  const { projects } = useStore(data);
  const projectOptions = (projects.data ?? [])
    .filter((row) => row.archived !== true)
    .map((row) => ({ value: projectCode(row.id), label: basename(row.id) }));

  const [name, setName] = useState(draft.name);
  const [transport, setTransport] = useState<Transport>(draft.transport);
  const [url, setUrl] = useState(draft.url);
  const [command, setCommand] = useState(draft.command);
  const [args, setArgs] = useState(() => draft.args.map((value, index) => ({ key: index + 1, value })));
  const [pairs, setPairs] = useState<PairDraft[]>(() =>
    draft.secretNames.map((secret, index) => ({ key: index + 1, name: secret, value: "", required: true })),
  );
  const [scopeKind, setScopeKind] = useState<"machine" | "project">("machine");
  const [projectId, setProjectId] = useState("");
  const save = useAction();
  const { clear } = save;
  const pairSeq = useRef(draft.secretNames.length);
  const argSeq = useRef(draft.args.length);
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
  const missingValue = pairs.find((pair) => pair.required && pair.value === "");
  const endpointOk = transport === "stdio" ? command.trim() !== "" : isWebAddress(url.trim());
  const endpointReason = transport === "stdio" ? "Enter the command that starts the server." : "Enter an http or https address.";
  const reasons = [
    live && !gate.connected ? MCP_NOT_CONNECTED_REASON : null,
    locked ? APPROVER_REQUIRED_NOTICE : null,
    MCP_NAME_PATTERN.test(trimmedName) ? null : MCP_NAME_REASON,
    endpointOk ? null : endpointReason,
    pairIncomplete ? `Each ${pairNoun.toLowerCase()} needs a name.` : null,
    missingValue ? `Enter the value for ${missingValue.name}.` : null,
    scopeKind === "project" && projectId === "" ? "Choose a project." : null,
  ];
  const formBlocked = reasons.find((reason) => reason !== null) ?? null;

  const saveServer = (focusSource?: HTMLElement | null) => {
    if (formBlocked !== null) return;
    focusSource?.closest<HTMLElement>('[role="dialog"]')?.focus();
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
    void save.run("Saving…", async () => {
      let receipt: McpServerReceipt;
      try {
        receipt = await surfaces.mcpServers.add({ name: trimmedName, transport: transportInput, scope, enabled: true });
      } catch {
        throw new Error("Could not add the MCP server. Check the details and try again.");
      }
      onSaved(receipt);
      return { kind: "saved", text: `Added ${trimmedName}.` };
    });
  };

  // An edit makes the failed run's values stale: its Retry would send them again, so the result goes.
  useEffect(() => clear(), [name, transport, url, command, args, pairs, scopeKind, projectId, clear]);

  return (
    <Dialog
      title="Add MCP server"
      onClose={onClose}
      footer={
        <>
          <ActionStatus action={save} />
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={formBlocked !== null || save.pending} pending={save.pending} onClick={() => saveServer()}>
            Save server
          </Button>
        </>
      }
    >
      <form
        noValidate
        onKeyDown={(event) => {
          // Save sits in the footer, outside this form, so the browser has no submit button to send Enter to.
          if (event.key === "Enter" && !event.nativeEvent.isComposing && event.target instanceof HTMLInputElement) {
            event.preventDefault();
            saveServer(event.target);
          }
        }}
      >
        <fieldset className="settings-fieldset" disabled={locked || save.pending}>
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
                  setPairs((prev) => [...prev, { key, name: "", value: "", required: false }]);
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
    </Dialog>
  );
}
