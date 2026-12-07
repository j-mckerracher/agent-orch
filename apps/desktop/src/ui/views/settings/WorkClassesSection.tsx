/** DPES-677. The "Work classes" section of the Settings page: named defaults for agent, model and effort, saved as one set. */
import { useId, useState } from "react";
import { useGate, useServices, useSurface } from "../../services";
import { Button, EmptyState } from "../../theme";
import { Notice } from "../../widgets";
import { effortsFor } from "../workspace/ModelPicker";
import { SaveButton, useSaveGuard } from "./SaveBar";
import { FIXTURE_SAVE_TEXT, NOT_CONNECTED_REASON } from "./settingsModel";
import type { SaveResult } from "./useSettings";
import { useWorkClasses, type WorkClassesLoad, type WorkClassesModel } from "./useWorkClasses";
import { classesOf, draftError, rowsOf, withAgent, withModel, type ClassRow } from "./workClassesModel";

const INTRO_TEXT =
  "Named defaults for agent, model and effort. A task submitted with a work class uses the class's choices for anything the task leaves unset. The daemon checks each class's model and effort against the live agent catalog when you save, and one refused class keeps the whole set unsaved.";
const EMPTY_TEXT = "No work classes yet.";
const UNREADABLE_TEXT = "The saved work classes cannot be read, so no class applies. Saving replaces the saved set.";
const REFRESH_FAILED_TEXT = "The last refresh failed. The work classes shown may be out of date.";
const SAVED_TEXT = "Saved. Tasks submitted with a work class use these defaults.";
const UNSUPPORTED_TITLE = "Work classes are not available on this daemon.";
const UNSUPPORTED_DETAIL = "It does not offer the agents capability, so work classes cannot be changed here.";
const NO_AGENT_HINT = "Choose an agent to set its model and effort.";
const BLANK_ROW: ClassRow = { name: "", agent: "", model: "", effort: "" };

export function WorkClassesSection() {
  const model = useWorkClasses();
  const gate = useGate();
  const headingId = useId();
  const [retrying, setRetrying] = useState(false);
  const { load } = model;
  return (
    <section aria-labelledby={headingId} className="settings-section">
      <h2 id={headingId}>Work classes</h2>
      <p className="settings-intro">{INTRO_TEXT}</p>
      {load.status === "loading" || (load.status === "failed" && gate.settling) ? (
        <p role="status">Loading work classes...</p>
      ) : load.status === "unsupported" ? (
        <EmptyState role="status" title={UNSUPPORTED_TITLE} description={UNSUPPORTED_DETAIL} />
      ) : load.status === "failed" ? (
        <div>
          <Notice tone="bad" role="alert">
            The work classes could not be read. {load.reason}
          </Notice>
          <Button
            pending={retrying}
            onClick={() => {
              setRetrying(true);
              void model.reload().finally(() => setRetrying(false));
            }}
          >
            Retry
          </Button>
        </div>
      ) : (
        <WorkClassForm model={model} load={load} />
      )}
    </section>
  );
}

