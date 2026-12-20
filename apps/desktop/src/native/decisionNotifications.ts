import { invoke } from "@tauri-apps/api/core";
import { listen as tauriListen } from "@tauri-apps/api/event";
import { insideTauri } from "./tauriConnector";

/** `unknown`: the system does not report this app's notification permission here, so none is claimed. */
export type NotificationPermission = "granted" | "denied" | "prompt" | "unavailable" | "unknown";

export interface DecisionNotificationSnapshot {
  enabled: boolean;
  reminder_interval_minutes: number | null;
  permission: NotificationPermission;
  pending_count: number | null;
  error: string | null;
  /** True while the first-run step that asks for notifications is still owed. A turn-on or turn-off answers it. */
  onboarding: boolean;
  /** Why reminders are paused right now, or absent/empty when they are not. */
  reminder_paused_reason?: string | null;
}

export interface DecisionNotificationSettings {
  /** null keeps the saved state, so an interval save cannot switch notifications on or off. */
  enabled: boolean | null;
  /** Absent keeps the saved interval, so a turn-on or turn-off cannot overwrite one saved meanwhile. */
  reminder_interval_minutes?: number | null;
  request_permission: boolean;
  /** Answers the first-run question. With `enabled: null` the host keeps its saved on or off state, so this cannot overwrite a choice. */
  answer_first_run?: boolean;
}

/**
 * A LOCAL action on the current notice. It only silences or postpones this app's reminders; the
 * decisions stay pending. It never grants, decides, approves or rejects an approval.
 */
export type DecisionNoticeAction = { action: "acknowledge" } | { action: "defer"; minutes: number };

export interface DecisionNotificationsClient {
  get(): Promise<DecisionNotificationSnapshot>;
  set(settings: DecisionNotificationSettings): Promise<DecisionNotificationSnapshot>;
  notice(action: DecisionNoticeAction): Promise<DecisionNotificationSnapshot>;
  listen(
    onSnapshot: (snapshot: DecisionNotificationSnapshot) => void,
    onError: () => void,
  ): Promise<() => void>;
}

const EVENT_NAME = "decision-notifications-status";
const PREVIEW_SNAPSHOT: DecisionNotificationSnapshot = {
  enabled: false,
  reminder_interval_minutes: null,
  permission: "unavailable",
  pending_count: null,
  error: "Native notifications are unavailable in this preview.",
  onboarding: false,
  reminder_paused_reason: null,
};

function validInterval(value: unknown): value is number | null {
  return value === null || (typeof value === "number" && Number.isInteger(value) && value >= 5 && value <= 1440);
}

function validSettings(value: unknown): value is DecisionNotificationSettings {
  return (
    typeof value === "object" &&
    value !== null &&
    "enabled" in value &&
    (value.enabled === null || typeof value.enabled === "boolean") &&
    (!("reminder_interval_minutes" in value) || validInterval(value.reminder_interval_minutes)) &&
    "request_permission" in value &&
    typeof value.request_permission === "boolean" &&
    (!("answer_first_run" in value) || typeof value.answer_first_run === "boolean")
  );
}

function validNotice(value: unknown): value is DecisionNoticeAction {
  if (typeof value !== "object" || value === null || !("action" in value)) return false;
  if (value.action === "acknowledge") return Object.keys(value).length === 1;
  return (
    value.action === "defer" &&
    Object.keys(value).length === 2 &&
    "minutes" in value &&
    typeof value.minutes === "number" &&
    validInterval(value.minutes)
  );
}

