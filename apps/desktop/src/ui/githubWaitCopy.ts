/**
 * Copy for a cloud task that waits for the owner's GitHub connection, and for the pushed-commit check (DPES-1292). The
 * daemon sends typed codes, and every sentence the desktop shows for them lives here. An unknown code reads as unknown.
 */

const WAIT_LINES: Record<string, string> = {
  github_not_connected:
    "Waiting for GitHub. Connect your GitHub account, and this task runs in the cloud from its pushed commit.",
  github_authorization_expired:
    "Waiting for GitHub. Your GitHub connection has expired. Reconnect it, and this task runs in the cloud.",
};

const DELIVERY_LINES: Record<string, string> = {
  pending: "Checking the pushed commit on origin.",
  verified: "Pushed commit verified on origin.",
  not_found: "Pushed commit not found on origin.",
  unreadable: "Could not check the pushed commit on origin.",
};

export const GITHUB_CONNECT_LABEL = "Connect GitHub";

/** The sentence for a wait code. A code this app does not recognise is said so, never guessed at. */
export function githubWaitLine(code: string): string {
  return Object.hasOwn(WAIT_LINES, code)
    ? WAIT_LINES[code]
    : "Waiting for GitHub, for a reason this app does not recognise. Check the connection in Settings.";
}

/** The sentence for a delivery check state. An unknown state reads as unchecked, never as verified. */
export function deliveryCheckLine(state: string): string {
  return Object.hasOwn(DELIVERY_LINES, state)
    ? DELIVERY_LINES[state]
    : "The pushed commit could not be checked on origin.";
}
