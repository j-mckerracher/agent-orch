/**
 * Fleet-wide dispatch and queue controls in the global top bar.
 *
 * Replaces the stacked buttons that previously lived inside the Workspace-only
 * "Local agents" disclosure, keeping pause/resume, bulk stop, and Queue settings
 * one click away from every view.
 */
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { isFixtureId } from "../../daemon/api";
import type { DaemonError } from "../../daemon/errors";
import { notOk, observation } from "../../sources/surfaces/result";
import type {
  ActivitySnapshot,
  Provenance,
  QueueEntry,
  SettingsSnapshot,
  SurfaceReceipt,
  SurfaceResult,
} from "../../sources/surfaces/types";
import { ActionStatus, useAction } from "../action";
import { canCancel } from "../format";
import { useGate, useServices, useStore, useSurface } from "../services";
import { Button, Pill } from "../theme";
import { ErrorNotice, SimulatedReceipts } from "../widgets";
import { usePopover } from "../usePopover";
import { useRetained } from "../views/workspace/useRetained";
import "./topbar.css";

type Loaded<T> = { status: "loading" } | SurfaceResult<T>;
type WorkPauseState = "running" | "paused" | "unknown";
type BulkStopScope = "running" | "queued" | "all";

const WORK_PAUSE_POLL_MS = 5_000;

function workPauseStateOf(workPaused: boolean | undefined): WorkPauseState {
  if (workPaused === true) return "paused";
  if (workPaused === false) return "running";
  return "unknown";
}

function workStatusLabel(state: WorkPauseState): string {
  if (state === "paused") return "Work paused";
  if (state === "running") return "Work running";
  return "Work status unknown";
}

const ACTIVITY_POLL_MS = 15_000;

