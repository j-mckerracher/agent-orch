import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import {
  createDecisionNotificationsClient,
  type DecisionNoticeAction,
  type DecisionNotificationSettings,
  type DecisionNotificationSnapshot,
  type DecisionNotificationsClient,
  type NotificationPermission,
} from "../../../native/decisionNotifications";
import { NotificationsSection } from "./NotificationsSection";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

const snapshot = (overrides: Partial<DecisionNotificationSnapshot> = {}): DecisionNotificationSnapshot => ({
  enabled: false,
  reminder_interval_minutes: 240,
  permission: "prompt",
  pending_count: null,
  error: null,
  onboarding: false,
  reminder_paused_reason: null,
  ...overrides,
});

function clientFor(initial: DecisionNotificationSnapshot) {
  let current = initial;
  let listener: ((next: DecisionNotificationSnapshot) => void) | undefined;
  const sets: DecisionNotificationSettings[] = [];
  const notices: DecisionNoticeAction[] = [];
  const client: DecisionNotificationsClient = {
    get: vi.fn(async () => current),
    notice: vi.fn(async (action) => {
      notices.push(action);
      return current;
    }),
    set: vi.fn(async (settings) => {
      sets.push(settings);
      current = snapshot({
        ...current,
        // An interval save sends no enable value (null) and keeps the saved state, as the host does.
        enabled: settings.enabled ?? current.enabled,
        reminder_interval_minutes: settings.reminder_interval_minutes !== undefined ? settings.reminder_interval_minutes : current.reminder_interval_minutes,
        permission: settings.request_permission && current.permission === "prompt" ? "granted" : current.permission,
        error: current.permission === "denied" ? current.error : null,
      });
      listener?.(current);
      return current;
    }),
    listen: vi.fn(async (onSnapshot) => {
      listener = onSnapshot;
      return () => { listener = undefined; };
    }),
  };
  return { client, sets, notices, emit: (next: DecisionNotificationSnapshot) => listener?.(next) };
}

const PERMISSION_LABELS: ReadonlyArray<readonly [NotificationPermission, string]> = [
  ["granted", "granted"],
  ["denied", "denied"],
  ["prompt", "not asked yet"],
  ["unknown", "not reported by this computer"],
  ["unavailable", "unavailable"],
];

