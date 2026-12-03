/**
 * The Skills view's rules as pure functions: what a row says about where a skill loads, which errors block an install,
 * which folders are default targets, and how a search narrows the list. The components only render these answers.
 */
import { agentDisplayName } from "../../../daemon/agentDisplayNames";
import type {
  SkillDiagnostic,
  SkillEntry,
  SkillHistoryRow,
  SkillLoadedBy,
  SkillRoot,
  SkillShadow,
  SkillSource,
  SkillStage,
  SkillsSnapshot,
  StagedSkillFile,
} from "../../../sources/surfaces/types";
import { PERMISSION_LEVELS, permissionLabel } from "../workspace/permissionLevel";

/** The one error the daemon reports for extra frontmatter keys. The skill still loads, so it does not block an install. */
export const NON_BLOCKING_ERROR = "unexpected_fields";

/** Restricted and Extended are never observed, so a row says so instead of implying they load or do not. */
export const NOT_OBSERVED_NOTE = "Restricted and Extended: not observed.";
export const NO_LOADS_TEXT = "No harness loads it at Auto or Full.";

/** The harnesses the daemon observes, in the order of its observation matrix. */
export const HARNESS_IDS = ["claude-code", "codex", "github-copilot", "omp"] as const;
/** The levels the daemon observes. Restricted and Extended are never observed, so a row says so. */
export const LOAD_LEVELS = ["auto", "full"] as const;

export const SKILLS_UNSUPPORTED_REASON =
  "This orchestrator service does not offer skills. Update the service to see and change skills here.";

export interface SourceFields {
  kind: "folder" | "git";
  folder: string;
  url: string;
  ref: string;
  subpath: string;
}

export interface RootGroup {
  root: SkillRoot;
  skills: SkillEntry[];
}

export function levelLabel(level: string): string {
  const known = PERMISSION_LEVELS.find((candidate) => candidate === level);
  return known === undefined ? level : permissionLabel(known);
}

export function loadsText(entry: SkillLoadedBy): string {
  return `${agentDisplayName(entry.agent)}: ${entry.levels.map(levelLabel).join(", ")}`;
}

export function shadowText(shadow: SkillShadow): string {
  const agent = agentDisplayName(shadow.agent);
  if (shadow.effect === "hidden") return `${agent}: hidden, because the copy at ${shadow.path} wins.`;
  if (shadow.effect === "renamed") return `${agent}: renamed, because the copy at ${shadow.path} keeps the name.`;
  return `${agent}: shadowed by the copy at ${shadow.path}.`;
}

export function tokensText(tokens: number): string {
  return `about ${tokens} tokens`;
}

export function countText(root: SkillRoot): string {
  const skills = `${root.skillCount} ${root.skillCount === 1 ? "skill" : "skills"}`;
  return root.errorCount > 0 ? `${skills}, ${root.errorCount} with errors` : skills;
}

/** A commit is shown by its first twelve characters in lists; the review shows the whole SHA. */
export function sourceText(row: SkillHistoryRow): string {
  return row.commit === null ? row.source : `${row.source} at ${row.commit.slice(0, 12)}`;
}

export function historyText(row: SkillHistoryRow): string {
  if (row.event === "install") {
    return `Installed ${row.name} from ${sourceText(row)}${row.replaced ? ", replacing the copy that was there" : ""}.`;
  }
  if (row.event === "uninstall") return `Uninstalled ${row.name} from ${row.path}.`;
  return `${row.event} ${row.name}`;
}

/** The folder a skill is installed as: the last segment of its path, which the install audit row is bound to. */
export function folderName(path: string): string {
  return /[^\\/]+$/.exec(path)?.[0] ?? path;
}

/** The review's label for a source: a folder's path, or a git URL with the ref and subfolder that were staged. */
export function sourceLabel(source: SkillSource): string {
  if (source.kind === "folder") return source.path;
  const ref = source.ref === undefined ? "" : ` at ${source.ref}`;
  const subfolder = source.subpath === undefined ? "" : `, subfolder ${source.subpath}`;
  return `${source.url}${ref}${subfolder}`;
}