function parseSnapshot(value: unknown): DecisionNotificationSnapshot {
  if (
    typeof value !== "object" ||
    value === null ||
    !("enabled" in value) ||
    typeof value.enabled !== "boolean" ||
    !("reminder_interval_minutes" in value) ||
    !validInterval(value.reminder_interval_minutes) ||
    !("permission" in value) ||
    !["granted", "denied", "prompt", "unavailable", "unknown"].includes(String(value.permission)) ||
    !("pending_count" in value) ||
    !(value.pending_count === null || (typeof value.pending_count === "number" && Number.isInteger(value.pending_count) && value.pending_count >= 0)) ||
    !("error" in value) ||
    !(value.error === null || (typeof value.error === "string" && value.error.length <= 240)) ||
    !("onboarding" in value) ||
    typeof value.onboarding !== "boolean"
  ) {
    throw new Error("Native notifications returned invalid status.");
  }
  const permission = value.permission;
  if (permission !== "granted" && permission !== "denied" && permission !== "prompt" && permission !== "unavailable" && permission !== "unknown") {
    throw new Error("Native notifications returned invalid status.");
  }
  const reminderPausedReason =
    "reminder_paused_reason" in value ? value.reminder_paused_reason : undefined;
  if (
    reminderPausedReason !== undefined &&
    reminderPausedReason !== null &&
    typeof reminderPausedReason !== "string"
  ) {
    throw new Error("Native notifications returned invalid status.");
  }
  return {
    enabled: value.enabled,
    reminder_interval_minutes: value.reminder_interval_minutes,
    permission,
    pending_count: value.pending_count,
    error: value.error,
    onboarding: value.onboarding,
    reminder_paused_reason: reminderPausedReason ?? null,
  };
}

/** The host rejects with a plain sentence the person can act on; anything else (a parse failure) gets the fixed text. */
function reasonOf(error: unknown, fallback: string): string {
  return typeof error === "string" && error.length > 0 && error.length <= 240 ? error : fallback;
}

function isNativeHost(): boolean {
  return typeof window !== "undefined" && insideTauri(window);
}

export function createDecisionNotificationsClient(): DecisionNotificationsClient {
  // This page's turn-ons and turn-offs are ordered in one session that the host issues, and counted within it. The
  // host refuses a click of an older session, or an older count of this one, so a closed window cannot undo a newer one.
  let session: number | undefined;
  let sessionRequest: Promise<number> | undefined;
  let toggles = 0;
  // The host's session for this page. A failed request is not kept, so the next turn-on or turn-off asks again rather
  // than sending an unordered one.
  const sessionOf = async (): Promise<number> => {
    if (session !== undefined) return session;
    sessionRequest ??= invoke<unknown>("decision_notifications_session")
      .then((value) => {
        if (typeof value !== "number" || !Number.isSafeInteger(value)) throw new Error("Notification session is invalid.");
        session = value;
        return value;
      })
      .finally(() => {
        sessionRequest = undefined;
      });
    return sessionRequest;
  };
  return {
    async get() {
      if (!isNativeHost()) return PREVIEW_SNAPSHOT;
      try {
        return parseSnapshot(await invoke<unknown>("decision_notifications_get"));
      } catch {
        throw new Error("Notification state could not be loaded.");
      }
    },
    async set(settings) {
      if (!validSettings(settings)) throw new Error("Notification settings are invalid.");
      if (!isNativeHost()) return PREVIEW_SNAPSHOT;
      try {
        // A turn-on or turn-off is ordered when it is sent: this page's session and its count. Without a session it is
        // not sent at all. An interval save keeps the saved state and needs no order.
        const order = settings.enabled === null ? null : { session: await sessionOf(), sequence: ++toggles };
        const ordered = order === null ? settings : { ...settings, order };
        return parseSnapshot(await invoke<unknown>("decision_notifications_set", { settings: ordered }));
      } catch (error) {
        throw new Error(reasonOf(error, "Notification settings could not be saved."));
      }
    },
    async notice(action) {
      if (!validNotice(action)) throw new Error("Notification action is invalid.");
      if (!isNativeHost()) return PREVIEW_SNAPSHOT;
      try {
        const notice = { action: action.action, minutes: action.action === "defer" ? action.minutes : null };
        return parseSnapshot(await invoke<unknown>("decision_notifications_notice", { notice }));
      } catch (error) {
        throw new Error(reasonOf(error, "Notification action could not be applied."));
      }
    },
    async listen(onSnapshot, onError) {
      if (!isNativeHost()) return () => undefined;
      try {
        return await tauriListen<unknown>(EVENT_NAME, ({ payload }) => {
          try {
            onSnapshot(parseSnapshot(payload));
          } catch {
            onError();
          }
        });
      } catch {
        throw new Error("Notification status updates could not be subscribed.");
      }
    },
  };
}

export const decisionNotificationsClient = createDecisionNotificationsClient();
