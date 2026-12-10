import { afterEach, describe, expect, it } from "vitest";
import { ALL_CAPABILITIES, type SettingsWire } from "../../daemon/types";
import { FakeDaemon } from "../../test/fakeDaemon";
import { connect } from "./testkit";

const stops: Array<() => void> = [];
afterEach(() => {
  while (stops.length) stops.pop()!();
});

const WIRE: SettingsWire = {
  load: { cpu_percent: 80, memory_percent: 85, disk_percent: 100 },
  gate: {
    state: "closed",
    hold: { meter: "cpu", mean_percent: 91, limit_percent: 80, reopen_percent: 70 },
    meters: [
      { meter: "cpu", state: "mean", mean_percent: 91 },
      { meter: "memory", state: "unknown", reason: "warming_up" },
      { meter: "disk", state: "off" },
    ],
  },
};

async function settingsOf(fake: FakeDaemon, start = true) {
  const connected = await connect(fake, start);
  stops.push(connected.stop);
  return connected.surfaces.settings;
}

const NO_ROLES = { primary: null, backup: null };

describe("live D17 settings adapter", () => {
  it("maps dispatch defaults and sends a group replacement without changing unrelated settings", async () => {
    const fake = new FakeDaemon();
    const wire = { ...WIRE, dispatch_defaults: { default_agent: "codex", providers: { codex: { model: "m1", effort: "high" } } } };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", wire);
    const source = await settingsOf(fake);
    const defaults = { defaultAgent: "codex", providers: { codex: { model: "m1", effort: "high" } }, implementationBackup: null, scout: NO_ROLES, subOrchestrator: NO_ROLES };
    expect(await source.get()).toMatchObject({ status: "ok", data: { dispatchDefaults: defaults } });
    await source.setGroups({ dispatchDefaults: { value: defaults, lastRead: defaults } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String), dispatch_defaults: wire.dispatch_defaults,
    });
  });

  it("omits all three role keys from settings.set when no role is set", async () => {
    const fake = new FakeDaemon();
    const wire = { ...WIRE, dispatch_defaults: { default_agent: "codex", providers: {} } };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", wire);
    const source = await settingsOf(fake);
    const defaults = { defaultAgent: "codex", providers: {}, implementationBackup: null, scout: NO_ROLES, subOrchestrator: NO_ROLES };
    await source.setGroups({ dispatchDefaults: { value: defaults, lastRead: defaults } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String), dispatch_defaults: { default_agent: "codex", providers: {} },
    });
  });

  it("sends the implementation backup when one is set", async () => {
    const fake = new FakeDaemon();
    const wire = { ...WIRE, dispatch_defaults: { default_agent: "codex", providers: {} } };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", wire);
    const source = await settingsOf(fake);
    const lastRead = { defaultAgent: "codex", providers: {}, implementationBackup: null, scout: NO_ROLES, subOrchestrator: NO_ROLES };
    const value = { ...lastRead, implementationBackup: { agent: "claude-code", selection: { model: "m2" } } };
    await source.setGroups({ dispatchDefaults: { value, lastRead } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String),
      dispatch_defaults: {
        default_agent: "codex",
        providers: {},
        implementation_backup: { agent: "claude-code", selection: { model: "m2" } },
      },
    });
  });

  it("sends a cleared backup as null when the last-read backup was set", async () => {
    const fake = new FakeDaemon();
    const wire = { ...WIRE, dispatch_defaults: { default_agent: "codex", providers: {} } };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", wire);
    const source = await settingsOf(fake);
    const lastRead = { defaultAgent: "codex", providers: {}, implementationBackup: { agent: "claude-code", selection: {} }, scout: NO_ROLES, subOrchestrator: NO_ROLES };
    const value = { ...lastRead, implementationBackup: null };
    await source.setGroups({ dispatchDefaults: { value, lastRead } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String),
      dispatch_defaults: { default_agent: "codex", providers: {}, implementation_backup: null },
    });
  });

  it("reads an older daemon's dispatch defaults without role keys as no backup and no roles", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", { ...WIRE, dispatch_defaults: { default_agent: "codex", providers: {} } });
    const source = await settingsOf(fake);
    expect(await source.get()).toMatchObject({
      status: "ok",
      data: { dispatchDefaults: { implementationBackup: null, scout: NO_ROLES, subOrchestrator: NO_ROLES } },
    });
  });

  it("maps orchestrator rules and sends null to clear them", async () => {
    const fake = new FakeDaemon();
    const wire = { ...WIRE, orchestrator_rules: "Always delegate." };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", { ...WIRE, orchestrator_rules: null });
    const source = await settingsOf(fake);
    expect(await source.get()).toMatchObject({ status: "ok", data: { orchestratorRules: "Always delegate." } });
    await source.setGroups({ orchestratorRules: null });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String),
      orchestrator_rules: null,
    });
  });

  it("maps_the_retention_period_both_ways_and_sends_the_whole_group", async () => {
    const fake = new FakeDaemon();
    const retention = {
      transcript_days: 30, activity_days: 14, decision_log_days: null, session_handoffs_keep: 5, brief_versions_keep: 10,
      finished_task_days: 90, idle_deps_days: 7, idle_worktree_days: 30, database_cap_mb: null, max_live_sessions: 4, session_idle_minutes: 30,
    };
    fake.stub("settings.get", { ...WIRE, retention });
    fake.stub("settings.set", { ...WIRE, retention });
    const source = await settingsOf(fake);
    const mapped = {
      transcriptDays: 30, activityDays: 14, decisionLogDays: null, sessionHandoffsKeep: 5, briefVersionsKeep: 10,
      finishedTaskDays: 90, idleDepsDays: 7, idleWorktreeDays: 30, databaseCapMb: null, maxLiveSessions: 4, sessionIdleMinutes: 30,
    };
    expect(await source.get()).toMatchObject({ status: "ok", data: { retention: mapped } });
    await source.setGroups({ retention: mapped });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({ idempotency_key: expect.any(String), retention });
  });

  it("settings_live_maps_the_wire_to_limits_readings_and_a_hold_and_defaults_the_feed_to_the_sampler", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", WIRE);
    const result = await (await settingsOf(fake)).get();
    expect(result).toMatchObject({ status: "ok", provenance: { kind: "daemon", id: "D17", methods: ["settings.get", "settings.set", "settings.workClasses.get", "settings.workClasses.set"] } });
    expect(result.status === "ok" && result.data).toEqual({
      limits: { cpu: 80, memory: 85, disk: 100 },
      gate: {
        state: "closed",
        hold: { meter: "cpu", meanPercent: 91, limitPercent: 80, reopenPercent: 70 },
        readings: {
          cpu: { state: "mean", meanPercent: 91 },
          memory: { state: "unknown", reason: "warming_up" },
          disk: { state: "off" },
        },
      },
      feed: "sampler",
    });
  });

  it("settings_live_reads_a_meter_the_daemon_did_not_list_as_unknown_never_as_zero", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", { ...WIRE, gate: { state: "open", hold: null, meters: [{ meter: "cpu", state: "mean", mean_percent: 10 }] }, feed: "disabled_by_environment" });
    const result = await (await settingsOf(fake)).get();
    expect(result.status === "ok" && result.data.gate).toMatchObject({
      hold: null,
      readings: { memory: { state: "unknown", reason: "unavailable" }, disk: { state: "unknown", reason: "unavailable" } },
    });
    expect(result.status === "ok" && result.data.feed).toBe("disabled_by_environment");
  });

  it("settings_live_reads_a_daemon_without_the_settings_capability_as_unsupported_and_sends_nothing", async () => {
    const fake = new FakeDaemon();
    fake.capabilitiesOverride = ALL_CAPABILITIES.filter((capability) => capability !== "settings");
    const result = await (await settingsOf(fake)).get();
    expect(result).toMatchObject({ status: "unsupported", provenance: { kind: "daemon", id: "D17" } });
    expect(fake.callsTo("settings.get")).toEqual([]);
  });

  it("settings_live_reads_a_lost_connection_as_unavailable_and_a_failed_call_as_unavailable", async () => {
    const down = await (await settingsOf(new FakeDaemon(), false)).get();
    expect(down).toMatchObject({ status: "unavailable", provenance: { kind: "daemon", id: "D17" } });
    const fake = new FakeDaemon();
    fake.failNext("settings.get", { code: -32603, message: "store busy" });
    expect(await (await settingsOf(fake)).get()).toMatchObject({ status: "unavailable" });
  });

  it("settings_live_save_sends_only_the_given_limits_and_returns_the_snapshot_the_daemon_answers_with", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.set", WIRE);
    const receipt = await (await settingsOf(fake)).set({ cpu: 85, memory: 90 });
    expect(receipt).toMatchObject({ simulated: false, provenance: { kind: "daemon", id: "D17" }, snapshot: { limits: { cpu: 80, memory: 85, disk: 100 } } });
    expect(fake.callsTo("settings.set")).toEqual([
      { method: "settings.set", params: { idempotency_key: expect.any(String), load: { cpu_percent: 85, memory_percent: 90 } } },
    ]);
  });

  it("settings_live_save_rejects_when_the_daemon_refuses_it_and_mints_a_new_key_for_the_next_try", async () => {
    const fake = new FakeDaemon();
    fake.failNext("settings.set", { code: -32012, message: "approver required" });
    fake.stub("settings.set", WIRE);
    const settings = await settingsOf(fake);
    await expect(settings.set({ cpu: 85 })).rejects.toMatchObject({ kind: "forbidden" });
    await settings.set({ cpu: 85 });
    const keys = fake.callsTo("settings.set").map((call) => (call.params as { idempotency_key: string }).idempotency_key);
    expect(keys).toHaveLength(2);
    expect(keys[0]).not.toBe(keys[1]);
  });

  it("maps_the_permission_worker_and_pull_request_settings_both_ways_and_sends_each_changed_group_whole", async () => {
    const fake = new FakeDaemon();
    const wire = {
      ...WIRE,
      unattended_pr_tasks: true,
      unattended_full_permission: false,
      default_task_permission: "restricted",
      worker_limits: { max_concurrent_workers: 4, max_workers_per_project: 2 },
      auto_create_pull_requests: true,
      work_paused: true,
    };
    fake.stub("settings.get", wire);
    fake.stub("settings.set", wire);
    const source = await settingsOf(fake);
    expect(await source.get()).toMatchObject({
      status: "ok",
      data: {
        unattendedPrTasks: true,
        unattendedFullPermission: false,
        defaultTaskPermission: "restricted",
        workerLimits: { maxConcurrentWorkers: 4, maxWorkersPerProject: 2 },
        autoCreatePullRequests: true,
        workPaused: true,
      },
    });
    await source.setGroups({
      unattendedFullPermission: true,
      defaultTaskPermission: "full",
      workerLimits: { maxConcurrentWorkers: 6, maxWorkersPerProject: 3 },
      autoCreatePullRequests: false,
      workPaused: false,
    });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String),
      unattended_full_permission: true,
      default_task_permission: "full",
      worker_limits: { max_concurrent_workers: 6, max_workers_per_project: 3 },
      auto_create_pull_requests: false,
      work_paused: false,
    });
  });

  it("maps_the_global_check_intervals_both_ways_and_sends_them_inside_the_supervision_group", async () => {
    const fake = new FakeDaemon();
    const supervision = { base_interval_secs: 600, min_interval_secs: 60, attempt_wall_minutes: 120, open_work_check_minutes: 20, idle_check_minutes: 90 };
    fake.stub("settings.get", { ...WIRE, supervision });
    fake.stub("settings.set", { ...WIRE, supervision });
    const source = await settingsOf(fake);
    expect(await source.get()).toMatchObject({ status: "ok", data: { supervision: { openWorkCheckMinutes: 20, idleCheckMinutes: 90 } } });
    await source.setGroups({ supervision: { openWorkCheckMinutes: 20, idleCheckMinutes: 90 } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({
      idempotency_key: expect.any(String),
      supervision: { open_work_check_minutes: 20, idle_check_minutes: 90 },
    });
  });

  it("omits_the_global_check_intervals_when_an_older_daemon_omits_them", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", { ...WIRE, supervision: { base_interval_secs: 600, min_interval_secs: 60, attempt_wall_minutes: 120 } });
    const result = await (await settingsOf(fake)).get();
    expect(result).toMatchObject({ status: "ok", data: { supervision: { baseIntervalSecs: 600, minIntervalSecs: 60, attemptWallMinutes: 120 } } });
    if (result.status === "ok") {
      expect(result.data.supervision?.openWorkCheckMinutes).toBeUndefined();
      expect(result.data.supervision?.idleCheckMinutes).toBeUndefined();
    }
  });

  it("reads_an_older_daemon_without_low_battery_fields_and_sends_a_pause_as_work_paused_alone", async () => {
    const fake = new FakeDaemon();
    const older = { ...WIRE, work_paused: false };
    fake.stub("settings.get", older);
    fake.stub("settings.set", older);
    const source = await settingsOf(fake);
    const result = await source.get();
    expect(result).toMatchObject({ status: "ok", data: { workPaused: false } });
    if (result.status === "ok") {
      expect(result.data).not.toHaveProperty("lowBatteryThresholdPercent");
      expect(result.data).not.toHaveProperty("lowBattery");
    }
    await source.setGroups({ workPaused: true });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({ idempotency_key: expect.any(String), work_paused: true });
  });

  it("reads and updates cloud-first dispatch independently of overflow", async () => {
    const fake = new FakeDaemon();
    fake.stub("settings.get", { ...WIRE, cloud_first: false });
    fake.stub("settings.set", { ...WIRE, cloud_first: true });
    const source = await settingsOf(fake);
    expect(await source.get()).toMatchObject({ status: "ok", data: { cloudFirst: false } });
    expect(await source.setGroups({ cloudFirst: true })).toMatchObject({ snapshot: { cloudFirst: true } });
    expect(fake.callsTo("settings.set")[0]?.params).toEqual({ idempotency_key: expect.any(String), cloud_first: true });
  });
});
