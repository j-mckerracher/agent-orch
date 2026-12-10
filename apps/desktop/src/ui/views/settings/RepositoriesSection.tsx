import { useEffect, useId, useRef, useState } from "react";
import type { ProjectRow } from "../../../daemon/types";
import { APPROVER_REQUIRED_NOTICE, presentError, type DaemonError } from "../../../daemon/errors";
import { ActionStatus, useAction } from "../../action";
import { basename } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Dialog } from "../../Dialog";
import { Button, Pill } from "../../theme";
import { LoadableRegion } from "../../widgets";
import { REPOSITORY_PATH_EXAMPLE, REPOSITORY_PATH_HINT, REPOSITORY_PATH_LABEL, repositoryPathProblem } from "../../repositoryPath";

type VisibleRootState = Exclude<NonNullable<ProjectRow["root_state"]>, "linked_worktree">;

const ROOT_STATE_LABEL: Record<VisibleRootState, string> = {
  missing: "Folder missing",
  not_git: "Not a Git repository",
};

/** Linked worktrees are temporary and stay registered in the daemon, but are hidden from this list. */
function isVisibleRepository(row: ProjectRow): row is ProjectRow & { root_state?: VisibleRootState } {
  return row.root_state !== "linked_worktree";
}

/** A missing folder is stale, so the bulk action takes it. A folder that is not a repository is left to Delete. */
function isBulkRemovable(row: ProjectRow): boolean {
  return row.root_state === "missing";
}

function removalFailure(error: DaemonError): string {
  if (error.kind === "conflict") return "Cannot delete this repository while it has active tasks or pending approvals.";
  const { reason, nextStep } = presentError(error);
  return `The repository was not deleted. ${reason} ${nextStep}`;
}

