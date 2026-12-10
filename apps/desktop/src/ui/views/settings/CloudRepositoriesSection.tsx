/**
 * Settings > Cloud: which registered repositories may run tasks in the cloud (`cloud_execution`). Each switch saves its
 * own repository, so a failure shows beside that row. A repository that cannot run cloud tasks keeps its switch off and
 * says why.
 */
import { useEffect, useId, useState } from "react";
import { APPROVER_REQUIRED_NOTICE, asDaemonError } from "../../../daemon/errors";
import type { ProjectRow } from "../../../daemon/types";
import { FIXTURE_SAVE_TEXT, saveFailureText } from "../../../sources/surfaces/projectDefaults";
import { ActionStatus, useAction } from "../../action";
import { CLOUD_REPOS_SECTION_INTRO, CLOUD_REPOS_SECTION_TITLE, PROJECT_CLOUD_EXECUTION_LABEL } from "../../cloudOverflowCopy";
import { basename } from "../../format";
import { useGate, useServices, useStore } from "../../services";
import { Button, Pill } from "../../theme";
import { LoadableRegion } from "../../widgets";
import { NOT_CONNECTED_REASON } from "./settingsModel";
import { Section } from "./SupervisionSection";

const ROOT_STATE_LABEL: Record<NonNullable<ProjectRow["root_state"]>, string> = {
  missing: "Folder missing",
  not_git: "Not a Git repository",
  linked_worktree: "Linked worktree",
};

const ROOT_STATE_REASON: Record<NonNullable<ProjectRow["root_state"]>, string> = {
  missing: "The folder is missing, so its tasks cannot run in the cloud.",
  not_git: "The folder is not a Git repository, so its tasks cannot run in the cloud.",
  linked_worktree: "The folder is a linked worktree, so its tasks cannot run in the cloud.",
};

const IN_PLACE_REASON = "The home directory runs its tasks in place, so they cannot run in the cloud.";
const MODE_REASON = "Set delivery mode to direct-pr or no-mistakes in Defaults first.";

type Eligibility = { eligible: true } | { eligible: false; reason: string };

/** Tasks run in the cloud only from a folder that runs tasks, in a pull request mode, and never in place. */
function cloudEligibility(row: ProjectRow): Eligibility {
  if (row.in_place) return { eligible: false, reason: IN_PLACE_REASON };
  if (row.root_state !== undefined) return { eligible: false, reason: ROOT_STATE_REASON[row.root_state] };
  if (row.mode !== "direct-pr" && row.mode !== "no-mistakes") return { eligible: false, reason: MODE_REASON };
  return { eligible: true };
}

/** Repositories that allow cloud tasks first, then by folder name, then by path. */
function bySwitchThenName(a: ProjectRow, b: ProjectRow): number {
  return (
    Number(b.cloud_execution === true) - Number(a.cloud_execution === true) ||
    basename(a.id).localeCompare(basename(b.id)) ||
    a.id.localeCompare(b.id)
  );
}

/** `needle` is lower case. It matches the folder name, the path or the repository code. */
function matches(row: ProjectRow, needle: string): boolean {
  return [basename(row.id), row.id, row.code ?? ""].some((text) => text.toLowerCase().includes(needle));
}

