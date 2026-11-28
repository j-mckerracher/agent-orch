/**
 * DPES-881: the submit form for one cloud run. It asks only for the task id and an optional assignment id: the daemon
 * derives every other submit value from the task and its configuration. It checks nothing either: the daemon refuses
 * an invalid value, and that refusal is what the form shows.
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
  optional?: boolean;
}

const FIELDS: readonly Field[] = [
  { key: "task_id", label: "Task id" },
  { key: "assignment_id", label: "Assignment id", optional: true },
];

export function CloudSubmitForm({ onSubmitted }: { onSubmitted: (runId: string) => void }) {
  const { data, cloudRuns } = useServices();
  const { draft } = useStore(cloudRuns);
  const submit = useAction();

  const send = (fresh: boolean) => {
    const assignmentId = draft.assignment_id.trim();
    const request = {
      task_id: draft.task_id.trim(),
      ...(assignmentId ? { assignment_id: assignmentId } : {}),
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
        A retry resends the same request and does not duplicate a run. Start new submission mints a new request id,
        which the daemon refuses for a task that already has one.
      </p>
      <ActionStatus action={submit} />
    </form>
  );
}
