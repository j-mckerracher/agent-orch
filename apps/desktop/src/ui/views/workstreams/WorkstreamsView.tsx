import { useEffect, useId, useRef, useState, type ReactNode } from "react";
import { basename } from "../../format";
import { ActionStatus, useAction, type Outcome } from "../../action";
import { useLastingAction } from "../../lastingAction";
import { useGate, useServices, useStore } from "../../services";
import { formatAge } from "../../shell/ResourceStrip";
import { Button, Disclosure, EmptyState, Pill } from "../../theme";
import { PlaceholderBadge } from "../../widgets";
import type { WorkstreamTab } from "../../router";
import { WorkstreamDetail } from "./WorkstreamDetail";
import { ARCHIVED_REASON, ListMenu, NewWorkstreamButton, STALE_REASON, UNREAD_REASON, useGroupRunner } from "./Manage";
import {
  progressOf,
  reloadWorkstreams,
  taskCount,
  taskListNotice,
  useWorkstreamModel,
  workstreamStatus,
  type WsGroup,
} from "./model";
import { relativesOf, subWorkstreamCount, visibleGroups } from "./tree";
import { WsTabs } from "./WsTabs";
import { BulkBar, bulkOutcome } from "./BulkBar";
import { BULK_OPS, chosenRows, runBulk, selectable, shownRows, workstreamCount, type BulkOp } from "./bulk";
import { setIds } from "../../SelectionBar";
import "./workstreams.css";

const FIXTURE_CREATE_REASON = "Disabled: this is placeholder data. Nothing would be created.";
const OFFLINE_CREATE_REASON = "Disabled: the daemon is not connected. Create is offered once this connection is live.";
// While the first connection is still opening, "not connected" would read as a failure; the answer may still arrive.
const SETTLING_CREATE_REASON = "Disabled: the daemon connection is still being established. Create is offered once it is live.";
const AGE_TICK_MS = 5_000;
const BULK_FIXTURE_REASON = "Disabled: this is placeholder data. Nothing would be changed.";
const BULK_OFFLINE_REASON = "Disabled: the daemon is not connected. Changes are offered once this connection is live.";
// As with create, "not connected" would read as a failure while the first connection is still opening.
const BULK_SETTLING_REASON = "Disabled: the daemon connection is still being established. Changes are offered once it is live.";
const BUSY_REASON = "Another change is still being recorded.";

type Status = "active" | "suspended" | "archived";
const TABS: ReadonlyArray<{ id: Status; label: string }> = [
  { id: "active", label: "Active" },
  { id: "suspended", label: "Suspended" },
  { id: "archived", label: "Archived" },
];

/** Re-renders on an interval so "Updated N s ago" keeps moving between daemon reads. */
function useNow(): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), AGE_TICK_MS);
    return () => clearInterval(timer);
  }, []);
  return now;
}

/** When the daemon last answered for this workstream: the observation time of its D9 counts. */
function updatedAt(group: WsGroup): { observedAt: string; ageMs: number } | null {
  return group.counts.status === "ok" ? { observedAt: group.counts.observedAt, ageMs: group.counts.ageMs } : null;
}

function WorkstreamRow({
  group,
  now,
  nested,
  parentTitle,
  onOpen,
  select,
}: {
  group: WsGroup;
  now: number;
  nested: boolean;
  /** The parent's title for a sub-workstream; null when it is not a sub-workstream or the parent is not in the list. */
  parentTitle: string | null;
  onOpen: () => void;
  /** Set in select mode for a row that takes part in bulk changes: its checkbox and whether it is checked. */
  select?: { checked: boolean; disabled: boolean; onToggle: () => void };
}) {
  const status = workstreamStatus(group);
  const progress = progressOf(group);
  const updated = updatedAt(group);
  const projects = group.projectIds.map(basename);
  return (
    <li
      className={[nested && "ws-row-child", select && "ws-row-selectable"].filter(Boolean).join(" ") || undefined}
      data-nested={nested ? "true" : undefined}
    >
      {select && (
        <input
          type="checkbox"
          className="ws-row-check"
          aria-label={`Select ${group.title}`}
          checked={select.checked}
          disabled={select.disabled}
          onChange={select.onToggle}
        />
      )}
      <button type="button" className="ws-row-card" onClick={onOpen} data-testid="ws-row">
        <span className="ws-dot" data-tone={status.tone} aria-hidden="true" />
        <span className="ws-row-main">
          <span className="ws-row-name">
            {group.title}
            {group.parentId !== null && (
              <span className="ws-child-badge" data-testid="ws-child-badge">
                Sub-workstream
              </span>
            )}
          </span>
          <small>
            {[
              group.parentId !== null && !nested ? `Sub-workstream of ${parentTitle ?? "a workstream that was not found"}` : null,
              projects.length > 3 ? `${projects.length} repositories` : projects.join(", "),
              group.activeChildren !== null && group.activeChildren > 0 ? subWorkstreamCount(group.activeChildren) : null,
            ]
              .filter((part): part is string => part !== null && part !== "")
              .join(" · ")}
          </small>
        </span>
        <Pill tone={status.tone}>{status.label}</Pill>
        <span className="ws-progress">
          {progress === null ? (
            "Tasks unknown"
          ) : (
            <>
              <span>
                {progress.done} of {taskCount(progress.total)} done
              </span>
              <span className="ws-bar" aria-hidden="true">
                <i style={{ width: `${progress.total === 0 ? 0 : (progress.done / progress.total) * 100}%` }} />
              </span>
            </>
          )}
        </span>
        <span className="ws-row-updated">
          {updated ? `Updated ${formatAge(updated.observedAt, updated.ageMs, now)}` : "Not read"}
        </span>
        <span aria-hidden="true">›</span>
      </button>
    </li>
  );
}

