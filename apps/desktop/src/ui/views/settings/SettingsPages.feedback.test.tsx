import { cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { DecisionNotificationSettings, DecisionNotificationSnapshot, DecisionNotificationsClient } from "../../../native/decisionNotifications";
import { DaemonError } from "../../../daemon/errors";
import type { SurfaceSources } from "../../../sources/surfaces/types";
import { createFixtureSurfaces } from "../../../sources/surfaces/fixtures";
import { renderSettingsPage } from "../../../test/settingsPage";
import { createServices } from "../../createServices";
import { PAGES } from "./settingsPages";
import { SettingsPage, usePageSave } from "./pageSave";
import type { Outcome } from "../../action";

afterEach(cleanup);

/**
 * The guard for "every action button gives feedback" (DPES-1170, docs/contributing.md). Each row is a button on a
 * Settings page that does something when clicked. After a click with a succeeding client a status text must appear;
 * with a failing client an alert must. A button a page gains later and this table does not list fails the coverage
 * test, so it cannot ship silent.
 */
const snapshot = (overrides: Partial<DecisionNotificationSnapshot> = {}): DecisionNotificationSnapshot => ({
  enabled: true,
  reminder_interval_minutes: 240,
  permission: "granted",
  pending_count: 2,
  error: null,
  onboarding: false,
  ...overrides,
});

function stub(fail: boolean): DecisionNotificationsClient {
  const answer = async () => {
    if (fail) throw new Error("Unable to save notification settings.");
    return snapshot();
  };
  // A save answers with the state it saved, as the host does: a turn-on or turn-off is reflected, and an interval save
  // (no enable value) keeps the state it had.
  const saved = async (settings: DecisionNotificationSettings) => {
    if (fail) throw new Error("Unable to save notification settings.");
    return snapshot({
      enabled: settings.enabled ?? true,
      ...(settings.reminder_interval_minutes !== undefined ? { reminder_interval_minutes: settings.reminder_interval_minutes } : {}),
    });
  };
  return { get: vi.fn(async () => snapshot()), set: vi.fn(saved), notice: vi.fn(answer), listen: vi.fn(async () => () => undefined) };
}

const services = (notifications: DecisionNotificationsClient) => createServices({ surfaces: createFixtureSurfaces(), notifications });

/** page, button name, what to do first (the interval save needs a changed value to reach the host), the success text. */
const BUTTONS = [
  { page: "notifications", button: "Save reminder interval", prepare: { label: "Reminder interval", value: "120" }, saved: "Saved. Reminders repeat every 2 hours." },
  { page: "notifications", button: "Disable notifications", saved: "Notifications disabled. Your reminder interval is kept." },
  { page: "notifications", button: "Acknowledge reminders", saved: "Reminders silenced for the decisions pending now." },
  { page: "notifications", button: "Defer reminders 60 minutes", saved: "Reminders deferred for 60 minutes." },
] as const;

/** Buttons that only navigate or change something visible at once; they need no feedback of their own. */
const NO_FEEDBACK_NEEDED: Record<string, string[]> = { notifications: [] };

async function openPage(page: string, fail: boolean) {
  const user = userEvent.setup();
  renderSettingsPage(services(stub(fail)), page);
  await screen.findByText(/Permission: granted/);
  return user;
}

describe("Settings buttons give feedback", () => {
  for (const row of BUTTONS) {
    it(`${row.page}: "${row.button}" says what happened when it works`, async () => {
      const user = await openPage(row.page, false);
      if ("prepare" in row) await user.selectOptions(screen.getByLabelText(row.prepare.label), row.prepare.value);
      await user.click(screen.getByRole("button", { name: row.button }));
      expect(await screen.findByText(row.saved)).toBeInTheDocument();
    });

    it(`${row.page}: "${row.button}" says why and offers Retry when it fails`, async () => {
      const user = await openPage(row.page, true);
      if ("prepare" in row) await user.selectOptions(screen.getByLabelText(row.prepare.label), row.prepare.value);
      await user.click(screen.getByRole("button", { name: row.button }));
      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent(/Unable to save notification (settings|history)\./);
      expect(within(alert).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });
  }

  it("lists every button on the Notifications page", async () => {
    await openPage("notifications", false);
    const page = screen.getByRole("heading", { level: 2, name: "Notifications" }).closest("section, div, main") ?? document.body;
    const known = new Set<string>([...BUTTONS.map((row) => row.button), ...NO_FEEDBACK_NEEDED.notifications]);
    const shown = within(page as HTMLElement)
      .getAllByRole("button")
      .map((button) => button.textContent?.trim() ?? "")
      .filter((name) => !PAGES.some((page) => page.label === name));
    expect(shown.filter((name) => !known.has(name))).toEqual([]);
  });
});

/** How a call answers in a row: it works, it fails, or it never answers, so the pending state can be seen. */
type Mode = "works" | "fails" | "holds";

function answer<T>(mode: Mode, works: () => Promise<T>): Promise<T> {
  if (mode === "fails") return Promise.reject(new DaemonError("grant-not-found", "Fixture rejected the call."));
  if (mode === "holds") return new Promise<T>(() => undefined);
  return works();
}

/** A first load that fails, so the page shows its Retry; the Retry then answers as `mode` says once `recover` runs. */
function firstLoadFails<T>(mode: Mode, works: () => Promise<T>) {
  let failing = true;
  return {
    read: () => (failing ? answer("fails", works) : answer(mode, works)),
    recover: () => {
      failing = false;
    },
  };
}

interface FeedbackRow {
  name: string;
  page: string;
  /** The control, by accessible name, as it reads before it is pressed. */
  control: string | RegExp;
  /** The section (by heading) that holds the control; a page-wide control has none. */
  section?: RegExp;
  /** The control sits in one list row, whose result must show in that row. */
  inRow?: boolean;
  /** The page's first load fails, so the control is a Retry that shows only after that failure. */
  loadFails?: boolean;
  /** Text the row or section shows while the call is held. */
  pending?: string;
  surfaces: (mode: Mode) => { surfaces: SurfaceSources; notifications?: DecisionNotificationsClient; recover: () => void };
  works: (scope: HTMLElement) => Promise<void>;
  failure: RegExp;
}

const FEEDBACK_ROWS: FeedbackRow[] = [
  {
    name: "notifications: Retry when the status load failed",
    page: "notifications",
    section: /^Decision notifications/,
    control: "Retry",
    loadFails: true,
    surfaces: (mode) => {
      const read = firstLoadFails(mode, async () => snapshot());
      return { surfaces: createFixtureSurfaces(), notifications: { ...stub(false), get: vi.fn(read.read) }, recover: read.recover };
    },
    works: async () => {
      expect(await screen.findByText(/Permission: granted/)).toBeInTheDocument();
    },
    failure: /Notification state could not be loaded\./,
  },
  {
    name: "agents: Retry when the work classes did not load",
    page: "agents",
    section: /^Work classes/,
    control: "Retry",
    loadFails: true,
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      const read = firstLoadFails(mode, () => base.settings.workClasses());
      return { surfaces: { ...base, settings: { ...base.settings, workClasses: read.read } }, recover: read.recover };
    },
    works: async (scope) => {
      await waitFor(() => expect(within(scope).queryByRole("alert")).not.toBeInTheDocument());
    },
    failure: /The work classes could not be read/,
  },
  {
    name: "limits: Retry when the machine load limits did not load",
    page: "limits",
    section: /^Machine load limits/,
    control: "Retry",
    loadFails: true,
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      const read = firstLoadFails(mode, () => base.settings.get());
      return { surfaces: { ...base, settings: { ...base.settings, get: read.read } }, recover: read.recover };
    },
    works: async (scope) => {
      await waitFor(() => expect(within(scope).queryByRole("alert")).not.toBeInTheDocument());
    },
    failure: /The retry did not work either\./,
  },
  {
    name: "storage: Refresh figures measures again and says when it cannot",
    page: "storage",
    control: "Refresh figures",
    pending: "Measuring storage.",
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      return {
        surfaces: { ...base, storage: { ...base.storage, refresh: () => answer(mode, () => base.storage.refresh()) } },
        recover: () => undefined,
      };
    },
    works: async (scope) => {
      await waitFor(() => expect(within(scope).getByRole("button", { name: "Refresh figures" })).not.toHaveAttribute("aria-busy"));
      expect(within(scope).getByRole("list", { name: "Use by record kind" })).toBeInTheDocument();
    },
    failure: /Storage use could not be read\./,
  },
  {
    name: "permissions: Revoke CLI permission",
    page: "permissions",
    control: "Revoke CLI permission: gh (All repositories)",
    inRow: true,
    pending: "Revoking…",
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      return {
        surfaces: { ...base, cliPermissions: { ...base.cliPermissions, revoke: (id: string) => answer(mode, () => base.cliPermissions.revoke(id)) } },
        recover: () => undefined,
      };
    },
    works: async (scope) => {
      await waitFor(() => expect(scope).toHaveTextContent("Revoked gh."));
    },
    failure: /no longer exists/,
  },
  {
    name: "permissions: Revoke standing approval",
    page: "permissions",
    control: /Revoke standing approval/,
    inRow: true,
    pending: "Revoking…",
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      return {
        surfaces: { ...base, grants: { ...base.grants, revoke: (id: string) => answer(mode, () => base.grants.revoke(id)) } },
        recover: () => undefined,
      };
    },
    works: async (scope) => {
      await waitFor(() => expect(scope).toHaveTextContent("Standing approval revoked."));
    },
    failure: /no longer exists/,
  },
  {
    name: "permissions: Delete an ended standing approval",
    page: "permissions",
    control: /Delete standing approval/,
    inRow: true,
    pending: "Deleting…",
    surfaces: (mode) => {
      const base = createFixtureSurfaces();
      const endedList = async () => {
        const listed = await base.grants.list();
        if (listed.status !== "ok") return listed;
        return { ...listed, data: { ...listed.data, grants: listed.data.grants.map((grant) => ({ ...grant, status: "expired" as const })) } };
      };
      return {
        surfaces: { ...base, grants: { ...base.grants, list: endedList, delete: (id: string) => answer(mode, () => base.grants.delete(id)) } },
        recover: () => undefined,
      };
    },
    works: async (scope) => {
      await waitFor(() => expect(scope).toHaveTextContent("Standing approval deleted."));
    },
    failure: /no longer exists/,
  },
];

