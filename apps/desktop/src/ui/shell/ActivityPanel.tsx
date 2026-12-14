/**
 * Workspace activity panel (M7-12): the content of the shell's `activity` slot.
 *
 * Data and contracts:
 * - Queue and attention come from D11 `surfaces.activity` (derived from `tasks.list` and
 *   `approvals.list` when a daemon is bound; PLACEHOLDER fixtures in `?fixture=1` mode).
 *   The panel re-reads the source whenever the connection changes or `AppData` refreshes
 *   `tasks`/`approvals` after a live event, and keeps the last answer on screen meanwhile.
 * - The badge is the `AppData` pending-decision count (approvals, proposed actions and open questions,
 *   `pendingDecisionCount`), the exact value `ReviewCount` and the top bar show, so the three agree. The Attention
 *   row is a link to the Review page that carries the same count; it never expands. Without both lists loaded
 *   (including fixture mode) the count shows "—", never 0 and never a sample number.
 * - Queued tasks are grouped honestly: "Up next" only for capacity-waiting or source-named next
 *   tasks, "Waiting" for known blockers, "Unclassified" when the daemon reports no reason.
 * - Slots come from the live `queue.snapshot` (`limits.max_concurrent_workers`) and read "not available"
 *   only when the daemon sends none. Dispatch order, pause, stop-all and queue settings have no daemon
 *   support: fixture mode labels them PLACEHOLDER; live mode omits the budget line until the daemon
 *   reports one and disables the controls with a visible note.
 * - Per-task Stop and Force stop need a live connection with the `tasks` capability and ask for confirmation.
 *   Fixture rows use simulated stop and never reach the daemon.
 *
 * Layout: the shell's activity column sits beside main on the Workspace route (stacked above main at 960 px and
 * below). A "Workspace activity" disclosure button (attention count, `aria-expanded`/`aria-controls`) controls the
 * card under it. The card is open on every load and not remembered. The column is reserved whether or not the card
 * is open, so it never covers the conversation; for that reason a press or focus outside does not close it (no
 * `usePopover`). Escape inside the panel collapses it and returns focus to the trigger. The card grows with its
 * content and scrolls inside itself past 90% of the column height (`ActivityPanel.css`). The sections are direct
 * children of `.activity-sections`: Execution queue, Attention, Local agents, Cloud agents, then System Usage.
 * Local agents flashes like Attention while queued tasks cannot start (a closed load gate or paused work), and its
 * body opens with the reason. This component renders no landmark.
 */
import { useEffect, useId, useRef, useState } from "react";
import { isFixtureId } from "../../daemon/api";
import type { ForceStopAuditRetry } from "../../daemon/appData";
import { isMissingFeature } from "../../daemon/errors";
import { forceStopMessage, stallText } from "../format";
import { notOk, observation } from "../../sources/surfaces/result";
import type {
  ActivitySnapshot,
  LoadHold,
  Measured,
  Provenance,
  QueueEntry,
  SettingsSnapshot,
  SurfaceResult,
  UsageSummary,
  WaitingReason,
} from "../../sources/surfaces/types";
import { heldSets } from "../../sources/surfaces/holds";
import { basename, canCancel, decisionCountText, openQuestions, pendingDecisionCount, pendingProposals, stateLabel } from "../format";
import { getCachedValue, setCachedValue, useGate, useServices, useStore, useSurface } from "../services";
import { Badge, Button, Disclosure, Pill, type Tone } from "../theme";
import { ActionStatus, useKeyedActions, type Action, type KeyedActions, type Outcome } from "../action";
import { failureText } from "../widgets";
import { NavLink } from "./NavLink";
import { agentDisplayName } from "../../daemon/agentDisplayNames";
import { formatAge, ResourceStrip } from "./ResourceStrip";
import { PlacementNote } from "../PlacementNote";
import { CLOUD_WAIT_GROUP_EMPTY, CLOUD_WAIT_GROUP_TITLE, cloudRunningLine } from "../cloudOverflowCopy";
import { useRetained } from "../views/workspace/useRetained";
import "./ActivityPanel.css";

type Loaded<T> = { status: "loading" } | SurfaceResult<T>;

