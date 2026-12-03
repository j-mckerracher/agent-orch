import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type {
  DecisionNotificationSettings,
  DecisionNotificationSnapshot,
  DecisionNotificationsClient,
} from "../../native/decisionNotifications";
import { createServices } from "../createServices";
import { ServicesProvider } from "../services";
import { NotificationsOnboarding } from "./NotificationsOnboarding";

const HEADING = "Get alerts when a decision needs you?";

const snapshot = (overrides: Partial<DecisionNotificationSnapshot> = {}): DecisionNotificationSnapshot => ({
  enabled: false,
  reminder_interval_minutes: 240,
  permission: "prompt",
  pending_count: null,
  error: null,
  onboarding: true,
  ...overrides,
});

/** A host stub. `set` records each save and answers as the host does: a turn-on or turn-off answers onboarding. */
function fakeHost(initial: DecisionNotificationSnapshot) {
  let listener: ((next: DecisionNotificationSnapshot) => void) | undefined;
  const sets: DecisionNotificationSettings[] = [];
  const client: DecisionNotificationsClient = {
    get: vi.fn(async () => initial),
    set: vi.fn(async (settings) => {
      sets.push(settings);
      return snapshot({ enabled: settings.enabled === true, permission: settings.enabled ? "granted" : "prompt", onboarding: false });
    }),
    notice: vi.fn(async () => initial),
    listen: vi.fn(async (onSnapshot) => {
      listener = onSnapshot;
      return () => {
        listener = undefined;
      };
    }),
  };
  return { client, sets, emit: (next: DecisionNotificationSnapshot) => listener?.(next) };
}

function renderCard(client: DecisionNotificationsClient) {
  return render(
    <ServicesProvider services={createServices({ notifications: client })}>
      <NotificationsOnboarding />
    </ServicesProvider>,
  );
}

const card = () => screen.queryByRole("heading", { name: HEADING });

describe("first-run notifications card", () => {
  it("asks while the host still owes the step, with Turn on notifications and Not now", async () => {
    renderCard(fakeHost(snapshot()).client);

    expect(await screen.findByRole("heading", { name: HEADING })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Turn on notifications" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Not now" })).toBeInTheDocument();
  });

  it("stays hidden while the host reports the step answered, and appears once it owes it", async () => {
    const fake = fakeHost(snapshot());
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.get).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    renderCard(fake.client);

    await act(async () => answer?.(snapshot({ onboarding: false })));
    expect(card()).not.toBeInTheDocument();

    act(() => fake.emit(snapshot({ onboarding: true })));
    expect(await screen.findByRole("heading", { name: HEADING })).toBeInTheDocument();
  });

  it("hides once the host reports the step answered, such as from Settings", async () => {
    const fake = fakeHost(snapshot());
    renderCard(fake.client);
    await screen.findByRole("heading", { name: HEADING });

    act(() => fake.emit(snapshot({ enabled: true, permission: "granted", onboarding: false })));
    expect(card()).not.toBeInTheDocument();
  });

  it("renders nothing in browser preview, where the host reports no onboarding", async () => {
    const { container } = render(
      <ServicesProvider services={createServices({})}>
        <NotificationsOnboarding />
      </ServicesProvider>,
    );

    await act(async () => undefined);
    expect(container).toBeEmptyDOMElement();
  });

  it("turns notifications on through the host, which asks macOS for permission", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    await waitFor(() => expect(fake.sets).toEqual([{ enabled: true, request_permission: true }]));
  });

  it("answers Not now with notifications off, and hides the card at once", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Not now" }));
    expect(card()).not.toBeInTheDocument();
    await waitFor(() => expect(fake.sets).toEqual([{ enabled: false, request_permission: false }]));
  });

  it("keeps the card up while the turn-on request is pending, even after the host has saved the choice", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    let answer: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answer = resolve;
        }),
    );
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByText("Turning on…")).toBeInTheDocument();

    // The host saves the choice before it waits for macOS, so onboarding reads as answered while the request is pending.
    act(() => fake.emit(snapshot({ enabled: true, permission: "prompt", onboarding: false })));
    expect(card()).toBeInTheDocument();

    await act(async () => answer?.(snapshot({ enabled: true, permission: "granted", onboarding: false })));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
  });

  it("keeps the blocked outcome after the host answers onboarding", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    vi.mocked(fake.client.set).mockResolvedValueOnce(snapshot({ enabled: true, permission: "denied", onboarding: false }));
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Allow them in System Settings → Notifications → MCAO");

    act(() => fake.emit(snapshot({ enabled: true, permission: "denied", onboarding: false })));
    expect(screen.getByRole("alert")).toHaveTextContent("Allow them in System Settings → Notifications → MCAO");
    expect(screen.getByRole("button", { name: "Close" })).toBeInTheDocument();
  });

  it("shows the enabled outcome, and Close hides the card for the rest of the session", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Close" }));
    expect(card()).not.toBeInTheDocument();

    // A snapshot that owes the step again does not bring the card back in this session.
    act(() => fake.emit(snapshot({ onboarding: true })));
    expect(card()).not.toBeInTheDocument();
  });

  it("reports a turn-on the host could not save, and closes with Close", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Notification settings could not be saved."));
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");
    await user.click(screen.getByRole("button", { name: "Close" }));
    expect(card()).not.toBeInTheDocument();
  });

  it("brings the card back with the reason when Not now cannot be saved", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Notification settings could not be saved."));
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Not now" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");
    expect(screen.getByRole("button", { name: "Close" })).toBeInTheDocument();
  });
});