describe("notifications settings section", () => {
  it("requests permission only after explicit enable and shows actual permission and count", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 2 }));
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByText(/Permission: not asked yet/)).toHaveTextContent("Decisions needing attention: 2");
    expect(fake.client.set).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "Enable notifications" }));

    await waitFor(() => expect(fake.sets).toEqual([{ enabled: true, request_permission: true }]));
    expect(await screen.findByText(/Notifications: enabled · Permission: granted/)).toBeInTheDocument();
  });

  it("keeps Disable available after permission is denied while notifications are on", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "denied", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByRole("button", { name: "Retry permission" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disable notifications" }));

    await waitFor(() => expect(fake.sets).toEqual([{ enabled: false, request_permission: false }]));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Disable notifications" })).not.toBeInTheDocument();
  });

  it("explains a blocked permission once, next to Retry permission", async () => {
    render(<NotificationsSection client={clientFor(snapshot({ enabled: true, permission: "denied", pending_count: 1 })).client} />);

    expect(await screen.findByRole("button", { name: "Retry permission" })).toBeInTheDocument();
    expect(screen.getByText(/Notifications: enabled, but blocked by macOS/)).toBeInTheDocument();
    expect(screen.getByText(/No alerts or reminders appear while macOS blocks them/)).toBeInTheDocument();
    // The System Settings path is given once, in the explanation, and not repeated in an outcome.
    expect(screen.getAllByText(/System Settings/)).toHaveLength(1);
  });

  it("says no alert appears until macOS allows notifications, and offers Enable notifications to ask again", async () => {
    const fake = clientFor(snapshot({ enabled: true, permission: "prompt", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByText(/Notifications: enabled, but macOS has not allowed them yet/)).toBeInTheDocument();
    expect(screen.getByText("No alert appears until macOS allows notifications. Choose Enable notifications to ask macOS again.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Enable notifications" })).toBeInTheDocument();
    act(() => fake.emit(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    expect(screen.queryByText(/No alert appears until macOS allows notifications/)).not.toBeInTheDocument();
  });

  it("hides the prompt paragraph while the Enable request is pending", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "prompt", pending_count: 1 }));
    vi.mocked(fake.client.set).mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined));
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByText(/No alert appears until macOS allows notifications/)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    expect(screen.queryByText(/No alert appears until macOS allows notifications/)).not.toBeInTheDocument();
  });

  it.each(PERMISSION_LABELS)("labels a %s permission as %s", async (permission, label) => {
    render(<NotificationsSection client={clientFor(snapshot({ enabled: true, permission })).client} />);

    expect(await screen.findByText(new RegExp(`Permission: ${label}`))).toBeInTheDocument();
  });

  it("keeps Disable available while the permission query is unavailable and notifications are on", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "unavailable", error: "OS notifications are unavailable." }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Disable notifications" }));

    await waitFor(() => expect(fake.sets).toEqual([{ enabled: false, request_permission: false }]));
  });

  it("marks only the toggle that is running as busy", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "denied", pending_count: 1 }));
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Disabling…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disable notifications" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("button", { name: "Retry permission" })).toBeDisabled();

    await act(async () => answer?.(snapshot({ enabled: false, permission: "denied", pending_count: 1 })));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
  });

  it("keeps the Enable button mounted while its request is pending, even after a live granted update", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();

    act(() => fake.emit(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    expect(screen.getByRole("button", { name: "Enable notifications" })).toHaveAttribute("aria-busy", "true");

    await act(async () => answer?.(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
  });

  it("keeps the running Enable mounted and focused when permission becomes unavailable mid-request", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    render(<NotificationsSection client={fake.client} />);

    const enable = await screen.findByRole("button", { name: "Enable notifications" });
    await user.click(enable);
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();

    act(() => fake.emit(snapshot({ permission: "unavailable", pending_count: 1 })));
    expect(screen.getByRole("button", { name: "Enable notifications" })).toBe(enable);
    expect(enable).toHaveFocus();

    await act(async () => answer?.(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
  });

  it("keeps the running Disable mounted and focused when permission becomes unavailable mid-request", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    render(<NotificationsSection client={fake.client} />);

    const disable = await screen.findByRole("button", { name: "Disable notifications" });
    await user.click(disable);
    expect(await screen.findByText("Disabling…")).toBeInTheDocument();

    act(() => fake.emit(snapshot({ enabled: true, permission: "unavailable", pending_count: 1 })));
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBe(disable);
    expect(disable).toHaveFocus();

    await act(async () => answer?.(snapshot({ enabled: false, permission: "unavailable", pending_count: 1 })));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
  });

  it("moves focus to Disable when Enable completes, since the pressed Enable is replaced", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set).mockResolvedValueOnce(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));

    const disable = await screen.findByRole("button", { name: "Disable notifications" });
    await waitFor(() => expect(disable).toHaveFocus());
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
  });

  it("moves focus to Enable when Disable completes, since the pressed Disable is replaced", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    vi.mocked(fake.client.set).mockResolvedValueOnce(snapshot({ enabled: false, permission: "granted", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Disable notifications" }));

    const enable = await screen.findByRole("button", { name: "Enable notifications" });
    await waitFor(() => expect(enable).toHaveFocus());
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
  });

  it("keeps Disable and the interval controls usable while an Enable waits for the system prompt", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set).mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();

    // The backend publishes the saved setting before it waits for the system, so Disable is offered at once.
    act(() => fake.emit(snapshot({ enabled: true, permission: "prompt", pending_count: 1 })));
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBeEnabled();
    expect(screen.getByLabelText("Reminder interval")).toBeEnabled();
  });

  it("lets Disable end a waiting Enable, and Enable can then be retried", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let release: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            release = resolve;
          }),
      )
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "prompt", pending_count: 1 }))
      .mockResolvedValueOnce(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    act(() => fake.emit(snapshot({ enabled: true, permission: "prompt", pending_count: 1 })));

    await user.click(screen.getByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();

    // The backend ends the waiting request with the setting off, so its Enable returns and enables nothing.
    await act(async () => release?.(snapshot({ enabled: false, permission: "prompt", pending_count: 1 })));
    await waitFor(() => expect(screen.queryByText("Enabling…")).not.toBeInTheDocument());
    expect(screen.queryByText("Turning on was cancelled. Notifications stay off.")).not.toBeInTheDocument();
    expect(screen.queryByText("Notifications enabled.")).not.toBeInTheDocument();

    const retry = screen.getByRole("button", { name: "Enable notifications" });
    expect(retry).not.toHaveAttribute("aria-busy");
    await user.click(retry);
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    expect(vi.mocked(fake.client.set)).toHaveBeenCalledTimes(3);
  });

  it("renders the reminder-paused reason when the daemon omits the queue capability", async () => {
    render(
      <NotificationsSection
        client={clientFor(
          snapshot({
            enabled: true,
            permission: "granted",
            pending_count: 1,
            reminder_paused_reason:
              "Reminders paused: the local daemon does not report a queue capability.",
          }),
        ).client}
      />,
    );
    expect(
      await screen.findByText(
        "Reminders paused: the local daemon does not report a queue capability.",
      ),
    ).toHaveRole("alert");
  });

  it("saves the interval while an Enable waits for the system without sending the setting off", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set)
      .mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined))
      .mockResolvedValueOnce(snapshot({ enabled: true, permission: "prompt", reminder_interval_minutes: 60, pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText("Reminder interval"), "60");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));
    expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
    expect(vi.mocked(fake.client.set).mock.calls[1][0]).toEqual({ enabled: null, reminder_interval_minutes: 60, request_permission: false });
  });

  it("offers Disable during an Enable prompt even when no live status update arrives", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set).mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    // The live subscription can fail, so Disable must not wait for a status update to be offered.
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBeEnabled();
  });

  it("keeps an interval save off after Disable, while the cancelled Enable is still open", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let release: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            release = resolve;
          }),
      )
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "prompt", pending_count: 1 }))
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 60, pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();

    // The cancelled Enable is still open while its final refresh runs, so the save must still send the setting off.
    await user.selectOptions(screen.getByLabelText("Reminder interval"), "60");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));
    expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
    expect(vi.mocked(fake.client.set).mock.calls[2][0]).toEqual({ enabled: null, reminder_interval_minutes: 60, request_permission: false });
    await act(async () => release?.(snapshot({ enabled: false, permission: "prompt", pending_count: 1 })));
  });

  it("keeps Disable offered during an Enable wait when the Disable fails", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set)
      .mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined))
      .mockRejectedValueOnce(new Error("Notification settings could not be saved."));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disable notifications" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBeEnabled();
  });

  it("offers Disable again while a retried Enable waits for the system", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    vi.mocked(fake.client.set)
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "granted", pending_count: 1 }))
      .mockRejectedValueOnce(new Error("Notification settings could not be saved."))
      .mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");

    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBeEnabled();
  });

  it("clears the Enable confirmation when Disable runs", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set)
      .mockResolvedValueOnce(snapshot({ enabled: true, permission: "granted", pending_count: 1 }))
      .mockImplementationOnce(() => new Promise<DecisionNotificationSnapshot>(() => undefined));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Disable notifications" }));
    expect(screen.queryByText("Notifications enabled.")).not.toBeInTheDocument();
  });

  it("does not leave a superseded Enable's outcome beside the Disable that followed it", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let release: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            release = resolve;
          }),
      )
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "prompt", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();

    // The superseded Enable ends after the Disable; its outcome must not show beside the Disable's.
    await act(async () => release?.(snapshot({ enabled: false, permission: "prompt", pending_count: 1 })));
    await waitFor(() => expect(screen.queryByText("Enabling…")).not.toBeInTheDocument());
    expect(screen.queryByText("Turning on was cancelled. Notifications stay off.")).not.toBeInTheDocument();
    expect(screen.getByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();
  });

  it("reads the host's state when a superseded answer would otherwise leave the section stale", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let release: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            release = resolve;
          }),
      )
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 60, pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    vi.mocked(fake.client.get).mockResolvedValueOnce(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    await user.selectOptions(screen.getByLabelText("Reminder interval"), "60");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));
    expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();

    await act(async () => release?.(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    expect(await screen.findByText(/Notifications: enabled · Permission: granted/)).toBeInTheDocument();
  });

  it("does not let a delayed read replace an answer that arrived after it", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let answerEnable: ((next: DecisionNotificationSnapshot) => void) | undefined;
    let answerSave: ((next: DecisionNotificationSnapshot) => void) | undefined;
    let answerRead: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerEnable = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerSave = resolve;
          }),
      );
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    vi.mocked(fake.client.get).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answerRead = resolve;
        }),
    );
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    await user.selectOptions(screen.getByLabelText("Reminder interval"), "60");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));

    // The Enable answer is superseded by the save, so the host is read. The save is accepted first, and the read
    // answers last with the older interval, which must not replace the saved one.
    await act(async () =>
      answerEnable?.(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 240, pending_count: 1 })),
    );
    await act(async () =>
      answerSave?.(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 60, pending_count: 1 })),
    );
    expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
    await act(async () =>
      answerRead?.(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 240, pending_count: 1 })),
    );
    expect(screen.getByLabelText("Reminder interval")).toHaveValue("60");
  });

  it("clears a retried Enable's outcome and Retry when a later Disable supersedes it", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let answerRetry: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockRejectedValueOnce(new Error("Could not turn on."))
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerRetry = resolve;
          }),
      )
      .mockResolvedValueOnce(snapshot({ enabled: false, permission: "granted", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Could not turn on.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Disable notifications" }));
    expect(await screen.findByText("Notifications disabled. Your reminder interval is kept.")).toBeInTheDocument();

    // The retried Enable ends after the Disable; neither its outcome nor its Retry may stay beside the Disable's.
    await act(async () => answerRetry?.(snapshot({ enabled: true, permission: "granted", pending_count: 1 })));
    await waitFor(() => expect(screen.queryByText("Enabling…")).not.toBeInTheDocument());
    expect(screen.queryByText("Notifications enabled.")).not.toBeInTheDocument();
    expect(screen.queryByText("Could not turn on.")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  });

  it("keeps Enable pending until a delayed Allow answers, then reports enabled without a failure", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 2 }));
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Enabling…")).toBeInTheDocument();

    await act(async () => answer?.(snapshot({ enabled: true, permission: "granted", pending_count: 2 })));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    expect(screen.queryByText(/has not allowed notifications yet/)).not.toBeInTheDocument();
  });

  it("does not keep a failed permission request after a later Enable succeeds", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot());
    vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Unable to request OS notification permission."));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Unable to request OS notification permission.")).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Enable notifications" }));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    expect(screen.queryByText("Unable to request OS notification permission.")).not.toBeInTheDocument();
  });

  it("reads the host's state back after a failed Enable, even when no live update arrives", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Unable to request OS notification permission."));
    render(<NotificationsSection client={fake.client} />);

    await screen.findByText(/Permission: not asked yet/);
    vi.mocked(fake.client.get).mockResolvedValueOnce(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    await user.click(screen.getByRole("button", { name: "Enable notifications" }));

    expect(await screen.findByText("Unable to request OS notification permission.")).toBeInTheDocument();
    expect(await screen.findByText(/Notifications: enabled · Permission: granted/)).toBeInTheDocument();
  });

  it("keeps a pending save's answer when a fallback read lands first", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ pending_count: 1 }));
    let answerEnable: ((next: DecisionNotificationSnapshot) => void) | undefined;
    let answerSave: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerEnable = resolve;
          }),
      )
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerSave = resolve;
          }),
      );
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));
    await user.selectOptions(screen.getByLabelText("Reminder interval"), "60");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));
    vi.mocked(fake.client.get).mockResolvedValueOnce(
      snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 240, pending_count: 1 }),
    );

    // The Enable answer is superseded by the save, so the host is read, and that read lands before the save answers.
    await act(async () =>
      answerEnable?.(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 240, pending_count: 1 })),
    );
    await act(async () =>
      answerSave?.(snapshot({ enabled: false, permission: "prompt", reminder_interval_minutes: 60, pending_count: 1 })),
    );
    expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
    expect(screen.getByLabelText("Reminder interval")).toHaveValue("60");
  });

  it("renders no disabled owner, response-time, silence or audit controls", async () => {
    render(<NotificationsSection client={clientFor(snapshot()).client} />);
    await screen.findByText(/Permission: not asked yet/);
    const section = screen.getByRole("heading", { name: "Decision notifications" }).closest("section")!;
    expect(within(section).queryByText(/owner|response time|silence|audit/i)).toBeNull();
    for (const control of within(section).queryAllByRole("button")) expect(control).toBeEnabled();
  });

  it("rejects invalid interval atomically without native save", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 1 }));
    render(<NotificationsSection client={fake.client} />);
    await screen.findByText(/Notifications: enabled/);

    await user.selectOptions(screen.getByLabelText("Reminder interval"), "custom");
    await user.clear(screen.getByLabelText("Custom reminder interval (5–1440 minutes)"));
    await user.type(screen.getByLabelText("Custom reminder interval (5–1440 minutes)"), "4");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));

    expect(screen.getByRole("alert")).toHaveTextContent("Enter a whole number from 5 to 1440 minutes.");
    expect(fake.client.set).not.toHaveBeenCalled();
    expect(screen.getByText(/Decisions needing attention: 1/)).toBeInTheDocument();

    await user.clear(screen.getByLabelText("Custom reminder interval (5–1440 minutes)"));
    await user.type(screen.getByLabelText("Custom reminder interval (5–1440 minutes)"), "5");
    await user.click(screen.getByRole("button", { name: "Save reminder interval" }));
    await waitFor(() => expect(fake.sets).toEqual([{ enabled: null, reminder_interval_minutes: 5, request_permission: false }]));
  });

  it("shows denial and unknown count, and asks again only from Retry permission", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ permission: "denied", error: "Permission denied." }));
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByText(/Permission: denied/)).toHaveTextContent("Decisions needing attention: unknown");
    expect(screen.getByRole("alert")).toHaveTextContent("Permission denied.");
    await user.click(screen.getByRole("button", { name: "Retry permission" }));
    await waitFor(() => expect(fake.sets[0]).toEqual({ enabled: true, request_permission: true }));
  });

  it("marks browser-preview notifications unavailable without offering fake enablement", async () => {
    render(<NotificationsSection />);

    expect(await screen.findByText(/Notifications: unavailable · Permission: unavailable/)).toHaveTextContent("Decisions needing attention: unknown");
    expect(screen.getByText("Native notifications are unavailable in this preview.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /Enable|Retry permission/ })).not.toBeInTheDocument();
  });

  it("shows native state-load errors without turning unknown count into zero", async () => {
    const client: DecisionNotificationsClient = {
      get: vi.fn(async () => { throw new Error("private host detail"); }),
      set: vi.fn(async () => snapshot()),
      notice: vi.fn(async () => snapshot()),
      listen: vi.fn(async () => () => undefined),
    };
    render(<NotificationsSection client={client} />);

    expect(await screen.findByText("Notifications: unknown · Permission: unknown · Decisions needing attention: unknown. Notification state could not be loaded.")).toBeInTheDocument();
    expect(screen.queryByText(/Decisions needing attention: 0/)).not.toBeInTheDocument();
    expect(client.set).not.toHaveBeenCalled();
  });

  it("still loads state and controls when the live subscription is rejected", async () => {
    const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
    fake.client.listen = vi.fn(async () => { throw new Error("event.listen not allowed"); });
    render(<NotificationsSection client={fake.client} />);

    expect(await screen.findByText(/Permission: granted/)).toBeInTheDocument();
    expect(screen.getByText("Live status updates are unavailable; reopen Settings to refresh.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Disable notifications" })).toBeInTheDocument();
  });

  it("shows the load error when both the subscription and state load fail", async () => {
    const client: DecisionNotificationsClient = {
      get: vi.fn(async () => { throw new Error("private host detail"); }),
      set: vi.fn(async () => snapshot()),
      notice: vi.fn(async () => snapshot()),
      listen: vi.fn(async () => { throw new Error("event.listen not allowed"); }),
    };
    render(<NotificationsSection client={client} />);

    expect(await screen.findByText(/Notification state could not be loaded\./)).toBeInTheDocument();
  });

  it("keeps newer event state over stale command results and removes listener on unmount", async () => {
    const user = userEvent.setup();
    let resolveSet: ((value: DecisionNotificationSnapshot) => void) | undefined;
    let emit: ((next: DecisionNotificationSnapshot) => void) | undefined;
    const stop = vi.fn();
    const client: DecisionNotificationsClient = {
      get: vi.fn(async () => snapshot()),
      set: vi.fn(() => {
        return new Promise<DecisionNotificationSnapshot>((resolve) => {
          resolveSet = resolve;
        });
      }),
      notice: vi.fn(async () => snapshot()),
      listen: vi.fn(async (onSnapshot) => {
        emit = onSnapshot;
        return stop;
      }),
    };
    const view = render(<NotificationsSection client={client} />);
    await screen.findByText(/Permission: not asked yet/);
    await user.click(screen.getByRole("button", { name: "Enable notifications" }));

    act(() => emit?.(snapshot({ enabled: true, permission: "granted", pending_count: 4 })));
    await screen.findByText(/Decisions needing attention: 4/);
    // The host's own read carries the event's state, so the stale answer below cannot replace it.
    vi.mocked(client.get).mockResolvedValue(snapshot({ enabled: true, permission: "granted", pending_count: 4 }));
    await act(async () => resolveSet?.(snapshot({ enabled: true, permission: "prompt", pending_count: 1 })));
    expect(screen.getByText(/Permission: granted/)).toHaveTextContent("Decisions needing attention: 4");

    view.unmount();
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("defaults the reminder interval to 4 hours", async () => {
    const fake = clientFor(snapshot());
    render(<NotificationsSection client={fake.client} />);

    await screen.findByText(/Permission: not asked yet/);
    expect(screen.getByLabelText("Reminder interval")).toHaveValue("240");
    expect(screen.getByRole("option", { name: "240 minutes" })).toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "15 minutes" })).not.toBeInTheDocument();
  });

  it("acknowledges and defers the notice locally: only the local notice action is called, never a decision", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 2 }));
    render(<NotificationsSection client={fake.client} />);
    await screen.findByText(/Decisions needing attention: 2/);

    await user.click(screen.getByRole("button", { name: "Acknowledge reminders" }));
    await screen.findByText("Reminders silenced for the decisions pending now.");
    await user.click(screen.getByRole("button", { name: "Defer reminders 60 minutes" }));
    await screen.findByText("Reminders deferred for 60 minutes.");

    await waitFor(() => expect(fake.notices).toEqual([{ action: "acknowledge" }, { action: "defer", minutes: 60 }]));
    expect(screen.getByText(/nothing is approved or rejected/)).toBeInTheDocument();
    // The component can reach only this client; settings are untouched and the decisions stay pending.
    expect(fake.client.set).not.toHaveBeenCalled();
    expect(Object.keys(fake.client).sort()).toEqual(["get", "listen", "notice", "set"]);
    expect(screen.getByText(/Decisions needing attention: 2/)).toBeInTheDocument();
  });

  it("offers local actions only when decisions are pending", async () => {
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 0 }));
    const view = render(<NotificationsSection client={fake.client} />);
    await screen.findByText(/Decisions needing attention: 0/);
    expect(screen.queryByRole("button", { name: /Acknowledge reminders|Defer reminders/ })).not.toBeInTheDocument();

    act(() => fake.emit(snapshot({ enabled: true, permission: "granted", pending_count: null })));
    await screen.findByText(/Decisions needing attention: unknown/);
    expect(screen.queryByRole("button", { name: /Acknowledge reminders|Defer reminders/ })).not.toBeInTheDocument();
    view.unmount();
  });

  it("shows a failed local action without changing the pending count", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 3 }));
    vi.mocked(fake.client.notice).mockRejectedValueOnce(new Error("Unable to save notification history."));
    render(<NotificationsSection client={fake.client} />);
    await screen.findByText(/Decisions needing attention: 3/);

    await user.click(screen.getByRole("button", { name: "Acknowledge reminders" }));

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Unable to save notification history.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeInTheDocument();
    expect(screen.getByText(/Decisions needing attention: 3/)).toBeInTheDocument();
  });

  describe("button feedback", () => {
    const intervalSelect = () => screen.getByLabelText("Reminder interval");
    const saveButton = () => screen.getByRole("button", { name: "Save reminder interval" });

    it("says what was saved, and that an unchanged value is already set", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: granted/);
      expect(screen.getByText("Saved: every 4 hours.")).toBeInTheDocument();

      await user.click(saveButton());
      expect(await screen.findByText("Already set to every 4 hours.")).toBeInTheDocument();
      expect(fake.client.set).not.toHaveBeenCalled();

      await user.selectOptions(intervalSelect(), "120");
      expect(screen.getByText("Not saved yet. Saved: every 4 hours.")).toBeInTheDocument();
      expect(screen.queryByText("Already set to every 4 hours.")).not.toBeInTheDocument();
      await user.click(saveButton());
      expect(await screen.findByText("Saved. Reminders repeat every 2 hours.")).toBeInTheDocument();
      expect(screen.getByText("Saved: every 2 hours.")).toBeInTheDocument();

      await user.selectOptions(intervalSelect(), "off");
      await user.click(saveButton());
      expect(await screen.findByText("Saved. Reminders are off.")).toBeInTheDocument();
    });

    it("shows the button as pending and disables the other controls until the host answers", async () => {
      const user = userEvent.setup();
      let finish: (() => void) | undefined;
      const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
      const set = fake.client.set;
      fake.client.set = vi.fn(async (settings) => {
        await new Promise<void>((resolve) => { finish = resolve; });
        return set(settings);
      });
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: granted/);
      await user.selectOptions(intervalSelect(), "60");
      await user.click(saveButton());

      expect(saveButton()).toHaveAttribute("aria-busy", "true");
      expect(saveButton()).not.toBeDisabled();
      expect(screen.getByRole("button", { name: "Disable notifications" })).toBeDisabled();
      expect(intervalSelect()).toBeDisabled();
      expect(screen.getByText("Saving…")).toBeInTheDocument();

      await act(async () => finish?.());
      expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
      expect(saveButton()).not.toHaveAttribute("aria-busy");
      expect(intervalSelect()).toBeEnabled();
    });

    it("explains a failed save in an alert next to the control, keeps the value, and retries", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
      vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Unable to save notification settings."));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: granted/);
      await user.selectOptions(intervalSelect(), "60");
      await user.click(saveButton());

      const alert = await screen.findByRole("alert");
      expect(alert).toHaveTextContent("Unable to save notification settings.");
      expect(intervalSelect()).toHaveValue("60");

      await user.click(within(alert).getByRole("button", { name: "Retry" }));
      expect(await screen.findByText("Saved. Reminders repeat every hour.")).toBeInTheDocument();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });

    it("keeps a confirmation and a failure through a live snapshot, and clears them when the person edits", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: granted/);

      await user.selectOptions(intervalSelect(), "120");
      await user.click(saveButton());
      await screen.findByText("Saved. Reminders repeat every 2 hours.");
      act(() => fake.emit(snapshot({ enabled: true, permission: "granted", reminder_interval_minutes: 120, pending_count: 2 })));
      await screen.findByText(/Decisions needing attention: 2/);
      expect(screen.getByText("Saved. Reminders repeat every 2 hours.")).toBeInTheDocument();

      await user.selectOptions(intervalSelect(), "60");
      expect(screen.queryByText("Saved. Reminders repeat every 2 hours.")).not.toBeInTheDocument();

      vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Unable to save notification settings."));
      await user.click(saveButton());
      await screen.findByRole("alert");
      act(() => fake.emit(snapshot({ enabled: true, permission: "granted", reminder_interval_minutes: 120, pending_count: 3 })));
      await screen.findByText(/Decisions needing attention: 3/);
      expect(screen.getByRole("alert")).toHaveTextContent("Unable to save notification settings.");
    });

    it("shows the allowed range before the click and ties the error to the field after it", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ enabled: true, permission: "granted" }));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: granted/);
      await user.selectOptions(intervalSelect(), "custom");

      const field = screen.getByLabelText(/Custom reminder interval/);
      expect(field).toHaveAttribute("aria-invalid", "false");
      await user.clear(field);
      await user.type(field, "4");
      expect(field).toHaveAttribute("aria-invalid", "true");
      const hint = document.getElementById(field.getAttribute("aria-describedby") ?? "");
      expect(hint).toHaveTextContent("Enter a whole number from 5 to 1440 minutes.");
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();

      await user.click(saveButton());
      expect(screen.getByRole("alert")).toBe(hint);
      expect(field).toHaveFocus();
      expect(screen.getByText("Not saved yet. Saved: every 4 hours.")).toBeInTheDocument();
    });

    it("says whether Enable worked, and offers Retry when macOS blocks it", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ permission: "prompt" }));
      vi.mocked(fake.client.set).mockResolvedValueOnce(snapshot({ enabled: true, permission: "denied" }));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Permission: not asked yet/);

      await user.click(screen.getByRole("button", { name: "Enable notifications" }));
      expect(await screen.findByRole("alert")).toHaveTextContent("Notifications are blocked for MCAO.");

      await user.click(within(screen.getByRole("alert")).getByRole("button", { name: "Retry" }));
      expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    });

    it("keeps a reminder confirmation when the pending count drops to zero", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot({ enabled: true, permission: "granted", pending_count: 2 }));
      render(<NotificationsSection client={fake.client} />);
      await screen.findByText(/Decisions needing attention: 2/);

      await user.click(screen.getByRole("button", { name: "Defer reminders 60 minutes" }));
      await screen.findByText("Reminders deferred for 60 minutes.");
      act(() => fake.emit(snapshot({ enabled: true, permission: "granted", pending_count: 0 })));
      await screen.findByText(/Decisions needing attention: 0/);

      expect(screen.queryByRole("button", { name: /Defer reminders/ })).not.toBeInTheDocument();
      expect(screen.getByText("Reminders deferred for 60 minutes.")).toBeInTheDocument();
    });

    it("explains an unreachable host and offers Retry", async () => {
      const user = userEvent.setup();
      const fake = clientFor(snapshot());
      vi.mocked(fake.client.get).mockRejectedValueOnce(new Error("down"));
      render(<NotificationsSection client={fake.client} />);

      expect(await screen.findByRole("alert")).toHaveTextContent("Notification state could not be loaded.");
      await user.click(screen.getByRole("button", { name: "Retry" }));
      expect(await screen.findByText(/Permission: not asked yet/)).toBeInTheDocument();
    });

    it("says why nothing can be changed when notifications are unavailable", async () => {
      const fake = clientFor(snapshot({ permission: "unavailable", error: "No notification service." }));
      render(<NotificationsSection client={fake.client} />);

      expect(await screen.findByText(/Reminders cannot be changed while notifications are unavailable/)).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: "Save reminder interval" })).not.toBeInTheDocument();
    });
  });
});