/**
 * Loads a surface and re-runs when `deps` change. Unlike `useSurface`, the previous answer
 * stays visible until the next one resolves, so an event-driven refresh does not flash
 * "loading". A rejected load becomes `unavailable` with the source's own provenance. The last
 * ok answer under `cacheKey` on this connection seeds the first render, so a revisit shows it at once.
 */
const ACTIVITY_POLL_MS = 15_000;

function useRefreshing<T>(
  load: () => Promise<SurfaceResult<T>>,
  provenance: Provenance,
  deps: readonly unknown[],
  cacheKey: string,
  pollMs?: number,
): Loaded<T> {
  const { connection } = useServices();
  const [result, setResult] = useState<Loaded<T>>(() => {
    const cached = getCachedValue<Loaded<T>>(connection, cacheKey);
    return cached?.status === "ok" ? cached : { status: "loading" };
  });
  useEffect(() => {
    let live = true;
    const settle = (value: Loaded<T>) => {
      if (!live) return;
      setCachedValue(connection, cacheKey, value);
      setResult(value);
    };
    const run = () => {
      load().then(settle, (error: unknown) => {
        const observedAtMs = Date.now();
        settle({
          status: "unavailable",
          reason: error instanceof Error ? error.message : "source failed",
          provenance,
          observedAt: new Date(observedAtMs).toISOString(),
          ageMs: 0,
        });
      });
    };
    run();
    const timer = pollMs ? setInterval(() => document.visibilityState !== "hidden" && run(), pollMs) : undefined;
    return () => {
      live = false;
      clearInterval(timer);
    };
    // `load` closes over the source; `deps` is the re-run contract.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, deps);
  return result;
}

const WAITING_LABEL: Record<WaitingReason, { text: string; tone: Tone }> = {
  dependency: { text: "Waiting on a dependency", tone: "warn" },
  capacity: { text: "Waiting for capacity", tone: "warn" },
  approval: { text: "Waiting for approval", tone: "warn" },
  paused: { text: "Dispatch paused", tone: "warn" },
  unknown: { text: "Waiting (reason not reported)", tone: "neutral" },
};

/** What stops every queued task from starting. A full slot count or a per-task wait is not one. */
type DispatchBlock = { kind: "load"; hold: LoadHold } | { kind: "paused" } | { kind: "battery" };

const METER_LABEL: Record<LoadHold["meter"], string> = { cpu: "CPU", memory: "memory", disk: "disk" };

function blockText(block: DispatchBlock): string {
  if (block.kind === "paused") return "Work is paused. Resume dispatch from the top bar to let agents start.";
  if (block.kind === "battery") return "Dispatch is paused for low battery. It resumes when the battery recovers or the machine is plugged in.";
  const { meter, meanPercent, limitPercent, reopenPercent } = block.hold;
  const name = METER_LABEL[meter];
  // The daemon rounds the mean down, so a mean shown at the reopen level is still just over it.
  const now = meanPercent > reopenPercent ? `${meanPercent}%` : `just over ${reopenPercent}%`;
  const fix =
    meter === "disk"
      ? "Free disk space on this machine, or raise the disk limit in Queue settings."
      : `Wait for ${name} use to drop, or raise its limit in Queue settings.`;
  return (
    `The machine load gate is closed. Average ${name} use is ${now} over the last minute. ` +
    `Once closed, the gate opens only when ${name} use averages ${reopenPercent}% or lower, ` +
    `${limitPercent - reopenPercent} points under its ${limitPercent}% limit. ${fix}`
  );
}

function Placeholder({ id }: { id: "D11" | "D12" }) {
  return (
    <Badge tone="placeholder" data-testid={`badge-${id}`}>
      PLACEHOLDER DATA ({id})
    </Badge>
  );
}

function unavailableText<T>(value: Measured<T>): string {
  return value.status === "ok" ? "" : value.reason;
}

interface StopControl {
  /** Null when stopping is allowed. */
  blockedReason: string | null;
  describedBy: string;
  actionFor: KeyedActions<string>["actionFor"];
  /** Runs the stop for one task and resolves when its result is set. */
  run: (taskId: string) => Promise<void>;
  /** Same, escalated: the force stop of one Running task. */
  runForce: (taskId: string) => Promise<void>;
}

const FORCE_CONFIRM_LOCAL = "Force stop targets verified processes linked to this task. Some processes may remain. Unsaved work may be lost.";
const FORCE_CONFIRM_CLOUD =
  "Force stop asks the cloud platform to end this run and waits for confirmation. Unsaved work may be lost.";

function UnlistedStopStatus({ action }: { action: Action }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (action.state.phase === "done" && document.activeElement === document.body) ref.current?.focus();
  }, [action.state.phase]);
  return (
    <div ref={ref} tabIndex={-1} className="activity-note" data-testid="activity-notice">
      <ActionStatus action={action} />
    </div>
  );
}

