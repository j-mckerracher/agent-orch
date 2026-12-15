/**
 * Daemon and transport failures as one typed error.
 *
 * Codes come from `crates/orchestrator-ipc` (handshake -32001..-32004,
 * -32601, -32600) and `RpcError` (-32602, -32010..-32032, -32603). Messages
 * from the daemon are sanitized and path-free; the UI still never renders a
 * token, which the webview does not hold.
 */

export type DaemonErrorKind =
  | "auth"
  | "version"
  | "capability-unavailable"
  | "capability-not-negotiated"
  | "method-unavailable"
  | "invalid-handshake"
  | "invalid-params"
  | "not-found"
  | "parent-not-found"
  | "conflict"
  | "forbidden"
  | "idempotency-conflict"
  | "idempotency-in-progress"
  | "slow-consumer"
  | "result-too-large"
  | "committed-result-too-large"
  | "replay-gap"
  | "epoch-mismatch"
  | "conversation-busy"
  // Client-only: a send the daemon still answered with conflict after its retries. Nothing was recorded.
  | "agent-starting"
  | "proposal-not-found"
  | "proposal-not-pending"
  | "proposal-invalid"
  | "grant-not-found"
  | "grant-invalid"
  | "steer-refused"
  | "steer-not-writer"
  | "steer-unconfirmed"
  | "capacity-exhausted"
  | "task-catalog-pending"
  | "task-agent-unavailable"
  | "internal"
  | "timeout"
  | "disconnected"
  | "daemon-unavailable"
  | "protocol";

const KIND_BY_CODE: Record<number, DaemonErrorKind> = {
  [-32001]: "auth",
  [-32002]: "capability-unavailable",
  [-32003]: "version",
  [-32004]: "capability-not-negotiated",
  [-32600]: "invalid-handshake",
  [-32601]: "method-unavailable",
  [-32602]: "invalid-params",
  [-32010]: "not-found",
  [-32020]: "parent-not-found",
  [-32011]: "conflict",
  [-32012]: "forbidden",
  [-32013]: "idempotency-conflict",
  [-32014]: "idempotency-in-progress",
  [-32015]: "slow-consumer",
  [-32016]: "result-too-large",
  [-32017]: "replay-gap",
  [-32018]: "epoch-mismatch",
  [-32019]: "conversation-busy",
  [-32021]: "proposal-not-found",
  [-32022]: "proposal-not-pending",
  [-32023]: "proposal-invalid",
  [-32024]: "grant-not-found",
  [-32025]: "grant-invalid",
  [-32026]: "steer-refused",
  [-32027]: "steer-unconfirmed",
  [-32028]: "steer-not-writer",
  [-32029]: "capacity-exhausted",
  [-32030]: "committed-result-too-large",
  [-32031]: "task-catalog-pending",
  [-32032]: "task-agent-unavailable",
  [-32603]: "internal",
};

export class DaemonError extends Error {
  readonly kind: DaemonErrorKind;
  readonly code: number | null;

  constructor(kind: DaemonErrorKind, message: string, code: number | null = null) {
    super(message);
    this.name = "DaemonError";
    this.kind = kind;
    this.code = code;
  }

  static fromRpc(code: number, message: string): DaemonError {
    return new DaemonError(KIND_BY_CODE[code] ?? "protocol", message, code);
  }

  /**
   * True when the request may have been applied and the outcome is unknown,
   * so a retry of the same logical mutation must reuse its idempotency key.
   */
  get indeterminate(): boolean {
    return (
      this.kind === "timeout" ||
      this.kind === "disconnected" ||
      this.kind === "idempotency-in-progress" ||
      this.kind === "internal" ||
      this.kind === "protocol"
    );
  }

  /**
   * True when the daemon finished handling a keyed request and stored its reply under the key,
   * but the serialized reply exceeded the negotiated frame limit. Repeating the same key and
   * params replays this answer without re-running the handler; other params return conflict.
   * The reply body (including any domain-level failure inside it) and current state are not known.
   */
  get committed(): boolean {
    return this.kind === "committed-result-too-large";
  }

  /** Connection-level failures that make cached data stale. */
  get connectionLevel(): boolean {
    return (
      this.kind === "auth" ||
      this.kind === "version" ||
      this.kind === "capability-unavailable" ||
      this.kind === "disconnected" ||
      this.kind === "daemon-unavailable" ||
      this.kind === "invalid-handshake"
    );
  }
}

