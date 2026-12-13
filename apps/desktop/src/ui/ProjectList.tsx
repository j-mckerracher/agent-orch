/** S1: project list and repository registration. */
import { useEffect, useId, useRef, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, type DaemonError } from "../daemon/errors";
import { Crumbs } from "./ConnectionStrip";
import { Dialog } from "./Dialog";
import { basename } from "./format";
import { useLastingAction } from "./lastingAction";
import { removeRepositories } from "./repositoryRemoval";
import { SelectionBar, setIds } from "./SelectionBar";
import { useGate, useServices, useStore } from "./services";
import { isWorktreeProject, REPOSITORY_PATH_EXAMPLE, REPOSITORY_PATH_HINT, REPOSITORY_PATH_LABEL, repositoryPathProblem } from "./repositoryPath";
import { ErrorNotice, LoadableRegion } from "./widgets";
import { Button } from "./theme";

/** Short lists are scanned by eye; the filter appears only once they outgrow that. */
const FILTER_THRESHOLD = 10;

/** The display name is the last segment of the id, so matching the id matches the name and the path. */
function matchesFilter(projectId: string, filter: string): boolean {
  return projectId.toLowerCase().includes(filter.trim().toLowerCase());
}

function repositoryCount(count: number): string {
  return `${count} ${count === 1 ? "repository" : "repositories"}`;
}

