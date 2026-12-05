/** Conversation targets of the Orchestrator Workspace and the keys that store their drafts. */
import type { ConversationTarget } from "../../../sources/surfaces/types";

export const GLOBAL_TARGET: ConversationTarget = { kind: "global" };

export interface TargetOption {
  key: string;
  target: ConversationTarget;
  /** Name shown in the picker and used in "Talking to: …". */
  label: string;
  /** One line under the header; never an invented figure. */
  scope: string;
  /** True for fixture-only options (Global in fixture mode): they carry the D10 PLACEHOLDER badge. */
  placeholder: boolean;
  /** 1 for a sub-workstream listed under its parent; absent (top level) otherwise. */
  depth?: number;
  /** The key of the parent option a nested option is listed under. */
  parentKey?: string;
  /** The parent workstream's title, for any sub-workstream, even when its parent is not offered as a target. Null when it is not known. */
  parentTitle?: string | null;
}

/** Stable key for a target; also the draft key. The `workstream:` prefix keeps workstreams apart from `global`. */
export function targetKey(target: ConversationTarget): string {
  return target.kind === "global" ? "global" : `workstream:${target.workstreamId}`;
}

/** The target a stored key names. Any other key, such as a removed repository's `project:` key, names none. */
export function parseTargetKey(key: string | null): ConversationTarget | null {
  if (key === "global") return GLOBAL_TARGET;
  if (key?.startsWith("workstream:") && key.length > "workstream:".length) {
    return { kind: "workstream", workstreamId: key.slice("workstream:".length) };
  }
  return null;
}

/** The id that names the target in the daemon; Global has none. */
export function targetId(target: ConversationTarget): string | null {
  return target.kind === "global" ? null : target.workstreamId;
}

/** Case-insensitive substring match over the option's label and scope. */
export function filterTargets(options: readonly TargetOption[], query: string): TargetOption[] {
  const needle = query.trim().toLowerCase();
  if (needle === "") return [...options];
  return options.filter((option) => `${option.label} ${option.scope}`.toLowerCase().includes(needle));
}
