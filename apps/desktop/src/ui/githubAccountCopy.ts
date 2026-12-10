/**
 * Plain-language copy for the GitHub account card (DPES-1292 S7). A typed refusal reads as a sentence, never as its code.
 * The desktop has no locale layer, so the copy lives here, beside the card, as cloudOverflowCopy.ts does.
 */
import type { UnavailableReason } from "./githubAccount";

export const GITHUB_SECTION_TITLE = "GitHub account";
export const GITHUB_SECTION_INTRO =
  "Cloud agents clone, push and open pull requests as this GitHub account. The token stays on the controller and never reaches this machine.";
export const CHECKING_TEXT = "Checking GitHub sign-in…";
export const NOT_CONNECTED_TEXT = "No GitHub account is connected.";
export const CONNECT_LABEL = "Connect GitHub account";
export const DISCONNECT_LABEL = "Disconnect";
export const WAITING_TEXT = "Waiting for approval on GitHub…";
export const ENTER_CODE_TEXT = "Open GitHub, enter this code, and approve MCAO's access to your account.";
export const LINK_COPY_HINT_TEXT = "Clicking the link copies the code to your clipboard and opens GitHub in your browser.";
export const CODE_COPIED_TEXT = "Code copied to clipboard.";
export const COPY_FAILED_TEXT = "Opened GitHub, but could not copy the code to your clipboard. Copy it above.";
export const OPEN_FAILED_TEXT = "Code copied to clipboard, but your browser could not be opened. Open the address above manually.";
export const COPY_AND_OPEN_FAILED_TEXT =
  "Could not copy the code or open your browser. Copy the code and open the address above manually.";
export const STOP_WAITING_LABEL = "Stop waiting";
export const DISCONNECTED_TEXT = "GitHub account disconnected.";
export const CONNECTED_OUTCOME_TEXT = "GitHub account connected.";
export const REVOKE_NOT_CONFIRMED_TEXT =
  "Disconnected here, but GitHub did not confirm that the token was revoked. To revoke it now, remove this app at github.com/settings/applications.";

const UNAVAILABLE_TEXT: Record<UnavailableReason, string> = {
  source_off: "GitHub sign-in is turned off for this cloud controller, so no account can be connected here.",
  cloud_not_configured: "This daemon has no cloud configuration, so GitHub sign-in is not available here.",
};

const ENDED_TEXT = {
  expired: "The code expired before it was entered on GitHub. Connect again for a new code.",
  denied: "GitHub sign-in was declined. Connect again if that was a mistake.",
  cancelled: "Stopped waiting. Connect again to finish.",
} as const;

const FALLBACK_TEXT = "GitHub did not complete the request. Try again.";

/** The sentence for each typed refusal the daemon sends on the GitHub calls. A code without one reads as the fallback. */
const REFUSAL_TEXT: Partial<Record<string, string>> = {
  github_source_off: UNAVAILABLE_TEXT.source_off,
  cloud_not_configured: UNAVAILABLE_TEXT.cloud_not_configured,
  cloud_sign_in_required:
    "The cloud sign-in on this machine is missing or expired. Run gcloud auth login, then try again.",
  github_not_connected: "No GitHub account is connected. Connect one first.",
  github_authorization_expired: "The GitHub authorization has expired. Connect again to renew it.",
  github_account_mismatch:
    "GitHub signed in with a different account from the one set up for this owner. If you want to revoke that authorization, remove this app at github.com/settings/applications. Sign in to GitHub as the owner's account, then connect again.",
  github_app_not_installed:
    "The GitHub App is not installed for the account that authorized it. Install it for that account and connect again, or remove this app at github.com/settings/applications to revoke the authorization.",
  github_rate_limited: "GitHub is limiting requests right now. Wait a few minutes, then try again.",
  github_unreachable: "GitHub could not be reached, so nothing changed. Try again in a moment.",
  github_unexpected_response: "GitHub answered in a way the controller does not recognise. Try again later.",
  github_not_mapped: "No GitHub account is set up for this owner yet, so GitHub cannot be connected here.",
  github_flow_unknown: "This sign-in was replaced or has ended. Start again.",
  github_grant_busy: "The GitHub connection is being refreshed. Try again in a moment.",
  unavailable: "The controller could not read its GitHub state. Try again in a moment.",
};

export function unavailableText(reason: UnavailableReason): string {
  return UNAVAILABLE_TEXT[reason];
}

export function connectedText(login: string): string {
  return `Connected as ${login}.`;
}

export function endedText(kind: keyof typeof ENDED_TEXT): string {
  return ENDED_TEXT[kind];
}

export function refusalText(code: string): string {
  return REFUSAL_TEXT[code] ?? FALLBACK_TEXT;
}
