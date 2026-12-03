/**
 * Pure parts of the Storage section (DPES-1220): what each retention control offers, which saves shorten what is kept
 * (and so need a preview first), and the words for sizes and results. No React: the section renders these and the tests
 * read them directly.
 */
import type { RetentionSettings, StorageCleanup, StorageKindUsage, StorageOrchestratorUsage, StorageRepoUsage } from "../../../sources/surfaces/types";

export type RetentionField = keyof RetentionSettings;

/** The text a control's typed value is kept as; a number box and a select both read and write text. */
export type RetentionTyped = Partial<Record<RetentionField, string>>;

/** Every setting the section shows, in the order the page lists them. */
export const RETENTION_FIELDS: readonly RetentionField[] = [
  "transcriptDays",
  "activityDays",
  "decisionLogDays",
  "sessionHandoffsKeep",
  "briefVersionsKeep",
  "finishedTaskDays",
  "idleDepsDays",
  "idleWorktreeDays",
  "databaseCapMb",
  "maxLiveSessions",
  "sessionIdleMinutes",
];

/**
 * One control. A select offers `choices`, where `null` is the setting's own word for no limit (`nullLabel`). A number box
 * takes a whole number from `min` to `max`.
 */
interface Control {
  label: string;
  hint: string;
  choices?: readonly (number | null)[];
  nullLabel?: string;
  unit?: "days" | "count" | "megabytes";
  min?: number;
  max?: number;
}

export const RETENTION_CONTROLS: Record<RetentionField, Control> = {
  transcriptDays: {
    label: "Conversation messages kept",
    hint: "Older messages are removed after this long. A conversation that loses some says so.",
    choices: [7, 14, 30, 90, 180, 365, null],
    nullLabel: "Forever",
    unit: "days",
  },
  activityDays: {
    label: "Agent activity kept",
    hint: "Tool and thinking records of agent runs. A run that is still going keeps its own.",
    choices: [7, 14, 30, 90],
    unit: "days",
  },
  decisionLogDays: {
    label: "Decision log kept",
    hint: "Each decision with its reason. Decisions about open tasks and workstreams are kept.",
    choices: [30, 90, 180, 365, null],
    nullLabel: "Forever",
    unit: "days",
  },
  sessionHandoffsKeep: {
    label: "Session handoffs kept per conversation",
    hint: "The notes an orchestrator session writes before it restarts. The newest are kept.",
    choices: [1, 5, 20],
    unit: "count",
  },
  briefVersionsKeep: {
    label: "Brief versions kept per conversation",
    hint: "Earlier versions of a standing brief. The current one is always kept.",
    choices: [1, 10, 50],
    unit: "count",
  },
  finishedTaskDays: {
    label: "Finished tasks kept",
    hint: "Counted from the day a task is archived. A task with unlanded work or an open commitment is kept.",
    choices: [30, 90, 180, 365, null],
    nullLabel: "Forever",
    unit: "days",
  },
  idleDepsDays: {
    label: "Dependency folders removed after idle",
    hint: "Git-ignored node_modules, target and .venv in an unused worktree slot.",
    choices: [1, 7, 30, null],
    nullLabel: "Never",
    unit: "days",
  },
  idleWorktreeDays: {
    label: "Idle worktrees removed after",
    hint: "A worktree slot that is clean, unused and holds no unlanded work.",
    choices: [7, 30, 90, null],
    nullLabel: "Never",
    unit: "days",
  },
  databaseCapMb: {
    label: "Database size limit",
    hint: "Over the limit, the oldest messages and activity go first. Decisions and handoffs are never removed for the limit.",
    choices: [100, 250, 500, 1000, null],
    nullLabel: "Off",
    unit: "megabytes",
  },
  maxLiveSessions: {
    label: "Live orchestrator sessions at most",
    hint: "Sessions that run at once. At the limit, the one idle longest is handed off and stopped.",
    min: 1,
    max: 16,
  },
  sessionIdleMinutes: {
    label: "Stop an idle session after (minutes)",
    hint: "A stopped session is rebuilt from the record on its next message.",
    min: 5,
    max: 1440,
  },
};

