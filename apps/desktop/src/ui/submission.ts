import type { SubmitDraft } from "./drafts";
import type { PermissionLevelWire, TaskPolicyChoice, TaskSubmission, WorkItemWire } from "../daemon/types";
import { isAssignmentProfile } from "../daemon/types";
import { isFixtureId } from "../daemon/api";
import { intakeBlock } from "./intake";

export type SubmissionResult = { ok: true; submission: TaskSubmission } | { ok: false; errors: string[] };

const ids = (text: string): string[] =>
  text
    .split(/[\s,]+/)
    .map((part) => part.trim())
    .filter(Boolean);

/** Mirrors `MAX_RETRIES` and `MAX_REPAIRS` in the engine's contract limits. */
const MAX_ATTEMPTS = 10;

function limit(text: string, label: string, errors: string[]): number {
  const value = Number(text);
  if (text.trim() === "" || !Number.isInteger(value) || value < 0 || value > MAX_ATTEMPTS) {
    errors.push(`${label} must be a whole number from 0 to ${MAX_ATTEMPTS}.`);
    return 0;
  }
  return value;
}

/** Accept display capitalization, but send only identifiers with a daemon launcher. */
function canonicalAgentId(value: string): "omp" | "codex" | "claude-code" | "github-copilot" | null {
  switch (value.trim().toLowerCase()) {
    case "omp":
      return "omp";
    case "codex":
      return "codex";
    case "claude-code":
    case "claude code":
      return "claude-code";
    case "github-copilot":
    case "github copilot":
      return "github-copilot";
    default:
      return null;
  }
}

/** The picks the daemon takes: an `Inherit` field is left out. `error` names a verification pick that has no command. */
export function policyChoiceOf(draft: SubmitDraft): { choice: TaskPolicyChoice; error: string | null } {
  const choice: TaskPolicyChoice = draft.delivery === "Inherit" ? {} : { delivery: draft.delivery };
  if (draft.verification === "None") return { choice: { ...choice, verification: "None" }, error: null };
  if (draft.verification === "Commands") {
    const commands = draft.commands
      .split("\n")
      .map((line) => line.trim().split(/\s+/).filter(Boolean))
      .filter((argv) => argv.length > 0);
    if (commands.length === 0) return { choice, error: "Add at least one verification command, or choose None." };
    return { choice: { ...choice, verification: { Commands: { commands } } }, error: null };
  }
  return { choice, error: null };
}

/** Validates the form locally; the daemon remains the authority on the contract. */
export function buildSubmission(projectId: string, draft: SubmitDraft, workItem: WorkItemWire | null = null, permission?: PermissionLevelWire): SubmissionResult {
  const errors: string[] = [];
  if (draft.objective.trim() === "") errors.push("Objective is required.");
  if (!isAssignmentProfile(draft.profile)) errors.push("Profile must be docs-only, small, standard or high-risk.");
  const block = intakeBlock(workItem);
  if (block !== null) errors.push(block);
  const agent = canonicalAgentId(draft.agent);
  if (draft.agent.trim() !== "" && agent === null) errors.push("Agent must be omp, codex, claude-code or github-copilot.");
  const dependencies = ids(draft.dependencies);
  const parent = draft.parentId.trim();
  if (dependencies.some(isFixtureId) || isFixtureId(parent)) {
    errors.push("Placeholder ids cannot be used as dependencies or parent.");
  }
  if (new Set(dependencies).size !== dependencies.length) errors.push("Dependencies must not repeat a task ID.");
  const maxRetries = limit(draft.maxRetries, "Max retries", errors);
  const maxRepairs = limit(draft.maxRepairs, "Max repairs", errors);
  const policy = policyChoiceOf(draft);
  if (policy.error !== null) errors.push(policy.error);
  if (errors.length > 0) return { ok: false, errors };
  return {
    ok: true,
    submission: {
      project_id: projectId,
      parent_id: parent === "" ? null : parent,
      objective: draft.objective.trim(),
      kind: draft.kind,
      profile: draft.profile,
      ...(agent === null ? {} : { agent }),
      dependencies,
      ...policy.choice,
      autonomy: draft.autonomy,
      max_retries: maxRetries,
      max_repairs: maxRepairs,
      ...(workItem === null ? {} : { work_item: workItem }),
      ...(permission === undefined ? {} : { permission }),
    },
  };
}
