import { afterEach, describe, expect, it } from "vitest";
import type { StorageCleanupReport, StorageUsageReport } from "../../daemon/types";
import { FakeDaemon } from "../../test/fakeDaemon";
import { createFixtureStorage, DEFAULT_RETENTION, FIXTURE_STORAGE_NOTICE } from "./storage";
import { connect } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

const USAGE: StorageUsageReport = {
  measured_at_ms: 1,
  database_bytes: 4_194_304,
  task_status_bytes: 0,
  worktrees_bytes: 0,
  by_kind: [{ kind: "tasks", label: "Tasks", bytes: 2048, rows: 3 }],
  by_orchestrator: [{ target_kind: "project", target_id: "/work/alpha", label: "alpha", bytes: 1024, entries: 2 }],
  worktrees_by_repo: [],
  cap_mb: null,
  cap_exceeded_protected_only: false,
};

const CLEANUP: StorageCleanupReport = {
  ran_at_ms: 2,
  freed_database_bytes: 0,
  freed_task_status_bytes: 0,
  freed_worktree_bytes: 1_610_612_736,
  transcript_rows_removed: 340,
  activity_rows_removed: 0,
  decision_rows_removed: 0,
  handoffs_removed: 0,
  brief_versions_removed: 0,
  knowledge_versions_removed: 0,
  tasks_pruned: 0,
  deps_dirs_removed: 4,
  worktree_slots_removed: 2,
  vacuumed: true,
};

async function storageOf(fake: FakeDaemon) {
  const connected = await connect(fake, true);
  stops.push(connected.stop);
  return connected.surfaces.storage;
}

describe("storage source (D17)", () => {
  it("usage_reads_the_report_into_the_surface_shape", async () => {
    const fake = new FakeDaemon();
    fake.stub("storage.usage", USAGE);
    expect(await (await storageOf(fake)).usage()).toMatchObject({
      status: "ok",
      data: {
        measuredAtMs: 1,
        databaseBytes: 4_194_304,
        byKind: [{ kind: "tasks", label: "Tasks", bytes: 2048, rows: 3 }],
        byOrchestrator: [{ targetKind: "project", targetId: "/work/alpha", label: "alpha", bytes: 1024, entries: 2 }],
        worktreesByRepo: [],
        capMb: null,
        capExceededProtectedOnly: false,
      },
    });
  });

  it("refresh_calls_storage_usage_refresh_and_answers_the_same_shape", async () => {
    const fake = new FakeDaemon();
    fake.stub("storage.usage.refresh", USAGE);
    expect(await (await storageOf(fake)).refresh()).toMatchObject({ status: "ok", data: { databaseBytes: 4_194_304 } });
    expect(fake.callsTo("storage.usage.refresh")).toHaveLength(1);
  });

  it("preview_sends_the_retention_in_the_daemon_shape_and_maps_the_items", async () => {
    const fake = new FakeDaemon();
    fake.stub("storage.preview", {
      total_estimated_bytes: 2_097_152,
      items: [{ kind: "conversation_entries", label: "Conversation messages", rows_to_remove: 900, estimated_bytes: 2_097_152, summary: "This removes about 2 MB." }],
    });
    const result = await (await storageOf(fake)).preview({ ...DEFAULT_RETENTION, transcriptDays: 30, databaseCapMb: null });
    expect(fake.callsTo("storage.preview")[0]!.params).toEqual({
      retention: {
        transcript_days: 30,
        activity_days: 14,
        decision_log_days: 180,
        session_handoffs_keep: 5,
        brief_versions_keep: 10,
        finished_task_days: 90,
        idle_deps_days: 7,
        idle_worktree_days: 30,
        database_cap_mb: null,
        max_live_sessions: 4,
        session_idle_minutes: 30,
      },
    });
    expect(result).toMatchObject({
      status: "ok",
      data: { totalEstimatedBytes: 2_097_152, items: [{ kind: "conversation_entries", rowsToRemove: 900, estimatedBytes: 2_097_152, summary: "This removes about 2 MB." }] },
    });
  });

  it("cleanup_sends_no_params_and_returns_the_freed_figures_as_a_real_receipt", async () => {
    const fake = new FakeDaemon();
    fake.stub("storage.cleanup", CLEANUP);
    const receipt = await (await storageOf(fake)).cleanup();
    expect(fake.callsTo("storage.cleanup")[0]!.params).toEqual({});
    expect(receipt).toMatchObject({
      simulated: false,
      result: { freedWorktreeBytes: 1_610_612_736, transcriptRowsRemoved: 340, depsDirsRemoved: 4, worktreeSlotsRemoved: 2, vacuumed: true },
    });
  });

  it("a_daemon_without_the_storage_methods_reads_unsupported_not_unavailable", async () => {
    expect(await (await storageOf(new FakeDaemon())).usage()).toMatchObject({ status: "unsupported" });
  });

  it("fixture_cleanup_removes_nothing_and_says_so", async () => {
    const receipt = await createFixtureStorage("success", () => 0).cleanup();
    expect(receipt).toMatchObject({ simulated: true, notice: FIXTURE_STORAGE_NOTICE });
    expect(FIXTURE_STORAGE_NOTICE).toBe("Fixture data: nothing was removed.");
  });

  it("fixture_preview_names_the_transcript_period_it_was_asked_about", async () => {
    const result = await createFixtureStorage("success", () => 0).preview({ ...DEFAULT_RETENTION, transcriptDays: 7 });
    expect(result).toMatchObject({ status: "ok", data: { items: [{ summary: expect.stringContaining("older than 7 days") }] } });
  });

  it("fixture_usage_is_unavailable_when_the_scenario_says_so", async () => {
    expect(await createFixtureStorage("unavailable", () => 0).usage()).toMatchObject({ status: "unavailable" });
  });
});
