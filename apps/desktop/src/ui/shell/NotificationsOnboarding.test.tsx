import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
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

/** Lets the promises already queued run before the next assertion. */
const settle = () => act(() => new Promise<void>((resolve) => setTimeout(resolve, 0)));

/**
 * A host stub that keeps its own state, as the desktop host does: `get` reads it, and `set` saves it and answers with the
 * saved state. A null `enabled` keeps the saved state. An explicit turn-on or turn-off, or `answer_first_run`, answers
 * the first-run question. `emit` delivers a status update and changes the state to match.
 */
function fakeHost(initial: DecisionNotificationSnapshot) {
  let host = initial;
  let listener: ((next: DecisionNotificationSnapshot) => void) | undefined;
  const sets: DecisionNotificationSettings[] = [];
  const client: DecisionNotificationsClient = {
    get: vi.fn(async () => host),
    set: vi.fn(async (settings) => {
      sets.push(settings);
      const answers = settings.enabled !== null || settings.answer_first_run === true;
      host = {
        ...host,
        enabled: settings.enabled ?? host.enabled,
        permission: settings.enabled === true ? "granted" : host.permission,
        onboarding: answers ? false : host.onboarding,
      };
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

  it("answers Not now without changing the saved notifications, and hides the card once the answer is saved", async () => {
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

    await screen.findByRole("dialog", { name: HEADING });
    // The status line is there before any save, so its text can appear without moving the footer.
    expect(screen.getByRole("status")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Not now" }));

    expect(screen.getByRole("button", { name: "Not now" })).toHaveAttribute("aria-busy", "true");
    expect(screen.getByRole("button", { name: "Turn on notifications" })).toBeDisabled();
    expect(screen.getByRole("status")).toHaveTextContent("Saving…");
    expect(card()).toBeInTheDocument();
    // Not now sends enabled: null, so the host keeps the saved on or off state.
    expect(fake.client.set).toHaveBeenCalledWith({ enabled: null, request_permission: false, answer_first_run: true });

    await act(async () => answer?.(snapshot({ onboarding: false })));
    await waitFor(() => expect(card()).not.toBeInTheDocument());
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

  it("offers Retry when a turn-on cannot be saved, and a second success shows its outcome", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    let answerRetry: ((next: DecisionNotificationSnapshot) => void) | undefined;
    vi.mocked(fake.client.set)
      .mockRejectedValueOnce(new Error("Notification settings could not be saved."))
      .mockImplementationOnce(
        () =>
          new Promise<DecisionNotificationSnapshot>((resolve) => {
            answerRetry = resolve;
          }),
      );
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");
    await waitFor(() => expect(screen.getByRole("button", { name: "Close" })).toHaveFocus());

    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByText("Turning on…")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("button", { name: "Turn on notifications" })).toHaveFocus());
    expect(fake.client.set).toHaveBeenLastCalledWith({ enabled: true, request_permission: true });

    await act(async () => answerRetry?.(snapshot({ enabled: true, permission: "granted", onboarding: false })));
    expect(await screen.findByText("Notifications enabled.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
    expect(fake.client.set).toHaveBeenCalledTimes(2);
  });

  it("brings the card back with the reason when Not now cannot be saved", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    vi.mocked(fake.client.set).mockRejectedValueOnce(new Error("Notification settings could not be saved."));
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Not now" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Notification settings could not be saved.");
    expect(screen.getByRole("button", { name: "Close" })).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(card()).not.toBeInTheDocument());
    expect(fake.client.set).toHaveBeenCalledTimes(2);
    expect(fake.client.set).toHaveBeenLastCalledWith({ enabled: null, request_permission: false, answer_first_run: true });
  });

  it("hides the card on Escape during a pending Not now, and does not show its later failure", async () => {
    const user = userEvent.setup();
    const fake = fakeHost(snapshot());
    let fail: ((reason: Error) => void) | undefined;
    vi.mocked(fake.client.set).mockImplementationOnce(
      () =>
        new Promise<DecisionNotificationSnapshot>((_, reject) => {
          fail = reject;
        }),
    );
    renderCard(fake.client);

    await user.click(await screen.findByRole("button", { name: "Not now" }));
    await user.keyboard("{Escape}");
    expect(card()).not.toBeInTheDocument();

    await act(async () => fail?.(new Error("Notification settings could not be saved.")));
    await settle();
    expect(card()).not.toBeInTheDocument();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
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

  it("closes on Escape during a pending turn-on, and does not reopen when the answer arrives", async () => {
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

    // fireEvent moves no focus, so the turn-on must take focus itself: once Not now is removed, Escape reaches the dialog
    // only if focus is still inside it.
    fireEvent.click(await screen.findByRole("button", { name: "Turn on notifications" }));
    expect(await screen.findByText("Turning on…")).toBeInTheDocument();
    await waitFor(() => expect(screen.getByRole("button", { name: "Turn on notifications" })).toHaveFocus());

    await user.keyboard("{Escape}");
    expect(card()).not.toBeInTheDocument();

    // The request was sent and is answered now. The answer is not shown, and the dialog does not come back.
    await act(async () => answer?.(snapshot({ enabled: true, permission: "granted", onboarding: false })));
    await settle();
    expect(card()).not.toBeInTheDocument();
    expect(screen.queryByText("Notifications enabled.")).not.toBeInTheDocument();
    expect(vi.mocked(fake.client.set)).toHaveBeenCalledWith({ enabled: true, request_permission: true });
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
