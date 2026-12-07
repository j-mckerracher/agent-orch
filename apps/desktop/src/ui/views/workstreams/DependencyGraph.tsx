import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { useServices } from "../../services";
import { useShellTier } from "../../shell/useShellTier";
import { Disclosure } from "../../theme";
import {
  agentColorIndex,
  agentKeyOf,
  CRITICAL_R,
  type GraphEdge,
  LANE_PAD_TOP,
  LEFT_RAIL_W,
  layoutCompletionGrid,
  layoutMultiLaneGraph,
  type PlacedLane,
  STATION_R,
  type StationVisualState,
  type SubwayLaneInput,
  textDependencies,
  TILE_SIZE,
} from "./graph";
import { taskLabelOf, type WsTask } from "./model";

/** Clears the label centered under a station, so the tooltip never covers the focused station's own name. */
const TOOLTIP_GAP = 50;
/** A grid section's title and count sit on its header line, at the margin graph.ts lays out. */
const GRID_TEXT_X = 16;
const GRID_HEADER_BASELINE = 17;
/** Six `--ws-agent-N` colors; a lane's accent cycles through them. */
const LANE_ACCENTS = 6;

type ColorMode = "status" | "agent";
type ViewMode = "subway" | "grid";

const STATE_NAME: Record<StationVisualState, string> = {
  succeeded: "Succeeded",
  running: "Running",
  stalled: "Running, stalled",
  verifying: "Verifying",
  waiting: "Waiting",
  verification_failed: "Verification failed",
  failed: "Failed",
  cancelled: "Cancelled",
  ready: "Ready to start",
  queued: "Queued",
};

const CAPTION: Record<StationVisualState, string> = {
  succeeded: "Succeeded",
  running: "Running",
  stalled: "Stalled",
  verifying: "Verifying",
  waiting: "Waiting",
  verification_failed: "Verify failed",
  failed: "Failed",
  cancelled: "Cancelled",
  ready: "Ready",
  queued: "Queued",
};

const OUTLINE: Record<StationVisualState, boolean> = {
  succeeded: false,
  running: false,
  stalled: false,
  verifying: true,
  waiting: true,
  verification_failed: false,
  failed: false,
  cancelled: false,
  ready: true,
  queued: true,
};

const STATE_ORDER: readonly StationVisualState[] = [
  "succeeded",
  "running",
  "stalled",
  "verifying",
  "waiting",
  "verification_failed",
  "failed",
  "cancelled",
  "ready",
  "queued",
];

/** Cuts a label to `max` characters, the last one an ellipsis. */
function clip(text: string, max: number): string {
  if (text.length > max) return `${text.slice(0, max - 1)}…`;
  return text;
}

/** A task's state as the map words it, so the text list and the station agree. */
function statusWords(task: WsTask): string {
  const words: string[] = [task.state];
  if (task.stalled) words.push("stalled");
  if (task.pendingDecision) words.push("decision pending");
  return words.join(", ");
}

function StationMark({ state }: { state: StationVisualState }) {
  switch (state) {
    case "succeeded":
      return <path className="ws-subway-glyph" d="M-4 0.5L-1.4 3.1L4 -2.9" />;
    case "running":
      return <path className="ws-subway-glyph-solid" d="M-2.6 -3.6L3.8 0L-2.6 3.6Z" />;
    case "stalled":
      return <path className="ws-subway-glyph" d="M-2.6 -3.6V3.6M2.6 -3.6V3.6" />;
    case "verifying":
      return (
        <>
          <circle className="ws-subway-glyph" r={3.2} />
          <circle className="ws-subway-glyph-solid" r={1.2} />
        </>
      );
    case "waiting":
      return <path className="ws-subway-glyph" d="M0 -4.2L4.2 0L0 4.2L-4.2 0Z" />;
    case "verification_failed":
      return (
        <>
          <path className="ws-subway-glyph" d="M0 -3.6V1.2" />
          <circle className="ws-subway-glyph-solid" cy={3.2} r={1.2} />
        </>
      );
    case "failed":
      return <path className="ws-subway-glyph" d="M-3 -3L3 3M3 -3L-3 3" />;
    case "cancelled":
      return <path className="ws-subway-glyph" d="M-3.2 3.2L3.2 -3.2" />;
    case "ready":
    case "queued":
      return null;
  }
}

