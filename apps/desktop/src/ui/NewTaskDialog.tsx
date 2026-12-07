/** New task form in a dialog: kind, agent and delivery up front; the rest under "More options". */
import { useId, useState } from "react";
import type { DaemonError } from "../daemon/errors";
import { agentDisplayName } from "../daemon/agentDisplayNames";
import { ASSIGNMENT_PROFILES, type AssignmentProfile, type AutonomyPolicy, type EffectivePolicyChoice, type PolicyLayer, type TaskKind, type WorkItemWire } from "../daemon/types";
import type { PermissionLevel } from "../sources/surfaces/types";
import { Dialog } from "./Dialog";
import type { DeliveryChoice, SubmitDraft, VerificationChoice } from "./drafts";
import { intakeBlock } from "./intake";
import { verificationText } from "./format";
import { buildSubmission, policyChoiceOf } from "./submission";
import { useGate, useServices, useStore, useSurface } from "./services";
import { Button, Disclosure } from "./theme";
import { WorkItemIntake } from "./WorkItemIntake";
import { ErrorNotice } from "./widgets";
import { PermissionLevelNotes, PermissionLevelPicker } from "./views/workspace/PermissionLevelPicker";
import { TASK_PREFERENCE_KEY, browserStorage, permissionForSend, readSavedLevel, saveLevel } from "./views/workspace/permissionLevel";

const LAYER_TEXT: Record<PolicyLayer, string> = {
  task: "set on this task",
  project: "from this repository's defaults",
  machine: "from the machine default",
  role: "from an Agents role default",
};

const PROFILE_LABEL: Record<AssignmentProfile, string> = { "docs-only": "Docs only", small: "Small", standard: "Standard", "high-risk": "High risk" };

const SUBMISSION_HELP = "Submitting queues the task. An eligible task may start an agent automatically when the scheduler can run it.";

/** What a task submitted with these picks gets. The daemon resolves it; this shows its answer and the layer that decides it. */
function EffectivePolicyNotice({ projectId, choice, error }: { projectId: string; choice: EffectivePolicyChoice; error: string | null }) {
  const { surfaces } = useServices();
  const source = surfaces.projectDefaults;
  const loaded = useSurface(
    () => source.effectivePolicy(projectId, choice),
    `effective-policy:${projectId}:${JSON.stringify(choice)}`,
    source.provenance,
  );
  if (error !== null) return <p className="muted ps-wide">{error}</p>;
  if (loaded.status === "loading" || loaded.status === "unsupported") return null;
  if (loaded.status !== "ok") return <p className="muted ps-wide">Effective policy unavailable: {loaded.reason}</p>;
  const { delivery, verification, agent } = loaded.data;
  const agentText = agent === null ? "none set" : `${agentDisplayName(agent.value)} (${LAYER_TEXT[agent.layer]})`;
  return (
    <p className="muted ps-wide">
      Delivery: {delivery.value} ({LAYER_TEXT[delivery.layer]}). Verification: {verificationText(verification.value)} ({LAYER_TEXT[verification.layer]}). Agent: {agentText}.
    </p>
  );
}

