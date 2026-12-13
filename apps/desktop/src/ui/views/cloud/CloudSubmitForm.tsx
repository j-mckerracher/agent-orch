/**
 * DPES-881: the submit form for one cloud run. It asks only for the task id. The daemon derives every other submit
 * value from the task and its configuration, and refuses a caller assignment id. It checks nothing either: the daemon
 * refuses an invalid value, and that refusal is what the form shows.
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
}

const FIELDS: readonly Field[] = [
  { key: "task_id", label: "Task id" },
];

/** A new submit reports its task as running, so any other status means the run existed before this submit. */
function submittedText(runId: string, status: string): string {
  return status === "running" ? `Submitted ${runId}.` : `Run ${runId} already existed; its task is ${status}.`;
}

export function CloudSubmitForm({ onSubmitted }: { onSubmitted: (runId: string) => void }) {
  const { data, cloudRuns } = useServices();
  const { draft } = useStore(cloudRuns);
  const submit = useAction();

  const submitRun = (event: FormEvent) => {
    event.preventDefault();
    void submit.run("Submitting…", async (): Promise<Outcome> => {
      const taskId = draft.task_id.trim();
      const result = await data.submitCloudRun({ task_id: taskId });
      if (!result.ok) return { kind: "failed", text: cloudFailureText("Submit cloud run", result.error) };
      // The receipt reports the task's status, not the service's, so a new run has no state until its status is read.
      cloudRuns.record(result.value.run_id, null, taskId);
      onSubmitted(result.value.run_id);
      return { kind: "saved", text: submittedText(result.value.run_id, result.value.status) };
    });
  };

  return (
    <form className="cloud-form" aria-label="Submit a cloud run" onSubmit={submitRun}>
      {FIELDS.map((field) => (
        <label key={field.key} className="cloud-field">
          <span>{field.label}</span>
          <input
            value={draft[field.key]}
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
      <p className="cloud-form-note">
        A retry sends the same task. The daemon owns the request id, so a retry replays the run it already made instead
        of starting another.
      </p>
      <ActionStatus action={submit} />
    </form>
  );
}