export function RepositoriesSection() {
  const { data, drafts, router } = useServices();
  const { projects } = useStore(data);
  const { registerPath } = useStore(drafts);
  const gate = useGate();
  const inputId = useId();
  const hintId = useId();
  const headingId = useId();
  const formId = useId();
  const [localError, setLocalError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  // The dialog closes on success, so the result shows beside the list; a failure stays in the dialog, where it is read.
  const register = useAction();
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);
  // The ids the bulk dialog was opened with, so it removes exactly the rows the person was shown.
  const [confirmFlagged, setConfirmFlagged] = useState<string[] | null>(null);
  const dialogOpen = confirmRemove !== null || confirmFlagged !== null;
  const remove = useAction();
  const flagged = (projects.data ?? []).filter(isBulkRemovable);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const rowsRef = useRef(new Map<string, HTMLLIElement>());
  const pendingFocusRef = useRef<string | null>(null);
  const latestRows = useRef<readonly ProjectRow[]>([]);
  const removeLocked = !(gate.connected && gate.connection.approver);
  const removeReasonId = useId();

  const submit = () => {
    const path = registerPath.trim();
    const problem = repositoryPathProblem(path);
    if (problem) {
      setLocalError(problem);
      return;
    }
    setLocalError(null);
    void register.run("Registering…", async () => {
      const result = await data.registerProject(path);
      if (!result.ok) {
        const { reason, nextStep } = presentError(result.error);
        // The daemon's own sentence says what the folder is wrong about, which the fixed reason does not.
        const detail = result.error.kind === "invalid-params" ? ` ${result.error.message}` : "";
        throw new Error(`The repository was not registered. ${reason} ${nextStep}${detail}`);
      }
      drafts.setRegisterPath("");
      setAdding(false);
      return { kind: "saved", text: "Repository registered." };
    });
  };

  const close = () => {
    setAdding(false);
    setLocalError(null);
    register.clear();
  };

  const closeRemove = () => {
    if (remove.pending) return;
    setConfirmRemove(null);
    setConfirmFlagged(null);
    remove.clear();
  };

  const focusAfterRemove = (removedId: string) => {
    const list = (projects.data ?? []).filter(isVisibleRepository);
    const idx = list.findIndex((row) => row.id === removedId);
    const neighbor = list[idx + 1] ?? list[idx - 1];
    // Defer focus until after Dialog unmounts so its opener-restore does not overwrite it.
    pendingFocusRef.current = neighbor ? neighbor.id : "";
  };

  useEffect(() => {
    latestRows.current = projects.data ?? [];
  }, [projects.data]);

  useEffect(() => {
    if (pendingFocusRef.current === null || dialogOpen) return;
    const targetId = pendingFocusRef.current;
    pendingFocusRef.current = null;
    const target = targetId === "" ? headingRef.current : (rowsRef.current.get(targetId) ?? headingRef.current);
    target?.focus();
  }, [projects.data, dialogOpen]);

  const confirmDelete = (projectId: string) => {
    void remove.run("Deleting…", async () => {
      const result = await data.removeProject(projectId);
      if (!result.ok) throw new Error(removalFailure(result.error));
      focusAfterRemove(projectId);
      setConfirmRemove(null);
      return { kind: "saved", text: "Repository deleted." };
    });
  };

  // Removal only archives, so each row is one call and a row that fails does not stop the rest. A row another window
  // already removed counts as removed, so Retry after a partial run reports only what is still wrong.
  const removeFlagged = (projectIds: string[]) => {
    void remove.run("Removing…", async () => {
      // A retry reads the list as it is now, so a row another window repaired or removed since the dialog opened is left alone.
      const targets = projectIds.filter((id) => latestRows.current.some((row) => row.id === id && isBulkRemovable(row)));
      const failures: string[] = [];
      for (const projectId of targets) {
        const result = await data.removeProject(projectId);
        if (!result.ok && result.error.kind !== "not-found") failures.push(`${basename(projectId)}: ${removalFailure(result.error)}`);
      }
      // Only a successful removal refreshes the list, so a run where every row was already gone reads it once here.
      await data.refreshAll();
      const summary = `Removed ${targets.length - failures.length} of ${targets.length}.`;
      if (failures.length > 0) throw new Error(`${summary} ${failures.join(" ")}`);
      pendingFocusRef.current = "";
      setConfirmFlagged(null);
      return { kind: "saved", text: summary };
    });
  };

  return (
    <section aria-labelledby={headingId} className="settings-section">
      <div className="settings-head-row">
        <h3 id={headingId} ref={headingRef} tabIndex={-1}>Your repositories</h3>
        <Button
          onClick={() => {
            register.clear();
            setAdding(true);
          }}
        >
          Add repository
        </Button>
      </div>
      {!adding && <ActionStatus action={register} />}
      {!dialogOpen && <ActionStatus action={remove} />}
      {adding && (
        <Dialog
          title="Add a repository"
          onClose={close}
          footer={
            <>
              <Button onClick={close} disabled={register.pending}>
                Cancel
              </Button>
              <Button
                type="submit"
                form={formId}
                variant="primary"
                pending={register.pending}
                disabled={!gate.can("projects") || registerPath.trim() === ""}
              >
                Register repository
              </Button>
            </>
          }
        >
          <form
            id={formId}
            noValidate
            onSubmit={(event) => {
              event.preventDefault();
              submit();
            }}
          >
            <div className="settings-row">
              <label htmlFor={inputId}>{REPOSITORY_PATH_LABEL}</label>
              <input
                id={inputId}
                type="text"
                className="settings-path"
                value={registerPath}
                onChange={(event) => {
                  drafts.setRegisterPath(event.target.value);
                  setLocalError(null);
                }}
                placeholder={REPOSITORY_PATH_EXAMPLE}
                aria-describedby={hintId}
                autoComplete="off"
                spellCheck={false}
              />
              <p id={hintId} className="settings-hint">{REPOSITORY_PATH_HINT}</p>
            </div>
            {!gate.connected && <p className="settings-hint">Registration is unavailable while offline; the draft is kept.</p>}
            {localError && <p role="alert" className="settings-error">{localError}</p>}
            <ActionStatus action={register} />
          </form>
        </Dialog>
      )}
      {confirmRemove !== null && (
        <Dialog
          title="Delete repository?"
          onClose={closeRemove}
          footer={
            <>
              <Button onClick={closeRemove} disabled={remove.pending}>
                Cancel
              </Button>
              <Button
                variant="danger"
                data-dialog-default
                pending={remove.pending}
                disabled={!gate.can("projects") || removeLocked}
                onClick={() => confirmDelete(confirmRemove)}
              >
                Delete
              </Button>
            </>
          }
        >
          <p>
            Remove <strong>{basename(confirmRemove)}</strong> (<code>{confirmRemove}</code>) from your registered repositories?
            Files on disk and past task history are not touched, and you can add it again later.
          </p>
          <ActionStatus action={remove} />
        </Dialog>
      )}
      {confirmFlagged !== null && (
        <Dialog
          title="Remove flagged repositories?"
          onClose={closeRemove}
          footer={
            <>
              <Button onClick={closeRemove} disabled={remove.pending}>
                Cancel
              </Button>
              <Button
                variant="danger"
                data-dialog-default
                pending={remove.pending}
                disabled={!gate.can("projects") || removeLocked}
                onClick={() => removeFlagged(confirmFlagged)}
              >
                Remove {confirmFlagged.length} {confirmFlagged.length === 1 ? "repository" : "repositories"}
              </Button>
            </>
          }
        >
          <p>
            Remove {confirmFlagged.length === 1 ? "this repository" : "these repositories"} from your registered repositories? Each
            one&apos;s folder is missing. Files on disk and past task history are not touched, and you can add a repository again
            later.
          </p>
          <ActionStatus action={remove} />
        </Dialog>
      )}
      <LoadableRegion
        what="repositories"
        loadable={projects}
        connected={gate.connected}
        isEmpty={(rows) => rows.filter(isVisibleRepository).length === 0}
        emptyText="None yet. Add the first repository."
        onRetry={() => void data.refreshAll()}
      >
        {(rows) => (
          <ul aria-label="Registered repositories" className="ps-list">
            {rows.filter(isVisibleRepository).map((row) => (
              <li
                key={row.id}
                className="ps-project-row"
                tabIndex={-1}
                ref={(node) => {
                  if (node === null) rowsRef.current.delete(row.id);
                  else rowsRef.current.set(row.id, node);
                }}
              >
                <strong>{basename(row.id)}</strong> <code>{row.id}</code>
                {row.root_state !== undefined && <Pill tone="warn">{ROOT_STATE_LABEL[row.root_state]}</Pill>}
                <Button
                  aria-label={`Open repository: ${basename(row.id)}`}
                  onClick={() => router.navigate({ name: "project", projectId: row.id })}
                >
                  Open
                </Button>
                <Button
                  aria-label={`Repository defaults: ${basename(row.id)}`}
                  onClick={() => router.navigate({ name: "defaults", projectId: row.id })}
                >
                  Defaults
                </Button>
                <Button
                  variant="danger"
                  aria-label={`Delete repository: ${basename(row.id)}`}
                  aria-describedby={gate.connected && removeLocked ? removeReasonId : undefined}
                  disabled={!gate.can("projects") || removeLocked || remove.pending}
                  onClick={() => {
                    remove.clear();
                    setConfirmRemove(row.id);
                  }}
                >
                  Delete
                </Button>
              </li>
            ))}
          </ul>
        )}
      </LoadableRegion>
      {flagged.length > 0 && (
        <Button
          variant="danger"
          aria-describedby={gate.connected && removeLocked ? removeReasonId : undefined}
          disabled={!gate.can("projects") || removeLocked || remove.pending}
          onClick={() => {
            remove.clear();
            setConfirmFlagged(flagged.map((row) => row.id));
          }}
        >
          Remove all missing repositories ({flagged.length})
        </Button>
      )}
      {gate.connected && removeLocked && (
        <p id={removeReasonId} className="settings-reason">
          {APPROVER_REQUIRED_NOTICE}
        </p>
      )}
    </section>
  );
}
