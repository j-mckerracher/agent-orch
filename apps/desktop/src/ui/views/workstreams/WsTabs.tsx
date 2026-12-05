import { useId, useRef, useState, type KeyboardEvent, type ReactNode } from "react";

export interface WsTab {
  id: string;
  label: string;
  content: ReactNode;
}

/**
 * Tablist for one workstream's detail (OX-W3). Roving tab stop with arrow, Home and End keys,
 * as in the decision filters. Inactive panels stay mounted and hidden, so their text is kept.
 * With `activeId` the caller owns the selection: a choice calls `onSelect` and the route can hold it.
 */
export function WsTabs({
  label,
  tabs,
  actions,
  activeId,
  onSelect,
}: {
  label: string;
  tabs: readonly WsTab[];
  actions?: ReactNode;
  /** Controlled mode: the selected tab id. Without it the tabs keep their own selection. */
  activeId?: string;
  onSelect?: (id: string) => void;
}) {
  const baseId = useId();
  const [active, setActive] = useState<string | undefined>(tabs[0]?.id);
  const refs = useRef(new Map<string, HTMLButtonElement>());
  const selected = activeId === undefined ? active : activeId;
  const current = tabs.some((tab) => tab.id === selected) ? selected : tabs[0]?.id;

  const choose = (id: string) => {
    if (activeId === undefined) setActive(id);
    else onSelect?.(id);
  };

  const select = (id: string) => {
    choose(id);
    refs.current.get(id)?.focus();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = tabs.findIndex((tab) => tab.id === current);
    let next: number;
    if (event.key === "ArrowRight") next = (index + 1) % tabs.length;
    else if (event.key === "ArrowLeft") next = (index - 1 + tabs.length) % tabs.length;
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = tabs.length - 1;
    else return;
    event.preventDefault();
    const target = tabs[next];
    if (target) select(target.id);
  };

  return (
    <div className="ws-tabs">
      <div className="ws-tablist-row">
        <div role="tablist" aria-label={label} className="ws-tablist" onKeyDown={onKeyDown}>
          {tabs.map((tab) => (
            <button
              key={tab.id}
              ref={(node) => {
                if (node) refs.current.set(tab.id, node);
                else refs.current.delete(tab.id);
              }}
              type="button"
              role="tab"
              id={`${baseId}-tab-${tab.id}`}
              aria-selected={tab.id === current}
              aria-controls={`${baseId}-panel-${tab.id}`}
              tabIndex={tab.id === current ? 0 : -1}
              className="ws-tab"
              onClick={() => choose(tab.id)}
            >
              {tab.label}
            </button>
          ))}
        </div>
        {actions}
      </div>
      {tabs.map((tab) => (
        <div
          key={tab.id}
          role="tabpanel"
          id={`${baseId}-panel-${tab.id}`}
          aria-labelledby={`${baseId}-tab-${tab.id}`}
          hidden={tab.id !== current}
          className="ws-tabpanel"
        >
          {tab.content}
        </div>
      ))}
    </div>
  );
}