export function CloudRepositoriesSection() {
  const { data, surfaces } = useServices();
  const { projects } = useStore(data);
  const gate = useGate();
  const [query, setQuery] = useState("");
  const blockedId = useId();
  // Like the Defaults tab: a fixture source edits without a connection, and a daemon source needs one and the approver.
  const live = surfaces.projectDefaults.provenance.kind === "daemon";
  const locked = live && !(gate.connected && gate.connection.approver);
  const blocked = live && !gate.connected ? NOT_CONNECTED_REASON : locked ? APPROVER_REQUIRED_NOTICE : null;

  // Defaults edits happen on another route, so reload the project list when Cloud opens.
  useEffect(() => {
    if (gate.connected) void data.refreshAll();
  }, [data, gate.connected]);

  return (
    <Section title={CLOUD_REPOS_SECTION_TITLE} intro={CLOUD_REPOS_SECTION_INTRO}>
      <LoadableRegion
        what="repositories"
        loadable={projects}
        connected={gate.connected}
        isEmpty={(rows) => rows.length === 0}
        emptyText="None yet. Add a repository under Repositories first."
        onRetry={() => void data.refreshAll()}
      >
        {(rows) => {
          const needle = query.trim().toLowerCase();
          const shown = [...rows].sort(bySwitchThenName).filter((row) => needle === "" || matches(row, needle));
          const enabled = rows.filter((row) => row.cloud_execution === true).length;
          return (
            <>
              <input
                type="search"
                aria-label="Filter repositories"
                placeholder="Filter repositories…"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
              <p className="settings-hint">{`${enabled} of ${rows.length} repositories allow cloud tasks`}</p>
              {shown.length === 0 ? (
                <p className="settings-hint">No repository matches the filter.</p>
              ) : (
                <ul aria-label="Cloud repositories" className="ps-list">
                  {shown.map((row) => (
                    <CloudRepositoryRow key={row.id} row={row} locked={locked} blockedId={blockedId} />
                  ))}
                </ul>
              )}
            </>
          );
        }}
      </LoadableRegion>
      {blocked !== null && (
        <p id={blockedId} className="settings-reason">
          {blocked}
        </p>
      )}
    </Section>
  );
}

/** One repository's switch. Its save shows beside the row, and the other rows stay usable while it runs. */
function CloudRepositoryRow({ row, locked, blockedId }: { row: ProjectRow; locked: boolean; blockedId: string }) {
  const { data, router, surfaces } = useServices();
  const toggle = useAction();
  const switchId = useId();
  const reasonId = useId();
  // What the switch shows while its save runs, and what the last save confirmed until the list catches up.
  const [sending, setSending] = useState<boolean | null>(null);
  const [fresh, setFresh] = useState<boolean | null>(null);
  useEffect(() => setFresh(null), [row.cloud_execution]);
  const name = basename(row.id);
  const eligibility = cloudEligibility(row);
  const on = sending ?? fresh ?? row.cloud_execution === true;

  const change = (next: boolean) => {
    if (toggle.pending || (!eligibility.eligible && next)) return;
    void toggle.run("Saving…", async () => {
      setSending(next);
      try {
        const loaded = await surfaces.projectDefaults.get(row.id);
        if (loaded.status !== "ok") return { kind: "failed", text: `The defaults for ${name} could not be read. ${loaded.reason} Nothing was changed.` };
        // The other fields go back as read, so the save changes only the cloud grant.
        const receipt = await surfaces.projectDefaults.set(row.id, { ...loaded.data, cloudExecution: next }).catch((error: unknown) => {
          throw new Error(saveFailureText(asDaemonError(error)));
        });
        if (receipt.simulated) return { kind: "fixture", text: FIXTURE_SAVE_TEXT };
        setFresh(receipt.defaults.cloudExecution === true);
        await data.refreshAll();
        return { kind: "saved", text: next ? "Cloud tasks allowed." : "Cloud tasks turned off." };
      } finally {
        setSending(null);
      }
    });
  };

  return (
    <li className="ps-project-row">
      <strong>{name}</strong> <code>{row.id}</code>{" "}
      <Pill>{row.mode ?? "local-only"}</Pill>
      {row.root_state !== undefined && <Pill tone="warn">{ROOT_STATE_LABEL[row.root_state]}</Pill>}
      <div className="settings-switch">
        <div className="settings-field">
          <input
            id={switchId}
            type="checkbox"
            role="switch"
            aria-label={`${PROJECT_CLOUD_EXECUTION_LABEL} for ${name}`}
            checked={on}
            disabled={locked || (!eligibility.eligible && !on)}
            aria-disabled={toggle.pending || undefined}
            aria-busy={toggle.pending || undefined}
            aria-describedby={[!eligibility.eligible && reasonId, locked && blockedId].filter(Boolean).join(" ") || undefined}
            onChange={(event) => change(event.target.checked)}
          />
          <label htmlFor={switchId}>{PROJECT_CLOUD_EXECUTION_LABEL}</label>
        </div>
        {!eligibility.eligible && (
          <p id={reasonId} className="settings-reason">
            {eligibility.reason}
          </p>
        )}
        <ActionStatus action={toggle} />
      </div>
      <Button aria-label={`Defaults for ${name}`} onClick={() => router.navigate({ name: "defaults", projectId: row.id })}>
        Defaults
      </Button>
    </li>
  );
}
