/*
 * The Repositories panel of one workstream: the repositories it declares, the registered ones it can still declare,
 * and the repositories its tasks touch without declaring them. Each write quotes the revision the operator read, so a
 * stale write reloads the workstream instead of overwriting it (see `useGroupRunner`).
 */
import { useId, useRef, useState, type FormEvent } from "react";
import type { DaemonError } from "../../../daemon/errors";
import { MAX_WORKSTREAM_REPOSITORIES, type ProjectRow } from "../../../daemon/types";
import { ActionStatus, useAction, useKeyedActions, type KeyedActions } from "../../action";
import { basename } from "../../format";
import { useServices, useStore } from "../../services";
import { Button, Panel } from "../../theme";
import { RepositoryListNotice, useGroupRunner } from "./Manage";
import { addableRepositories, declaredRepositories, isRegistered, repositoryListState, touchedRepositories, type RepositoryListState, type RepositoryRow, type WsGroup } from "./model";

export const ARCHIVED_REPOSITORIES_REASON = "This workstream is archived, so its repositories cannot change.";
const NO_DECLARED_REPOSITORIES =
  "No repositories declared yet. Add the repositories this workstream covers so its orchestrator knows where work goes.";
const CHANGED_TEXT = "This workstream changed or already has that setting. The list is reloading.";
const NOT_REGISTERED_TEXT = "That repository is no longer registered.";
const LIMIT_TEXT = `This workstream already declares ${MAX_WORKSTREAM_REPOSITORIES} repositories, the most it can have.`;

/** Plain words for the two refusals a repository write can meet; any other failure keeps the shared wording. */
function repositoryFailure(failure: DaemonError): string | null {
  if (failure.kind === "conflict") return CHANGED_TEXT;
  if (failure.kind === "not-found") return NOT_REGISTERED_TEXT;
  return null;
}

/** The first choice of the Add control: why it has none, or a prompt when it has choices. */
function choicePrompt(
  state: RepositoryListState,
  registered: readonly ProjectRow[] | null,
  choices: readonly ProjectRow[],
  full: boolean,
): string {
  if (full) return "Remove a repository to add another";
  if (registered === null) return state === "failed" ? "Retry to load repositories" : "Repositories are loading";
  if (choices.length > 0) return "Choose a repository";
  return registered.some((row) => row.archived !== true) ? "Every registered repository is declared already" : "No repository is registered on this computer";
}

/** One declared repository: its Remove, and the result of that Remove beside it. */
function DeclaredRepository({
  row,
  target,
  keyed,
  disabled,
  describedBy,
  onRun,
}: {
  row: RepositoryRow;
  target: { id: string; revision: number };
  keyed: KeyedActions<string>;
  disabled: boolean;
  describedBy: string | undefined;
  onRun: () => void;
}) {
  const { surfaces } = useServices();
  const targetRef = useRef(target);
  targetRef.current = target;
  const disabledRef = useRef(disabled);
  disabledRef.current = disabled;
  const rawAction = keyed.actionFor(row.id);
  const action = { ...rawAction, retry: () => { if (!disabledRef.current) rawAction.retry(); } };
  const run = useGroupRunner(rawAction, repositoryFailure);
  return (
    <li data-testid="ws-repository">
      <strong>{row.removed ? `${row.name} (removed from this computer)` : row.name}</strong>{" "}
      <small className="ws-subtle" title={row.id}>
        {row.id}
      </small>{" "}
      <Button
        pending={action.pending}
        disabled={disabled && !action.pending}
        aria-label={`Remove ${row.name}`}
        aria-describedby={describedBy}
        onClick={() => {
          void run(`Remove repository ${row.name}`, () => {
            onRun();
            return surfaces.workstreams.removeRepository(targetRef.current, row.id);
          });
        }}
      >
        Remove
      </Button>
      {action.state.phase === "idle" ? null : <ActionStatus action={action} />}
    </li>
  );
}

/** One touched repository's declare: its button, and the result of that declare beside it. */
function TouchedRepository({
  id,
  target,
  keyed,
  disabled,
  describedBy,
  onRun,
}: {
  id: string;
  target: { id: string; revision: number };
  keyed: KeyedActions<string>;
  disabled: boolean;
  describedBy: string | undefined;
  onRun: () => void;
}) {
  const { surfaces } = useServices();
  const targetRef = useRef(target);
  targetRef.current = target;
  const disabledRef = useRef(disabled);
  disabledRef.current = disabled;
  const rawAction = keyed.actionFor(id);
  const action = { ...rawAction, retry: () => { if (!disabledRef.current) rawAction.retry(); } };
  const run = useGroupRunner(rawAction, repositoryFailure);
  return (
    <>
      <Button
        pending={action.pending}
        disabled={disabled && !action.pending}
        aria-describedby={describedBy}
        onClick={() => {
          void run(`Declare repository ${basename(id)}`, () => {
            onRun();
            return surfaces.workstreams.addRepository(targetRef.current, id);
          });
        }}
      >
        Add to declared repositories
      </Button>
      {action.state.phase === "idle" ? null : <ActionStatus action={action} />}
    </>
  );
}