export function NewTaskDialog({
  projectId,
  inPlace,
  workItem,
  onWorkItemChange,
  onClose,
}: {
  projectId: string;
  inPlace: boolean;
  workItem: WorkItemWire | null;
  onWorkItemChange: (next: WorkItemWire | null) => void;
  onClose: () => void;
}) {
  const { data, router, drafts } = useServices();
  const draft = useStore(drafts).submit[projectId] ?? drafts.submitDraft(projectId);
  const gate = useGate();
  const formId = useId();
  const submitHelpId = useId();
  const [errors, setErrors] = useState<string[]>([]);
  const [failure, setFailure] = useState<DaemonError | null>(null);
  const [busy, setBusy] = useState(false);
  const [permission, setPermission] = useState<PermissionLevel>(() => readSavedLevel(browserStorage(), TASK_PREFERENCE_KEY));
  // An older daemon predates permission levels and runs a task at Restricted, so the form reads Restricted (DPES-1105).
  const olderDaemon = gate.connected && !gate.can("permission_levels");
  const shownLevel: PermissionLevel = olderDaemon ? "restricted" : permission;
  const permissionOnWire = permissionForSend(permission, !olderDaemon);
  const choosePermission = (next: PermissionLevel) => {
    saveLevel(next, browserStorage(), TASK_PREFERENCE_KEY);
    setPermission(next);
  };
  const set = (patch: Parameters<typeof drafts.patchSubmit>[1]) => drafts.patchSubmit(projectId, patch);
  // A task of an in-place project (the home directory) runs in it directly, so it only reports.
  const block = intakeBlock(workItem);
  const picks: SubmitDraft = inPlace ? { ...draft, delivery: "ReportOnly" } : draft;
  const policy = policyChoiceOf(picks);
  const noticeChoice: EffectivePolicyChoice = { kind: draft.kind, ...policy.choice, ...(draft.agent.trim() === "" ? {} : { agent: draft.agent.trim() }) };

  const submit = async () => {
    if (busy) return;
    setFailure(null);
    const built = buildSubmission(projectId, picks, workItem, permissionOnWire);
    if (!built.ok) {
      setErrors(built.errors);
      return;
    }
    setErrors([]);
    setBusy(true);
    const result = await data.submitTask(built.submission);
    setBusy(false);
    if (result.ok) {
      drafts.clearSubmit(projectId);
      onClose();
      router.navigate({ name: "task", projectId, taskId: result.value.contract.id });
    } else {
      setFailure(result.error);
    }
  };

  return (
    <Dialog
      title="New task"
      onClose={onClose}
      footer={
        <>
          <Button onClick={onClose} disabled={busy}>
            Cancel
          </Button>
          <Button type="submit" form={formId} variant="primary" pending={busy} disabled={!gate.can("tasks") || block !== null} aria-describedby={submitHelpId}>
            Create task
          </Button>
        </>
      }
    >
      <WorkItemIntake value={workItem} onChange={onWorkItemChange} />
      <form
        id={formId}
        className="ps-form"
        onSubmit={(event) => {
          event.preventDefault();
          void submit();
        }}
      >
        <label className="ps-wide">
          Objective
          <textarea value={draft.objective} onChange={(e) => set({ objective: e.target.value })} />
        </label>
        <label>
          Kind
          <select value={draft.kind} onChange={(e) => set({ kind: e.target.value as TaskKind })}>
            <option>Implement</option>
            <option>Investigate</option>
          </select>
        </label>
        <label>
          Agent
          <input
            value={draft.agent}
            placeholder="Settings default"
            onChange={(e) => set({ agent: e.target.value })}
          />
        </label>
        <label>
          Profile
          <select value={draft.profile} onChange={(e) => set({ profile: e.target.value as AssignmentProfile })}>
            {ASSIGNMENT_PROFILES.map((profile) => (
              <option key={profile} value={profile}>
                {PROFILE_LABEL[profile]}
              </option>
            ))}
          </select>
        </label>
        {inPlace ? (
          <p className="muted ps-wide">This folder is the home directory: a task runs in it directly and only reports.</p>
        ) : (
          <label>
            Delivery
            <select value={draft.delivery} onChange={(e) => set({ delivery: e.target.value as DeliveryChoice })}>
              <option>Inherit</option>
              <option>ReportOnly</option>
              <option>LocalReview</option>
              <option>PullRequest</option>
            </select>
          </label>
        )}
        <EffectivePolicyNotice projectId={projectId} choice={noticeChoice} error={policy.error} />
        <Disclosure summary="More options" className="ps-wide">
          <div className="ps-form">
            <PermissionLevelPicker
              level={shownLevel}
              daemonAdvertises={!olderDaemon}
              agent={draft.agent.trim() || undefined}
              onChange={choosePermission}
            />
            <PermissionLevelNotes olderDaemon={olderDaemon} />
            <label>
              Autonomy
              <select value={draft.autonomy} onChange={(e) => set({ autonomy: e.target.value as AutonomyPolicy })}>
                <option>WorkspaceWrites</option>
                <option>ApprovalRequired</option>
              </select>
            </label>
            <label>
              Verification
              <select
                value={draft.verification}
                onChange={(e) => set({ verification: e.target.value as VerificationChoice })}
              >
                <option>Inherit</option>
                <option>None</option>
                <option>Commands</option>
              </select>
            </label>
            {draft.verification === "Commands" && (
              <label className="ps-wide">
                Verification commands (one per line; split on spaces, no shell quoting)
                <textarea value={draft.commands} onChange={(e) => set({ commands: e.target.value })} />
              </label>
            )}
            <label>
              Parent task ID (optional)
              <input value={draft.parentId} onChange={(e) => set({ parentId: e.target.value })} />
            </label>
            <label>
              Dependencies (task IDs, comma or space separated)
              <input value={draft.dependencies} onChange={(e) => set({ dependencies: e.target.value })} />
            </label>
            <label>
              Max retries
              <input value={draft.maxRetries} onChange={(e) => set({ maxRetries: e.target.value })} />
            </label>
            <label>
              Max repairs
              <input value={draft.maxRepairs} onChange={(e) => set({ maxRepairs: e.target.value })} />
            </label>
          </div>
        </Disclosure>
        <p id={submitHelpId} className="muted ps-wide">{SUBMISSION_HELP}</p>
        {!gate.connected && <p className="muted ps-wide">Offline: the draft is kept until you can create the task.</p>}
        {block !== null && <p className="muted ps-wide">{block}</p>}
        {errors.length > 0 && (
          <ul role="alert" className="ps-steps ps-wide">
            {errors.map((message) => (
              <li key={message}>{message}</li>
            ))}
          </ul>
        )}
        {failure && <ErrorNotice error={failure} action="Submitting the task" />}
        {failure?.indeterminate && (
          <p role="status" className="ps-wide">
            The outcome is unknown. Submitting the same form again reuses the same request key.
          </p>
        )}
      </form>
    </Dialog>
  );
}
