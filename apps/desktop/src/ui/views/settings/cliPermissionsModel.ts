/**
 * Pure domain helpers for time-bound CLI permissions (Settings section & inline fail-and-prompt cards).
 */
import { presentError, type DaemonError } from "../../../daemon/errors";
import type { CliDurationCode } from "../../../daemon/types";
import type { ActivityItem, CliGrant, ConversationEntry, ToolItem } from "../../../sources/surfaces/types";
import type { Tone } from "../../theme";

export const CLI_SECTION_TITLE = "CLI permissions";
export const CLI_STANCE_TEXT =
  "Normal dev tools run freely. gh, az, gcloud, aws, kubectl and terraform need one-time time-bound approval below Full. Any other CLI can be allowed by name the same way.";
export const CLI_CODEX_NOTE = "Note: Codex does not enforce per-CLI blocks at launch.";
export const CLI_REVOKE_LOCKED_NOTE = "Only the app that started the service can grant or revoke CLI permissions.";
export const CLI_NOT_CONNECTED_REASON = "Reconnect to the daemon to manage CLI permissions.";
export const CLI_NAME_REASON = "Enter a CLI name using letters, digits, - or _.";
export const CLI_FIXTURE_TEXT = "Fixture data: nothing was saved.";

export const GUARDED_CLIS_DEFAULT: readonly string[] = ["gh", "az", "gcloud", "aws", "kubectl", "terraform"];

export interface CliDurationOption {
  value: CliDurationCode;
  label: string;
}

export const CLI_DURATION_OPTIONS: readonly CliDurationOption[] = [
  { value: "1h", label: "1 hour" },
  { value: "1d", label: "1 day" },
  { value: "30d", label: "30 days" },
  { value: "6m", label: "6 months" },
  { value: "1y", label: "1 year" },
  { value: "forever", label: "Forever" },
];

export const DEFAULT_CLI_DURATION: CliDurationCode = "30d";

const SHELL_TOOL_NAMES: Record<string, true> = {
  bash: true,
  shell: true,
  run_shell_command: true,
};

const ENV_ASSIGNMENT = /^[A-Za-z_][A-Za-z0-9_]*=(?:"[^"]*"|'[^']*'|[^\s]*)$/;

function stripQuotes(token: string): string {
  if ((token.startsWith('"') && token.endsWith('"')) || (token.startsWith("'") && token.endsWith("'"))) {
    return token.slice(1, -1);
  }
  return token;
}

function commandBasename(token: string): string {
  const clean = stripQuotes(token);
  const slash = Math.max(clean.lastIndexOf("/"), clean.lastIndexOf("\\"));
  const base = slash >= 0 ? clean.slice(slash + 1) : clean;
  return base.toLowerCase().replace(/\.exe$/, "");
}

/**
 * Splits a shell command summary into whitespace-separated tokens, respecting simple quotes
 * and stopping at shell control operators (`&&`, `||`, `;`, `|`).
 */
function leadingCommandTokens(summary: string): string[] {
  const tokens: string[] = [];
  let current = "";
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < summary.length; i++) {
    const ch = summary[i]!;
    if (quote !== null) {
      if (ch === quote) {
        quote = null;
      }
      current += ch;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === ";" || ch === "|" || ch === "&") {
      if (current.length > 0) tokens.push(current);
      break;
    }
    if (/\s/.test(ch)) {
      if (current.length > 0) {
        tokens.push(current);
        current = "";
      }
      continue;
    }
    current += ch;
  }
  if (current.length > 0) tokens.push(current);
  return tokens;
}

/**
 * Returns the guarded CLI name if `toolName` is a shell tool and `summary` invokes one of `guardedClis`
 * (allowing leading `KEY=val` assignments, `env`, `sudo`, or path prefixes like `/opt/homebrew/bin/gh`).
 */
export function extractBlockedGuardedCli(
  toolName: string,
  summary: string,
  guardedClis: readonly string[] = GUARDED_CLIS_DEFAULT,
): string | null {
  if (!SHELL_TOOL_NAMES[toolName.trim().toLowerCase()]) return null;
  const guarded = new Set(guardedClis.map((c) => c.toLowerCase()));
  const tokens = leadingCommandTokens(summary.trim());
  let idx = 0;

  while (idx < tokens.length) {
    const raw = tokens[idx]!;
    const base = commandBasename(raw);

    if (ENV_ASSIGNMENT.test(raw)) {
      idx++;
      continue;
    }
    if (base === "env") {
      idx++;
      while (idx < tokens.length && (tokens[idx]!.startsWith("-") || ENV_ASSIGNMENT.test(tokens[idx]!))) {
        idx++;
      }
      continue;
    }
    if (base === "sudo") {
      idx++;
      while (idx < tokens.length && tokens[idx]!.startsWith("-")) {
        const flag = tokens[idx]!;
        idx++;
        if ((flag === "-u" || flag === "-g" || flag === "-C" || flag === "-p") && idx < tokens.length) {
          idx++;
        }
      }
      continue;
    }
    return guarded.has(base) ? base : null;
  }
  return null;
}

