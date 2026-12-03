/**
 * Storage and record retention (DPES-1220): `storage.usage`, `storage.usage.refresh`, `storage.preview` and
 * `storage.cleanup`. The retention settings themselves travel in the `retention` group of `settings.get` and `settings.set`.
 *
 * Rules:
 * - the live source never imports fixtures. A failed read is `unavailable`, `unsupported` when the daemon has no such method.
 * - a preview changes nothing. A cleanup is one pass with the saved settings, answered with what it freed.
 * - the fixture source never calls the daemon and never removes anything. Its cleanup receipt says so.
 */
import type { ConnectionManager } from "../../daemon/connection";
import type { RetentionSettings as RetentionWire, StorageCleanupReport, StoragePreviewReport, StorageUsageReport } from "../../daemon/types";
import type { SurfaceFixtureScenario } from "./fixtures";
import { liveRead } from "./liveSupport";
import { notOk, observation, okResult } from "./result";
import type {
  Provenance,
  RetentionSettings,
  StorageCleanup,
  StoragePreview,
  StorageReceipt,
  StorageSource,
  StorageUsage,
  SurfaceResult,
} from "./types";

export const STORAGE_METHODS = ["storage.usage", "storage.usage.refresh", "storage.preview", "storage.cleanup"] as const;

export const FIXTURE_STORAGE_NOTICE = "Fixture data: nothing was removed.";

const MB = 1024 * 1024;
const GB = 1024 * MB;

/** The retention a fresh install starts with (DPES-1220). The fixture source shows it. */
export const DEFAULT_RETENTION: RetentionSettings = {
  transcriptDays: 90,
  activityDays: 14,
  decisionLogDays: 180,
  sessionHandoffsKeep: 5,
  briefVersionsKeep: 10,
  finishedTaskDays: 90,
  idleDepsDays: 7,
  idleWorktreeDays: 30,
  databaseCapMb: 250,
  maxLiveSessions: 4,
  sessionIdleMinutes: 30,
};

export function mapRetention(wire: RetentionWire): RetentionSettings {
  return {
    transcriptDays: wire.transcript_days,
    activityDays: wire.activity_days,
    decisionLogDays: wire.decision_log_days,
    sessionHandoffsKeep: wire.session_handoffs_keep,
    briefVersionsKeep: wire.brief_versions_keep,
    finishedTaskDays: wire.finished_task_days,
    idleDepsDays: wire.idle_deps_days,
    idleWorktreeDays: wire.idle_worktree_days,
    databaseCapMb: wire.database_cap_mb,
    maxLiveSessions: wire.max_live_sessions,
    sessionIdleMinutes: wire.session_idle_minutes,
  };
}

export function retentionWireOf(retention: RetentionSettings): RetentionWire {
  return {
    transcript_days: retention.transcriptDays,
    activity_days: retention.activityDays,
    decision_log_days: retention.decisionLogDays,
    session_handoffs_keep: retention.sessionHandoffsKeep,
    brief_versions_keep: retention.briefVersionsKeep,
    finished_task_days: retention.finishedTaskDays,
    idle_deps_days: retention.idleDepsDays,
    idle_worktree_days: retention.idleWorktreeDays,
    database_cap_mb: retention.databaseCapMb,
    max_live_sessions: retention.maxLiveSessions,
    session_idle_minutes: retention.sessionIdleMinutes,
  };
}

function mapUsage(wire: StorageUsageReport): StorageUsage {
  return {
    measuredAtMs: wire.measured_at_ms,
    databaseBytes: wire.database_bytes,
    taskStatusBytes: wire.task_status_bytes,
    worktreesBytes: wire.worktrees_bytes,
    byKind: wire.by_kind.map((row) => ({ kind: row.kind, label: row.label, bytes: row.bytes, rows: row.rows })),
    byOrchestrator: wire.by_orchestrator.map((row) => ({
      targetKind: row.target_kind,
      targetId: row.target_id,
      label: row.label,
      bytes: row.bytes,
      entries: row.entries,
    })),
    worktreesByRepo: wire.worktrees_by_repo.map((row) => ({
      projectId: row.project_id,
      projectName: row.project_name,
      totalBytes: row.total_bytes,
      depsBytes: row.deps_bytes,
      slotCount: row.slot_count,
      idleSlotCount: row.idle_slot_count,
    })),
    capMb: wire.cap_mb,
    capExceededProtectedOnly: wire.cap_exceeded_protected_only,
  };
}

function mapPreview(wire: StoragePreviewReport): StoragePreview {
  return {
    totalEstimatedBytes: wire.total_estimated_bytes,
    items: wire.items.map((item) => ({
      kind: item.kind,
      label: item.label,
      rowsToRemove: item.rows_to_remove,
      estimatedBytes: item.estimated_bytes,
      summary: item.summary,
    })),
  };
}