/** The source the form describes, or null while a required field is empty. Optional fields stay out when blank. */
export function buildSource(fields: SourceFields): SkillSource | null {
  if (fields.kind === "folder") {
    const path = fields.folder.trim();
    return path === "" ? null : { kind: "folder", path };
  }
  const url = fields.url.trim();
  if (url === "") return null;
  const ref = fields.ref.trim();
  const subpath = fields.subpath.trim();
  return {
    kind: "git",
    url,
    ...(ref === "" ? {} : { ref }),
    ...(subpath === "" ? {} : { subpath }),
  };
}

/** Only an error blocks an install, and not every error: `unexpected_fields` still loads. Warnings never block. */
export function isBlockingError(diagnostic: SkillDiagnostic): boolean {
  return diagnostic.code !== NON_BLOCKING_ERROR;
}

export function blockingErrors(errors: readonly SkillDiagnostic[]): SkillDiagnostic[] {
  return errors.filter(isBlockingError);
}

/** Why the staged copy cannot be installed yet, or null. The approver lock is checked by the view, not here. */
export function installBlockReason(stage: SkillStage, replace: boolean): string | null {
  if (blockingErrors(stage.errors).length > 0) return "Fix the errors above before installing.";
  if (stage.conflicts.length > 0 && !replace) return "Confirm the replacement before installing.";
  return null;
}

/** The skill folder MCAO installs into by default: the one every harness can reach at Auto and Full. */
export function isDefaultInstallTarget(root: SkillRoot): boolean {
  return root.installTarget && /[\\/]\.agents[\\/]skills$/.test(root.path);
}

/** What an install target reaches, as the observation matrix states it. Empty for a folder the matrix does not cover. */
export function targetReach(root: SkillRoot): string {
  if (/[\\/]\.claude[\\/]skills$/.test(root.path)) return "Claude Code reads this folder only at Full.";
  if (/[\\/]\.agents[\\/]skills$/.test(root.path)) {
    return "Codex, GitHub Copilot and OMP read this folder at Auto and Full. Claude Code does not read it.";
  }
  return "";
}

/** Whether a root loads for a harness at a level, or null when the daemon did not observe that pair. */
export function observedLoad(root: SkillRoot, agent: string, level: string): boolean | null {
  return root.loads.find((cell) => cell.agent === agent && cell.level === level)?.loaded ?? null;
}

/** True only when every Auto and Full cell of the root was observed, and none of them loads. */
export function rootLoadsNothing(root: SkillRoot): boolean {
  return HARNESS_IDS.every((agent) => LOAD_LEVELS.every((level) => observedLoad(root, agent, level) === false));
}

/**
 * Where a row's copy loads at Auto and Full. A harness or level the root did not observe reads as not observed, and
 * "No harness loads it" is said only when every Auto and Full cell was observed false.
 */
export function loadLines(skill: SkillEntry, root: SkillRoot): string[] {
  const lines = skill.loadedBy.map(loadsText);
  for (const agent of HARNESS_IDS) {
    const unobserved = LOAD_LEVELS.filter((level) => observedLoad(root, agent, level) === null);
    if (unobserved.length > 0) {
      lines.push(`${agentDisplayName(agent)}: not observed at ${unobserved.map(levelLabel).join(", ")}.`);
    }
  }
  if (lines.length === 0 && rootLoadsNothing(root)) lines.push(NO_LOADS_TEXT);
  return lines;
}

export function matchesSearch(skill: SkillEntry, query: string): boolean {
  const needle = query.trim().toLowerCase();
  if (needle === "") return true;
  return skill.name.toLowerCase().includes(needle) || (skill.description ?? "").toLowerCase().includes(needle);
}

/** Roots in the daemon's order, each with the skills that match. A search leaves out roots with no match. */
export function groupByRoot(snapshot: SkillsSnapshot, query: string): RootGroup[] {
  const groups = snapshot.roots.map((root) => ({
    root,
    skills: snapshot.skills.filter((skill) => skill.rootId === root.id && matchesSearch(skill, query)),
  }));
  return query.trim() === "" ? groups : groups.filter((group) => group.skills.length > 0);
}

/** SKILL.md first, then the other files in the order the daemon gave them. */
export function fileOrder(files: readonly StagedSkillFile[]): StagedSkillFile[] {
  return [...files.filter((file) => file.path === "SKILL.md"), ...files.filter((file) => file.path !== "SKILL.md")];
}
