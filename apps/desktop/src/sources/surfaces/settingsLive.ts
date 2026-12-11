/**
 * Live D17 adapter (DPES-1105): `settings.get` and `settings.set`, the machine load limits and the
 * gate they feed.
 *
 * Rules (shared with `derived.ts`, which wires this in):
 * - Never imports fixtures. A failed read is `unavailable`, or `unsupported` when the daemon has no
 *   `settings` capability; it is never answered with fixture data.
 * - A meter the gate cannot read is unknown, never zero.
 * - `settings.set` is a user-only method: the daemon refuses it unless this session proved the approver
 *   secret. The call carries an idempotency key that is reused only while the previous outcome is unknown.
 */
import type { ConnectionManager } from "../../daemon/connection";
import { asDaemonError } from "../../daemon/errors";
import type { IdempotencyTracker } from "../../daemon/idempotency";
import type {
  AgentChoiceWire,
  DispatchDefaultsWire,
  LoadLimitsWire,
  LoadMeterWire,
  RoleChoiceWire,
  SettingsPatchWire,
  SettingsWire,
  CloudDefaultsPatchWire,
  CloudOverflowPatchWire,
  WorkClassesWire,
  WorkClassInput,
} from "../../daemon/types";
import { liveRead } from "./liveSupport";
import { mapRetention, retentionWireOf } from "./storage";
import type {
  AgentChoice,
  DispatchDefaults,
  DispatchDefaultsPatch,
  GroupsPatch,
  LoadLimits,
  LoadReading,
  Provenance,
  RoleChoices,
  SettingsSource,
  SettingsSnapshot,
  WorkClass,
  WorkClassesReceipt,
  WorkClassesSnapshot,
} from "./types";

export const SETTINGS_METHODS = ["settings.get", "settings.set", "settings.workClasses.get", "settings.workClasses.set"] as const;

function readingOf(wire: LoadMeterWire | undefined): LoadReading {
  if (wire?.state === "mean") return { state: "mean", meanPercent: wire.mean_percent };
  if (wire?.state === "off") return { state: "off" };
  // A meter the daemon did not list, or could not read, is unknown.
  return { state: "unknown", reason: wire?.state === "unknown" && wire.reason === "warming_up" ? "warming_up" : "unavailable" };
}

function choiceOf(wire: AgentChoiceWire | null | undefined): AgentChoice | null {
  return wire ? { agent: wire.agent, selection: wire.selection ?? {} } : null;
}

/** An older daemon sends no role keys, so an absent role reads as no primary and no backup. */
function rolesOf(wire: RoleChoiceWire | undefined): RoleChoices {
  return { primary: choiceOf(wire?.primary), backup: choiceOf(wire?.backup) };
}

function dispatchDefaultsOf(wire: DispatchDefaultsWire): DispatchDefaults {
  return {
    defaultAgent: wire.default_agent,
    providers: wire.providers,
    implementationBackup: choiceOf(wire.implementation_backup),
    scout: rolesOf(wire.scout),
    subOrchestrator: rolesOf(wire.sub_orchestrator),
  };
}

