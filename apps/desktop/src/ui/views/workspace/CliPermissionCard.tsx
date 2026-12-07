/** Inline fail-and-prompt card rendered when an agent tried to run an ungranted guarded CLI. */
import { useId, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, presentError } from "../../../daemon/errors";
import type { CliDurationCode } from "../../../daemon/types";
import type { CliGrantInput } from "../../../sources/surfaces/types";
import { Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import {
  CLI_DURATION_OPTIONS,
  DEFAULT_CLI_DURATION,
  cliGrantFailureText,
} from "../settings/cliPermissionsModel";
import "./ActionCard.css";

export interface CliPermissionCardProps {
  cli: string;
  /** Project code (`p-xxxxxxxx`) when a project scope is available; null/undefined for machine-only. */
  projectId?: string | null;
  projectLabel?: string | null;
  connected: boolean;
  approver: boolean;
  durations?: readonly CliDurationCode[];
  onGrant: (input: CliGrantInput) => Promise<void>;
  /** Optional retry callback; when provided, "Allow & Retry" is rendered alongside "Allow". */
  onRetry?: () => void | Promise<void>;
  onDismiss: () => void;
}

export function CliPermissionCard({
  cli,
  projectId,
  projectLabel,
  connected,
  approver,
  durations,
  onGrant,
  onRetry,
  onDismiss,
}: CliPermissionCardProps) {
  const headingId = useId();
  const durationId = useId();
  const scopeId = useId();

  const durationOptions =
    durations && durations.length > 0
      ? CLI_DURATION_OPTIONS.filter((opt) => durations.includes(opt.value))
      : CLI_DURATION_OPTIONS;

  const [duration, setDuration] = useState<CliDurationCode>(DEFAULT_CLI_DURATION);
  const [scopeChoice, setScopeChoice] = useState<"machine" | "project">("machine");
  const [pendingAction, setPendingAction] = useState<"allow" | "retry" | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);
  const [allowedText, setAllowedText] = useState<string | null>(null);

  const hasProject = projectId != null && projectId !== "";
  const disabled = !connected || !approver || pendingAction !== null || allowedText !== null;
  const disabledNotice = !connected
    ? "Reconnect to the daemon to allow this CLI."
    : !approver
      ? APPROVER_REQUIRED_NOTICE
      : null;

  const handleGrant = async (andRetry: boolean) => {
    if (disabled) return;
    setPendingAction(andRetry ? "retry" : "allow");
    setErrorText(null);
    try {
      const scope =
        scopeChoice === "project" && hasProject
          ? ({ kind: "project", id: projectId } as const)
          : ({ kind: "machine" } as const);
      await onGrant({ cli, scope, duration });
    } catch (error) {
      setErrorText(cliGrantFailureText(asDaemonError(error)));
      setPendingAction(null);
      return;
    }
    const retry = andRetry ? onRetry : undefined;
    setAllowedText(retry ? `Allowed ${cli}. Retrying.` : `Allowed ${cli}.`);
    if (retry) {
      try {
        await retry();
      } catch (error) {
        const { reason, nextStep } = presentError(asDaemonError(error));
        setAllowedText(`Allowed ${cli}.`);
        setErrorText(`Allowed ${cli}, but the retry failed. ${reason} ${nextStep}`);
      }
    }
    setPendingAction(null);
  };

  return (
    <article className="ws-action-card" aria-live="off" aria-labelledby={headingId}>
      <header className="ws-action-head">
        <h3 id={headingId}>
          Agent tried to run <code>{cli}</code>
        </h3>
        <Pill tone="warn">Blocked</Pill>
      </header>

      <div className="ws-action-buttons">
        <label htmlFor={durationId} className="ws-action-approver">
          Duration
        </label>
        <select
          id={durationId}
          aria-label="Duration"
          value={duration}
          disabled={disabled}
          onChange={(event) => setDuration(event.target.value as CliDurationCode)}
        >
          {durationOptions.map((option) => (
            <option key={option.value} value={option.value}>
              {option.label}
            </option>
          ))}
        </select>

        <label htmlFor={scopeId} className="ws-action-approver">
          Scope
        </label>
        <select
          id={scopeId}
          aria-label="Scope"
          value={hasProject ? scopeChoice : "machine"}
          disabled={disabled || !hasProject}
          onChange={(event) => setScopeChoice(event.target.value === "project" ? "project" : "machine")}
        >
          <option value="machine">All repositories</option>
          {hasProject && <option value="project">{projectLabel ? `This repository (${projectLabel})` : "This repository"}</option>}
        </select>
      </div>

      {disabledNotice && <p className="ws-action-approver">{disabledNotice}</p>}
      <p role="status" className="ws-action-approver">
        {allowedText}
      </p>
      {errorText && (
        <Notice tone="bad" role="alert">
          {errorText}
        </Notice>
      )}

      <div className="ws-action-buttons">
        {onRetry && (
          <Button
            variant="primary"
            disabled={disabled}
            pending={pendingAction === "retry"}
            onClick={() => void handleGrant(true)}
          >
            Allow &amp; Retry
          </Button>
        )}
        <Button
          variant={onRetry ? "secondary" : "primary"}
          disabled={disabled}
          pending={pendingAction === "allow"}
          onClick={() => void handleGrant(false)}
        >
          Allow
        </Button>
        <Button disabled={pendingAction !== null} onClick={onDismiss}>
          Dismiss
        </Button>
      </div>
    </article>
  );
}
