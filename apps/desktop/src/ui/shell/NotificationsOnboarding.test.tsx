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

/** Lets the promises already queued run, so a write that follows a read has happened by the time this returns. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

/**
 * A host stub that keeps its own state, as the desktop host does: `get` reads it, and `set` saves it and answers with
 * the saved state. `emit` delivers a status update and changes the state to match. `changeQuietly` changes the state
 * with no update, as a dropped subscription would.
 */
function fakeHost(initial: DecisionNotificationSnapshot) {
  let host = initial;
  let listener: ((next: DecisionNotificationSnapshot) => void) | undefined;
  const sets: DecisionNotificationSettings[] = [];
  const client: DecisionNotificationsClient = {
    get: vi.fn(async () => host),
    set: vi.fn(async (settings) => {
      sets.push(settings);
      host = snapshot({ enabled: settings.enabled === true, permission: settings.enabled ? "granted" : "prompt", onboarding: false });
      return host;
    }),
    notice: vi.fn(async () => host),
    listen: vi.fn(async (onSnapshot) => {
      listener = onSnapshot;
      return () => {
        listener = undefined;
      };
    }),
  };
  return {
    client,
    sets,
    emit: (next: DecisionNotificationSnapshot) => {
      host = next;
      listener?.(next);
    },
    changeQuietly: (next: DecisionNotificationSnapshot) => {
      host = next;
    },
  };
}

function renderCard(client: DecisionNotificationsClient) {
  return render(
    <ServicesProvider services={createServices({ notifications: client })}>
      <NotificationsOnboarding />
    </ServicesProvider>,
  );
}

const card = () => screen.queryByRole("dialog", { name: HEADING });

/** Host states that a Settings change can leave while this card's snapshot still says the step is owed. */
const SETTINGS_CHANGED: ReadonlyArray<readonly [string, Partial<DecisionNotificationSnapshot>]> = [
  ["turned notifications on", { enabled: true, onboarding: true }],
  ["answered the step", { enabled: false, onboarding: false }],
];

describe("first-run notifications card", () => {
  it("asks while the host still owes the step, with Turn on notifications and Not now", async () => {
    renderCard(fakeHost(snapshot()).client);

    const dialog = await screen.findByRole("dialog", { name: HEADING });
    expect(dialog).toHaveAttribute("aria-modal", "true");
    expect(screen.getByRole("button", { name: "Turn on notifications" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Not now" })).toBeInTheDocument();
    // The safe choice comes first in the footer, and the dialog gives it focus when it opens.
    await waitFor(() => expect(screen.getByRole("button", { name: "Not now" })).toHaveFocus());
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

    await waitFor(() => expect(answer).toBeDefined());
    await act(async () => answer?.(snapshot({ onboarding: false })));
    expect(card()).not.toBeInTheDocument();

    act(() => fake.emit(snapshot({ onboarding: true })));
    expect(await screen.findByRole("dialog", { name: HEADING })).toBeInTheDocument();
  });

  it("hides once the host reports the step answered, such as from Settings", async () => {
    const fake = fakeHost(snapshot());
    renderCard(fake.client);
    await screen.findByRole("dialog", { name: HEADING });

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
    // The host's state is read first, and the write follows that read.
    expect(vi.mocked(fake.client.get).mock.invocationCallOrder.at(-1)).toBeLessThan(
      vi.mocked(fake.client.set).mock.invocationCallOrder[0],
    );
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

  it("closes on Escape without writing, returns focus to where it was, and shows the card again on the next launch", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    const view = render(
      <>
        <button type="button">Open settings</button>
        <ServicesProvider services={createServices({ notifications: fake.client })}>
          <NotificationsOnboarding />
        </ServicesProvider>
      </>,
    );
    // The card opens once the host's state is read, so focus is on the button before then: that is where focus returns.
    screen.getByRole("button", { name: "Open settings" }).focus();
    await screen.findByRole("dialog", { name: HEADING });
    await waitFor(() => expect(screen.getByRole("button", { name: "Not now" })).toHaveFocus());

    await user.keyboard("{Escape}");
    expect(card()).not.toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("button", { name: "Open settings" })).toHaveFocus());
    expect(fake.client.set).not.toHaveBeenCalled();

    // Nothing was written, so the host still owes the step and the next launch shows the card again.
    view.unmount();
    renderCard(fake.client);
    expect(await screen.findByRole("dialog", { name: HEADING })).toBeInTheDocument();
  });

  it.each(SETTINGS_CHANGED)("reads the host before Not now, and closes without writing when Settings %s", async (_change, current) => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    renderCard(fake.client);
    await screen.findByRole("dialog", { name: HEADING });

    // Settings changed the state with no update reaching the card, so the card's own snapshot is stale.
    fake.changeQuietly(snapshot(current));
    await user.click(screen.getByRole("button", { name: "Not now" }));
    await waitFor(() => expect(fake.client.get).toHaveBeenCalledTimes(2));
    await settle();
    expect(fake.client.set).not.toHaveBeenCalled();
    expect(card()).not.toBeInTheDocument();
  });

  it("does not write Not now when the host's state cannot be read, and says why", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    renderCard(fake.client);
    await screen.findByRole("dialog", { name: HEADING });

    vi.mocked(fake.client.get).mockRejectedValueOnce(new Error("Notification state could not be loaded."));
    await user.click(screen.getByRole("button", { name: "Not now" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Notification state could not be loaded.");
    expect(fake.client.set).not.toHaveBeenCalled();
  });

  it("subscribes to status updates before it reads the state", async () => {
    const fake = fakeHost(snapshot());
    let subscribed: ((stop: () => void) => void) | undefined;
    vi.mocked(fake.client.listen).mockImplementationOnce(
      () =>
        new Promise<() => void>((resolve) => {
          subscribed = resolve;
        }),
    );
    renderCard(fake.client);

    await settle();
    expect(fake.client.get).not.toHaveBeenCalled();

    await act(async () => subscribed?.(() => undefined));
    expect(await screen.findByRole("dialog", { name: HEADING })).toBeInTheDocument();
    expect(fake.client.get).toHaveBeenCalledTimes(1);
  });

  it("still reads the state once when the status subscription fails", async () => {
    const fake = fakeHost(snapshot());
    vi.mocked(fake.client.listen).mockRejectedValueOnce(new Error("event.listen not allowed"));
    renderCard(fake.client);

    expect(await screen.findByRole("dialog", { name: HEADING })).toBeInTheDocument();
    expect(fake.client.get).toHaveBeenCalledTimes(1);
  });

  it("keeps a status update that arrives during the first read over that read", async () => {
    const fake = fakeHost(snapshot());
    let answerRead: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.get).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((resolve) => {
          answerRead = resolve;
        }),
    );
    renderCard(fake.client);
    await waitFor(() => expect(answerRead).toBeDefined());

    act(() => fake.emit(snapshot({ onboarding: false })));
    await act(async () => answerRead?.(snapshot({ onboarding: true })));
    expect(card()).not.toBeInTheDocument();
  });

  it("moves focus to Close once the answer is shown", async () => {
    const user = userEvent.setup();
    renderCard(fakeHost(snapshot()).client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("button", { name: "Close" })).toHaveFocus());
  });
});