export const STORAGE_INTRO = "What MCAO keeps on this machine, and how long it keeps each kind of record. Saving removes nothing by itself.";
export const STORAGE_SAVED_TEXT = "Saved. Removal follows these settings from the next cleanup pass.";
export const RETENTION_UNAVAILABLE = "The daemon does not send storage settings, so they cannot be changed here.";
export const USAGE_UNSUPPORTED = "Storage use is not available on this daemon.";
export const INVALID_REASON = "Fix the numbers marked above before saving.";
export const PREVIEW_FAILED_TEXT = "The preview could not be read, so nothing was saved.";
export const CAP_PROTECTED_TEXT = "Over the size limit, but only decisions and handoffs are left, so nothing more was removed.";

const KB = 1024;
const MB = KB * 1024;
const GB = MB * 1024;

const scaled = (value: number, unit: string): string => `${value < 10 ? value.toFixed(1) : Math.round(value)} ${unit}`;

/** A size in the largest unit that reads well: `4.0 MB`, `250 MB`, `3.7 GB`. Below a kilobyte it is bytes. */
export function sizeText(bytes: number): string {
  if (bytes < KB) return `${bytes} bytes`;
  if (bytes < MB) return scaled(bytes / KB, "KB");
  if (bytes < GB) return scaled(bytes / MB, "MB");
  return scaled(bytes / GB, "GB");
}

/** `1 row`, `3120 rows`. `many` is the plural when adding an `s` would be wrong: `entry` takes `entries`. */
export function plural(count: number, noun: string, many = `${noun}s`): string {
  return `${count} ${count === 1 ? noun : many}`;
}

/** What one choice reads as, in the setting's own words: `90 days`, `Forever`, `Newest 5`, `250 MB`, `Off`. */
export function optionText(field: RetentionField, value: number | null): string {
  const control = RETENTION_CONTROLS[field];
  if (value === null) return control.nullLabel ?? "";
  switch (control.unit) {
    case "days":
      return value === 1 ? "1 day" : `${value} days`;
    case "count":
      return `Newest ${value}`;
    case "megabytes":
      return value >= 1000 ? `${value / 1000} GB` : `${value} MB`;
    default:
      return String(value);
  }
}

/** The `value` a select option carries: the number as text, or the empty text for a null choice. */
export const choiceValue = (value: number | null): string => (value === null ? "" : String(value));

/**
 * The choices a select offers: the design's list, plus the saved value when that list does not name it, in order, with
 * the null choice last. A setting changed outside this page still shows its own value.
 */
export function choicesFor(field: RetentionField, saved: number | null): readonly (number | null)[] {
  const choices = RETENTION_CONTROLS[field].choices ?? [];
  if (saved === null || choices.includes(saved)) return choices;
  const numbers = choices.filter((value): value is number => value !== null);
  const sorted = [...numbers, saved].sort((a, b) => a - b);
  return choices.includes(null) ? [...sorted, null] : sorted;
}

/** Settings that remove records already kept. A limit that does not remove anything never waits for a preview. */
const REMOVES: readonly RetentionField[] = [
  "transcriptDays",
  "activityDays",
  "decisionLogDays",
  "sessionHandoffsKeep",
  "briefVersionsKeep",
  "finishedTaskDays",
  "idleDepsDays",
  "idleWorktreeDays",
  "databaseCapMb",
];

/** Settings where `null` keeps the most: Forever, Never or Off. */
const NULL_KEEPS_MOST: Partial<Record<RetentionField, true>> = {
  transcriptDays: true,
  decisionLogDays: true,
  finishedTaskDays: true,
  idleDepsDays: true,
  idleWorktreeDays: true,
  databaseCapMb: true,
};

function isShorter(field: RetentionField, from: number | null, to: number | null): boolean {
  if (from === to) return false;
  if (from === null || to === null) return NULL_KEEPS_MOST[field] === true && to !== null;
  return to < from;
}