/** The `#/workstreams` global view (OX-S4). Register it through `register.tsx`. */
export function WorkstreamsView() {
  const model = useWorkstreamModel();
  const { surfaces, router } = useServices();
  const headingId = useId();
  // One action per control group: the list's Archive finished and Refresh each keep their own result up here.
  const archiveAction = useLastingAction();
  const runArchive = useGroupRunner(archiveAction);
  const refreshAction = useAction();
  const createAction = useLastingAction();
  const runCreate = useGroupRunner(createAction);
  const gate = useGate();
  const now = useNow();
  // A route that names a workstream opens it on first render and whenever navigation names one (DPES-1105).
  const route = useStore(router);
  const routeWorkstream = route.name === "global" ? route.workstreamId : undefined;
  const [selected, setSelected] = useState<string | null>(routeWorkstream ?? null);
  useEffect(() => {
    // The route names the workstream on screen, or none: the list, after "← Workstreams" or the sidebar's arrow.
    if (route.name === "global") setSelected(route.workstreamId ?? null);
  }, [route]);
  const [filter, setFilter] = useState("");
  const [listTab, setListTab] = useState<Status>("active");
  // The selected workstream ids while select mode is on; null while it is off.
  const [selection, setSelection] = useState<ReadonlySet<string> | null>(null);
  const bulk = useLastingAction();
  // Read by a bulk run when each row's turn comes, so a retry sees the latest revisions and states.
  const latestGroups = useRef<readonly WsGroup[]>([]);
  useEffect(() => {
    latestGroups.current = model.status === "ready" ? model.groups : [];
  });
  // Changing tab clears the selection; select mode may stay on.
  const changeTab = (next: Status) => {
    if (next === listTab) return;
    setListTab(next);
    setSelection((prev) => (prev === null ? null : new Set<string>()));
    bulk.clear();
  };
  const toggleSelecting = () => {
    setSelection((prev) => (prev === null ? new Set<string>() : null));
    bulk.clear();
  };
  const live = surfaces.workstreams.provenance.kind !== "fixture";
  const createLocked = !live
    ? FIXTURE_CREATE_REASON
    : model.status === "ready" && model.stale
      ? STALE_REASON
      : !gate.can("workstreams")
        ? gate.settling
          ? SETTLING_CREATE_REASON
          : OFFLINE_CREATE_REASON
        : null;

  // Refresh reads the daemon itself, so its result is real: a failed read is an alert, not a silent reload.
  const refreshRead = async (): Promise<Outcome> => {
    const read = await surfaces.workstreams.workstreams();
    reloadWorkstreams();
    if (read.status !== "ok") throw new Error(`Refresh failed. ${read.reason}`);
    return { kind: "saved", text: "Workstreams refreshed." };
  };
  const menu = (
    <ListMenu
      controls={{ run: runArchive, busy: archiveAction.pending || refreshAction.pending, locked: null }}
      live={live}
      onRefresh={() => void refreshAction.run("Refreshing workstreams…", refreshRead)}
    />
  );
  const heading = (count: number | null, marker: ReactNode) => (
    <header className="ws-head">
      <div className="ws-head-title">
        <div className="ws-title-row">
          <h1 id={headingId}>Workstreams</h1>
          {count !== null && <span className="ws-subtle">{count} active</span>}
          {marker}
        </div>
        <p className="ws-head-summary">Each workstream groups related repositories and tasks toward one goal.</p>
      </div>
      <div className="ws-head-actions">
        <NewWorkstreamButton
          run={runCreate}
          busy={createAction.pending}
          locked={createLocked}
          onCreated={(id) => {
            setFilter("");
            setSelected(id);
            router.navigate({ name: "global", view: "workstreams", workstreamId: id });
          }}
        />
        {menu}
        <ActionStatus action={createAction} />
        <ActionStatus action={archiveAction} />
        <ActionStatus action={refreshAction} />
      </div>
    </header>
  );

  let body;
  if (model.status === "loading") {
    body = (
      <>
        {heading(null, null)}
        <p role="status">Loading workstreams…</p>
      </>
    );
  } else if (model.status === "offline") {
    body = (
      <>
        {heading(null, null)}
        <p role="status">
          Offline: no cached workstreams. This is not an empty list. · observed{" "}
          <time dateTime={model.observedAt}>{formatAge(model.observedAt, model.ageMs, now)}</time>
        </p>
      </>
    );
  } else if (model.status === "error") {
    body = (
      <>
        {heading(null, null)}
        <p role="alert" className="notice notice-error">
          Workstreams failed to load: {model.message} · observed{" "}
          <time dateTime={model.observedAt}>{formatAge(model.observedAt, model.ageMs, now)}</time>
        </p>
      </>
    );
  } else if (model.status !== "ready") {
    body = (
      <>
        {heading(null, null)}
        <p role="status">
          <PlaceholderBadge provenance={model.provenance} />{" "}
          {model.status === "unsupported" ? "Not supported" : model.status === "unknown" ? "Unknown" : "Unavailable"}:{" "}
          {model.reason} · observed <time dateTime={model.observedAt}>{formatAge(model.observedAt, model.ageMs, now)}</time>
        </p>
      </>
    );
  } else {
    const { groups, mode, unlinked, unlinkedKnown, taskList, stale } = model;
    const fixture = mode === "fixture";
    const marker = fixture ? <PlaceholderBadge provenance={model.provenance} compact /> : null;
    const current = groups.find((group) => group.id === selected) ?? null;
    // The route's tab applies only to the workstream it names; any other selection opens on Overview.
    const tab: WorkstreamTab =
      current !== null && route.name === "global" && route.workstreamId === current.id ? (route.tab ?? "overview") : "overview";
    const first = groups.find((group) => group.state !== "archived")?.id;
    const by = (state: Status) => groups.filter((group) => group.state === state);
    const relatives = current ? relativesOf(groups, current) : { parent: null, children: [] };
    const titles = new Map(groups.map((group) => [group.id, group.title]));
    const ops = BULK_OPS[listTab];
    const selecting = selection !== null && ops.length > 0;
    // Only the chosen rows the tab shows are acted on: a row hidden by the search or the tab is never sent.
    const shown = shownRows(groups, listTab, filter);
    const chosen = chosenRows(shown, selection);
    const bulkLock = !live
      ? BULK_FIXTURE_REASON
      : stale
        ? STALE_REASON
        : !gate.can("workstreams")
          ? gate.settling
            ? BULK_SETTLING_REASON
            : BULK_OFFLINE_REASON
          : bulk.pending
            ? BUSY_REASON
            : null;
    const pickRow = (id: string, on: boolean) => {
      setSelection((prev) => setIds(prev, [id], on));
      bulk.clear();
    };
    const pickShown = (on: boolean) => {
      setSelection((prev) => setIds(prev, shown.map((group) => group.id), on));
      bulk.clear();
    };
    const runOp = (op: BulkOp, picked: readonly WsGroup[]) => {
      const ids = picked.map((group) => group.id);
      void bulk.run(`${op.doing} ${workstreamCount(ids.length)}…`, async () => {
        const run = await runBulk(op, ids, () => latestGroups.current, (target, change) => surfaces.workstreams.update(target, change));
        setSelection((prev) => setIds(prev, [...run.settled, ...run.skipped], false));
        return bulkOutcome(op, run);
      });
    };
    const rows = (state: Status, empty: string) => {
      const list = visibleGroups(groups, state, filter);
      const picking = selection === null || BULK_OPS[state].length === 0 ? null : selection;
      return list.length === 0 ? (
        <p className="ws-subtle" role="status">
          {empty}
        </p>
      ) : (
        <ul className="ws-items" aria-label="Workstreams">
          {list.map(({ item, nested }) => (
            <WorkstreamRow
              key={item.id}
              group={item}
              now={now}
              nested={nested}
              select={
                picking !== null && selectable(item)
                  ? { checked: picking.has(item.id), disabled: bulk.pending, onToggle: () => pickRow(item.id, !picking.has(item.id)) }
                  : undefined
              }
              parentTitle={item.parentId === null ? null : (titles.get(item.parentId) ?? null)}
              onOpen={() => {
                setSelected(item.id);
                router.navigate({ name: "global", view: "workstreams", workstreamId: item.id });
              }}
            />
          ))}
        </ul>
      );
    };
    const needle = filter.trim();
    const locked = !current
      ? null
      : stale
        ? STALE_REASON
        : current.unreadReason !== null
          ? UNREAD_REASON
          : current.state === "archived"
            ? ARCHIVED_REASON
            : null;
    const freshest = groups
      .map(updatedAt)
      .reduce<{ observedAt: string; ageMs: number } | null>(
        (latest, next) => (next && (!latest || Date.parse(next.observedAt) > Date.parse(latest.observedAt)) ? next : latest),
        null,
      );

    body = (
      <>
        {stale && <p className="ws-source"><strong>Stale: the connection was lost; this is the last data received.</strong></p>}
        {live && taskList.status === "error" && (
          <p role="alert" className="ws-source">
            {taskListNotice(taskList)}
          </p>
        )}
        {current ? (
          <WorkstreamDetail
            key={current.id}
            group={current}
            parent={relatives.parent}
            subWorkstreams={relatives.children}
            first={current.id === first}
            fixture={fixture}
            marker={marker}
            unlinked={unlinked}
            unlinkedKnown={unlinkedKnown}
            locked={locked}
            taskList={taskList}
            stale={stale}
            onBack={() => {
              setSelected(null);
              router.navigate({ name: "global", view: "workstreams" });
            }}
            onOpenWorkstream={(id) => {
              setSelected(id);
              router.navigate({ name: "global", view: "workstreams", workstreamId: id });
            }}
            tab={tab}
            onTab={(next) => router.navigate({ name: "global", view: "workstreams", workstreamId: current.id, tab: next })}
          />
        ) : (
          <>
            {heading(by("active").length, marker)}
            {groups.length === 0 ? (
              <EmptyState
                title="No workstreams"
                description={
                  fixture
                    ? "There are no placeholder workstreams."
                    : "No workstreams exist yet. Create one with + New workstream, then link tasks to it."
                }
              />
            ) : (
              <>
                <WsTabs
                  label="Workstream status"
                  activeId={listTab}
                  onSelect={(id) => changeTab(id as Status)}
                  actions={
                    <div className="ws-tab-tools">
                      {ops.length > 0 && (
                        <Button variant="quiet" aria-pressed={selection !== null} disabled={bulk.pending} onClick={toggleSelecting}>
                          Select
                        </Button>
                      )}
                      <input
                        type="search"
                        className="ws-search"
                        aria-label="Search workstreams"
                        placeholder="Search workstreams"
                        value={filter}
                        onChange={(event) => {
                          setFilter(event.target.value);
                          // Retry replays the run's ids, which may now include rows the search hides.
                          bulk.clear();
                        }}
                      />
                    </div>
                  }
                  tabs={TABS.map(({ id, label }) => ({
                    id,
                    label: `${label} ${by(id).length}`,
                    content: (
                      <>
                        {id === listTab && selecting && (
                          <BulkBar
                            ops={ops}
                            shown={shown}
                            chosen={chosen}
                            lock={bulkLock}
                            action={bulk}
                            onSelectAll={pickShown}
                            onRun={runOp}
                            onDone={toggleSelecting}
                          />
                        )}
                        {rows(id, needle === "" ? `No ${id} workstreams.` : "No workstream matches the search.")}
                        {id === "active" && by("archived").length > 0 && (
                          <Disclosure summary="Archived" count={by("archived").length} data-testid="ws-archived">
                            {rows("archived", "No archived workstream matches the search.")}
                          </Disclosure>
                        )}
                      </>
                    ),
                  }))}
                />
                <footer className="ws-foot">
                  {live && !unlinkedKnown && <span data-testid="ws-unlinked">Tasks not in any workstream: unknown.</span>}
                  {live && unlinked.length > 0 && (
                    <span data-testid="ws-unlinked">{taskCount(unlinked.length)} not in any workstream.</span>
                  )}
                  <span className="ws-spacer" />
                  {freshest && (
                    <span data-testid="ws-updated">
                      ↻ Updated <time dateTime={freshest.observedAt}>{formatAge(freshest.observedAt, freshest.ageMs, now)}</time>
                    </span>
                  )}
                </footer>
              </>
            )}
          </>
        )}
      </>
    );
  }

  return (
    <section className="ws-view" aria-label="Workstreams" data-testid="workstreams-view">
      {body}
    </section>
  );
}