export function ProjectList() {
  const { connection, data, router, drafts } = useServices();
  const [filter, setFilter] = useState("");
  const { projects } = useStore(data);
  const { registerPath } = useStore(drafts);
  const gate = useGate();
  const [error, setError] = useState<DaemonError | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [selection, setSelection] = useState<ReadonlySet<string> | null>(null);
  const [confirming, setConfirming] = useState<readonly string[] | null>(null);
  const selectButtonId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const removal = useLastingAction();
  useEffect(() => {
    // The dialog's original opener is disabled while removal runs.
    if (removal.pending) heading.current?.focus();
  }, [removal.pending]);
  const rows = projects.data?.filter((row) => !isWorktreeProject(row)) ?? [];
  const filterable = rows.length > FILTER_THRESHOLD || filter !== "";
  const shown = filterable ? rows.filter((row) => matchesFilter(row.id, filter)) : rows;
  const selected = selection === null ? [] : shown.filter((row) => selection.has(row.id)).map((row) => row.id);
  const removeLock = !gate.can("projects")
    ? "Connect to a daemon that supports repository management to remove repositories."
    : !gate.connection.approver
      ? APPROVER_REQUIRED_NOTICE
      : null;

  const select = (ids: readonly string[], checked: boolean) => {
    setSelection((previous) => setIds(previous, ids, checked));
    removal.clear();
  };

  const removeSelected = (confirmed: readonly string[]) => {
    setConfirming(null);
    let remaining = confirmed;
    void removal.run("Removing repositories…", async () => {
      const current = connection.getSnapshot();
      if (current.status !== "connected" || !current.capabilities.includes("projects")) {
        throw new Error("Reconnect before retrying removal.");
      }
      if (!current.approver) throw new Error(APPROVER_REQUIRED_NOTICE);
      // Retry consumes only refused paths. A successful path is never sent twice, even if it has been registered again.
      const attempted = remaining;
      const failures = await removeRepositories(data, attempted);
      remaining = failures.map(({ id }) => id);
      const refused = new Set(remaining);
      setSelection((previous) => setIds(previous, attempted.filter((id) => !refused.has(id)), false));
      if (failures.length > 0) {
        throw new Error(`Removed ${confirmed.length - failures.length} of ${confirmed.length}. ${failures.map(({ id, reason }) => `${id}: ${reason}`).join(" ")}`);
      }
      return { kind: "saved", text: `Removed ${repositoryCount(confirmed.length)}.` };
    });
  };

  const register = async () => {
    if (busy) return;
    const path = registerPath.trim();
    setError(null);
    const problem = repositoryPathProblem(path);
    if (problem) {
      setLocalError(problem);
      return;
    }
    setLocalError(null);
    setBusy(true);
    const result = await data.registerProject(path);
    setBusy(false);
    if (result.ok) {
      drafts.setRegisterPath("");
      router.navigate({ name: "project", projectId: result.value.id });
    } else {
      setError(result.error);
    }
  };

  return (
    <main className="ps-page">
      <Crumbs items={[{ label: "Repositories" }]} />
      <h1 ref={heading} tabIndex={-1}>Repositories</h1>
      <form
        className="ps-inline-form"
        onSubmit={(event) => {
          event.preventDefault();
          void register();
        }}
      >
        <label>
          {REPOSITORY_PATH_LABEL}
          <input
            value={registerPath}
            onChange={(event) => drafts.setRegisterPath(event.target.value)}
            placeholder={REPOSITORY_PATH_EXAMPLE}
            aria-describedby="register-path-hint"
            autoComplete="off"
            spellCheck={false}
          />
        </label>
        <p id="register-path-hint" className="muted ps-inline-full">{REPOSITORY_PATH_HINT}</p>
        <Button type="submit" variant="primary" pending={busy} disabled={!gate.can("projects") || registerPath.trim() === ""}>
          Register
        </Button>
        {!gate.connected && (
          <span className="muted ps-inline-full"> Registration is unavailable while offline; the draft is kept.</span>
        )}
        {localError && (
          <p role="alert" className="ps-inline-full">
            {localError}
          </p>
        )}
        {error && <ErrorNotice error={error} action="Registering the repository" />}
      </form>
      <div className="ps-list-tools">
        {filterable && (
          <label>
            Filter repositories
            <input
              type="search"
              value={filter}
              disabled={removal.pending}
              onChange={(event) => {
                setFilter(event.target.value);
                removal.clear();
              }}
            />
          </label>
        )}
        {(rows.length > 0 || selection !== null) && (
          <Button
            id={selectButtonId}
            variant="quiet"
            aria-pressed={selection !== null}
            disabled={removal.pending}
            onClick={() => {
              setSelection((previous) => (previous === null ? new Set<string>() : null));
              removal.clear();
            }}
          >
            Select
          </Button>
        )}
      </div>
      {selection !== null && (
        <SelectionBar
          shown={shown.length}
          chosen={selected.length}
          ops={[{ label: "Remove", count: selected.length, danger: true, onSelect: () => setConfirming(selected) }]}
          reason={removeLock ?? (removal.pending ? "Removal is in progress." : selected.length === 0 ? "Select at least one repository." : null)}
          action={removal}
          onSelectAll={(checked) => select(shown.map(({ id }) => id), checked)}
          onDone={() => {
            setSelection(null);
            removal.clear();
            (rows.length > 0 ? document.getElementById(selectButtonId) : heading.current)?.focus();
          }}
        />
      )}
      {confirming !== null && (
        <Dialog
          title={`Remove ${repositoryCount(confirming.length)}?`}
          onClose={() => setConfirming(null)}
          footer={
            <>
              <Button onClick={() => setConfirming(null)}>Cancel</Button>
              <Button variant="danger" disabled={removeLock !== null} onClick={() => removeSelected(confirming)}>
                Remove {repositoryCount(confirming.length)}
              </Button>
            </>
          }
        >
          <ul>
            {confirming.map((id) => <li key={id}><code>{id}</code></li>)}
          </ul>
          <p>Removal only unregisters these repositories. Files on disk and past task history stay intact. You can register them again later.</p>
        </Dialog>
      )}
      <LoadableRegion
        what="repositories"
        loadable={projects}
        connected={gate.connected}
        isEmpty={() => rows.length === 0}
        emptyText="No repositories registered."
        onRetry={() => void data.refreshAll()}
      >
        {() => shown.length === 0 ? (
          <p role="status">No repositories match “{filter.trim()}”.</p>
        ) : (
          <ul aria-label="Repositories" className="ps-list">
            {shown.map((row) => (
              <li key={row.id} className="ps-project-row">
                {selection !== null && (
                  <input
                    type="checkbox"
                    aria-label={`Select ${row.id}`}
                    checked={selection.has(row.id)}
                    disabled={removal.pending}
                    onChange={(event) => select([row.id], event.target.checked)}
                  />
                )}
                <strong>{basename(row.id)}</strong> <code>{row.id}</code>{" "}
                <Button onClick={() => router.navigate({ name: "project", projectId: row.id })}>Open</Button>
              </li>
            ))}
          </ul>
        )}
      </LoadableRegion>
    </main>
  );
}