export function mapSettings(wire: SettingsWire): SettingsSnapshot {
  const meters = new Map(wire.gate.meters.map((meter) => [meter.meter, meter]));
  const { hold } = wire.gate;
  return {
    limits: { cpu: wire.load.cpu_percent, memory: wire.load.memory_percent, disk: wire.load.disk_percent },
    gate: {
      state: wire.gate.state,
      hold: hold
        ? { meter: hold.meter, meanPercent: hold.mean_percent, limitPercent: hold.limit_percent, reopenPercent: hold.reopen_percent }
        : null,
      readings: { cpu: readingOf(meters.get("cpu")), memory: readingOf(meters.get("memory")), disk: readingOf(meters.get("disk")) },
    },
    feed: wire.feed ?? "sampler",
    // An older daemon sends neither group; the page then says it cannot change them.
    ...(wire.supervision
      ? {
          supervision: {
            baseIntervalSecs: wire.supervision.base_interval_secs,
            minIntervalSecs: wire.supervision.min_interval_secs,
            attemptWallMinutes: wire.supervision.attempt_wall_minutes,
            ...(wire.supervision.open_work_check_minutes === undefined
              ? {}
              : { openWorkCheckMinutes: wire.supervision.open_work_check_minutes }),
            ...(wire.supervision.idle_check_minutes === undefined
              ? {}
              : { idleCheckMinutes: wire.supervision.idle_check_minutes }),
          },
        }
      : {}),
    ...(wire.wake_limits
      ? {
          wakeLimits: {
            hourlyCap: wire.wake_limits.hourly_cap,
            dailyCap: wire.wake_limits.daily_cap,
            dailyTokenBudget: wire.wake_limits.daily_token_budget,
          },
        }
      : {}),
    ...(wire.chat_pr_delivery === undefined ? {} : { chatPrDelivery: wire.chat_pr_delivery }),
    ...(wire.autonomous_actions === undefined ? {} : { autonomousActions: wire.autonomous_actions }),
    ...(wire.mcp === undefined ? {} : { mcpEnabled: wire.mcp.enabled }),
    ...(wire.home_directory === undefined ? {} : { homeDirectory: wire.home_directory }),
    ...(wire.dispatch_defaults === undefined ? {} : { dispatchDefaults: dispatchDefaultsOf(wire.dispatch_defaults) }),
    ...(wire.orchestrator_rules === undefined ? {} : { orchestratorRules: wire.orchestrator_rules }),
    ...(wire.retention === undefined ? {} : { retention: mapRetention(wire.retention) }),
    ...(wire.question_stance === undefined ? {} : { questionStance: wire.question_stance }),
    ...(wire.unattended_pr_tasks === undefined ? {} : { unattendedPrTasks: wire.unattended_pr_tasks }),
    ...(wire.unattended_full_permission === undefined ? {} : { unattendedFullPermission: wire.unattended_full_permission }),
    ...(wire.default_task_permission === undefined ? {} : { defaultTaskPermission: wire.default_task_permission }),
    ...(wire.worker_limits === undefined
      ? {}
      : {
          workerLimits: {
            maxConcurrentWorkers: wire.worker_limits.max_concurrent_workers,
            maxWorkersPerProject: wire.worker_limits.max_workers_per_project,
          },
        }),
    ...(wire.auto_create_pull_requests === undefined ? {} : { autoCreatePullRequests: wire.auto_create_pull_requests }),
    ...(wire.work_paused === undefined ? {} : { workPaused: wire.work_paused }),
    ...(wire.cloud_first === undefined ? {} : { cloudFirst: wire.cloud_first }),
    ...(wire.low_battery_threshold_percent === undefined ? {} : { lowBatteryThresholdPercent: wire.low_battery_threshold_percent }),
    ...(wire.low_battery === undefined
      ? {}
      : {
          lowBattery: {
            supported: wire.low_battery.supported,
            paused: wire.low_battery.paused,
            percent: wire.low_battery.percent,
            onAcPower: wire.low_battery.on_ac_power,
          },
        }),
    ...(wire.cloud_overflow === undefined
      ? {}
      : {
          cloudOverflow: {
            enabled: wire.cloud_overflow.enabled,
            afterSeconds: wire.cloud_overflow.after_seconds,
            agent: wire.cloud_overflow.agent ?? null,
            model: wire.cloud_overflow.model ?? null,
            thinking: wire.cloud_overflow.thinking ?? null,
          },
        }),
    ...(wire.cloud_defaults === undefined
      ? {}
      : {
          cloudDefaults: {
            harness: wire.cloud_defaults.harness,
            model: wire.cloud_defaults.model,
            effort: wire.cloud_defaults.effort,
            defaultModel: wire.cloud_defaults.default_model,
            defaultEffort: wire.cloud_defaults.default_effort,
            models: wire.cloud_defaults.models,
            efforts: wire.cloud_defaults.efforts,
          },
        }),
  };
}

function choiceWireOf(choice: AgentChoice | null): AgentChoiceWire | null {
  return choice === null ? null : { agent: choice.agent, selection: choice.selection };
}

function roleWireOf(roles: RoleChoices): RoleChoiceWire {
  return { primary: choiceWireOf(roles.primary), backup: choiceWireOf(roles.backup) };
}

const roleSet = (roles: RoleChoices) => roles.primary !== null || roles.backup !== null;

/**
 * An older daemon refuses keys it does not know, so a role key goes out only when the typed or last-read value uses it.
 * A backup cleared since the last read goes out as null so the daemon forgets it.
 */