describe("native decision notification client", () => {
  it("sends the local notice action as one notice command and rejects invalid actions before the host", async () => {
    invoke.mockClear();
    invoke.mockResolvedValue({
      enabled: true,
      reminder_interval_minutes: 240,
      permission: "granted",
      pending_count: 1,
      error: null,
      onboarding: false,
    });
    Object.assign(window, { __TAURI_INTERNALS__: {} });
    try {
      const client = createDecisionNotificationsClient();
      await client.notice({ action: "acknowledge" });
      await client.notice({ action: "defer", minutes: 60 });
      expect(invoke.mock.calls).toEqual([
        ["decision_notifications_notice", { notice: { action: "acknowledge", minutes: null } }],
        ["decision_notifications_notice", { notice: { action: "defer", minutes: 60 } }],
      ]);

      invoke.mockClear();
      for (const invalid of [
        { action: "defer", minutes: 4 },
        { action: "defer", minutes: 1441 },
        { action: "defer" },
        { action: "acknowledge", minutes: 60 },
        { action: "approve" },
        { action: "reject" },
      ]) {
        await expect(client.notice(invalid as never)).rejects.toThrow("Notification action is invalid.");
      }
      expect(invoke).not.toHaveBeenCalled();
    } finally {
      Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    }
  });

  it("passes the host's reason for a rejected save or notice on, and uses fixed text only for an unreadable answer", async () => {
    invoke.mockClear();
    Object.assign(window, { __TAURI_INTERNALS__: {} });
    try {
      const client = createDecisionNotificationsClient();
      const settings = { enabled: true, reminder_interval_minutes: 240, request_permission: false };
      invoke.mockResolvedValueOnce(1);
      invoke.mockRejectedValueOnce("Unable to save notification settings.");
      await expect(client.set(settings)).rejects.toThrow("Unable to save notification settings.");
      invoke.mockRejectedValueOnce("Unable to save notification history.");
      await expect(client.notice({ action: "acknowledge" })).rejects.toThrow("Unable to save notification history.");
      invoke.mockRejectedValueOnce(new Error("private host detail"));
      await expect(client.set(settings)).rejects.toThrow("Notification settings could not be saved.");
      invoke.mockResolvedValueOnce({ nonsense: true });
      await expect(client.notice({ action: "acknowledge" })).rejects.toThrow("Notification action could not be applied.");
    } finally {
      Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    }
  });

  it("orders each turn-on or turn-off in the session the host issues to this page", async () => {
    invoke.mockClear();
    Object.assign(window, { __TAURI_INTERNALS__: {} });
    try {
      const client = createDecisionNotificationsClient();
      const settings = { enabled: true, reminder_interval_minutes: 240, request_permission: false };
      const saved = { enabled: true, reminder_interval_minutes: 240, permission: "granted", pending_count: 0, error: null, onboarding: false };
      invoke.mockResolvedValueOnce(7).mockResolvedValueOnce(saved).mockResolvedValueOnce(saved);
      await client.set(settings);
      await client.set(settings);
      expect(invoke).toHaveBeenNthCalledWith(1, "decision_notifications_session");
      expect(invoke).toHaveBeenNthCalledWith(2, "decision_notifications_set", { settings: { ...settings, order: { session: 7, sequence: 1 } } });
      expect(invoke).toHaveBeenNthCalledWith(3, "decision_notifications_set", { settings: { ...settings, order: { session: 7, sequence: 2 } } });
    } finally {
      Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    }
  });

  it("reports enabled, not granted, when the system does not report permission", async () => {
    const user = userEvent.setup();
    const fake = clientFor(snapshot({ permission: "unknown" }));
    render(<NotificationsSection client={fake.client} />);

    await user.click(await screen.findByRole("button", { name: "Enable notifications" }));

    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    expect(screen.queryByText(/Permission: granted/)).not.toBeInTheDocument();
  });

  it("reads whether the first-run step is still owed, and rejects a status that leaves it out", async () => {
    invoke.mockClear();
    Object.assign(window, { __TAURI_INTERNALS__: {} });
    try {
      const client = createDecisionNotificationsClient();
      const status = { enabled: false, reminder_interval_minutes: 240, permission: "prompt", pending_count: null, error: null };
      invoke.mockResolvedValueOnce({ ...status, onboarding: true });
      expect((await client.get()).onboarding).toBe(true);
      invoke.mockResolvedValueOnce(status);
      await expect(client.get()).rejects.toThrow("Notification state could not be loaded.");
    } finally {
      Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    }
  });

  it("previews without the first-run step", async () => {
    expect((await createDecisionNotificationsClient().get()).onboarding).toBe(false);
  });
});