function mapCleanup(wire: StorageCleanupReport): StorageCleanup {
  return {
    ranAtMs: wire.ran_at_ms,
    freedDatabaseBytes: wire.freed_database_bytes,
    freedTaskStatusBytes: wire.freed_task_status_bytes,
    freedWorktreeBytes: wire.freed_worktree_bytes,
    transcriptRowsRemoved: wire.transcript_rows_removed,
    activityRowsRemoved: wire.activity_rows_removed,
    decisionRowsRemoved: wire.decision_rows_removed,
    handoffsRemoved: wire.handoffs_removed,
    briefVersionsRemoved: wire.brief_versions_removed,
    knowledgeVersionsRemoved: wire.knowledge_versions_removed,
    tasksPruned: wire.tasks_pruned,
    depsDirsRemoved: wire.deps_dirs_removed,
    worktreeSlotsRemoved: wire.worktree_slots_removed,
    vacuumed: wire.vacuumed,
  };
}

export function createLiveStorage(connection: ConnectionManager, provenance: Provenance, now: () => number): StorageSource {
  return {
    provenance,
    usage: () => liveRead(provenance, now, async () => mapUsage(await connection.api().storageUsage())),
    refresh: () => liveRead(provenance, now, async () => mapUsage(await connection.api().storageUsageRefresh())),
    preview: (retention) =>
      liveRead(provenance, now, async () => mapPreview(await connection.api().storagePreview(retentionWireOf(retention)))),
    // A failed pass rejects, so the page says what went wrong and never reports anything as freed.
    async cleanup() {
      const wire = await connection.api().storageCleanup();
      return { simulated: false, provenance, notice: null, result: mapCleanup(wire) };
    },
  };
}

function fixtureUsage(measuredAtMs: number): StorageUsage {
  return {
    measuredAtMs,
    databaseBytes: 4 * MB,
    taskStatusBytes: Math.round(6.4 * MB),
    worktreesBytes: Math.round(3.7 * GB),
    byKind: [
      { kind: "conversation_entries", label: "Conversation messages", bytes: MB, rows: 3120 },
      { kind: "session_activity", label: "Agent activity", bytes: Math.round(0.55 * MB), rows: 8400 },
      { kind: "decision_log", label: "Decision log", bytes: Math.round(0.2 * MB), rows: 310 },
      { kind: "session_handoffs", label: "Session handoffs", bytes: 30_000, rows: 4 },
      { kind: "memory", label: "Preferences and learnings", bytes: 9_000, rows: 6 },
      { kind: "tasks", label: "Tasks", bytes: 40_000, rows: 9 },
    ],
    byOrchestrator: [
      { targetKind: "global", targetId: null, label: "Global orchestrator", bytes: Math.round(0.9 * MB), entries: 1400 },
      { targetKind: "workstream", targetId: "fixture:ws-infra", label: "Infrastructure", bytes: 200_000, entries: 300 },
      { targetKind: "project", targetId: "fixture:project-alpha", label: "alpha", bytes: 150_000, entries: 220 },
    ],
    worktreesByRepo: [
      {
        projectId: "fixture:project-alpha",
        projectName: "alpha",
        totalBytes: Math.round(3.7 * GB),
        depsBytes: Math.round(3.4 * GB),
        slotCount: 6,
        idleSlotCount: 4,
      },
    ],
    capMb: DEFAULT_RETENTION.databaseCapMb,
    capExceededProtectedOnly: false,
  };
}

/** A sample of what the proposed retention would remove. Nothing is removed in fixture mode. */
function fixturePreview(retention: RetentionSettings): StoragePreview {
  const days = retention.transcriptDays;
  if (days === null) return { totalEstimatedBytes: 0, items: [] };
  const item = {
    kind: "conversation_entries",
    label: "Conversation messages",
    rowsToRemove: 900,
    estimatedBytes: 2 * MB,
    summary: `This removes about 2 MB of messages older than ${days} days.`,
  };
  return { totalEstimatedBytes: item.estimatedBytes, items: [item] };
}

export function createFixtureStorage(scenario: SurfaceFixtureScenario, now: () => number): StorageSource {
  const provenance: Provenance = { kind: "fixture", id: "D17", fixture: "storage" };
  function read<T>(value: () => T): Promise<SurfaceResult<T>> {
    if (scenario === "loading") return new Promise(() => undefined);
    if (scenario === "unavailable" || scenario === "unsupported" || scenario === "unknown") {
      return Promise.resolve(notOk<T>(provenance, scenario, `Fixture scenario: storage is ${scenario}.`, observation(now())));
    }
    return Promise.resolve(okResult(provenance, value(), observation(now())));
  }
  return {
    provenance,
    usage: () => read(() => fixtureUsage(now())),
    refresh: () => read(() => fixtureUsage(now())),
    preview: (retention) => read(() => fixturePreview(retention)),
    cleanup: (): Promise<StorageReceipt<StorageCleanup>> => Promise.resolve({ simulated: true, provenance, notice: FIXTURE_STORAGE_NOTICE }),
  };
}