function dispatchDefaultsWireOf({ value, lastRead }: DispatchDefaultsPatch): DispatchDefaultsWire {
  return {
    default_agent: value.defaultAgent,
    providers: value.providers,
    ...(value.implementationBackup !== null || lastRead.implementationBackup !== null
      ? { implementation_backup: choiceWireOf(value.implementationBackup) }
      : {}),
    ...(roleSet(value.scout) || roleSet(lastRead.scout) ? { scout: roleWireOf(value.scout) } : {}),
    ...(roleSet(value.subOrchestrator) || roleSet(lastRead.subOrchestrator)
      ? { sub_orchestrator: roleWireOf(value.subOrchestrator) }
      : {}),
  };
}

function patchOf(patch: Partial<LoadLimits>): Partial<LoadLimitsWire> {
  return {
    ...(patch.cpu === undefined ? {} : { cpu_percent: patch.cpu }),
    ...(patch.memory === undefined ? {} : { memory_percent: patch.memory }),
    ...(patch.disk === undefined ? {} : { disk_percent: patch.disk }),
  };
}

/** Only the fields present are sent, and a group with no field is left out: the daemon refuses an empty group. */
export function groupsPatchOf(
  patch: GroupsPatch,
): Pick<SettingsPatchWire, "supervision" | "wake_limits" | "chat_pr_delivery" | "autonomous_actions" | "mcp" | "home_directory" | "dispatch_defaults" | "orchestrator_rules" | "retention" | "unattended_pr_tasks" | "unattended_full_permission" | "default_task_permission" | "worker_limits" | "auto_create_pull_requests" | "work_paused" | "question_stance" | "low_battery_threshold_percent" | "cloud_overflow" | "cloud_defaults" | "cloud_first"> {
  const { supervision: s, wakeLimits: w } = patch;
  const supervision = {
    ...(s?.baseIntervalSecs === undefined ? {} : { base_interval_secs: s.baseIntervalSecs }),
    ...(s?.minIntervalSecs === undefined ? {} : { min_interval_secs: s.minIntervalSecs }),
    ...(s?.attemptWallMinutes === undefined ? {} : { attempt_wall_minutes: s.attemptWallMinutes }),
    ...(s?.openWorkCheckMinutes === undefined ? {} : { open_work_check_minutes: s.openWorkCheckMinutes }),
    ...(s?.idleCheckMinutes === undefined ? {} : { idle_check_minutes: s.idleCheckMinutes }),
  };
  // `null` is kept: it clears a cap. `undefined` is dropped: it leaves the cap alone.
  const wake_limits = {
    ...(w?.hourlyCap === undefined ? {} : { hourly_cap: w.hourlyCap }),
    ...(w?.dailyCap === undefined ? {} : { daily_cap: w.dailyCap }),
    ...(w?.dailyTokenBudget === undefined ? {} : { daily_token_budget: w.dailyTokenBudget }),
  };
  // Only the fields present are sent: the daemon refuses an empty cloud_overflow group.
  const overflow = patch.cloudOverflow;
  const cloudOverflowWire: CloudOverflowPatchWire = {
    ...(overflow?.enabled === undefined ? {} : { enabled: overflow.enabled }),
    ...(overflow?.afterSeconds === undefined ? {} : { after_seconds: overflow.afterSeconds }),
  };
  const cloudDefaults = patch.cloudDefaults;
  const cloudDefaultsWire: CloudDefaultsPatchWire = {
    ...(cloudDefaults?.model === undefined ? {} : { model: cloudDefaults.model }),
    ...(cloudDefaults?.effort === undefined ? {} : { effort: cloudDefaults.effort }),
  };
  return {
    ...(Object.keys(supervision).length === 0 ? {} : { supervision }),
    ...(Object.keys(wake_limits).length === 0 ? {} : { wake_limits }),
    ...(patch.chatPrDelivery === undefined ? {} : { chat_pr_delivery: patch.chatPrDelivery }),
    ...(patch.autonomousActions === undefined ? {} : { autonomous_actions: patch.autonomousActions }),
    ...(patch.mcpEnabled === undefined ? {} : { mcp: { enabled: patch.mcpEnabled } }),
    // `null` is kept: it clears the folder.
    ...(patch.homeDirectory === undefined ? {} : { home_directory: patch.homeDirectory }),
    ...(patch.dispatchDefaults === undefined ? {} : { dispatch_defaults: dispatchDefaultsWireOf(patch.dispatchDefaults) }),
    // `null` is kept: it clears the rules.
    ...(patch.orchestratorRules === undefined ? {} : { orchestrator_rules: patch.orchestratorRules }),
    ...(patch.retention === undefined ? {} : { retention: retentionWireOf(patch.retention) }),
    ...(patch.questionStance === undefined ? {} : { question_stance: patch.questionStance }),
    ...(patch.unattendedPrTasks === undefined ? {} : { unattended_pr_tasks: patch.unattendedPrTasks }),
    ...(patch.unattendedFullPermission === undefined ? {} : { unattended_full_permission: patch.unattendedFullPermission }),
    ...(patch.defaultTaskPermission === undefined ? {} : { default_task_permission: patch.defaultTaskPermission }),
    ...(patch.workerLimits === undefined
      ? {}
      : {
          worker_limits: {
            max_concurrent_workers: patch.workerLimits.maxConcurrentWorkers,
            max_workers_per_project: patch.workerLimits.maxWorkersPerProject,
          },
        }),
    ...(patch.autoCreatePullRequests === undefined ? {} : { auto_create_pull_requests: patch.autoCreatePullRequests }),
    ...(patch.workPaused === undefined ? {} : { work_paused: patch.workPaused }),
    ...(patch.cloudFirst === undefined ? {} : { cloud_first: patch.cloudFirst }),
    ...(patch.lowBatteryThresholdPercent === undefined ? {} : { low_battery_threshold_percent: patch.lowBatteryThresholdPercent }),
    ...(Object.keys(cloudOverflowWire).length === 0 ? {} : { cloud_overflow: cloudOverflowWire }),
    ...(Object.keys(cloudDefaultsWire).length === 0 ? {} : { cloud_defaults: cloudDefaultsWire }),
  };
}

