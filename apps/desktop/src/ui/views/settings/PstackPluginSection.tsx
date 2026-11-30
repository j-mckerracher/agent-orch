/**
 * Settings > Agents: status and one-click install for the required `pstack@mayo-skills` workflow
 * agent plugin (DPES-1126). Tasks fail before launch when this plugin is missing.
 */
import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, isMissingFeature, type DaemonError } from "../../../daemon/errors";
import type { PstackStatusRecord } from "../../../daemon/types";
import { useGate, useServices } from "../../services";
import { Button, Pill, type Tone } from "../../theme";
import { ErrorNotice } from "../../widgets";
import type { SettingsModel } from "./useSettings";

const POLL_INTERVAL_MS = 2000;

function manualInstallCommands(installer: PstackStatusRecord["installer"]): string {
  const cli = installer ?? "claude";
  const subcommand = cli === "codex" ? "add" : "install";
  return [
    `${cli} plugin marketplace add mc-innersource/mayo-skills`,
    `${cli} plugin ${subcommand} pstack@mayo-skills`,
  ].join("\n");
}

function statusBadge(record: PstackStatusRecord): { tone: Tone; text: string } {
  if (record.state === "installing") return { tone: "info", text: "Installing…" };
  if (record.installed) return { tone: "ok", text: "Installed" };
  if (record.state === "failed") return { tone: "bad", text: "Install failed" };
  return { tone: "warn", text: "Not installed" };
}

export function PstackPluginSection({
  model,
  pollIntervalMs = POLL_INTERVAL_MS,
}: {
  model: SettingsModel;
  pollIntervalMs?: number;
}) {
  const { connection } = useServices();
  const { connection: snap } = useGate();
  const headingId = useId();
  const [record, setRecord] = useState<PstackStatusRecord | null>(null);
  const [unsupported, setUnsupported] = useState(false);
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<{ error: DaemonError; action: string } | null>(null);
  const alive = useRef(true);

  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  const track = async (first: () => Promise<PstackStatusRecord>, action: string) => {
    setBusy(true);
    setFailure(null);
    try {
      let current = await first();
      while (current.state === "installing" && alive.current) {
        setRecord(current);
        await new Promise<void>((resolve) => setTimeout(resolve, pollIntervalMs));
        if (alive.current) current = await connection.api().agentsPstackStatus();
      }
      if (alive.current) setRecord(current);
    } catch (error) {
      if (!alive.current) return;
      const daemonError = asDaemonError(error);
      if (isMissingFeature(daemonError)) {
        setUnsupported(true);
      } else {
        setFailure({ error: daemonError, action });
      }
    } finally {
      if (alive.current) setBusy(false);
    }
  };

  useEffect(() => {
    if (!model.live) return;
    void track(() => connection.api().agentsPstackStatus(), "Checking pstack workflow agent plugin");
  }, [model.live, snap.generation]);

  if (!model.live || unsupported) return null;

  const badge = record ? statusBadge(record) : null;
  const locked = snap.approver === false;
  const installing = busy || record?.state === "installing";
  const canInstall = !locked && !installing && record !== null && !record.installed && record.installer !== null;
  const commands = manualInstallCommands(record?.installer ?? null);

  return (
    <section aria-labelledby={headingId} className="settings-section" data-testid="pstack-plugin-section">
      <div className="settings-row">
        <h3 id={headingId}>Workflow agent plugin (pstack)</h3>
        {badge && <Pill tone={badge.tone}>{badge.text}</Pill>}
        <Button
          type="button"
          disabled={busy}
          onClick={() => void track(() => connection.api().agentsPstackStatus(), "Checking pstack workflow agent plugin")}
        >
          Refresh status
        </Button>
      </div>

      {record?.installed ? (
        <p className="settings-hint">
          Task attempts run with <code>pstack:workflow-agent</code> from <code>mc-innersource/mayo-skills</code>.
        </p>
      ) : (
        <>
          <p className="settings-hint">
            Task attempts cannot start until <code>pstack@mayo-skills</code> is installed. Install it here or run these commands in a terminal:
          </p>
          <pre className="settings-code">
            <code>{commands}</code>
          </pre>
          {record && !record.installed && (
            <div className="settings-actions">
              <Button
                type="button"
                disabled={!canInstall}
                onClick={() => void track(() => connection.api().agentsPstackInstall(), "Installing pstack workflow agent plugin")}
              >
                {installing ? "Installing…" : "Install pstack plugin"}
              </Button>
              {record.installer !== null && !installing && (
                <span className="settings-hint">Uses your installed {record.installer} CLI.</span>
              )}
              {record.installer === null && (
                <span className="settings-hint">Install Claude Code, Copilot CLI, or Codex CLI first.</span>
              )}
            </div>
          )}
          {locked && <p className="settings-reason">{APPROVER_REQUIRED_NOTICE}</p>}
          {record?.state === "failed" && record.reason && (
            <p className="settings-reason" role="alert">
              {record.reason}
            </p>
          )}
        </>
      )}

      {failure && <ErrorNotice action={failure.action} error={failure.error} />}
    </section>
  );
}
