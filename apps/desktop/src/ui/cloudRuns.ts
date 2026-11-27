/**
 * DPES-881 cloud runs for the Agents view: the runs this app session submitted or opened (newest first) with the last
 * state seen for each, and the submit form's text. The daemon has no run list, so a restart empties the list; a run
 * can still be opened by id. Every list and log window is bounded.
 */
import { Store } from "../daemon/store";
import type { CloudLogsWire } from "../daemon/types";

/** Runs the list keeps. The oldest drop off the list; the service still holds them. */
export const CLOUD_RUNS_LIMIT = 50;
/** Log entries requested per page. The panel reads one page per click. */
export const LOG_PAGE_LIMIT = 100;
/** Log lines kept in memory per run. The oldest drop off the front and are counted in `dropped`. */
export const LOG_WINDOW_LINES = 2000;

export interface CloudRunEntry {
  runId: string;
  /** The last state the service reported; `null` until one is known. */
  state: string | null;
}

/** The submit form's text, one string per field. `cloud.submit` takes the parsed values. */
export interface CloudSubmitDraft {
  repo: string;
  commit: string;
  task_file: string;
  origin_repository: string;
  task_id: string;
  workflow_correlation: string;
  target: string;
  harness: string;
  model: string;
  thinking: string;
  toolchain_profile: string;
  max_runtime_seconds: string;
  assignment_id: string;
}

export const emptyCloudDraft = (): CloudSubmitDraft => ({
  repo: "",
  commit: "",
  task_file: "",
  origin_repository: "",
  task_id: "",
  workflow_correlation: "",
  target: "",
  harness: "",
  model: "",
  thinking: "",
  toolchain_profile: "",
  max_runtime_seconds: "",
  assignment_id: "",
});

export interface CloudRunsSnapshot {
  runs: CloudRunEntry[];
  draft: CloudSubmitDraft;
}

/** Session-scoped: survives navigation within the app, not a restart. */
export class CloudRunsStore extends Store<CloudRunsSnapshot> {
  constructor() {
    super({ runs: [], draft: emptyCloudDraft() });
  }

  /** Records a run's last state. A run not yet listed goes to the top; a listed run keeps its place. */
  record = (runId: string, state: string | null): void => {
    const { runs } = this.getSnapshot();
    if (runs.some((run) => run.runId === runId)) {
      this.update({ runs: runs.map((run) => (run.runId === runId ? { runId, state: state ?? run.state } : run)) });
    } else {
      this.update({ runs: [{ runId, state }, ...runs].slice(0, CLOUD_RUNS_LIMIT) });
    }
  };

  setDraftField = <K extends keyof CloudSubmitDraft>(field: K, value: string): void => {
    this.update({ draft: { ...this.getSnapshot().draft, [field]: value } });
  };
}

/** One run's log as read so far: the newest lines and where the next page starts. */
export interface LogWindow {
  lines: string[];
  /** Where the next page starts; `null` before the first page is read. */
  cursor: string | null;
  caughtUp: boolean;
  /** Lines read and then dropped from the front of the window. */
  dropped: number;
  /** Sequence gaps the service reported, counted across pages. */
  gaps: number;
}

export const EMPTY_LOG_WINDOW: LogWindow = { lines: [], cursor: null, caughtUp: false, dropped: 0, gaps: 0 };

/** Adds one page to the window and keeps only the newest LOG_WINDOW_LINES lines. */
export function appendLogPage(log: LogWindow, page: CloudLogsWire): LogWindow {
  const lines = log.lines.concat(page.entries.flatMap((entry) => entry.lines));
  const excess = Math.max(0, lines.length - LOG_WINDOW_LINES);
  return {
    lines: excess > 0 ? lines.slice(excess) : lines,
    // A page without a cursor keeps the last one, so a check for new lines never restarts the log.
    cursor: page.next_cursor ?? log.cursor,
    caughtUp: page.caught_up,
    dropped: log.dropped + excess,
    gaps: log.gaps + page.gaps.length,
  };
}