async function renderRow(row: FeedbackRow, mode: Mode) {
  const user = userEvent.setup();
  const made = row.surfaces(mode);
  renderSettingsPage(createServices({ surfaces: made.surfaces, notifications: made.notifications ?? stub(false) }), row.page);
  const scope = row.section === undefined ? document.body : (await screen.findByRole("heading", { name: row.section })).closest("section")!;
  const control = await within(scope).findByRole("button", { name: row.control });
  made.recover();
  return { user, control, scope: row.inRow ? control.closest("li")! : scope };
}

describe("Settings controls changed by DPES-1170 slice S2 give feedback", () => {
  for (const row of FEEDBACK_ROWS) {
    it(`${row.name}: shows pending while the call is held`, async () => {
      const { user, control, scope } = await renderRow(row, "holds");
      await user.click(control);
      expect(control).toHaveAttribute("aria-busy", "true");
      if (row.pending !== undefined) await waitFor(() => expect(scope).toHaveTextContent(row.pending!));
    });

    it(`${row.name}: says what happened when it works`, async () => {
      const { user, control, scope } = await renderRow(row, "works");
      await user.click(control);
      await row.works(scope);
    });

    it(`${row.name}: says why and offers Retry when it fails`, async () => {
      const { user, control, scope } = await renderRow(row, "fails");
      await user.click(control);
      await waitFor(() => expect(control).not.toHaveAttribute("aria-busy", "true"));
      await waitFor(() => expect(within(scope).getByRole("alert")).toHaveTextContent(row.failure));
      expect(within(scope).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    });
  }
});

function SaveSection({ run }: { run: () => Promise<Outcome> }) {
  usePageSave(null, run);
  return null;
}

describe("Save changes", () => {
  it("shows a section that throws as its own alert, and still saves the sections after it", async () => {
    const user = userEvent.setup();
    const later = vi.fn(async (): Promise<Outcome> => ({ kind: "saved", text: "Saved. The later section kept its values." }));
    render(
      <SettingsPage>
        <SaveSection
          run={async () => {
            throw new DaemonError("invalid-params", "bad values");
          }}
        />
        <SaveSection run={later} />
      </SettingsPage>,
    );
    await user.click(screen.getByRole("button", { name: "Save changes" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The daemon refused these values.");
    expect(screen.getByText("Saved. The later section kept its values.")).toBeInTheDocument();
    expect(later).toHaveBeenCalledTimes(1);
  });
});
