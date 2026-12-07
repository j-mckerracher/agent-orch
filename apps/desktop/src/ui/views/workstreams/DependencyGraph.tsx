import { useEffect, useId, useMemo, useRef, useState } from "react";
import type { CSSProperties } from "react";
import { useServices } from "../../services";
import { useShellTier } from "../../shell/useShellTier";
import { Disclosure } from "../../theme";
import {
  agentColorIndex,
  CRITICAL_R,
  LANE_PAD_TOP,
  LEFT_RAIL_W,
  layoutGraph,
  STATION_R,
  textDependencies,
  type StationVisualState,
} from "./graph";
import { taskLabelOf, type WsTask } from "./model";

/** Clears the label centered under a station, so the tooltip never covers the focused station's own name. */
const TOOLTIP_GAP = 50;

type ColorMode = "status" | "agent";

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

/**
 * Progress map (DPES-1290): one station per task, left to right by dependency depth. The text
 * list under it is the complete equivalent; narrow layouts get only that list.
 */
export function DependencyGraph({ title = "Workstream", tasks }: { title?: string; tasks: readonly WsTask[] }) {
  const tier = useShellTier();
  const { router } = useServices();
  const titleId = useId();
  const descId = useId();
  const tooltipId = useId();
  const scrollRef = useRef<HTMLDivElement | null>(null);
  const closeTimerRef = useRef<number | null>(null);
  const [colorMode, setColorMode] = useState<ColorMode>("status");
  const [activeId, setActiveId] = useState<string | null>(null);
  const [scroll, setScroll] = useState({ left: 0, top: 0, width: 0 });
  const layout = useMemo(() => layoutGraph(tasks), [tasks]);
  const rows = useMemo(() => textDependencies(tasks), [tasks]);
  const narrow = tier === "narrow";
  const withEdges = rows.filter((row) => row.predecessors.length > 0 || row.external.length > 0);
  const visualById = useMemo(
    () => new Map(layout.nodes.map((node) => [node.task.id, node.visualState])),
    [layout.nodes],
  );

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
  const showStation = (id: string) => {
    cancelClose();
    const viewportWidth = scrollRef.current?.clientWidth ?? 0;
    if (viewportWidth > 0 && viewportWidth !== scroll.width) {
      setScroll((prev) => ({ ...prev, width: viewportWidth }));
    }
    setActiveId(id);
  };
  const handleStationLeave = (related: EventTarget | null) => {
    if (related instanceof Element && related.closest(".ws-subway-tooltip")) return;
    cancelClose();
    setActiveId(null);
  };
  const scheduleClose = () => {
    cancelClose();
    setActiveId(null);
  };

  if (tasks.length === 0) {
    return (
      <div className="ws-graph" data-testid="dependency-graph">
        <p className="ws-graph-summary">No tasks in this workstream yet.</p>
      </div>
    );
  }

  const summary =
    withEdges.length === 0
      ? "No task in this workstream records a dependency."
      : `${withEdges.length} of ${tasks.length} tasks wait on a predecessor.`;
  const pct = Math.round((layout.done * 100) / layout.total);
  const activeNode = layout.nodes.find((node) => node.task.id === activeId);
  const activeDeps = rows.find((row) => row.task.id === activeId);
  const viewportW = scroll.width > 0 ? scroll.width : layout.width;
  const visibleX = activeNode !== undefined ? activeNode.x - scroll.left : 0;
  const anchorRight = activeNode !== undefined && visibleX < viewportW / 2;
  const rawTooltipLeft = visibleX + (anchorRight ? TOOLTIP_GAP : -TOOLTIP_GAP);
  const tooltipLeft = anchorRight
    ? Math.max(8, Math.min(rawTooltipLeft, Math.max(8, viewportW - 268)))
    : Math.max(268, Math.min(rawTooltipLeft, Math.max(268, viewportW - 8)));
  const openTask = (task: WsTask) => {
    if (!task.openable) return;
    router.navigate({ name: "task", projectId: task.projectId, taskId: task.id });
  };

  return (
    <div className="ws-graph" data-testid="dependency-graph">
      <p className="ws-graph-summary">{summary}</p>
      {!narrow && (
        <>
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
                  Stations are tasks, placed left to right by dependency depth; curves join each task to its
                  predecessors.
                </desc>
                <rect className="ws-subway-rail" x={0} y={0} width={LEFT_RAIL_W} height={layout.height} />
                <text className="ws-subway-rail-title" x={16} y={LANE_PAD_TOP}>
                  {clip(title, 22)}
                </text>
                <text className="ws-subway-rail-count" x={16} y={LANE_PAD_TOP + 20}>
                  {`${layout.done}/${layout.total} done (${pct}%)`}
                </text>
                <g aria-hidden="true">
                  {layout.edges.map((edge) => (
                    <path
                      key={`${edge.from}>${edge.to}`}
                      d={edge.path}
                      className={edge.criticalPath ? "ws-subway-edge ws-subway-edge-critical" : "ws-subway-edge"}
                    />
                  ))}
                </g>
                {layout.nodes.map((node) => {
                  const { task, visualState } = node;
                  const live = visualState === "running" || visualState === "stalled" || visualState === "verifying";
                  const label = `${taskLabelOf(task)}, ${STATE_NAME[visualState]}, agent ${node.agentKey}`;
                  return (
                    <g
                      key={task.id}
                      className="ws-subway-station"
                      transform={`translate(${node.x} ${node.y})`}
                      role={task.openable ? "button" : "img"}
                      tabIndex={0}
                      aria-label={node.criticalPath ? `${label}, on the critical path` : label}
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
                      onMouseEnter={() => showStation(task.id)}
                      onMouseLeave={(event) => handleStationLeave(event.relatedTarget)}
                      onFocus={() => showStation(task.id)}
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
            </div>
            {activeNode && activeDeps && (
              <div
                id={tooltipId}
                role="tooltip"
                className={anchorRight ? "ws-subway-tooltip" : "ws-subway-tooltip ws-subway-tooltip-left"}
                style={{
                  left: tooltipLeft,
                  top: activeNode.y - scroll.top - 10,
                }}
                onMouseEnter={cancelClose}
                onMouseLeave={scheduleClose}
              >
                <span>{taskLabelOf(activeNode.task)}</span>
                <span>{activeNode.task.state}</span>
                {activeNode.task.stalled && <span>Stalled</span>}
                {activeNode.task.pendingDecision && <span>Decision pending</span>}
                <span>{`Agent: ${activeNode.agentKey}`}</span>
                {activeDeps.predecessors.length > 0 && (
                  <span>
                    {`Waits on: ${activeDeps.predecessors.map((predecessor) => taskLabelOf(predecessor)).join(", ")}`}
                  </span>
                )}
                {activeDeps.external.length > 0 && (
                  <span>{`Waits on a task outside this workstream: ${activeDeps.external.join(", ")}`}</span>
                )}
                {activeNode.criticalPath && <span>On the critical path</span>}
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
          {layout.criticalCount > 0 && (
            <p className="ws-subway-critical-note">
              {`Critical path: ${layout.criticalCount} ${layout.criticalCount === 1 ? "station" : "stations"} on the longest open chain.`}
            </p>
          )}
          {layout.omitted > 0 && (
            <p className="ws-graph-note">
              {layout.omitted} more tasks are not drawn; the Tasks list has all of them.
            </p>
          )}
          {layout.cyclic && <p className="ws-graph-note">A dependency cycle was found; the layout is approximate.</p>}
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
              const visual = visualById.get(task.id);
              const stateText = visual === "stalled" || visual === "ready" ? STATE_NAME[visual] : statusWords(task);
              const hasDeps = predecessors.length > 0 || external.length > 0;
              return (
                <li key={task.id}>
                  <b>{taskLabelOf(task)}</b> ({stateText})
                  {hasDeps
                    ? ` waits on: ${[
                        ...predecessors.map((predecessor) => {
                          const pv = visualById.get(predecessor.id);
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
      </Disclosure>
    </div>
  );
}
