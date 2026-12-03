/** S1: project list and repository registration. */
import { useState } from "react";
import type { DaemonError } from "../daemon/errors";
import { Crumbs } from "./ConnectionStrip";
import { basename } from "./format";
import { useGate, useServices, useStore } from "./services";
import { REPOSITORY_PATH_EXAMPLE, REPOSITORY_PATH_HINT, REPOSITORY_PATH_LABEL, repositoryPathProblem } from "./repositoryPath";
import { ErrorNotice, LoadableRegion } from "./widgets";
import { Button } from "./theme";

/** Short lists are scanned by eye; the filter appears only once they outgrow that. */
const FILTER_THRESHOLD = 10;

/** The display name is the last segment of the id, so matching the id matches the name and the path. */
function matchesFilter(projectId: string, filter: string): boolean {
  return projectId.toLowerCase().includes(filter.trim().toLowerCase());
}

export function ProjectList() {
  const { data, router, drafts } = useServices();
  const [filter, setFilter] = useState("");
  const { projects } = useStore(data);
  const { registerPath } = useStore(drafts);
  const gate = useGate();
  const [error, setError] = useState<DaemonError | null>(null);
  const [localError, setLocalError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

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
      <h1>Repositories</h1>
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
      <LoadableRegion
        what="repositories"
        loadable={projects}
        connected={gate.connected}
        isEmpty={(rows) => rows.length === 0}
        emptyText="No repositories registered."
        onRetry={() => void data.refreshAll()}
      >
        {(rows) => {
          const filterable = rows.length > FILTER_THRESHOLD;
          const shown = filterable ? rows.filter((row) => matchesFilter(row.id, filter)) : rows;
          return (
            <>
              {filterable && (
                <label>
                  Filter repositories
                  <input type="search" value={filter} onChange={(event) => setFilter(event.target.value)} />
                </label>
              )}
              {shown.length === 0 ? (
                <p role="status">No repositories match “{filter.trim()}”.</p>
              ) : (
                <ul aria-label="Repositories" className="ps-list">
                  {shown.map((row) => (
                    <li key={row.id} className="ps-project-row">
                      <strong>{basename(row.id)}</strong> <code>{row.id}</code>{" "}
                      <Button onClick={() => router.navigate({ name: "project", projectId: row.id })}>Open</Button>
                    </li>
                  ))}
                </ul>
              )}
            </>
          );
        }}
      </LoadableRegion>
    </main>
  );
}