function mapWorkClasses(wire: WorkClassesWire): WorkClassesSnapshot {
  return {
    state: wire.state,
    classes: wire.classes.map((item) => ({ name: item.name, agent: item.agent, model: item.model, effort: item.effort })),
    maxClasses: wire.max_classes,
  };
}

/** The daemon's optional fields are left out when unset, never sent as null. */
function classInputOf(item: WorkClass): WorkClassInput {
  return {
    name: item.name,
    ...(item.agent === null ? {} : { agent: item.agent }),
    ...(item.model === null ? {} : { model: item.model }),
    ...(item.effort === null ? {} : { effort: item.effort }),
  };
}

export function createLiveSettings(
  connection: ConnectionManager,
  provenance: Provenance,
  keys: IdempotencyTracker,
  now: () => number,
): SettingsSource {
  return {
    provenance,
    get: () => liveRead(provenance, now, async () => mapSettings(await connection.api().settingsGet())),
    async set(patch) {
      const scope = "settings:set";
      const key = keys.keyFor(scope, JSON.stringify(patch));
      try {
        const wire = await connection.api().settingsSet(patchOf(patch), key);
        keys.settle(scope, null);
        return { simulated: false, provenance, snapshot: mapSettings(wire) };
      } catch (error) {
        keys.settle(scope, asDaemonError(error));
        throw error;
      }
    },
    async setGroups(patch) {
      const scope = "settings:set-groups";
      const key = keys.keyFor(scope, JSON.stringify(patch));
      try {
        const wire = await connection.api().settingsSetGroups(groupsPatchOf(patch), key);
        keys.settle(scope, null);
        return { simulated: false, provenance, snapshot: mapSettings(wire) };
      } catch (error) {
        keys.settle(scope, asDaemonError(error));
        throw error;
      }
    },
    workClasses: () => liveRead(provenance, now, async () => mapWorkClasses(await connection.api().settingsWorkClassesGet())),
    async setWorkClasses(classes): Promise<WorkClassesReceipt> {
      // The daemon refuses the whole set when one class is bad, and writes nothing.
      const wire = await connection.api().settingsWorkClassesSet(classes.map(classInputOf));
      if (wire.saved) return { kind: "saved", snapshot: mapWorkClasses(wire) };
      const { class: name, field, reason, detail } = wire.error;
      return { kind: "refused", refusal: { class: name, field, reason, detail } };
    },
  };
}