/**
 * One queued or running task. Collapsed it is a single compact row (state and objective), like the
 * wireframe's queue card; expanding it reveals the meta, the wait reason and the Stop control.
 */
function QueueRow({
  entry,
  stop,
  isNext,
  linkToAgent = false,
}: {
  entry: QueueEntry;
  stop: StopControl;
  isNext: boolean;
  linkToAgent?: boolean;
}) {
  const [confirming, setConfirming] = useState<"stop" | "force" | null>(null);
  const opener = useRef<"stop" | "force">("stop");
  const stopId = useId();
  const forceId = useId();
  const forceNoteId = useId();
  const confirmId = useId();
  const reasonId = useId();
  const returnFocus = useRef(false);
  // Keyboard focus follows the swap between Stop and its confirmation buttons.
  useEffect(() => {
    if (confirming) document.getElementById(confirmId)?.focus();
    else if (returnFocus.current) {
      returnFocus.current = false;
      (document.getElementById(opener.current === "force" ? forceId : stopId) ?? document.getElementById(stopId))?.focus();
    }
  }, [confirming, confirmId, stopId, forceId]);

  const waiting = entry.waiting && entry.placement?.kind !== "cloud" ? WAITING_LABEL[entry.waiting.reason] : null;
  const label = `${entry.objective} (${entry.taskId})`;
  const action = stop.actionFor(entry.taskId);
  const forceable = entry.state === "Running" && entry.forceStopAvailable === true;
  const forcing = confirming === "force";
  const ask = (kind: "stop" | "force") => {
    opener.current = kind;
    setConfirming(kind);
  };
  const cancelReason = canCancel(entry.state) ? null : `The task is ${stateLabel(entry.state)}; it can no longer be canceled.`;
  return (
    <li className="activity-row" data-testid={`activity-task-${entry.taskId}`}>
      <details className="activity-item" open={action.state.phase !== "idle" ? true : undefined}>
        <summary>
          <Pill tone={entry.state === "Running" || entry.state === "Verifying" ? "info" : "neutral"}>{stateLabel(entry.state)}</Pill>
          <span className="activity-item-title">{entry.objective}</span>
        </summary>
        <div className="activity-item-body">
          <span className="activity-row-meta">
            {entry.placement?.kind === "cloud"
              ? [basename(entry.projectId), entry.placement.target?.agent, entry.taskId].filter(Boolean).join(" · ")
              : `${basename(entry.projectId)} · ${agentDisplayName(entry.agent)} · ${entry.taskId}`}
          </span>
          {(isNext || waiting || entry.stalled) && (
            <span className="activity-row-pills">
              {isNext && <Pill tone="info">First in queue</Pill>}
              {waiting && <Pill tone={waiting.tone}>{waiting.text}</Pill>}
              {entry.stalled && <Pill tone="warn">Stalled</Pill>}
            </span>
          )}
          {entry.waiting && entry.placement?.kind !== "cloud" && <span className="activity-row-meta">{entry.waiting.detail}</span>}
          {entry.stalled && <span className="activity-row-meta">{stallText(entry.stalled)}</span>}
          {entry.placement && <PlacementNote placement={entry.placement} state={entry.state} />}
          {entry.waiting?.nextStep && <span className="activity-row-meta">Next step: {entry.waiting.nextStep}</span>}
          {cancelReason && <span id={reasonId} className="activity-row-meta">{cancelReason}</span>}
          {forcing && (
            <span id={forceNoteId} className="activity-row-meta">
              {entry.placement?.kind === "cloud" ? FORCE_CONFIRM_CLOUD : FORCE_CONFIRM_LOCAL}
            </span>
          )}
          {confirming ? (
            <div className="activity-row-actions" role="group" aria-label={`Confirm ${forcing ? "force stop" : "stop"} of ${label}`}>
              <Button
                id={confirmId}
                variant="danger"
                aria-describedby={forcing ? forceNoteId : undefined}
                pending={action.pending}
                disabled={stop.blockedReason !== null || (forcing ? !forceable : cancelReason !== null)}
                onClick={async () => {
                  await (forcing ? stop.runForce : stop.run)(entry.taskId);
                  returnFocus.current = document.activeElement === document.body ||
                    document.activeElement === document.getElementById(confirmId);
                  setConfirming(null);
                }}
              >
                {forcing ? "Confirm force stop" : "Confirm stop"}
              </Button>
              <Button
                variant="quiet"
                disabled={action.pending}
                onClick={() => {
                  returnFocus.current = true;
                  setConfirming(null);
                }}
              >
                Keep
              </Button>
            </div>
          ) : (
            <div className="activity-row-actions">
              {linkToAgent && (
                <NavLink
                  to={{ name: "global", view: "agents", taskId: entry.taskId }}
                  className="activity-agent-link"
                  data-testid={`activity-task-open-${entry.taskId}`}
                  aria-label={`Open agent window for ${label}`}
                >
                  Open agent
                </NavLink>
              )}
              <Button
                id={stopId}
                variant="danger"
                aria-label={`Stop ${label}`}
                aria-describedby={stop.blockedReason ? stop.describedBy : cancelReason ? reasonId : undefined}
                disabled={stop.blockedReason !== null || cancelReason !== null || action.pending}
                onClick={() => ask("stop")}
              >
                Stop
              </Button>
              {forceable && (
                <Button
                  id={forceId}
                  variant="danger"
                  aria-label={`Force stop ${label}`}
                  aria-describedby={stop.blockedReason ? stop.describedBy : undefined}
                  disabled={stop.blockedReason !== null || action.pending}
                  onClick={() => ask("force")}
                >
                  Force stop
                </Button>
              )}
            </div>
          )}
          {action.state.phase !== "idle" && <ActionStatus action={action} />}
        </div>
      </details>
    </li>
  );
}

