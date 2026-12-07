import { useId, useState } from "react";
import type { DaemonError } from "../daemon/errors";
import type { WorkItemWire } from "../daemon/types";
import { confirmCriterion, sourceLabel } from "./intake";
import { useGate, useServices } from "./services";
import { Button } from "./theme";
import { ErrorNotice } from "./widgets";

const HINT =
  "Paste the work item text, a Jira key such as DPES-673, or a GitHub issue reference such as owner/repo#12. A key or reference is recorded as the source only; nothing is fetched.";

/** DPES-673. Reads pasted text into a draft work item. The user confirms every criterion before the task can be submitted. */
export function WorkItemIntake({
  value,
  onChange,
}: {
  value: WorkItemWire | null;
  onChange: (next: WorkItemWire | null) => void;
}) {
  const { data } = useServices();
  const gate = useGate();
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<DaemonError | null>(null);
  const hintId = useId();

  const read = async () => {
    setFailure(null);
    setBusy(true);
    const result = await data.normalizeWorkItem(text);
    setBusy(false);
    if (result.ok) onChange(result.value);
    else setFailure(result.error);
  };

  const criteria = value?.acceptance_criteria ?? [];
  const confirmed = criteria.filter((criterion) => criterion.confirmed).length;

  return (
    <div className="ps-form">
      <label className="ps-wide">
        Work item (optional)
        <textarea aria-describedby={hintId} value={text} onChange={(event) => setText(event.target.value)} />
      </label>
      <p id={hintId} className="muted ps-wide">
        {HINT}
      </p>
      <div className="ps-form-footer">
        <Button pending={busy} disabled={!gate.can("tasks") || text.trim() === ""} onClick={() => void read()}>
          Read work item
        </Button>
        <span role="status" className="ui-action-pending">{busy ? "Reading the work item…" : null}</span>
      </div>
      {failure && <ErrorNotice error={failure} action="Reading the work item" />}
      {value && (
        <section aria-label="Work item review" className="ps-wide">
          <p>Source: {sourceLabel(value)}</p>
          <p>
            <strong>{value.title}</strong>
          </p>
          <p>{value.ask}</p>
          <fieldset>
            <legend>
              Acceptance criteria: {confirmed} of {criteria.length} confirmed
            </legend>
            <ol className="ps-steps">
              {criteria.map((criterion, index) => (
                <li key={index}>
                  <label>
                    <input
                      type="checkbox"
                      checked={criterion.confirmed}
                      onChange={(event) => onChange(confirmCriterion(value, index, event.target.checked))}
                    />{" "}
                    {criterion.text}
                    {criterion.drafted && <span className="muted"> (drafted: confirm it too)</span>}
                  </label>
                </li>
              ))}
            </ol>
          </fieldset>
          <Button onClick={() => onChange(null)}>Discard work item</Button>
        </section>
      )}
    </div>
  );
}
