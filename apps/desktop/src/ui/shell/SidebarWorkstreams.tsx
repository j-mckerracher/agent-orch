import { useId } from "react";
import { useLayoutSettings } from "../layout/layoutSettings";
import { WORKSTREAM_TABS, type Route, type WorkstreamTab } from "../router";
import { useServices } from "../services";
import { Pill } from "../theme";
import { ActionMenu, type MenuItem } from "../views/workstreams/ActionMenu";
import { STALE_REASON, UNREAD_REASON, WorkstreamActions } from "../views/workstreams/Manage";
import { FIXTURE_REASON } from "../views/workstreams/WorkstreamDetail";
import { useWorkstreamModel, workstreamStatus, type WsGroup, type WsModel } from "../views/workstreams/model";
import { nestUnderParents, type TreeRow } from "../views/workstreams/tree";
import { NavLink } from "./NavLink";
import "./SidebarWorkstreams.css";

/** Top-level workstreams the sidebar lists before a "Show N more" link to the full page. */
export const SIDEBAR_WORKSTREAM_LIMIT = 8;

type ReadyModel = Extract<WsModel, { status: "ready" }>;

const PAGE: Route = { name: "global", view: "workstreams" };

/** The line under the group header when the list has no rows to show, or null when it has rows. */
function noteOf(model: WsModel): string | null {
  switch (model.status) {
    case "loading":
      return "Loading workstreams…";
    case "offline":
      return "Workstreams unknown: the daemon is not connected.";
    case "error":
      return "Workstreams unknown: the list could not be read.";
    case "unavailable":
    case "unsupported":
    case "unknown":
      return `Workstreams unknown: ${model.reason}`;
    case "ready":
      if (model.groups.length === 0) return "No workstreams yet.";
      return model.groups.every((group) => group.state === "archived") ? "No active workstreams." : null;
  }
}

/** The rows of the first `limit` top-level workstreams with their sub-workstreams, and how many top-level rows were left out. */
export function capTopLevel<T>(rows: readonly TreeRow<T>[], limit: number): { shown: TreeRow<T>[]; hidden: number } {
  const topLevel = rows.filter((row) => !row.nested).length;
  let seen = 0;
  const shown = rows.filter((row) => {
    if (!row.nested) seen += 1;
    return seen <= limit;
  });
  return { shown, hidden: Math.max(0, topLevel - limit) };
}

/** A tab's entry in the "+" menu. Tasks and Objectives carry their counts; a count that could not be read is left out. */
function tabLabelOf(group: WsGroup, tab: WorkstreamTab): string {
  switch (tab) {
    case "overview":
      return "Overview";
    case "tasks":
      return group.unreadReason === null ? `Tasks ${group.tasks.length}` : "Tasks";
    case "objectives":
      return group.objectives.status === "ok" ? `Objectives ${group.objectives.value.length}` : "Objectives";
    case "dependencies":
      return "Dependencies";
    case "activity":
      return "Activity";
    case "knowledge":
      return "Knowledge";
  }
}

function SidebarRow({
  group,
  nested,
  current,
  first,
  locked,
  fixtureReason,
}: {
  group: WsGroup;
  nested: boolean;
  /** True while the Workstreams page shows this workstream. */
  current: boolean;
  first: boolean;
  locked: string | null;
  fixtureReason: string | null;
}) {
  const { router } = useServices();
  const status = workstreamStatus(group);
  const tabs: MenuItem[] = WORKSTREAM_TABS.map((tab) => ({
    label: tabLabelOf(group, tab),
    onSelect: () => router.navigate({ name: "global", view: "workstreams", workstreamId: group.id, tab }),
  }));
  return (
    <li
      className="shell-ws-row"
      data-nested={nested ? "true" : undefined}
      data-state={group.state === "suspended" ? "suspended" : undefined}
      data-testid="sidebar-ws-row"
    >
      <NavLink to={{ name: "global", view: "workstreams", workstreamId: group.id }} current={current} className="shell-ws-title">
        {group.title}
      </NavLink>
      {group.state === "suspended" && <small className="shell-ws-suspended">Suspended</small>}
      <WorkstreamActions
        group={group}
        first={first}
        locked={locked}
        fixtureReason={fixtureReason}
        compact
        label={`Actions for ${group.title}`}
        trigger={<span aria-hidden="true">⋯</span>}
        triggerClassName="shell-ws-trigger"
      />
      <ActionMenu
        label={`${group.title} sections`}
        triggerTitle="Workstream menu"
        trigger={<span aria-hidden="true">+</span>}
        triggerClassName="shell-ws-trigger"
        header={
          <div className="shell-ws-menu-head">
            <strong>{group.title}</strong>
            <Pill tone={status.tone}>{status.label}</Pill>
          </div>
        }
        items={tabs}
      />
    </li>
  );
}

function WorkstreamList({ id, model, openId }: { id: string; model: ReadyModel; openId: string | undefined }) {
  const live = model.groups.filter((group) => group.state !== "archived");
  const firstId = live[0]?.id;
  const { shown, hidden } = capTopLevel(
    nestUnderParents(live, (group) => group.id, (group) => group.parentId),
    SIDEBAR_WORKSTREAM_LIMIT,
  );
  const fixtureReason = model.mode === "fixture" ? FIXTURE_REASON : null;
  return (
    <ul id={id} className="shell-ws-list">
      {shown.map(({ item, nested }) => (
        <SidebarRow
          key={item.id}
          group={item}
          nested={nested}
          current={item.id === openId}
          first={item.id === firstId}
          locked={model.stale ? STALE_REASON : item.unreadReason === null ? null : UNREAD_REASON}
          fixtureReason={fixtureReason}
        />
      ))}
      {hidden > 0 && (
        <li className="shell-ws-more">
          <NavLink to={PAGE}>{`Show ${hidden} more`}</NavLink>
        </li>
      )}
    </ul>
  );
}

/**
 * The Workstreams group of the primary navigation. The label toggles the list (persisted, expanded by default) and never
 * navigates; the arrow opens the full Workstreams page. Each row links to its workstream and has its own "⋯" and "+" menus.
 */
export function SidebarWorkstreams({ route }: { route: Route }) {
  const model = useWorkstreamModel();
  const { workstreamsExpanded, setWorkstreamsExpanded } = useLayoutSettings();
  const listId = useId();
  const onPage = route.name === "global" && route.view === "workstreams";
  const openId = route.name === "global" && route.view === "workstreams" ? route.workstreamId : undefined;
  const note = noteOf(model);
  const listed = workstreamsExpanded && note === null && model.status === "ready";
  return (
    <div className="shell-ws-group">
      <div className="shell-ws-header">
        <button
          type="button"
          className="shell-nav-link shell-ws-toggle"
          aria-expanded={workstreamsExpanded}
          aria-controls={listed ? listId : undefined}
          onClick={() => setWorkstreamsExpanded(!workstreamsExpanded)}
        >
          <span className="shell-nav-icon" aria-hidden="true">
            ☰
          </span>
          <span className="shell-nav-label">Workstreams</span>
        </button>
        <NavLink to={PAGE} current={onPage ? (openId ? "true" : true) : false} className="shell-ws-open" aria-label="Open Workstreams page">
          ›
        </NavLink>
      </div>
      {workstreamsExpanded && note !== null && <p role="status" className="shell-ws-note">{note}</p>}
      {listed && model.status === "ready" && <WorkstreamList id={listId} model={model} openId={openId} />}
    </div>
  );
}