/**
 * A labeled, always-visible group of queue rows. Groups are not disclosures: only the rows are
 * expandable, and every row starts collapsed (spec §20-21), so Running is never expanded by default.
 */
function TaskGroup({
  title,
  entries,
  empty,
  note,
  stop,
  nextId,
  linkToAgent = false,
}: {
  title: string;
  entries: QueueEntry[];
  empty: string;
  note?: string;
  stop: StopControl;
  nextId?: string;
  linkToAgent?: boolean;
}) {
  return (
    <div role="group" aria-label={title} className="activity-queue-group" data-testid={`activity-queue-${title.toLowerCase().replace(/\s+/g, "-")}`}>
      <p className="activity-subhead">
        {title} <span className="activity-subcount">{entries.length}</span>
      </p>
      {note && <p className="activity-note">{note}</p>}
      {entries.length === 0 ? (
        <p className="activity-empty">{empty}</p>
      ) : (
        <ul className="activity-list">
          {entries.map((entry) => (
            <QueueRow key={entry.taskId} entry={entry} stop={stop} isNext={entry.taskId === nextId} linkToAgent={linkToAgent} />
          ))}
        </ul>
      )}
    </div>
  );
}

const WORK_PAUSE_POLL_MS = 5_000;

type WorkPauseState = "running" | "paused" | "unknown";

function workPauseStateOf(workPaused: boolean | undefined): WorkPauseState {
  if (workPaused === true) return "paused";
  if (workPaused === false) return "running";
  return "unknown";
}

function formatBudget(usage: Loaded<UsageSummary>): { text: string; fixture: boolean } | null {
  if (usage.status === "loading") return { text: "Budget: loading…", fixture: false };
  const fixture = usage.provenance.kind === "fixture";
  if (usage.status !== "ok") return null;
  const { budget, currency } = usage.data;
  if (budget.status !== "ok") return null;
  return { text: `Budget: ${budget.value.toFixed(2)} ${currency}`, fixture };
}

