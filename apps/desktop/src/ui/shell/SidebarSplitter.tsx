import { useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import { SIDEBAR_MAX, SIDEBAR_MIN } from "../layout/layoutSettings";
import "./SidebarSplitter.css";

const STEP = 16;
const STEP_LARGE = 64;

// Mirrors shell.css's 40vw cap so passive resizes update the control without rewriting saved width.
function activeWidthLimit(): number {
  if (typeof window === "undefined") return SIDEBAR_MAX;
  return Math.max(SIDEBAR_MIN, Math.min(SIDEBAR_MAX, Math.floor(window.innerWidth * 0.4)));
}

export interface SidebarSplitterProps {
  /** Id of the sidebar region this separator resizes. */
  controls: string;
  /** Current sidebar width in pixels (the saved width, or the default while unsaved). */
  width: number;
  collapsed: boolean;
  onResize(width: number): void;
  onToggle(): void;
  onReset(): void;
}

/**
 * WAI-ARIA window splitter for the sidebar: drag, arrow keys (Shift for larger steps), Home/End for the
 * bounds, Enter to collapse or expand, double-click to reset. A chevron button gives collapse a pointer target
 * and stays reachable while the sidebar is collapsed.
 * Updated: 2026-11-13 UTC (DPES-1102).
 */
export function SidebarSplitter({ controls, width, collapsed, onResize, onToggle, onReset }: SidebarSplitterProps) {
  const drag = useRef<{ startX: number; startWidth: number } | null>(null);
  const [maxWidth, setMaxWidth] = useState(activeWidthLimit);
  useEffect(() => {
    const updateMaxWidth = () => setMaxWidth(activeWidthLimit());
    window.addEventListener("resize", updateMaxWidth);
    return () => window.removeEventListener("resize", updateMaxWidth);
  }, []);

  // The rendered width can differ from the saved one (viewport clamp), so drags and keys start from what is on screen.
  const measure = () => {
    const rendered = document.getElementById(controls)?.getBoundingClientRect().width ?? 0;
    return collapsed ? 0 : rendered > 0 ? rendered : width;
  };
  const resizeTo = (requested: number) => onResize(Math.max(SIDEBAR_MIN, Math.min(maxWidth, requested)));

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    drag.current = { startX: event.clientX, startWidth: measure() };
    event.currentTarget.setPointerCapture?.(event.pointerId);
    event.preventDefault();
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!drag.current) return;
    resizeTo(drag.current.startWidth + event.clientX - drag.current.startX);
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    drag.current = null;
    if (event.currentTarget.hasPointerCapture?.(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? STEP_LARGE : STEP;
    switch (event.key) {
      case "ArrowLeft":
        // Arrow keys share Home's expanded minimum; collapse remains a separate action.
        if (collapsed) break;
        resizeTo(measure() - step);
        break;
      case "ArrowRight":
        resizeTo(measure() + step);
        break;
      case "Home":
        resizeTo(SIDEBAR_MIN);
        break;
      case "End":
        resizeTo(maxWidth);
        break;
      case "Enter":
        onToggle();
        break;
      default:
        return;
    }
    event.preventDefault();
  };

  return (
    <>
      <div
        className="shell-splitter"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize sidebar"
        aria-controls={controls}
        aria-valuemin={collapsed ? 0 : SIDEBAR_MIN}
        aria-valuemax={maxWidth}
        aria-valuenow={collapsed ? 0 : Math.round(Math.max(SIDEBAR_MIN, Math.min(width, maxWidth)))}
        tabIndex={0}
        data-testid="shell-splitter"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={endDrag}
        onPointerCancel={endDrag}
        onKeyDown={onKeyDown}
        onDoubleClick={onReset}
      />
      <button
        type="button"
        className="shell-splitter-toggle"
        aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
        aria-expanded={!collapsed}
        aria-controls={controls}
        data-testid="shell-sidebar-toggle"
        onClick={onToggle}
      >
        <span aria-hidden="true">{collapsed ? "›" : "‹"}</span>
      </button>
    </>
  );
}
