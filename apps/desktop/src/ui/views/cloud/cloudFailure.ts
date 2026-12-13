import {
  AWAITING_SETTLEMENT_CODE,
  AWAITING_SETTLEMENT_NOTICE,
  CLOUD_SIGN_IN_REQUIRED_CODE,
  presentError,
  type DaemonError,
} from "../../../daemon/errors";

/** The typed code the daemon sends when it has no cloud origin or storage bucket configured. */
const NOT_CONFIGURED = "cloud_not_configured";
const MISSING_CONFIG =
  "this daemon has no cloud configuration. Set AGENT_ORCH_CLOUD_ORIGIN " +
  "and AGENT_ORCH_CLOUD_BUCKET, then restart it.";

/**
 * The reason a cloud action failed, after its name. The UI keys on the daemon's typed code, never on its text:
 * a missing configuration gets a sentence that says what to set; a capacity refusal gets the presenter's reason and
 * next step (with upload-specific guidance when submitting a cloud run); an upload awaiting settlement gets its
 * notice; any other refusal shows the daemon's own words.
 */
export function cloudFailureText(action: string, error: DaemonError): string {
  if (error.kind === "invalid-params" && error.message === NOT_CONFIGURED) {
    return `${action} failed: ${MISSING_CONFIG}`;
  }
  if (error.kind === "invalid-params" && error.message === "cloud_work_target_not_configured") {
    return `${action} failed: set AGENT_ORCH_CLOUD_TARGET in the daemon configuration and restart it.`;
  }
  if (error.kind === "invalid-params" && error.message === CLOUD_SIGN_IN_REQUIRED_CODE) {
    const { reason, nextStep } = presentError(error);
    return `${action} failed. ${reason} ${nextStep}`;
  }
  if (error.kind === "invalid-params" && error.message === AWAITING_SETTLEMENT_CODE) {
    return `${action} failed: ${AWAITING_SETTLEMENT_NOTICE}`;
  }
  if (error.kind === "capacity-exhausted") {
    if (action === "Submit cloud run") {
      return (
        `${action} failed: The cloud has no free slot, or an upload for this task is already running. ` +
        "This request created nothing. Refresh the task before you retry, since a running upload may still create its run."
      );
    }
    const { reason, nextStep } = presentError(error);
    return `${action} failed: ${reason} ${nextStep}`;
  }
  return `${action} failed: ${error.message}`;
}
