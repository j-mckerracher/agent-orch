import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, presentError } from "../../../daemon/errors";
import { ActionStatus, useAction } from "../../action";
import { basename } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Dialog } from "../../Dialog";
import { Button } from "../../theme";
import { LoadableRegion } from "../../widgets";

function isAbsolutePath(path: string): boolean {
  return path.startsWith("/") || /^[A-Za-z]:[\\/]/.test(path) || path.startsWith("\\\\");
}

export function RepositoriesSection() {
  const { data, drafts, router } = useServices();
  const { projects } = useStore(data);
  const { registerPath } = useStore(drafts);
  const gate = useGate();
  const inputId = useId();
  const headingId = useId();
  const formId = useId();
  const [localError, setLocalError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  // The dialog closes on success, so the result shows beside the list; a failure stays in the dialog, where it is read.
  const register = useAction();
  const [confirmRemove, setConfirmRemove] = useState<string | null>(null);
  const remove = useAction();
  const headingRef = useRef<HTMLHeadingElement>(null);
  const rowsRef = useRef(new Map<string, HTMLLIElement>());
  const pendingFocusRef = useRef<string | null>(null);
  const removeLocked = !(gate.connected && gate.connection.approver);
  const removeReasonId = useId();

  const submit = () => {
    const path = registerPath.trim();
    if (!isAbsolutePath(path)) {
      setLocalError("Enter an absolute repository path.");
      return;
    }
    setLocalError(null);
    void register.run("Registering…", async () => {
      const result = await data.registerProject(path);
      if (!result.ok) {
        const { reason, nextStep } = presentError(result.error);
        throw new Error(`The repository was not registered. ${reason} ${nextStep}`);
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
    remove.clear();
  };

  const focusAfterRemove = (removedId: string) => {
    const list = projects.data ?? [];
    const idx = list.findIndex((row) => row.id === removedId);
    const neighbor = list[idx + 1] ?? list[idx - 1];
    // Defer focus until after Dialog unmounts so its opener-restore does not overwrite it.
    pendingFocusRef.current = neighbor ? neighbor.id : "";
  };

  useEffect(() => {
    if (pendingFocusRef.current === null || confirmRemove !== null) return;
    const targetId = pendingFocusRef.current;
    pendingFocusRef.current = null;
    const target = targetId === "" ? headingRef.current : (rowsRef.current.get(targetId) ?? headingRef.current);
    target?.focus();
  }, [projects.data, confirmRemove]);

  const confirmDelete = (projectId: string) => {
    void remove.run("Deleting…", async () => {
      const result = await data.removeProject(projectId);
      if (!result.ok) {
        if (result.error.kind === "conflict") {
          throw new Error("Cannot delete this repository while it has active tasks or pending approvals.");
        }
        const { reason, nextStep } = presentError(result.error);
        throw new Error(`The repository was not deleted. ${reason} ${nextStep}`);
      }
      focusAfterRemove(projectId);
      setConfirmRemove(null);
      return { kind: "saved", text: "Repository deleted." };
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
      {!confirmRemove && <ActionStatus action={remove} />}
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
              <label htmlFor={inputId}>Repository path</label>
              <input
                id={inputId}
                type="text"
                className="settings-path"
                value={registerPath}
                onChange={(event) => {
                  drafts.setRegisterPath(event.target.value);
                  setLocalError(null);
                }}
                placeholder="/path/to/repository"
                autoComplete="off"
                spellCheck={false}
              />
              <p className="settings-hint">Enter the full path of a Git repository on this machine.</p>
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
      <LoadableRegion
        what="repositories"
        loadable={projects}
        connected={gate.connected}
        isEmpty={(rows) => rows.length === 0}
        emptyText="None yet. Add the first repository."
        onRetry={() => void data.refreshAll()}
      >
        {(rows) => (
          <ul aria-label="Registered repositories" className="ps-list">
            {rows.map((row) => (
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
                <Button
                  aria-label={`Open project: ${basename(row.id)}`}
                  onClick={() => router.navigate({ name: "project", projectId: row.id })}
                >
                  Open
                </Button>
                <Button
                  aria-label={`Project defaults: ${basename(row.id)}`}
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
      {gate.connected && removeLocked && (
        <p id={removeReasonId} className="settings-reason">
          {APPROVER_REQUIRED_NOTICE}
        </p>
      )}
    </section>
  );
}
