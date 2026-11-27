/**
 * DPES-881: the cloud runs panel on the Agents view. It lists the runs this session submitted or opened, newest
 * first. A run opened by id joins the list once the service answers for it. Nothing here takes an origin, an
 * invoker or a bucket, and nothing checks a run id: the daemon refuses a malformed one.
 */
import { useState, type FormEvent } from "react";
import { useServices, useStore } from "../../services";
import { Button, Disclosure, Pill } from "../../theme";
import { CloudRunDetail } from "./CloudRunDetail";
import { CloudSubmitForm } from "./CloudSubmitForm";
import "./cloud.css";

export function CloudRunsPanel() {
  const { cloudRuns } = useServices();
  const { runs } = useStore(cloudRuns);
  const [selected, setSelected] = useState<string | null>(null);

  return (
    <section className="cloud-panel" aria-label="Cloud runs">
      <h3>Cloud runs</h3>
      <Disclosure summary="Submit a cloud run">
        <CloudSubmitForm onSubmitted={setSelected} />
      </Disclosure>
      <OpenRunById onOpen={setSelected} />
      {runs.length === 0 ? (
        <p className="muted">No cloud runs this session. Submit one, or open a run by id.</p>
      ) : (
        <ul className="cloud-runs" aria-label="Cloud run list">
          {runs.map((run) => (
            <li key={run.runId}>
              <button
                type="button"
                className="cloud-run-row"
                aria-pressed={run.runId === selected}
                onClick={() => setSelected(run.runId)}
              >
                <span className="cloud-run-id">{run.runId}</span>
                <Pill tone="neutral">{run.state ?? "not checked"}</Pill>
              </button>
            </li>
          ))}
        </ul>
      )}
      {selected !== null && <CloudRunDetail key={selected} runId={selected} />}
    </section>
  );
}

function OpenRunById({ onOpen }: { onOpen: (runId: string) => void }) {
  const [value, setValue] = useState("");

  const open = (event: FormEvent) => {
    event.preventDefault();
    onOpen(value.trim());
  };

  return (
    <form className="cloud-open" aria-label="Open a run by id" onSubmit={open}>
      <label className="cloud-field">
        <span>Run id</span>
        <input
          value={value}
          placeholder="run_ and 32 lowercase hex digits"
          onChange={(event) => setValue(event.target.value)}
        />
      </label>
      <Button type="submit">Open run</Button>
    </form>
  );
}