export function ActivityPanel() {
  const { surfaces, data, connection: connectionStore } = useServices();
  const connection = useStore(connectionStore);
  const appData = useStore(data);
  const gate = useGate();
  const stopNoteId = useId();
  const stopActions = useKeyedActions<string>({ lasting: true });
  const [pauseNonce, setPauseNonce] = useState(0);
  useEffect(() => {
    const onPauseChanged = () => setPauseNonce((n) => n + 1);
    window.addEventListener("mcao:work-pause-changed", onPauseChanged);
    return () => window.removeEventListener("mcao:work-pause-changed", onPauseChanged);
  }, []);
  const source = surfaces.activity;
  const fixture = source.provenance.kind === "fixture";
  const connectionDeps = [connection.generation, connection.status, connection.history.reason] as const;
  const tasksSig = (appData.tasks.data ?? []).map((t) => `${t.contract.id}=${t.state}`).join(" ");
  const approvalsSig = (appData.approvals.data ?? []).map((a) => a.id).join(" ");
  const cacheSuffix = `@${connection.generation}:${connection.status}`;
  const activity = useRefreshing(
    () => source.activity(),
    source.provenance,
    [source, ...connectionDeps, tasksSig, approvalsSig],
    `workspace-activity${cacheSuffix}`,
    fixture ? undefined : ACTIVITY_POLL_MS,
  );
  const usage = useRefreshing(
    () => surfaces.usage.usage(),
    surfaces.usage.provenance,
    [surfaces.usage, ...connectionDeps],
    `workspace-usage${cacheSuffix}`,
  );
  const settingsSource = surfaces.settings;
  const settingsLive = settingsSource.provenance.kind === "daemon";
  const settingsSupported = !settingsLive || gate.can("settings");
  const settingsLoaded = useSurface(
    () =>
      !fixture && settingsSupported
        ? settingsSource.get()
        : Promise.resolve(
            notOk<SettingsSnapshot>(settingsSource.provenance, "unsupported", "This daemon has no settings.", observation(Date.now())),
          ),
    `activity-work-pause#${pauseNonce}`,
    settingsSource.provenance,
    !fixture && settingsSupported ? { pollMs: WORK_PAUSE_POLL_MS } : undefined,
  );
  const settingsResult = useRetained(settingsLoaded, "activity-work-pause");
  const snapshot: ActivitySnapshot | null = activity.status === "ok" ? activity.data : null;
  const cloud = snapshot?.cloud;
  const settingsReadFailed = !fixture && settingsSupported && settingsLoaded.status !== "loading" && settingsLoaded.status !== "ok";
  const daemonSupportsWorkPause =
    !fixture && settingsSupported && !settingsReadFailed && settingsResult.status === "ok" && typeof settingsResult.data.workPaused === "boolean";
  const serverWorkPaused = daemonSupportsWorkPause && settingsResult.status === "ok" ? settingsResult.data.workPaused : undefined;
  const liveWorkPaused = settingsReadFailed ? undefined : serverWorkPaused;
  const workPauseState: WorkPauseState = fixture
    ? snapshot?.dispatchPaused.status === "ok"
      ? snapshot.dispatchPaused.value
        ? "paused"
        : "running"
      : "unknown"
    : workPauseStateOf(liveWorkPaused);
  // The automatic low-battery pause also holds new dispatch; a manual pause is the one the user sees first.
  const lowBatteryPaused = !fixture && settingsResult.status === "ok" && settingsResult.data.lowBattery?.paused === true;
  const batteryHolds = lowBatteryPaused && workPauseState !== "paused";
  // Open on every load, not remembered; nothing outside the panel closes it (see the header comment).
  const [open, setOpen] = useState(true);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const cardId = useId();

  // Cloud runs hold no local worker slot, so the local count leaves them out; the list still shows every running entry.
  const runningAll = snapshot?.running ?? [];
  const localRunning = runningAll.filter((entry) => entry.placement === undefined || entry.placement.kind === "local");
  const cloudRunning = runningAll.filter((entry) => entry.placement?.kind === "cloud").length;
  const queued = snapshot?.queued ?? [];
  const attention = snapshot?.attention ?? [];
  const waitingEntries = queued.filter((e) => e.waiting && ["dependency", "approval", "paused"].includes(e.waiting.reason));
  const nextId = snapshot?.upNext.status === "ok" ? snapshot.upNext.value : undefined;
  // "Up next" claims readiness, so it holds only tasks known to wait for capacity or named by the source.
  const upNextEntries = queued
    .filter((e) => !waitingEntries.includes(e) && e.placement?.kind !== "cloud" && (e.waiting?.reason === "capacity" || e.taskId === nextId))
    .sort((a, b) => Number(b.taskId === nextId) - Number(a.taskId === nextId));
  // A cloud-placed task has no local start position, so it is listed in its own group, not Up next.
  const cloudEntries = queued.filter((e) => e.placement?.kind === "cloud");
  const unclassifiedEntries = queued.filter((e) => !waitingEntries.includes(e) && !upNextEntries.includes(e) && !cloudEntries.includes(e));
  const listedTaskIds = new Set([...runningAll, ...queued].map((entry) => entry.taskId));

  const stopBlockedReason = fixture
    ? null
    : !gate.can("tasks")
      ? "stopping a task needs a live daemon connection."
      : null;
  const stopOutcome = async (taskId: string): Promise<Outcome> => {
    if (fixture) return { kind: "fixture", text: (await source.simulateStop(taskId)).notice };
    if (isFixtureId(taskId)) return { kind: "failed", text: "Sample tasks cannot be stopped." };
    const result = await data.cancelTask(taskId);
    if (!result.ok) {
      return { kind: result.error.committed ? "committed" : "failed", text: failureText("Stopping the task", result.error) };
    }
    return {
      kind: "saved",
      text: `Stop request acknowledged; the daemon now records ${taskId} as ${stateLabel(result.value.state)}. This is not proof that any process has stopped.`,
    };
  };
  const forceStopOutcome = async (
    taskId: string,
    audit?: { retry: ForceStopAuditRetry; warning: string },
  ): Promise<Outcome> => {
    if (fixture) return { kind: "fixture", text: (await source.simulateForceStop(taskId, "unconfirmed")).notice };
    if (isFixtureId(taskId)) return { kind: "failed", text: "Sample tasks cannot be stopped." };
    const retryAudit = (retry: ForceStopAuditRetry, warning: string) => ({
      label: "Retry audit",
      run: () => { void stopActions.run(taskId, "Recording the audit outcome…", () => forceStopOutcome(taskId, { retry, warning })); },
    });
    const result = await data.forceStopTask(taskId, audit?.retry);
    if (!result.ok) {
      if (audit) {
        return {
          kind: "committed",
          text: audit.warning,
          ...(result.error.kind !== "conflict" ? { followUp: retryAudit(audit.retry, audit.warning) } : {}),
        };
      }
      return {
        kind: result.error.committed ? "committed" : "failed",
        retryable: false,
        text: isMissingFeature(result.error)
          ? "This daemon does not support Force stop. Update MCAO."
          : failureText("Force stopping the task", result.error),
      };
    }
    const { outcome, task, audit_recorded: auditRecorded, auditRetry } = result.value;
    const message = forceStopMessage(outcome, task.state);
    const text = auditRecorded ? message : `${message} The outcome could not be recorded in the audit trail.`;
    return {
      kind: outcome.proof === "unconfirmed" || !auditRecorded ? "committed" : "saved",
      text,
      ...(auditRetry ? { followUp: retryAudit(auditRetry, text) } : {}),
    };
  };
  const stop: StopControl = {
    blockedReason: stopBlockedReason,
    describedBy: stopNoteId,
    actionFor: stopActions.actionFor,
    run: (taskId) => stopActions.run(taskId, "Stopping…", () => stopOutcome(taskId)),
    runForce: (taskId) => stopActions.run(taskId, "Force stopping…", () => forceStopOutcome(taskId)),
  };
  // The badge uses the same pending-decision count (approvals plus proposed actions) as the Review nav and top
  // bar, so the three cannot disagree. Fixture mode has no AppData list, so it shows "—" rather than a sample number.
  // `more`: the daemon held more proposed actions than it sent, so every count here reads "N+".
  const { more } = appData.proposals;
  const questionCount = openQuestions(appData.questions.data ?? []).length;
  const attentionTotal =
    appData.approvals.data && appData.proposals.data
      ? pendingDecisionCount(appData.approvals.data, appData.proposals.data, heldSets(appData.holds.data ?? []), appData.questions.data ?? [])
      : null;
  const attentionCount = attentionTotal !== null ? decisionCountText(attentionTotal, more) : null;
  const attentionWaiting = (attentionTotal !== null && attentionTotal > 0) || questionCount > 0;
  const badge = attentionCount ?? "—";
  // The source lists approvals only; a pending proposed action waits on its card in the conversation.
  const proposalCount = appData.proposals.data ? pendingProposals(appData.proposals.data).length : 0;
  const attentionKnown = !snapshot?.degraded?.approvals;
  const statusLine = snapshot
    ? `${localRunning.length} running, ${queued.length} queued, ${attentionKnown ? `${decisionCountText(attention.length + proposalCount + questionCount, more)} require attention` : "attention not available"}.`
    : activity.status === "loading"
      ? "Loading workspace activity."
      : `Workspace activity is ${activity.status} (observed ${formatAge(activity.observedAt, activity.ageMs, Date.now())}).`;
  const offline = activity.status === "loading" || activity.status === "ok" ? null : activity;

  const slotsReason = !snapshot
    ? "no activity source answered."
    : snapshot.slots.status === "ok"
      ? null
      : unavailableText(snapshot.slots);
  const budget = formatBudget(usage);
  const loadHold =
    !settingsReadFailed && settingsResult.status === "ok" && settingsResult.data.gate.state === "closed" ? settingsResult.data.gate.hold : null;
  const blocks: DispatchBlock[] = [
    ...(workPauseState === "paused" ? [{ kind: "paused" } as const] : []),
    ...(batteryHolds ? [{ kind: "battery" } as const] : []),
    ...(loadHold ? [{ kind: "load", hold: loadHold } as const] : []),
  ];
  const agentsBlocked = blocks.length > 0 && queued.length > 0;

  const attentionLabel =
    attentionCount === null
      ? fixture
        ? "attention count not available (sample data is not counted)"
        : "attention count not available"
      : `${attentionCount} require attention`;
  const count = (
    <span className="activity-badge" data-testid="activity-badge">
      <span aria-hidden="true">{badge}</span>
      <span className="activity-visually-hidden">{attentionLabel}</span>
    </span>
  );

  return (
    <div
      className="activity-panel"
      data-testid="workspace-activity"
      data-source={source.provenance.kind}
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        event.stopPropagation();
        setOpen(false);
        triggerRef.current?.focus();
      }}
    >
      <button
        ref={triggerRef}
        type="button"
        className="activity-trigger"
        aria-expanded={open}
        aria-controls={cardId}
        onClick={() => setOpen((value) => !value)}
      >
        <span className="activity-trigger-label">Workspace activity</span>
        {count}
      </button>
      <div id={cardId} className="activity-card" data-testid="activity-card" hidden={!open}>
        {fixture && <Placeholder id="D11" />}
        <p className="activity-visually-hidden" role="status" data-testid="activity-status">
          {statusLine}
        </p>
        {offline && (
          <p className="activity-note" role="status" data-testid="activity-offline">
            Activity is {offline.status}: {offline.reason} · observed{" "}
            <time dateTime={offline.observedAt}>{formatAge(offline.observedAt, offline.ageMs, Date.now())}</time>
          </p>
        )}
        {stopBlockedReason && (
          <p id={stopNoteId} className="activity-note">
            Stop is disabled: {stopBlockedReason}
          </p>
        )}
        {[...stopActions.keys].filter((taskId) => !listedTaskIds.has(taskId)).map((taskId) => (
          <UnlistedStopStatus key={taskId} action={stopActions.actionFor(taskId)} />
        ))}

        {snapshot?.cloud?.waitReason === "cloud_sign_in_required" && snapshot.cloud.queued > 0 && (
          <div className="activity-blocked" role="alert" data-testid="activity-cloud-sign-in">
            <p>
              <strong>
                Cloud sign-in required. {snapshot.cloud.queued} queued cloud{" "}
                {snapshot.cloud.queued === 1 ? "task" : "tasks"} cannot start.
              </strong>
            </p>
            <p>
              Sign in to Google Cloud in a terminal (<code>gcloud auth login</code>, or{" "}
              <code>gcloud auth application-default login</code> when using an invoker service account). The daemon
              retries automatically once credentials are valid.
            </p>
          </div>
        )}

        <div className="activity-sections">
          <Disclosure summary="Execution queue" count={snapshot ? runningAll.length + queued.length : "—"} className="activity-group" data-testid="activity-queue">
            {fixture && <Placeholder id="D11" />}
            {snapshot ? (
              <>
                {snapshot.degraded?.tasks && (
                  <p className="activity-note" data-testid="activity-tasks-degraded">
                    Task details are not available, so objectives and agents are missing and tasks being verified are not listed: {snapshot.degraded.tasks}
                  </p>
                )}
                {cloudRunning > 0 && <p className="activity-note">{cloudRunningLine(cloudRunning)}</p>}
                <TaskGroup title="Running" entries={runningAll} empty="No tasks are running." stop={stop} linkToAgent />
                <TaskGroup
                  title="Up next"
                  entries={upNextEntries}
                  empty="No queued task is known to be next to dispatch."
                  note={snapshot.upNext.status === "ok" ? undefined : `Dispatch order is not available: ${snapshot.upNext.reason}`}
                  stop={stop}
                  nextId={nextId}
                />
                <TaskGroup title={CLOUD_WAIT_GROUP_TITLE} entries={cloudEntries} empty={CLOUD_WAIT_GROUP_EMPTY} stop={stop} />
                <TaskGroup title="Waiting" entries={waitingEntries} empty="No task is waiting on a dependency or approval." stop={stop} />
                <TaskGroup
                  title="Unclassified"
                  entries={unclassifiedEntries}
                  empty="Every queued task has a reported wait reason."
                  note="The daemon does not say why these queued tasks are not running or when they will dispatch."
                  stop={stop}
                />
              </>
            ) : (
              <p className="activity-empty">Queue not available.</p>
            )}
          </Disclosure>

          <NavLink
            to={{ name: "global", view: "review" }}
            className={attentionWaiting ? "activity-group activity-attention-link activity-group-attention-waiting" : "activity-group activity-attention-link"}
            data-testid="activity-attention"
            aria-label={`Attention: ${attentionLabel}`}
          >
            <span className="ui-disclosure-title">Attention</span>
            <span className="ui-disclosure-count" aria-hidden="true">
              {badge}
            </span>
          </NavLink>

          <Disclosure
            summary="Local agents"
            count={`${snapshot?.slots.status === "ok" ? `${snapshot.slots.value.used} running · ${snapshot.slots.value.limit} max` : "not available"}${agentsBlocked ? " · blocked" : ""}`}
            className={agentsBlocked ? "activity-group activity-group-attention-waiting" : "activity-group"}
            data-testid="activity-slots"
          >
            {fixture && <Placeholder id="D11" />}
            {blocks.length > 0 && (
              <div className="activity-blocked" data-testid="activity-blocked">
                {/* Only the headline is live: the reasons carry polled readings that change while the gate stays closed. */}
                <p role="status">
                  <strong>
                    {queued.length > 0 ? `${queued.length} queued ${queued.length === 1 ? "task" : "tasks"} cannot start.` : "New tasks cannot start."}
                  </strong>
                </p>
                {blocks.map((block) => (
                  <p key={block.kind} data-testid={`activity-blocked-${block.kind}`}>
                    {blockText(block)}
                  </p>
                ))}
              </div>
            )}
            {snapshot?.slots.status === "ok" ? (
              <p data-testid="activity-slots-value">
                {snapshot.slots.value.used} of {snapshot.slots.value.limit} slots in use ·{" "}
                {Math.max(0, snapshot.slots.value.limit - snapshot.slots.value.used)} available
              </p>
            ) : (
              <p data-testid="activity-slots-value">Slots: not available{slotsReason ? ` (${slotsReason})` : ""}</p>
            )}
            <NavLink to={{ name: "global", view: "agents" }}>Open Local agents</NavLink>
            {budget && (
              <p data-testid="activity-budget">
                {budget.text} {budget.fixture && <Placeholder id="D12" />}
              </p>
            )}
          </Disclosure>
          <Disclosure
            summary="Cloud agents"
            count={cloud ? `${cloud.running} running · ${cloud.maxConcurrentRuns === null ? "max unavailable" : `${cloud.maxConcurrentRuns} max`}` : "—"}
            className="activity-group"
          >
            {cloud ? <p>{cloud.queued} queued</p> : <p className="activity-empty">Cloud queue counts are not available.</p>}
            <NavLink to={{ name: "global", view: "cloud-agents" }}>Open Cloud agents</NavLink>
          </Disclosure>
          <ResourceStrip defaultOpen />
        </div>
      </div>
    </div>
  );
}
