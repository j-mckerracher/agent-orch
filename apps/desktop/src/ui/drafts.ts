/** Form drafts; they survive navigation and disconnects, and the window lifecycle when storage is given. */
import { Store } from "../daemon/store";
import type { TaskKind, DeliveryPolicy, AutonomyPolicy, AssignmentProfile } from "../daemon/types";

/** A pick in the New task form. `Inherit` sends nothing, so the daemon applies the project's default, then the machine's. */
export type DeliveryChoice = DeliveryPolicy | "Inherit";
export type VerificationChoice = "Inherit" | "None" | "Commands";

export interface SubmitDraft {
  objective: string;
  kind: TaskKind;
  profile: AssignmentProfile;
  agent: string;
  parentId: string;
  dependencies: string;
  verification: VerificationChoice;
  commands: string;
  delivery: DeliveryChoice;
  autonomy: AutonomyPolicy;
  maxRetries: string;
  maxRepairs: string;
}

export const emptySubmitDraft = (): SubmitDraft => ({
  objective: "",
  kind: "Implement",
  profile: "standard",
  agent: "",
  parentId: "",
  dependencies: "",
  verification: "Inherit",
  commands: "",
  delivery: "Inherit",
  autonomy: "ApprovalRequired",
  maxRetries: "1",
  maxRepairs: "1",
});

/**
 * A target key of a repository coordinator, which no longer exists. Snapshots saved before E1 retired them still hold
 * drafts and history under such keys, and an old `coordinator` map; the loaders drop those and keep everything else.
 */
export const isRemovedTargetKey = (key: string): boolean => key.startsWith("project:");

/**
 * Orchestrator Workspace conversation state (M7-10). Keys are opaque target keys chosen by the
 * view (`global`, `workstream:<id>`); this store only keeps their text. A draft is form text and is
 * never sent anywhere by being stored.
 */
export interface WorkspaceDrafts {
  /** The selected conversation target key, or null before the user has chosen one. */
  target: string | null;
  drafts: Record<string, string>;
}

export const emptyWorkspaceDrafts = (): WorkspaceDrafts => ({ target: null, drafts: {} });

export interface DraftsSnapshot {
  registerPath: string;
  submit: Record<string, SubmitDraft>;
  /** Absent until the workspace view stores something; snapshots persisted before M7-10 lack it. */
  workspace?: WorkspaceDrafts;
  /** Unsent replies on the task window, by task id (a message) or question id (an answer). Absent until one is typed. */
  task?: Record<string, string>;
}

/** Bump when the persisted shape changes; an unknown version is discarded. */
export const DRAFTS_STORAGE_KEY = "agent-orch.drafts.v1";

export type DraftStorage = Pick<Storage, "getItem" | "setItem">;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

function loadTexts(value: unknown): Record<string, string> {
  const texts: Record<string, string> = {};
  if (isRecord(value)) {
    for (const [key, text] of Object.entries(value)) {
      if (typeof text === "string") texts[key] = text;
    }
  }
  return texts;
}

function loadWorkspace(value: unknown): WorkspaceDrafts | null {
  if (!isRecord(value) || !isRecord(value.drafts)) return null;
  const drafts: Record<string, string> = {};
  for (const [key, text] of Object.entries(value.drafts)) {
    if (typeof text === "string" && !isRemovedTargetKey(key)) drafts[key] = text;
  }
  return { target: typeof value.target === "string" ? value.target : null, drafts };
}

function loadDrafts(storage: DraftStorage): DraftsSnapshot | null {
  try {
    const raw = storage.getItem(DRAFTS_STORAGE_KEY);
    if (!raw) return null;
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed) || typeof parsed.registerPath !== "string") return null;
    if (!isRecord(parsed.submit)) return null;
    const submit: Record<string, SubmitDraft> = {};
    for (const [project, draft] of Object.entries(parsed.submit)) {
      if (isRecord(draft)) submit[project] = { ...emptySubmitDraft(), ...(draft as Partial<SubmitDraft>) };
    }
    const snapshot: DraftsSnapshot = { registerPath: parsed.registerPath, submit };
    const workspace = loadWorkspace(parsed.workspace);
    if (workspace) snapshot.workspace = workspace;
    if (isRecord(parsed.task)) snapshot.task = loadTexts(parsed.task);
    return snapshot;
  } catch {
    return null;
  }
}

/**
 * Adds `text` to a draft without discarding what the person already typed. A blank draft becomes `text`; a written one
 * keeps its words and gets `text` after a blank line.
 */
export function appendDraft(existing: string, text: string): string {
  return existing.trim() === "" ? text : `${existing}\n\n${text}`;
}

/**
 * Drafts survive navigation and disconnects. With a `storage`, they also
 * survive closing and reopening the window; they hold form text only.
 */
export class DraftsStore extends Store<DraftsSnapshot> {
  constructor(storage?: DraftStorage) {
    super((storage && loadDrafts(storage)) || { registerPath: "", submit: {} });
    if (storage) {
      this.subscribe(() => {
        try {
          storage.setItem(DRAFTS_STORAGE_KEY, JSON.stringify(this.getSnapshot()));
        } catch {
          // Persistence is best effort; the in-memory draft is still intact.
        }
      });
    }
  }

  setRegisterPath = (registerPath: string): void => this.update({ registerPath });

  submitDraft(projectId: string): SubmitDraft {
    return this.getSnapshot().submit[projectId] ?? emptySubmitDraft();
  }

  patchSubmit(projectId: string, patch: Partial<SubmitDraft>): void {
    this.update({ submit: { ...this.getSnapshot().submit, [projectId]: { ...this.submitDraft(projectId), ...patch } } });
  }

  clearSubmit(projectId: string): void {
    const { [projectId]: _dropped, ...rest } = this.getSnapshot().submit;
    this.update({ submit: rest });
  }

  workspace(): WorkspaceDrafts {
    return this.getSnapshot().workspace ?? emptyWorkspaceDrafts();
  }

  workspaceDraft(targetKey: string): string {
    return this.workspace().drafts[targetKey] ?? "";
  }

  setWorkspaceTarget(targetKey: string): void {
    this.update({ workspace: { ...this.workspace(), target: targetKey } });
  }

  /** An empty draft is removed so cleared conversations do not accumulate keys. */
  setWorkspaceDraft(targetKey: string, text: string): void {
    const { [targetKey]: _dropped, ...rest } = this.workspace().drafts;
    this.update({ workspace: { ...this.workspace(), drafts: text === "" ? rest : { ...rest, [targetKey]: text } } });
  }

  taskDraft(key: string): string {
    return this.getSnapshot().task?.[key] ?? "";
  }

  /** An empty draft is removed so sent replies do not accumulate keys. */
  setTaskDraft(key: string, text: string): void {
    const { [key]: _dropped, ...rest } = this.getSnapshot().task ?? {};
    this.update({ task: text === "" ? rest : { ...rest, [key]: text } });
  }
}