/** Mirrors the daemon's cli_permissions.grant name rule; pass a trimmed name. */
export function isValidCliName(name: string): boolean {
  return /^[A-Za-z0-9_-]{1,64}$/.test(name);
}

export function isCliGrantActive(grant: CliGrant, nowMs = Date.now()): boolean {
  if (grant.status !== "active") return false;
  if (grant.revokedAtMs !== null) return false;
  if (grant.expiresAtMs !== null && nowMs >= grant.expiresAtMs) return false;
  return true;
}

/** True when an active machine-wide grant or matching project grant covers `cli`. */
export function isCliCovered(
  grants: readonly CliGrant[],
  cli: string,
  projectId?: string | null,
  nowMs = Date.now(),
): boolean {
  const target = cli.trim().toLowerCase();
  return grants.some((grant) => {
    if (grant.cli.toLowerCase() !== target) return false;
    if (!isCliGrantActive(grant, nowMs)) return false;
    if (grant.scope.kind === "machine") return true;
    return projectId != null && projectId !== "" && grant.scope.id === projectId;
  });
}

/** Minimal tool-call shape accepted by `detectBlockedClisInEntries` (supports both `ToolItem` and `ok?: boolean`). */
export interface ToolCallLike {
  name: string;
  summary: string;
  state?: ToolItem["state"] | string;
  ok?: boolean;
}

/**
 * Scans conversation entries (or raw `ActivityItem` / `ToolCallLike` items) for failed shell calls targeting
 * a guarded CLI that is not yet covered by an active grant. Returns unique CLI names in first-seen order.
 */
export function detectBlockedClisInEntries(
  entries: readonly (ConversationEntry | ActivityItem | ToolCallLike)[],
  grants: readonly CliGrant[],
  options: {
    projectId?: string | null;
    guardedClis?: readonly string[];
    nowMs?: number;
  } = {},
): string[] {
  const guardedClis = options.guardedClis ?? GUARDED_CLIS_DEFAULT;
  const nowMs = options.nowMs ?? Date.now();
  const seen = new Set<string>();
  const blocked: string[] = [];

  const checkTool = (tool: ToolCallLike) => {
    if (tool.ok !== false && tool.state !== "failed" && tool.state !== "error") return;
    const cli = extractBlockedGuardedCli(tool.name, tool.summary, guardedClis);
    if (cli === null || seen.has(cli)) return;
    if (isCliCovered(grants, cli, options.projectId, nowMs)) return;
    seen.add(cli);
    blocked.push(cli);
  };

  for (const entry of entries) {
    if ("kind" in entry) {
      if (entry.kind === "activity" && "items" in entry && Array.isArray(entry.items)) {
        for (const item of entry.items) {
          if (item.kind === "tool") checkTool(item);
        }
      } else if (entry.kind === "tool") {
        checkTool(entry);
      }
    } else if ("name" in entry && "summary" in entry) {
      checkTool(entry);
    }
  }

  return blocked;
}

export interface CliStatusChip {
  text: string;
  tone: Tone;
}

export function cliStatusChip(grant: CliGrant, nowMs = Date.now()): CliStatusChip {
  if (grant.status === "revoked" || grant.revokedAtMs !== null) {
    return { text: "Revoked", tone: "neutral" };
  }
  if (grant.status === "expired" || (grant.status === "active" && grant.expiresAtMs !== null && nowMs >= grant.expiresAtMs)) {
    return { text: "Expired", tone: "neutral" };
  }
  if (grant.status === "active") {
    return { text: "Active", tone: "ok" };
  }
  return { text: grant.status, tone: "warn" };
}

export function cliScopeText(grant: CliGrant): string {
  if (grant.scope.kind === "machine") return "All repositories";
  return grant.scope.label ?? grant.scope.id;
}

export function cliDurationLabel(code: string): string {
  return CLI_DURATION_OPTIONS.find((option) => option.value === code)?.label ?? code;
}

export function cliExpiryText(grant: CliGrant, nowMs = Date.now()): string {
  if (grant.expiresAtMs === null) return "Forever";
  const leftMs = grant.expiresAtMs - nowMs;
  if (leftMs <= 0) return "Expired";
  const mins = Math.ceil(leftMs / 60_000);
  if (mins < 60) return `${mins}m left`;
  const hours = Math.ceil(leftMs / 3_600_000);
  if (hours < 48) return `${hours}h left`;
  const days = Math.ceil(leftMs / 86_400_000);
  return `${days}d left`;
}

export function cliGrantFailureText(error: DaemonError): string {
  if (error.kind === "forbidden") return CLI_REVOKE_LOCKED_NOTE;
  const { reason, nextStep } = presentError(error);
  return `${reason} ${nextStep}`;
}

export function cliRevokeFailureText(error: DaemonError): string {
  if (error.kind === "forbidden") return CLI_REVOKE_LOCKED_NOTE;
  if (error.kind === "grant-not-found") return "That CLI permission no longer exists.";
  const { reason, nextStep } = presentError(error);
  return `${reason} ${nextStep}`;
}