function WorkClassForm({ model, load }: { model: WorkClassesModel; load: Extract<WorkClassesLoad, { status: "ready" }> }) {
  const { surfaces } = useServices();
  const gate = useGate();
  const id = useId();
  const catalog = useSurface(() => surfaces.models.catalog(), "work-class-models", surfaces.models.provenance);
  const [rows, setRows] = useState<ClassRow[] | null>(null);
  const [result, setResult] = useState<SaveResult | null>(null);
  const { tried, guard } = useSaveGuard();
  const { snapshot } = load;
  const providers = catalog.status === "ok" ? catalog.data.providers : [];
  const value = rows ?? rowsOf(snapshot.classes);
  const reason = model.live && !gate.connected ? NOT_CONNECTED_REASON : draftError(value);
  const atMax = value.length >= snapshot.maxClasses;
  const change = (next: ClassRow[]) => {
    setRows(next);
    setResult(null);
  };
  const replace = (index: number, next: ClassRow) => change(value.map((row, i) => (i === index ? next : row)));
  const save = async () => {
    const outcome = await model.save(classesOf(value));
    if (outcome === null) return;
    setResult(outcome);
    if (outcome.kind === "saved") setRows(null);
  };
  return (
    <>
      {(snapshot.state === "invalid_configuration" || snapshot.state === "unavailable") && <Notice tone="warn">{UNREADABLE_TEXT}</Notice>}
      {load.refreshFailed && <Notice tone="warn">{REFRESH_FAILED_TEXT}</Notice>}
      {catalog.status !== "loading" && catalog.status !== "ok" && <Notice tone="warn">{catalog.reason}</Notice>}
      <form onSubmit={guard(reason, () => void save())}>
        {value.length === 0 && <p className="settings-hint">{EMPTY_TEXT}</p>}
        {value.map((row, i) => {
          const prefix = `${id}-${i}`;
          const provider = providers.find((item) => item.id === row.agent);
          const models = provider?.models.status === "ok" ? provider.models.value : [];
          const selected = models.find((item) => item.id === row.model);
          const efforts = effortsFor(provider, selected);
          return (
            <fieldset key={i} disabled={model.saving}>
              <legend>Work class {i + 1}</legend>
              <div className="settings-row">
                <label htmlFor={`${prefix}-name`}>Name</label>
                <input
                  id={`${prefix}-name`}
                  type="text"
                  value={row.name}
                  spellCheck={false}
                  autoComplete="off"
                  onChange={(event) => replace(i, { ...row, name: event.target.value })}
                />
              </div>
              <div className="settings-row">
                <label htmlFor={`${prefix}-agent`}>Agent</label>
                <select id={`${prefix}-agent`} value={row.agent} onChange={(event) => replace(i, withAgent(row, event.target.value))}>
                  <option value="">No default agent</option>
                  {row.agent !== "" && provider === undefined && <option value={row.agent}>{row.agent} (unavailable)</option>}
                  {providers.map((item) => (
                    <option key={item.id} value={item.id} disabled={!item.launchable}>
                      {item.name}
                      {item.launchable ? "" : " (unavailable)"}
                    </option>
                  ))}
                </select>
              </div>
              <div className="settings-row">
                <label htmlFor={`${prefix}-model`}>Model</label>
                <select
                  id={`${prefix}-model`}
                  value={row.model}
                  disabled={row.agent === "" || (models.length === 0 && row.model === "")}
                  onChange={(event) => replace(i, withModel(row, event.target.value))}
                >
                  <option value="">Agent default model</option>
                  {row.model !== "" && selected === undefined && <option value={row.model}>{row.model} (unavailable)</option>}
                  {models.map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.label}
                    </option>
                  ))}
                </select>
                {provider !== undefined && provider.models.status !== "ok" && <p className="settings-hint">{provider.models.reason}</p>}
              </div>
              <div className="settings-row">
                <label htmlFor={`${prefix}-effort`}>Effort</label>
                <select
                  id={`${prefix}-effort`}
                  value={row.effort}
                  disabled={row.agent === "" || (efforts.length === 0 && row.effort === "")}
                  onChange={(event) => replace(i, { ...row, effort: event.target.value })}
                >
                  <option value="">Agent default effort</option>
                  {row.effort !== "" && !efforts.includes(row.effort) && <option value={row.effort}>{row.effort} (unavailable)</option>}
                  {efforts.map((effort) => (
                    <option key={effort} value={effort}>
                      {effort}
                    </option>
                  ))}
                </select>
                {row.agent !== "" && efforts.length === 0 && <p className="settings-hint">No effort levels are reported for this choice.</p>}
              </div>
              {row.agent === "" && <p className="settings-hint">{NO_AGENT_HINT}</p>}
              <Button disabled={model.saving} onClick={() => change(value.filter((_, j) => j !== i))}>
                Remove work class {i + 1}
              </Button>
            </fieldset>
          );
        })}
        {atMax && <p className="settings-hint">{`This daemon allows at most ${snapshot.maxClasses} work classes.`}</p>}
        <div className="settings-actions">
          <Button disabled={model.saving || atMax} onClick={() => change([...value, BLANK_ROW])}>
            Add work class
          </Button>
          <SaveButton label="Save work classes" reason={reason} saving={model.saving} tried={tried} />
          <div role="status" aria-live="polite" aria-label="Work classes save result" className="settings-result">
            {result?.kind === "saved" && <p>{SAVED_TEXT}</p>}
            {result?.kind === "fixture" && <p>{FIXTURE_SAVE_TEXT}</p>}
            {result?.kind === "failed" && <Notice tone="bad">{result.message}</Notice>}
          </div>
        </div>
      </form>
    </>
  );
}