/** The settings a save would make shorter than the saved ones, so the page previews them before saving. */
export function shortenedFields(saved: RetentionSettings, proposed: RetentionSettings): RetentionField[] {
  return REMOVES.filter((field) => isShorter(field, saved[field], proposed[field]));
}

/** The whole number in `text` when it lies within `min` to `max`, else null. Spaces around it are ignored. */
export function parseWhole(text: string, min: number, max: number): number | null {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const value = Number(trimmed);
  return value >= min && value <= max ? value : null;
}

/**
 * What a save sends: each field from its typed text, else the saved value. `errors` names the number boxes whose text is
 * refused; their saved value stays in `retention` until the text is fixed. Every control writes only its own kind of value.
 */
export function proposedRetention(
  saved: RetentionSettings,
  typed: RetentionTyped,
): { retention: RetentionSettings; errors: Partial<Record<RetentionField, string>> } {
  const values = { ...saved } as Record<RetentionField, number | null>;
  const errors: Partial<Record<RetentionField, string>> = {};
  for (const field of RETENTION_FIELDS) {
    const text = typed[field];
    if (text === undefined) continue;
    const control = RETENTION_CONTROLS[field];
    if (control.choices) {
      if (text === "") {
        if (control.choices.includes(null)) values[field] = null;
      } else {
        values[field] = Number(text);
      }
      continue;
    }
    const value = parseWhole(text, control.min ?? 0, control.max ?? Number.MAX_SAFE_INTEGER);
    if (value === null) errors[field] = `Enter a whole number from ${control.min} to ${control.max}.`;
    else values[field] = value;
  }
  return { retention: values as RetentionSettings, errors };
}

const count = (value: number, noun: string): string | null => (value === 0 ? null : plural(value, noun));

/** What a cleanup pass reports: what it freed, what it removed, and whether the database file was compacted. */
export function cleanupText(report: StorageCleanup): string {
  const freed = report.freedDatabaseBytes + report.freedTaskStatusBytes + report.freedWorktreeBytes;
  const removed = [
    count(report.transcriptRowsRemoved, "message"),
    count(report.activityRowsRemoved, "activity row"),
    count(report.decisionRowsRemoved, "decision row"),
    count(report.handoffsRemoved, "handoff"),
    count(report.briefVersionsRemoved, "brief version"),
    count(report.knowledgeVersionsRemoved, "replaced document version"),
    count(report.tasksPruned, "finished task"),
    count(report.depsDirsRemoved, "dependency folder"),
    count(report.worktreeSlotsRemoved, "worktree slot"),
  ].filter((part): part is string => part !== null);
  const parts = [`Freed ${sizeText(freed)}.`, removed.length > 0 ? `Removed ${removed.join(", ")}.` : "Nothing was old enough to remove."];
  if (report.vacuumed) parts.push("The database file was compacted.");
  return parts.join(" ");
}

export const databaseText = (bytes: number, capMb: number | null): string =>
  `Database: ${sizeText(bytes)}. ${capMb === null ? "No size limit." : `Size limit ${sizeText(capMb * MB)}.`}`;
export const taskStatusText = (bytes: number): string => `Task status files: ${sizeText(bytes)}.`;
export const worktreesText = (bytes: number): string => `Worktrees: ${sizeText(bytes)}.`;
export const kindText = (row: StorageKindUsage): string => `${row.label}: ${sizeText(row.bytes)}, ${plural(row.rows, "row")}.`;
export const orchestratorText = (row: StorageOrchestratorUsage): string =>
  `${row.label}: ${sizeText(row.bytes)}, ${plural(row.entries, "entry", "entries")}.`;
export const repoText = (row: StorageRepoUsage): string =>
  `${row.projectName}: ${sizeText(row.totalBytes)} in ${plural(row.slotCount, "slot")}, ${row.idleSlotCount} idle. Dependency and build folders: ${sizeText(row.depsBytes)}.`;