export function asDaemonError(error: unknown): DaemonError {
  if (error instanceof DaemonError) return error;
  return new DaemonError("protocol", error instanceof Error ? error.message : "unexpected failure");
}

/**
 * True when the daemon lacks the feature: it does not implement the method, does not offer the
 * capability, or the connection retried the handshake without an optional capability. Panels show
 * `unsupported` for these and retrying will not help.
 */
export function isMissingFeature(error: DaemonError): boolean {
  return (
    error.kind === "method-unavailable" ||
    error.kind === "capability-unavailable" ||
    error.kind === "capability-not-negotiated"
  );
}

/** Shown by the card and the Review view when this app did not start the running daemon (DPES-1105). */
export const APPROVER_REQUIRED_NOTICE =
  "This app did not start the orchestrator service that is running, so it cannot approve or reject for it. Close the app and open it again once the service has stopped, about a minute after running work finishes. Nothing is lost.";

/** The typed code a cloud submit answers with when its outcome awaits the cloud's settlement (DPES-881). */
export const AWAITING_SETTLEMENT_CODE = "awaiting_settlement";
/** What the screens say instead of that code: a run may already exist, so wait for settlement rather than start over. */
export const AWAITING_SETTLEMENT_NOTICE =
  "the upload outcome is unknown and the run is awaiting settlement, so a run may already exist. A new task would start a separate run. Wait for settlement instead.";

/** The reason an attempt failed, as the screens show it: the awaiting-settlement code becomes its notice. */
export function attemptFailureText(reason: string | undefined): string {
  const trimmed = reason?.trim();
  if (trimmed === AWAITING_SETTLEMENT_CODE) return AWAITING_SETTLEMENT_NOTICE;
  return trimmed || "unavailable.";
}

export interface ErrorPresentation {
  reason: string;
  nextStep: string;
}

export const CLOUD_SIGN_IN_REQUIRED_CODE = "cloud_sign_in_required";

const CLOUD_SIGN_IN_REQUIRED: ErrorPresentation = {
  reason: "The daemon's cloud sign-in is missing or expired.",
  nextStep:
    "Run gcloud auth login on this machine for CLI sign-in. " +
    "For Application Default Credentials, renew the file set by GOOGLE_APPLICATION_CREDENTIALS if configured. " +
    "Otherwise, run gcloud auth application-default login. Then try again.",
};