/** A lane's count line. An unreadable lane reads "Tasks unknown", never 0/0. */
function countText({ done, total, pct }: Pick<PlacedLane, "done" | "total" | "pct">): string {
  if (done === null || total === null || pct === null) return "Tasks unknown";
  return `${done}/${total} done (${pct}%)`;
}

/** A station's accessible name. The critical path is named only when the station is on the drawn chain. */
function stationLabel(task: WsTask, state: StationVisualState, agentKey: string, critical: boolean): string {
  const label = `${taskLabelOf(task)}, ${STATE_NAME[state]}, agent ${agentKey}`;
  return critical ? `${label}, on the critical path` : label;
}

/** A cross-lane edge is dashed and never critical; a same-lane edge is solid, heavier on the open chain. */
function edgeClassOf(edge: GraphEdge): string {
  if (edge.crossLane) return "ws-subway-edge ws-subway-edge-cross";
  return edge.criticalPath ? "ws-subway-edge ws-subway-edge-critical" : "ws-subway-edge";
}

/**
 * A lane's title. A child lane's title opens its workstream by click, Enter or Space. The workstream's own title is
 * plain text.
 */
function LaneTitle({
  lane,
  x,
  y,
  className,
  onOpen,
}: {
  lane: Pick<PlacedLane, "id" | "title" | "isChild" | "unreadReason">;
  x: number;
  y: number;
  className: string;
  onOpen?: (workstreamId: string) => void;
}) {
  const text = (
    <text className={className} x={x} y={y}>
      {clip(lane.title, 22)}
    </text>
  );
  if (!lane.isChild) return text;
  return (
    <g
      className="ws-subway-lane-title"
      role="button"
      tabIndex={0}
      aria-label={lane.unreadReason === null ? lane.title : `${lane.title}, tasks unknown: ${lane.unreadReason}`}
      onClick={() => onOpen?.(lane.id)}
      onKeyDown={(event) => {
        if (event.key === "Enter" || event.key === " ") {
          event.preventDefault();
          onOpen?.(lane.id);
        }
      }}
    >
      {text}
    </g>
  );
}

/**
 * Progress map (DPES-1290, DPES-1291): one station per task, left to right by dependency depth, one lane per
 * workstream or sub-workstream. The completion grid draws every task as a square. The text list under both is the
 * complete equivalent; narrow layouts get only that list.
 */