/**
 * `lockedReason` disables every write and says why: fixture data, an archived workstream, a lost connection or unread
 * details. A declared repository the computer no longer registers stays listed as removed, and stays removable.
 */
export function RepositoriesPanel({ group, lockedReason, reasonId }: { group: WsGroup; lockedReason: string | null; reasonId: string }) {
  const { surfaces, data } = useServices();
  const { projects } = useStore(data);
  const change = useAction();
  const run = useGroupRunner(change, repositoryFailure);
  // Each row's own write, keyed by repository. The result of a row that leaves its list shows above the lists.
  const removals = useKeyedActions<string>();
  const declarations = useKeyedActions<string>();
  const [last, setLast] = useState<{ kind: "remove" | "declare"; id: string } | null>(null);
  const [picked, setPicked] = useState("");
  const limitId = useId();
  const registered = projects.data;
  const listState = repositoryListState(projects);
  const full = group.repositories.length >= MAX_WORKSTREAM_REPOSITORIES;
  const declared = declaredRepositories(group.repositories, registered);
  const choices = registered === null ? [] : addableRepositories(group.repositories, registered);
  const touched = touchedRepositories(group);
  // A pick that is no longer offered (declared meanwhile, the list reloaded, or the limit reached) is not sent.
  const choice = !full && choices.some((row) => row.id === picked) ? picked : "";
  const target = { id: group.id, revision: group.revision };
  // Every write quotes the revision on screen, so writes run one at a time: a row's write holds the others.
  const rowBusy = declared.some((row) => removals.actionFor(row.id).pending) || touched.some((id) => declarations.actionFor(id).pending);
  const off = change.pending || rowBusy || lockedReason !== null;
  // At the limit the add controls are off; Remove stays on.
  const addOff = off || full;
  const describedBy = lockedReason === null ? undefined : reasonId;
  const addDescribedBy = lockedReason === null && full ? limitId : describedBy;
  const lastAction = last === null ? null : last.kind === "remove" ? removals.actionFor(last.id) : declarations.actionFor(last.id);
  const lastListed = last === null || (last.kind === "remove" ? declared.some((row) => row.id === last.id) : touched.includes(last.id));
  const submit = async (event: FormEvent) => {
    event.preventDefault();
    if (choice === "") return;
    // The pick leaves the form whatever the outcome: a refused pick is not kept to send again after the reload.
    setPicked("");
    await run(`Add repository ${basename(choice)}`, () => surfaces.workstreams.addRepository(target, choice));
  };
  return (
    <Panel title="Repositories" headingLevel={2} className="ws-repositories">
      {lockedReason !== null && (
        <p className="ws-reason" id={reasonId}>
          {lockedReason}
        </p>
      )}
      <RepositoryListNotice projects={projects} />
      {last !== null && !lastListed && lastAction !== null && lastAction.state.phase !== "idle" && <ActionStatus action={lastAction} />}
      {declared.length === 0 ? (
        <p className="ws-subtle">{NO_DECLARED_REPOSITORIES}</p>
      ) : (
        <ul className="ws-repository-list" aria-label={`Repositories of ${group.title}`}>
          {declared.map((row) => (
            <DeclaredRepository
              key={row.id}
              row={row}
              target={target}
              keyed={removals}
              disabled={off}
              describedBy={describedBy}
              onRun={() => setLast({ kind: "remove", id: row.id })}
            />
          ))}
        </ul>
      )}
      {touched.length > 0 && (
        <div className="ws-repository-touched">
          <h3>Touched by tasks but not declared</h3>
          <ul aria-label={`Repositories touched by tasks of ${group.title}`}>
            {touched.map((id) => (
              <li key={id} data-testid="ws-touched-repository">
                <strong>{basename(id)}</strong> <small className="ws-subtle">{id}</small>{" "}
                {registered !== null && !isRegistered(id, registered) ? (
                  <span className="ws-subtle">(removed from this computer)</span>
                ) : (
                  <TouchedRepository
                    id={id}
                    target={target}
                    keyed={declarations}
                    disabled={addOff || registered === null}
                    describedBy={addDescribedBy}
                    onRun={() => setLast({ kind: "declare", id })}
                  />
                )}
              </li>
            ))}
          </ul>
        </div>
      )}
      {full && lockedReason === null && (
        <p className="ws-reason" id={limitId}>
          {LIMIT_TEXT}
        </p>
      )}
      <form className="ws-inline-form" aria-label="Add repository" onSubmit={submit}>
        <label>
          Repository to add
          <select value={choice} disabled={addOff || choices.length === 0} onChange={(event) => setPicked(event.target.value)}>
            <option value="">{choicePrompt(listState, registered, choices, full)}</option>
            {choices.map((row) => (
              <option key={row.id} value={row.id}>
                {basename(row.id)} ({row.id})
              </option>
            ))}
          </select>
        </label>
        <Button type="submit" pending={change.pending} disabled={addOff || choice === ""} aria-describedby={addDescribedBy}>
          Add repository
        </Button>
      </form>
      <ActionStatus action={change} />
    </Panel>
  );
}
