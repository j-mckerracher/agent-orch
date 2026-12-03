/*
 * The Repositories panel of one workstream: the repositories it declares, the registered ones it can still declare,
 * and the repositories its tasks touch without declaring them. Each write quotes the revision the operator read, so a
 * stale write reloads the workstream instead of overwriting it (see `useGroupRunner`).
 */
import { useId, useState, type FormEvent } from "react";
import type { DaemonError } from "../../../daemon/errors";
import { MAX_WORKSTREAM_REPOSITORIES, type ProjectRow } from "../../../daemon/types";
import { ActionStatus, useAction } from "../../action";
import { basename } from "../../format";
import { useServices, useStore } from "../../services";
import { Button, Panel } from "../../theme";
import { RepositoryListNotice, useGroupRunner } from "./Manage";
import { addableRepositories, declaredRepositories, isRegistered, repositoryListState, touchedRepositories, type RepositoryListState, type WsGroup } from "./model";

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

/**
 * `lockedReason` disables every write and says why: fixture data, an archived workstream, a lost connection or unread
 * details. A declared repository the computer no longer registers stays listed as removed, and stays removable.
 */
export function RepositoriesPanel({ group, lockedReason, reasonId }: { group: WsGroup; lockedReason: string | null; reasonId: string }) {
  const { surfaces, data } = useServices();
  const { projects } = useStore(data);
  const change = useAction();
  const run = useGroupRunner(change, repositoryFailure);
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
  const off = change.pending || lockedReason !== null;
  // At the limit the add controls are off; Remove stays on.
  const addOff = off || full;
  const describedBy = lockedReason === null ? undefined : reasonId;
  const addDescribedBy = lockedReason === null && full ? limitId : describedBy;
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
      {declared.length === 0 ? (
        <p className="ws-subtle">{NO_DECLARED_REPOSITORIES}</p>
      ) : (
        <ul className="ws-repository-list" aria-label={`Repositories of ${group.title}`}>
          {declared.map((row) => (
            <li key={row.id} data-testid="ws-repository">
              <strong>{row.removed ? `${row.name} (removed from this computer)` : row.name}</strong>{" "}
              <small className="ws-subtle" title={row.id}>
                {row.id}
              </small>{" "}
              <Button
                disabled={off}
                aria-label={`Remove ${row.name}`}
                aria-describedby={describedBy}
                onClick={() => void run(`Remove repository ${row.name}`, () => surfaces.workstreams.removeRepository(target, row.id))}
              >
                Remove
              </Button>
            </li>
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
                  <Button
                    disabled={addOff || registered === null}
                    aria-describedby={addDescribedBy}
                    onClick={() => void run(`Declare repository ${basename(id)}`, () => surfaces.workstreams.addRepository(target, id))}
                  >
                    Add to declared repositories
                  </Button>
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