function useRefreshing<T>(
  load: () => Promise<SurfaceResult<T>>,
  provenance: Provenance,
  deps: readonly unknown[],
  pollMs?: number,
): Loaded<T> {
  const [result, setResult] = useState<Loaded<T>>({ status: "loading" });
  useEffect(() => {
    let live = true;
    const run = () => {
      load().then(
        (value) => live && setResult(value),
        (error: unknown) => {
          if (!live) return;
          const observedAtMs = Date.now();
          setResult({
            status: "unavailable",
            reason: error instanceof Error ? error.message : "source failed",
            provenance,
            observedAt: new Date(observedAtMs).toISOString(),
            ageMs: 0,
          });
        },
      );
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

export function DispatchControls() {
  const { surfaces, data, connection: connectionStore, router } = useServices();
  const connection = useStore(connectionStore);
  const appData = useStore(data);
  const gate = useGate();

  const popover = usePopover();
  const { open: menuOpen, setOpen: setMenuOpen } = popover;
  const noticeRef = useRef<HTMLParagraphElement>(null);
  const lastStopScopeRef = useRef<BulkStopScope | null>(null);

  const menuId = useId();
  const menuTriggerId = useId();
  const pauseReasonId = useId();
  const stopConfirmId = useId();
  const stopScopeBaseId = useId();

  const [stopConfirmScope, setStopConfirmScope] = useState<BulkStopScope | null>(null);
  const [bulkStopping, setBulkStopping] = useState(false);
  const [pauseNonce, setPauseNonce] = useState(0);
  const pause = useAction();
  const [pauseOverride, setPauseOverride] = useState<{ paused: boolean; nonce: number } | null>(null);
  const [receipts, setReceipts] = useState<SurfaceReceipt[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [noticeFailed, setNoticeFailed] = useState(false);
  const [noticeFocus, setNoticeFocus] = useState(0);
  const [error, setError] = useState<DaemonError | null>(null);
  const [errorAction, setErrorAction] = useState("Stopping tasks");

  const announce = (text: string, failed = false) => {
    setNotice(text);
    setNoticeFailed(failed);
    setNoticeFocus((n) => n + 1);
  };

  useEffect(() => {
    if (noticeFocus > 0) noticeRef.current?.focus();
  }, [noticeFocus]);

  useEffect(() => {
    if (!menuOpen) {
      lastStopScopeRef.current = null;
      setStopConfirmScope(null);
      return;
    }
    if (stopConfirmScope !== null) {
      lastStopScopeRef.current = stopConfirmScope;
      document.getElementById(stopConfirmId)?.focus();
    } else if (lastStopScopeRef.current !== null) {
      const prior = lastStopScopeRef.current;
      lastStopScopeRef.current = null;
      document.getElementById(`${stopScopeBaseId}-${prior}`)?.focus();
    }
  }, [menuOpen, stopConfirmScope, stopConfirmId, stopScopeBaseId]);

  const source = surfaces.activity;
  const fixture = source.provenance.kind === "fixture";
  const connectionDeps = [connection.generation, connection.status, connection.history.reason] as const;
  const tasksSig = (appData.tasks.data ?? []).map((t) => `${t.contract.id}=${t.state}`).join(" ");
  const approvalsSig = (appData.approvals.data ?? []).map((a) => a.id).join(" ");
  const activity = useRefreshing(
    () => source.activity(),
    source.provenance,
    [source, ...connectionDeps, tasksSig, approvalsSig],
    fixture ? undefined : ACTIVITY_POLL_MS,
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
    `topbar-work-pause#${pauseNonce}`,
    settingsSource.provenance,
    !fixture && settingsSupported ? { pollMs: WORK_PAUSE_POLL_MS } : undefined,
  );
  const settingsResult = useRetained(settingsLoaded, "topbar-work-pause");

  useEffect(() => {
    if (pauseOverride !== null && settingsLoaded.status !== "loading" && pauseNonce >= pauseOverride.nonce) {
      setPauseOverride(null);
    }
  }, [pauseOverride, settingsLoaded, pauseNonce]);

  const snapshot: ActivitySnapshot | null = activity.status === "ok" ? activity.data : null;
  const settingsReadFailed = !fixture && settingsSupported && settingsLoaded.status !== "loading" && settingsLoaded.status !== "ok";
  const daemonSupportsWorkPause =
    !fixture && settingsSupported && !settingsReadFailed && settingsResult.status === "ok" && typeof settingsResult.data.workPaused === "boolean";
  const serverWorkPaused = daemonSupportsWorkPause && settingsResult.status === "ok" ? settingsResult.data.workPaused : undefined;
  const liveWorkPaused = settingsReadFailed ? undefined : (pauseOverride?.paused ?? serverWorkPaused);
  const workPauseState: WorkPauseState = fixture
    ? snapshot?.dispatchPaused.status === "ok"
      ? snapshot.dispatchPaused.value
        ? "paused"
        : "running"
      : "unknown"
    : workPauseStateOf(liveWorkPaused);
  const lowBatteryPaused = !fixture && settingsResult.status === "ok" && settingsResult.data.lowBattery?.paused === true;
  const batteryHolds = lowBatteryPaused && workPauseState !== "paused";

  const canTogglePause = fixture || (gate.connected && gate.can("settings") && gate.connection.approver && daemonSupportsWorkPause);

  const toggleWorkPause = useCallback(async () => {
    setError(null);
    if (fixture) {
      const receipt = await source.simulatePauseDispatch();
      setReceipts((all) => [...all, receipt]);
      return;
    }
    if (!canTogglePause || workPauseState === "unknown") return;
    const nextPaused = workPauseState !== "paused";
    await pause.run(nextPaused ? "Pausing new dispatch…" : "Resuming dispatch…", async () => {
      const receipt = await settingsSource.setGroups({ workPaused: nextPaused });
      const nextNonce = pauseNonce + 1;
      setPauseOverride({
        paused: typeof receipt.snapshot.workPaused === "boolean" ? receipt.snapshot.workPaused : nextPaused,
        nonce: nextNonce,
      });
      setPauseNonce(nextNonce);
      window.dispatchEvent(new Event("mcao:work-pause-changed"));
      return {
        kind: "saved",
        text: nextPaused ? "Work paused: orchestrators stopped assigning new work." : "Work resumed: orchestrators may assign work.",
      };
    });
  }, [fixture, source, canTogglePause, workPauseState, settingsSource, pauseNonce, pause.run]);

  const running = snapshot?.running ?? [];
  const queued = snapshot?.queued ?? [];
  const cancellableRunning = running.filter((entry) => canCancel(entry.state));
  const cancellableQueued = queued.filter((entry) => canCancel(entry.state));
  const cancellableAll = [...cancellableRunning, ...cancellableQueued];

  const scopeTasks = (scope: BulkStopScope): QueueEntry[] =>
    scope === "running" ? cancellableRunning : scope === "queued" ? cancellableQueued : cancellableAll;

  const runBulkStop = async (scope: BulkStopScope) => {
    const targets = scopeTasks(scope);
    if (targets.length === 0) {
      setStopConfirmScope(null);
      return;
    }
    setBulkStopping(true);
    setError(null);
    setErrorAction("Stopping tasks");
    setNotice(null);
    try {
      if (fixture) {
        for (const entry of targets) {
          const receipt = await source.simulateStop(entry.taskId);
          setReceipts((all) => [...all, receipt]);
        }
        setStopConfirmScope(null);
        setMenuOpen(false);
        return;
      }
      let stopped = 0;
      let lastError: DaemonError | null = null;
      for (const entry of targets) {
        if (isFixtureId(entry.taskId)) continue;
        const result = await data.cancelTask(entry.taskId);
        if (result.ok) stopped += 1;
        else lastError = result.error;
      }
      if (lastError) setError(lastError);
      if (stopped > 0) {
        announce(
          `Stop requested for ${stopped} ${stopped === 1 ? "task" : "tasks"}. This is not proof that any process has stopped.`,
          lastError !== null,
        );
      }
      setStopConfirmScope(null);
      setMenuOpen(false);
    } finally {
      setBulkStopping(false);
    }
  };

  const pauseReason = fixture
    ? null
    : !gate.connected
      ? "Connect to the daemon to pause or resume dispatch."
      : !gate.can("settings")
        ? "Not supported yet."
        : !gate.connection.approver
          ? "Only an approver session can pause or resume dispatch."
          : settingsReadFailed
            ? "Work status could not be read from the daemon."
            : !daemonSupportsWorkPause && settingsResult.status === "ok"
              ? "Not supported yet."
              : workPauseState === "unknown"
                ? "Loading work status…"
                : null;

  const stopMenuReason = fixture
    ? activity.status === "loading"
      ? "Loading queue status…"
      : !snapshot
        ? "Queue status could not be read."
        : cancellableAll.length === 0
          ? "No running or queued tasks to stop."
          : null
    : !gate.can("tasks")
      ? "Stopping tasks needs a live daemon connection."
      : activity.status === "loading"
        ? "Loading queue status…"
        : !snapshot
          ? "Queue status could not be read from the daemon."
          : cancellableAll.length === 0
            ? "No running or queued tasks to stop."
            : null;

  const statusText = batteryHolds
    ? "Paused: battery low"
    : workPauseState === "running"
      ? "Dispatch active"
      : workStatusLabel(workPauseState);
  const statusTone = workPauseState === "paused" || batteryHolds ? "warn" : workPauseState === "running" ? "ok" : "neutral";
  const hasFeedback = notice !== null || error !== null || receipts.length > 0;

  return (
    <div
      ref={popover.rootRef}
      className="top-dispatch"
      role="group"
      aria-label="Dispatch controls"
      data-testid="top-dispatch"
      data-work-state={workPauseState}
      data-battery-pause={batteryHolds ? "true" : undefined}
      onKeyDown={(event) => {
        if (event.key !== "Escape") return;
        if (stopConfirmScope !== null) {
          event.stopPropagation();
          setStopConfirmScope(null);
        } else if (menuOpen) {
          event.stopPropagation();
          setMenuOpen(false);
          document.getElementById(menuTriggerId)?.focus();
        }
      }}
      onBlur={popover.onBlur}
    >
      <span
        className="top-sr"
        role="status"
        aria-live="polite"
        aria-label={`Work status: ${batteryHolds ? "paused for low battery" : workPauseState}`}
      >
        {statusText}
      </span>
      {pauseReason && !menuOpen && (
        <span id={pauseReasonId} className="top-sr">
          {pauseReason}
        </span>
      )}
      <span className="top-dispatch-pause-group">
        <Button
          className="top-dispatch-pause"
          variant={workPauseState === "paused" ? "primary" : "secondary"}
          pending={pause.pending}
          disabled={pauseReason !== null}
          title={pauseReason ?? undefined}
          aria-describedby={pauseReason !== null ? pauseReasonId : undefined}
          onClick={() => void toggleWorkPause()}
        >
          <span className="top-dispatch-dot" aria-hidden="true" />
          {workPauseState === "paused" ? "Resume dispatch" : "Pause new dispatch"}
        </Button>
        <ActionStatus action={pause} className="top-dispatch-pause-status" />
      </span>
      <Button
        id={menuTriggerId}
        className="top-dispatch-trigger"
        variant="secondary"
        aria-expanded={menuOpen}
        aria-controls={menuOpen ? menuId : undefined}
        aria-haspopup="true"
        onClick={() => {
          setMenuOpen((value) => !value);
          lastStopScopeRef.current = null;
          setStopConfirmScope(null);
        }}
      >
        Stop menu
      </Button>

      {menuOpen && (
      <div id={menuId} className="top-dispatch-menu" data-testid="top-dispatch-menu">
        <div className="top-dispatch-menu-status">
          <Pill tone={statusTone}>{statusText}</Pill>
          {pauseReason && (
            <p id={pauseReasonId} className="top-dispatch-reason">
              {pauseReason}
            </p>
          )}
        </div>

        <div className="top-dispatch-stop" role="region" aria-label="Stop displayed queue tasks">
          {stopMenuReason !== null ? (
            <p className="top-dispatch-reason">{stopMenuReason}</p>
          ) : stopConfirmScope === null ? (
            <>
              <Button
                id={`${stopScopeBaseId}-running`}
                variant="secondary"
                disabled={bulkStopping || cancellableRunning.length === 0}
                onClick={() => setStopConfirmScope("running")}
              >
                Stop running ({cancellableRunning.length})
              </Button>
              <Button
                id={`${stopScopeBaseId}-queued`}
                variant="secondary"
                disabled={bulkStopping || cancellableQueued.length === 0}
                onClick={() => setStopConfirmScope("queued")}
              >
                Stop queued ({cancellableQueued.length})
              </Button>
              <Button
                id={`${stopScopeBaseId}-all`}
                variant="danger"
                disabled={bulkStopping || cancellableAll.length === 0}
                onClick={() => setStopConfirmScope("all")}
              >
                Stop all in queue ({cancellableAll.length})
              </Button>
            </>
          ) : (
            <div className="top-dispatch-confirm">
              <p className="top-dispatch-reason">
                Stop {scopeTasks(stopConfirmScope).length}{" "}
                {stopConfirmScope === "all" ? "displayed queue" : stopConfirmScope}{" "}
                {scopeTasks(stopConfirmScope).length === 1 ? "task" : "tasks"}?
              </p>
              <div className="top-dispatch-confirm-actions">
                <Button
                  id={stopConfirmId}
                  variant="danger"
                  pending={bulkStopping}
                  onClick={() => void runBulkStop(stopConfirmScope)}
                >
                  Confirm stop
                </Button>
                <Button variant="quiet" disabled={bulkStopping} onClick={() => setStopConfirmScope(null)}>
                  Cancel
                </Button>
              </div>
            </div>
          )}
        </div>

        <hr className="top-dispatch-divider" />

        <Button
          className="top-dispatch-settings"
          variant="quiet"
          onClick={() => {
            setMenuOpen(false);
            setStopConfirmScope(null);
            router.navigate({ name: "global", view: "settings", settingsPage: "limits" });
          }}
        >
          Queue settings
        </Button>
      </div>
      )}

      {hasFeedback && !menuOpen && (
        <div className="top-dispatch-feedback" data-testid="top-dispatch-feedback">
          {notice && (
            <p
              key={noticeFailed ? "alert" : "status"}
              ref={noticeRef}
              tabIndex={-1}
              role={noticeFailed ? "alert" : "status"}
              className="top-dispatch-notice"
              data-testid="top-dispatch-notice"
            >
              {notice}
            </p>
          )}
          {error && <ErrorNotice error={error} action={errorAction} />}
          {receipts.length > 0 && <SimulatedReceipts label="Simulated dispatch actions" receipts={receipts} />}
          <Button
            variant="quiet"
            className="top-dispatch-dismiss"
            onClick={() => {
              setNotice(null);
              setError(null);
              setReceipts([]);
            }}
          >
            Dismiss
          </Button>
        </div>
      )}
    </div>
  );
}
