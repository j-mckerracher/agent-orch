/**
 * DPES-881: the submit form for one cloud run. It has no field for the control origin, invoker or bucket: the
 * daemon's configuration supplies them. It checks nothing either: the daemon refuses an invalid value, and that
 * refusal is what the form shows.
 */
import type { FormEvent } from "react";
import type { CloudSubmitDraft } from "../../cloudRuns";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useServices, useStore } from "../../services";
import { Button } from "../../theme";
import { cloudFailureText } from "./cloudFailure";

interface Field {
  key: keyof CloudSubmitDraft;
  label: string;
  placeholder?: string;
  optional?: boolean;
}

const FIELDS: readonly Field[] = [
  { key: "repo", label: "Repository path", placeholder: "Absolute path to the git repository" },
  { key: "commit", label: "Commit", placeholder: "Full lowercase SHA-1" },
  { key: "task_file", label: "Task file", placeholder: "Absolute path to the task file" },
  { key: "origin_repository", label: "GitHub repository", placeholder: "owner/name" },
  { key: "task_id", label: "Task id" },
  { key: "workflow_correlation", label: "Workflow correlation" },
  { key: "target", label: "Target" },
  { key: "harness", label: "Harness" },
  { key: "model", label: "Model" },
  { key: "thinking", label: "Thinking" },
  { key: "toolchain_profile", label: "Toolchain profile" },
  { key: "max_runtime_seconds", label: "Max runtime (seconds)" },
  { key: "assignment_id", label: "Assignment id", optional: true },
];

export function CloudSubmitForm({ onSubmitted }: { onSubmitted: (runId: string) => void }) {
  const { data, cloudRuns } = useServices();
  const { draft } = useStore(cloudRuns);
  const submit = useAction();

  const send = (fresh: boolean) => {
    const request = {
      repo: draft.repo.trim(),
      commit: draft.commit.trim(),
      task_file: draft.task_file.trim(),
      origin_repository: draft.origin_repository.trim(),
      task_id: draft.task_id.trim(),
      workflow_correlation: draft.workflow_correlation.trim(),
      target: draft.target.trim(),
      harness: draft.harness.trim(),
      model: draft.model.trim(),
      thinking: draft.thinking.trim(),
      toolchain_profile: draft.toolchain_profile.trim(),
      max_runtime_seconds: Number(draft.max_runtime_seconds),
      assignment_id: draft.assignment_id.trim() || null,
    };
    if (fresh) data.discardCloudSubmitKey(request);
    void submit.run("Submitting…", async (): Promise<Outcome> => {
      const result = await data.submitCloudRun(request);
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Submit cloud run", result.error) };
      cloudRuns.record(result.value.run_id, result.value.status);
      onSubmitted(result.value.run_id);
      return { kind: "saved", text: `Submitted ${result.value.run_id}.` };
    });
  };

  const submitRun = (event: FormEvent) => {
    event.preventDefault();
    send(false);
  };

  return (
    <form className="cloud-form" aria-label="Submit a cloud run" onSubmit={submitRun}>
      {FIELDS.map((field) => (
        <label key={field.key} className="cloud-field">
          <span>{field.optional ? `${field.label} (optional)` : field.label}</span>
          <input
            value={draft[field.key]}
            placeholder={field.placeholder}
            disabled={submit.pending}
            onChange={(event) => {
              submit.clear();
              cloudRuns.setDraftField(field.key, event.target.value);
            }}
          />
        </label>
      ))}
      <Button type="submit" variant="primary" pending={submit.pending}>
        Submit run
      </Button>
      <Button type="button" disabled={submit.pending} onClick={() => send(true)}>
        Start new submission
      </Button>
      <p className="cloud-form-note">
        A retry resends the same request, so a run already created is not duplicated. Start new submission sends the form
        under a new request id, which can create a second run: use it when the task file changed since the last attempt.
      </p>
      <ActionStatus action={submit} />
    </form>
  );
}
