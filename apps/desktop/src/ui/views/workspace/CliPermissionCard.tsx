/** Inline fail-and-prompt card rendered when an agent tried to run an ungranted guarded CLI. */
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError, presentError } from "../../../daemon/errors";
import type { CliDurationCode } from "../../../daemon/types";
import type { CliGrantInput } from "../../../sources/surfaces/types";
import { Button, Pill } from "../../theme";
import { Notice } from "../../widgets";
import { CLEAR_MS } from "../../action";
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
  /** Called when an Allow or Allow & Retry flow finishes cleanly, so the host can start its hold expiry timer. */
  onDone?: () => void;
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
  onDone,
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
    let failed = false;
    if (retry) {
      try {
        await retry();
      } catch (error) {
        failed = true;
        const { reason, nextStep } = presentError(asDaemonError(error));
        setAllowedText(`Allowed ${cli}.`);
        setErrorText(`Allowed ${cli}, but the retry failed. ${reason} ${nextStep}`);
      }
    }
    setPendingAction(null);
    if (!failed) onDone?.();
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

/**
 * A grant that just landed keeps its card for CLEAR_MS, so the success line can be read before the host stops listing
 * the CLI as blocked. A held key is the card's key (the host's choice); the host renders every held card.
 */
export function useGrantHold(): { held: ReadonlySet<string>; hold: (key: string, autoRelease?: boolean) => void; releaseSoon: (key: string) => void } {
  const [held, setHeld] = useState<ReadonlySet<string>>(() => new Set());
  const timers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  useEffect(() => {
    const pending = timers.current;
    return () => {
      for (const timer of pending.values()) clearTimeout(timer);
    };
  }, []);
  const releaseSoon = useCallback((key: string) => {
    clearTimeout(timers.current.get(key));
    timers.current.set(
      key,
      setTimeout(() => {
        timers.current.delete(key);
        setHeld((current) => {
          const next = new Set(current);
          next.delete(key);
          return next;
        });
      }, CLEAR_MS),
    );
  }, []);
  const hold = useCallback(
    (key: string, autoRelease = true) => {
      clearTimeout(timers.current.get(key));
      timers.current.delete(key);
      setHeld((current) => new Set(current).add(key));
      if (autoRelease) releaseSoon(key);
    },
    [releaseSoon],
  );
  return { held, hold, releaseSoon };
}