export function DependencyGraph({
  title = "Workstream",
  tasks,
  lanes,
  onOpenLane,
}: {
  title?: string;
  tasks: readonly WsTask[];
  lanes?: readonly SubwayLaneInput[];
  onOpenLane?: (workstreamId: string) => void;
}) {
  const tier = useShellTier();
  const { router } = useServices();
  const titleId = useId();
  const descId = useId();
  const tooltipId = useId();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const [colorMode, setColorMode] = useState<ColorMode>("status");
  const [viewMode, setViewMode] = useState<ViewMode>("subway");
  const [activeId, setActiveId] = useState<string | null>(null);
  const [scroll, setScroll] = useState({ left: 0, top: 0, width: 0 });
  const laneList = useMemo<readonly SubwayLaneInput[]>(
    () => lanes ?? [{ id: "self", title, tasks, unreadReason: null, isChild: false }],
    [lanes, title, tasks],
  );
  const layout = useMemo(() => layoutMultiLaneGraph(laneList), [laneList]);
  const grid = useMemo(() => layoutCompletionGrid(laneList), [laneList]);
  // The grid has no cap and lays each readable task out once, so its tiles are the readable task set.
  const readable = useMemo(() => grid.sections.flatMap((section) => section.tiles.map((tile) => tile.task)), [grid]);
  const rows = useMemo(() => textDependencies(readable), [readable]);
  const nodeById = useMemo(() => new Map(layout.nodes.map((node) => [node.task.id, node])), [layout.nodes]);
  const tileById = useMemo(
    () => new Map(grid.sections.flatMap((section) => section.tiles).map((tile) => [tile.task.id, tile])),
    [grid],
  );
  const narrow = tier === "narrow";
  const withEdges = rows.filter((row) => row.predecessors.length > 0 || row.external.length > 0);
  // Multi-lane notes name each workstream's own Tasks list and chain; a single lane keeps the DPES-1290 wording.
  const hasChildLane = laneList.some((lane) => lane.isChild);
  const unreadLanes = laneList.filter((lane) => lane.unreadReason !== null);

  useEffect(() => {
    if (activeId === null) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setActiveId(null);
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [activeId]);

  useEffect(
    () => () => {
      if (closeTimerRef.current !== null) window.clearTimeout(closeTimerRef.current);
    },
    [],
  );

  const cancelClose = () => {
    if (closeTimerRef.current !== null) {
      window.clearTimeout(closeTimerRef.current);
      closeTimerRef.current = null;
    }
  };
  const showTask = (id: string) => {
    cancelClose();
    const viewportWidth = scrollRef.current?.clientWidth ?? 0;
    if (viewportWidth > 0 && viewportWidth !== scroll.width) {
      setScroll((prev) => ({ ...prev, width: viewportWidth }));
    }
    setActiveId(id);
  };
  const scheduleClose = () => {
    cancelClose();
    closeTimerRef.current = window.setTimeout(() => {
      closeTimerRef.current = null;
      setActiveId(null);
    }, 150);
  };
  const handleTaskLeave = (related: EventTarget | null) => {
    if (related instanceof Element && related.closest(".ws-subway-tooltip")) return;
    scheduleClose();
  };
  const switchView = (next: ViewMode) => {
    cancelClose();
    setViewMode(next);
    setActiveId(null);
  };

  if (!hasChildLane && laneList.every((lane) => lane.unreadReason === null) && readable.length === 0) {
    return (
      <div className="ws-graph" data-testid="dependency-graph">
        <p className="ws-graph-summary">No tasks in this workstream yet.</p>
      </div>
    );
  }

  const summary =
    withEdges.length === 0
      ? "No task in this workstream records a dependency."
      : `${withEdges.length} of ${readable.length} tasks wait on a predecessor.`;
  const activeNode = activeId === null ? undefined : nodeById.get(activeId);
  const activeTile = activeId === null ? undefined : tileById.get(activeId);
  const activeDeps = rows.find((row) => row.task.id === activeId);
  const activeCritical = activeNode?.criticalPath ?? false;
  // The tooltip hangs off the active station, or off the centre of the active tile.
  const anchor =
    viewMode === "subway"
      ? activeNode && { x: activeNode.x, y: activeNode.y }
      : activeTile && { x: activeTile.x + TILE_SIZE / 2, y: activeTile.y + TILE_SIZE / 2 };
  const viewportW = scroll.width > 0 ? scroll.width : viewMode === "subway" ? layout.width : grid.width;
  const visibleX = anchor !== undefined ? anchor.x - scroll.left : 0;
  const anchorRight = anchor !== undefined && visibleX < viewportW / 2;
  const rawTooltipLeft = visibleX + (anchorRight ? TOOLTIP_GAP : -TOOLTIP_GAP);
  const tooltipLeft = anchorRight
    ? Math.max(8, Math.min(rawTooltipLeft, Math.max(8, viewportW - 268)))
    : Math.max(268, Math.min(rawTooltipLeft, Math.max(268, viewportW - 8)));
  const openTask = (task: WsTask) => {
    if (!task.openable) return;
    router.navigate({ name: "task", projectId: task.projectId, taskId: task.id });
  };

  const subwaySvg = (
    <svg
      className="ws-subway-svg"
      role="group"
      aria-labelledby={titleId}
      aria-describedby={descId}
      viewBox={`0 0 ${layout.width} ${layout.height}`}
      width={layout.width}
      height={layout.height}
    >
      <title id={titleId}>{`Progress map of ${title}`}</title>
      <desc id={descId}>
        Stations are tasks, placed left to right by dependency depth; curves join each task to its predecessors.
      </desc>
      {layout.lanes.map((lane) => (
        <g key={lane.id}>
          <rect
            className={lane.accentIndex % 2 === 1 ? "ws-subway-lane ws-subway-lane-alt" : "ws-subway-lane"}
            x={0}
            y={lane.topY}
            width={layout.width}
            height={lane.height}
          />
          <rect className="ws-subway-rail" x={0} y={lane.topY} width={LEFT_RAIL_W} height={lane.height} />
          <rect
            className="ws-subway-lane-accent"
            x={0}
            y={lane.topY}
            width={4}
            height={lane.height}
            style={{ "--station-color": `var(--ws-agent-${lane.accentIndex % LANE_ACCENTS})` } as CSSProperties}
          />
          <LaneTitle
            lane={lane}
            x={16}
            y={lane.topY + LANE_PAD_TOP}
            className="ws-subway-rail-title"
            onOpen={onOpenLane}
          />
          <text className="ws-subway-rail-count" x={16} y={lane.topY + LANE_PAD_TOP + 20}>
            {countText(lane)}
          </text>
        </g>
      ))}
      <g aria-hidden="true">
        {layout.edges.map((edge) => (
          <path
            key={`${edge.from}>${edge.to}`}
            d={edge.path}
            className={edgeClassOf(edge)}
            strokeDasharray={edge.crossLane ? "6 4" : undefined}
          />
        ))}
      </g>
      {layout.nodes.map((node) => {
        const { task, visualState } = node;
        const live = visualState === "running" || visualState === "stalled" || visualState === "verifying";
        return (
          <g
            key={task.id}
            className="ws-subway-station"
            transform={`translate(${node.x} ${node.y})`}
            role={task.openable ? "button" : "img"}
            tabIndex={0}
            aria-label={stationLabel(task, visualState, node.agentKey, node.criticalPath)}
            aria-describedby={activeId === task.id ? tooltipId : undefined}
            data-testid="graph-node"
            data-state={task.state}
            data-visual-state={visualState}
            data-outline={OUTLINE[visualState] ? "" : undefined}
            style={
              colorMode === "agent"
                ? ({ "--station-color": `var(--ws-agent-${agentColorIndex(node.agentKey)})` } as CSSProperties)
                : undefined
            }
            onClick={() => openTask(task)}
            onKeyDown={(event) => {
              if (event.key === "Escape") setActiveId(null);
              else if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                openTask(task);
              }
            }}
            onMouseEnter={() => showTask(task.id)}
            onMouseLeave={(event) => handleTaskLeave(event.relatedTarget)}
            onFocus={() => showTask(task.id)}
            onBlur={() => setActiveId(null)}
          >
            {live && <circle className="ws-live-halo" r={STATION_R + 5} />}
            {node.criticalPath && <circle className="ws-subway-critical" r={CRITICAL_R} />}
            <circle className="ws-subway-disc" r={STATION_R} />
            <StationMark state={visualState} />
            <circle className="ws-subway-focus" r={STATION_R + 8} />
            <text className="ws-subway-name" y={24}>
              {clip(taskLabelOf(task), 16)}
            </text>
            <text className="ws-subway-caption" y={36}>
              {CAPTION[visualState]}
            </text>
          </g>
        );
      })}
    </svg>
  );

  const gridSvg = (
    <svg
      className="ws-subway-svg"
      role="group"
      aria-labelledby={titleId}
      aria-describedby={descId}
      viewBox={`0 0 ${grid.width} ${grid.height}`}
      width={grid.width}
      height={grid.height}
    >
      <title id={titleId}>{`Progress map of ${title}`}</title>
      <desc id={descId}>Each square is a task, filled left to right and row by row within its workstream.</desc>
      {grid.sections.map((section, index) => (
        <g key={section.id}>
          <rect
            className={index % 2 === 1 ? "ws-subway-lane ws-subway-lane-alt" : "ws-subway-lane"}
            x={0}
            y={section.topY}
            width={grid.width}
            height={section.height}
          />
          <LaneTitle
            lane={section}
            x={GRID_TEXT_X}
            y={section.topY + GRID_HEADER_BASELINE}
            className="ws-grid-title"
            onOpen={onOpenLane}
          />
          <text className="ws-grid-count" x={grid.width - GRID_TEXT_X} y={section.topY + GRID_HEADER_BASELINE}>
            {countText(section)}
          </text>
          {section.tiles.map((tile) => {
            const { task, visualState } = tile;
            const live = visualState === "running" || visualState === "stalled";
            const critical = nodeById.get(task.id)?.criticalPath ?? false;
            return (
              <rect
                key={task.id}
                data-testid="grid-tile"
                className={live ? "ws-grid-tile ws-live-tile" : "ws-grid-tile"}
                x={tile.x}
                y={tile.y}
                width={TILE_SIZE}
                height={TILE_SIZE}
                rx={4}
                role={task.openable ? "button" : "img"}
                tabIndex={0}
                aria-label={stationLabel(task, visualState, tile.agentKey, critical)}
                aria-describedby={activeId === task.id ? tooltipId : undefined}
                data-visual-state={visualState}
                data-outline={OUTLINE[visualState] ? "" : undefined}
                style={
                  colorMode === "agent"
                    ? ({ "--station-color": `var(--ws-agent-${agentColorIndex(tile.agentKey)})` } as CSSProperties)
                    : undefined
                }
                onClick={() => openTask(task)}
                onKeyDown={(event) => {
                  if (event.key === "Escape") setActiveId(null);
                  else if (event.key === "Enter" || event.key === " ") {
                    event.preventDefault();
                    openTask(task);
                  }
                }}
                onMouseEnter={() => showTask(task.id)}
                onMouseLeave={(event) => handleTaskLeave(event.relatedTarget)}
                onFocus={() => showTask(task.id)}
                onBlur={() => setActiveId(null)}
              />
            );
          })}
        </g>
      ))}
    </svg>
  );

  return (
    <div className="ws-graph" data-testid="dependency-graph">
      <p className="ws-graph-summary">{summary}</p>
      {!narrow && (
        <>
          <div className="ws-subway-modes" role="group" aria-label="Progress map view mode">
            <button
              type="button"
              className="ws-subway-mode"
              aria-pressed={viewMode === "subway"}
              onClick={() => switchView("subway")}
            >
              Subway Map
            </button>
            <button
              type="button"
              className="ws-subway-mode"
              aria-pressed={viewMode === "grid"}
              onClick={() => switchView("grid")}
            >
              Completion Grid
            </button>
          </div>
          <div className="ws-subway-modes" role="group" aria-label="Progress map color mode">
            <button
              type="button"
              className="ws-subway-mode"
              aria-pressed={colorMode === "status"}
              onClick={() => setColorMode("status")}
            >
              Color by Status
            </button>
            <button
              type="button"
              className="ws-subway-mode"
              aria-pressed={colorMode === "agent"}
              onClick={() => setColorMode("agent")}
            >
              Color by Agent
            </button>
          </div>
          <div className="ws-subway-frame">
            <div
              ref={scrollRef}
              className="ws-graph-scroll"
              role="region"
              aria-label="Progress map drawing"
              tabIndex={0}
              onScroll={(event) =>
                setScroll({
                  left: event.currentTarget.scrollLeft,
                  top: event.currentTarget.scrollTop,
                  width: event.currentTarget.clientWidth,
                })
              }
            >
              {viewMode === "subway" ? subwaySvg : gridSvg}
            </div>
            {anchor && activeDeps && (
              <div
                id={tooltipId}
                role="tooltip"
                className={anchorRight ? "ws-subway-tooltip" : "ws-subway-tooltip ws-subway-tooltip-left"}
                style={{
                  left: tooltipLeft,
                  top: anchor.y - scroll.top - 10,
                }}
                onMouseEnter={cancelClose}
                onMouseLeave={scheduleClose}
              >
                <span>{taskLabelOf(activeDeps.task)}</span>
                <span>{activeDeps.task.state}</span>
                {activeDeps.task.stalled && <span>Stalled</span>}
                {activeDeps.task.pendingDecision && <span>Decision pending</span>}
                <span>{`Agent: ${agentKeyOf(activeDeps.task)}`}</span>
                {activeDeps.predecessors.length > 0 && (
                  <span>
                    {`Waits on: ${activeDeps.predecessors.map((predecessor) => taskLabelOf(predecessor)).join(", ")}`}
                  </span>
                )}
                {activeDeps.external.length > 0 && (
                  <span>{`Waits on a task outside this workstream: ${activeDeps.external.join(", ")}`}</span>
                )}
                {activeCritical && <span>On the critical path</span>}
              </div>
            )}
          </div>
          {colorMode === "status" ? (
            <ul className="ws-subway-legend" aria-label="Station states">
              {STATE_ORDER.map((state) => (
                <li key={state}>
                  <svg className="ws-subway-key" viewBox="-12 -12 24 24" aria-hidden="true">
                    <g
                      className="ws-subway-station"
                      data-visual-state={state}
                      data-outline={OUTLINE[state] ? "" : undefined}
                    >
                      <circle className="ws-subway-disc" r={STATION_R} />
                      <StationMark state={state} />
                    </g>
                  </svg>
                  {`${STATE_NAME[state]} ${layout.stateCounts[state]}`}
                </li>
              ))}
            </ul>
          ) : (
            <ul className="ws-subway-legend" aria-label="Agents">
              {layout.agents.map((agent) => (
                <li key={agent.key}>
                  <span
                    className="ws-subway-swatch"
                    aria-hidden="true"
                    style={{ "--station-color": `var(--ws-agent-${agentColorIndex(agent.key)})` } as CSSProperties}
                  />
                  {`${agent.key} ${agent.count}`}
                </li>
              ))}
            </ul>
          )}
          {viewMode === "subway" && (
            <>
              {layout.criticalCount > 0 && (
                <p className="ws-subway-critical-note">
                  {`Critical path: ${layout.criticalCount} ${layout.criticalCount === 1 ? "station" : "stations"} on the longest open ${hasChildLane ? "chain of each workstream" : "chain"}.`}
                </p>
              )}
              {layout.omitted > 0 && (
                <p className="ws-graph-note">
                  {layout.omitted} more tasks are not drawn; {hasChildLane ? "each workstream's Tasks list has all of its own." : "the Tasks list has all of them."}
                </p>
              )}
              {layout.cyclic && <p className="ws-graph-note">A dependency cycle was found; the layout is approximate.</p>}
            </>
          )}
        </>
      )}
      <Disclosure
        key={narrow ? "narrow" : "wide"}
        summary="Dependencies as text"
        count={narrow ? rows.length : withEdges.length}
        defaultOpen={narrow}
        className="ws-graph-text"
      >
        {(narrow ? rows : withEdges).length === 0 ? (
          <p>No dependencies recorded.</p>
        ) : (
          <ul className="ws-deps">
            {(narrow ? rows : withEdges).map(({ task, predecessors, external }) => {
              const visual = tileById.get(task.id)?.visualState;
              const stateText = visual === "stalled" || visual === "ready" ? STATE_NAME[visual] : statusWords(task);
              const hasDeps = predecessors.length > 0 || external.length > 0;
              return (
                <li key={task.id}>
                  <b>{taskLabelOf(task)}</b> ({stateText})
                  {hasDeps
                    ? ` waits on: ${[
                        ...predecessors.map((predecessor) => {
                          const pv = tileById.get(predecessor.id)?.visualState;
                          return `${taskLabelOf(predecessor)} (${
                            pv === "stalled" || pv === "ready" ? STATE_NAME[pv] : statusWords(predecessor)
                          })`;
                        }),
                        ...external.map((id) => `${id} (not in this workstream, state unknown)`),
                      ].join("; ")}`
                    : ""}
                </li>
              );
            })}
          </ul>
        )}
        {unreadLanes.map((lane) => (
          <p key={lane.id}>{`${lane.title}: Tasks unknown (${lane.unreadReason}).`}</p>
        ))}
      </Disclosure>
    </div>
  );
}
