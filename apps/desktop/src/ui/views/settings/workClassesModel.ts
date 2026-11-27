/** DPES-677. Pure parts of the Work classes editor: the draft rows, the local name checks and the refusal wording. */
import type { WorkClass, WorkClassRefusal } from "../../../sources/surfaces/types";

/** One class as the form holds it. An empty string means unset. */
export interface ClassRow {
  name: string;
  agent: string;
  model: string;
  effort: string;
}

const NAME_PATTERN = /^[a-z0-9-]{1,32}$/;
const NAME_RULE = "Use 1 to 32 lowercase letters, digits or hyphens.";

/** DPES-677. Snapshot classes as draft rows; an unset field becomes an empty string. */
export function rowsOf(classes: WorkClass[]): ClassRow[] {
  return classes.map((item) => ({ name: item.name, agent: item.agent ?? "", model: item.model ?? "", effort: item.effort ?? "" }));
}

/** DPES-677. Draft rows as the classes a save sends; an empty field becomes null. */
export function classesOf(rows: ClassRow[]): WorkClass[] {
  return rows.map((row) => ({ name: row.name, agent: row.agent || null, model: row.model || null, effort: row.effort || null }));
}

/** DPES-677. The first problem with the draft names, in row order, or null when the names can be saved. */
export function draftError(rows: ClassRow[]): string | null {
  const seen = new Set<string>();
  for (const { name } of rows) {
    if (name === "") return "Every work class needs a name.";
    if (!NAME_PATTERN.test(name)) return `Work class name "${name}" is not valid. ${NAME_RULE}`;
    if (seen.has(name)) return `Work class name "${name}" is used more than once.`;
    seen.add(name);
  }
  return null;
}

/** DPES-677. A new agent makes the model and effort of the old one meaningless, so both are cleared. */
export function withAgent(row: ClassRow, agent: string): ClassRow {
  return { ...row, agent, model: "", effort: "" };
}

/** DPES-677. A new model makes the effort of the old one meaningless, so it is cleared. */
export function withModel(row: ClassRow, model: string): ClassRow {
  return { ...row, model, effort: "" };
}

/** DPES-677. What a refused set says; the class is named only when the daemon names one. */
export function refusalText(refusal: WorkClassRefusal): string {
  return refusal.class === null ? `Not saved. ${refusal.detail}` : `Not saved. Work class "${refusal.class}": ${refusal.detail}`;
}