const PRESENTATION: Record<DaemonErrorKind, ErrorPresentation> = {
  auth: {
    reason: "The daemon rejected authentication.",
    nextStep: "Restart the daemon or reinstall the client, then reconnect.",
  },
  version: {
    reason: "No protocol version is shared with the daemon.",
    nextStep: "Update the desktop app or the daemon so their versions match.",
  },
  "capability-unavailable": {
    reason: "The daemon does not offer a capability this screen needs.",
    nextStep: "Update the daemon; the affected actions stay disabled.",
  },
  "capability-not-negotiated": {
    reason: "This connection did not negotiate the capability.",
    nextStep: "Reconnect to negotiate again.",
  },
  "method-unavailable": {
    reason: "The daemon does not implement this method.",
    nextStep: "No action will be taken; update the daemon.",
  },
  "invalid-handshake": {
    reason: "The daemon rejected the connection handshake.",
    nextStep: "Reconnect; if it persists, update the app and daemon together.",
  },
  "invalid-params": {
    reason: "The daemon rejected the request as invalid.",
    nextStep: "Check the entered values and try again.",
  },
  "not-found": {
    reason: "The record no longer exists.",
    nextStep: "Refresh the list.",
  },
  "parent-not-found": {
    reason: "The parent task does not exist.",
    nextStep: "Enter an existing task ID or leave the parent blank.",
  },
  conflict: {
    reason: "The record is not in a state that allows this action.",
    nextStep: "Refresh to see the current state before trying again.",
  },
  forbidden: {
    reason: "The daemon refused this action.",
    nextStep: "Nothing was changed. Check the task state and policy.",
  },
  "idempotency-conflict": {
    reason: "This request key was already used for a different request.",
    nextStep: "Review the form and submit again as a new request.",
  },
  "idempotency-in-progress": {
    reason: "The same request is still being processed.",
    nextStep: "Wait, then refresh; retrying reuses the same request key.",
  },
  "slow-consumer": {
    reason: "The live event stream fell behind and was closed by the daemon.",
    nextStep: "History may be incomplete; the client resubscribes and refreshes.",
  },
  "result-too-large": {
    reason: "The result is too large to return.",
    nextStep: "Narrow the request.",
  },
  "committed-result-too-large": {
    reason: "The daemon finished this request, but its result is too large to return.",
    nextStep: "Do not repeat it; refresh to check the current state.",
  },
  "replay-gap": {
    reason: "The saved event position is no longer valid.",
    nextStep: "History is incomplete; the client starts a fresh baseline.",
  },
  "epoch-mismatch": {
    reason: "The saved event position belongs to a different daemon store.",
    nextStep: "History is incomplete; the client starts a fresh baseline.",
  },
  "conversation-busy": {
    reason: "A reply to this conversation is still running.",
    nextStep: "Wait for the reply to finish or cancel it, then try again.",
  },
  "agent-starting": {
    reason: "The orchestrator's agent is still starting. Your message was not sent.",
    nextStep: "Try again in a moment.",
  },
  "proposal-not-found": {
    reason: "The proposal no longer exists.",
    nextStep: "Refresh the conversation; its history may have been cleared.",
  },
  "proposal-not-pending": {
    reason: "The proposal was already decided.",
    nextStep: "Refresh to see the daemon's current state.",
  },
  "proposal-invalid": {
    reason: "The daemon cannot approve this proposal now.",
    nextStep: "Approve the proposal it depends on first, then try again.",
  },
  "grant-not-found": {
    reason: "The standing approval or its repository or workstream no longer exists.",
    nextStep: "Refresh the list.",
  },
  "grant-invalid": {
    reason: "The daemon refused the terms of this standing approval.",
    nextStep: "Check the kinds and the limits, then try again.",
  },
  "steer-refused": {
    reason: "The daemon did not send the steer. The reason is shown above.",
    nextStep: "Resolve the reason, then send again.",
  },
  "steer-not-writer": {
    reason: "Another window holds the steer claim for this session.",
    nextStep: "Attach to the session to take the claim.",
  },
  "steer-unconfirmed": {
    reason: "The daemon did not confirm the steer. The agent may or may not have received it.",
    nextStep: "Check the agent's output before sending the message again.",
  },
  "capacity-exhausted": {
    reason: "Cloud capacity is full right now.",
    nextStep: "Wait for a slot to free up, then try again.",
  },
  internal: {
    reason: "The daemon reported an internal error.",
    nextStep: "The outcome may be unknown. Refresh before retrying.",
  },
  timeout: {
    reason: "The daemon did not answer in time.",
    nextStep: "The outcome may be unknown. Refresh before retrying.",
  },
  disconnected: {
    reason: "The connection to the daemon was lost.",
    nextStep: "Actions are paused until the client reconnects.",
  },
  "task-catalog-pending": {
    reason: "The task agent's model list is still loading.",
    nextStep: "Wait a moment, then submit again. No task was created.",
  },
  "task-agent-unavailable": {
    reason: "The requested agent cannot start.",
    nextStep: "Install the CLI or remove the invalid executable override, then reopen MCAO and try again.",
  },
  "daemon-unavailable": {
    reason: "The daemon is not running and could not be started.",
    nextStep:
      "Nothing is known about running work. Check daemon.log in the data directory, then use Refresh / reconnect.",
  },
  protocol: {
    reason: "The daemon sent an unexpected response.",
    nextStep: "Reconnect; if it persists, update the app and daemon together.",
  },
};

export function presentError(error: DaemonError): ErrorPresentation {
  if (error.kind === "task-agent-unavailable" && error.message) {
    const detail = error.message;
    return {
      ...PRESENTATION[error.kind],
      reason: `${detail.charAt(0).toUpperCase()}${detail.slice(1).replace(/\.$/, "")}.`,
    };
  }
  if (error.kind === "invalid-params" && error.message === CLOUD_SIGN_IN_REQUIRED_CODE) {
    return CLOUD_SIGN_IN_REQUIRED;
  }
  return PRESENTATION[error.kind];
}
