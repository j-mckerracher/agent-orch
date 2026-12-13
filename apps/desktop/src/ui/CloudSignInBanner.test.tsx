import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DaemonError } from "../daemon/errors";
import { createFixtureSources } from "../sources/fixtures";
import { FakeDaemon } from "../test/fakeDaemon";
import { CloudSignInBanner } from "./CloudSignInBanner";
import { createServices } from "./createServices";
import { ServicesProvider, type Services } from "./services";

const started: Services[] = [];
afterEach(() => {
  for (const services of started.splice(0)) services.connection.stop();
  vi.useRealTimers();
});

async function mountBanner(fake: FakeDaemon, options?: { bridge?: boolean; connect?: boolean }) {
  const bridge = options?.bridge ?? true;
  const connect = options?.connect ?? true;
  const services = createServices({
    connector: bridge ? fake : undefined,
    sources: createFixtureSources(),
    connection: { requestTimeoutMs: 250, backoffMs: [5] },
  });
  started.push(services);
  const view = render(
    <ServicesProvider services={services}>
      <CloudSignInBanner />
    </ServicesProvider>,
  );
  if (bridge && connect) {
    await act(async () => services.connection.start());
    expect(services.connection.getSnapshot().status).toBe("connected");
  }
  return { ...view, user: userEvent.setup(), services };
}

describe("CloudSignInBanner", () => {
  it("stays hidden when cloud sign-in is valid or cloud is not configured", async () => {
    const signedIn = new FakeDaemon();
    signedIn.stub("cloud.check_sign_in", { status: "signed_in" });
    const first = await mountBanner(signedIn);
    await waitFor(() => expect(signedIn.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
    first.unmount();

    const unconfigured = new FakeDaemon();
    unconfigured.stub("cloud.check_sign_in", { status: "not_configured" });
    await mountBanner(unconfigured);
    await waitFor(() => expect(unconfigured.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
  });

  it("stays hidden in fixture mode, while disconnected, or when background check fails", async () => {
    const fixture = new FakeDaemon();
    fixture.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const a = await mountBanner(fixture, { bridge: false, connect: false });
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
    expect(fixture.callsTo("cloud.check_sign_in")).toHaveLength(0);
    a.unmount();

    const failing = new FakeDaemon();
    failing.failNext("cloud.check_sign_in", { code: -32601, message: "method not found" });
    await mountBanner(failing);
    await waitFor(() => expect(failing.callsTo("cloud.check_sign_in")).toHaveLength(1));
    expect(screen.queryByTestId("cloud-sign-in-banner")).not.toBeInTheDocument();
  });

  it("waits for browser login and ignores an older background check after verification succeeds", async () => {
    vi.useFakeTimers();
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", {
      status: "sign_in_required",
      command: "gcloud auth application-default login",
    });
    fake.stub("cloud.login", { status: "signed_in" });
    await mountBanner(fake);

    const banner = screen.getByRole("alert");
    expect(banner).toHaveTextContent("Cloud sign-in required");
    expect(banner).toHaveTextContent("gcloud auth application-default login");
    expect(screen.queryByRole("button", { name: "Check sign-in" })).not.toBeInTheDocument();

    fake.delayNext("cloud.check_sign_in", 200);
    await act(() => vi.advanceTimersByTimeAsync(5 * 60 * 1000));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);

    fake.delayNext("cloud.login", 100);
    const pendingButton = screen.getByRole("button", { name: "gcloud login" });
    pendingButton.focus();
    fireEvent.click(pendingButton);
    expect(screen.getByRole("status")).toHaveTextContent("Finish signing in in your browser.");
    expect(pendingButton).toHaveAttribute("aria-busy", "true");
    expect(pendingButton).toHaveAttribute("aria-disabled", "true");
    expect(pendingButton).not.toBeDisabled();
    expect(document.activeElement).toBe(pendingButton);
    fireEvent.click(pendingButton);

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(fake.callsTo("cloud.login")).toEqual([{ method: "cloud.login", params: {} }]);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it.each([
    {
      status: "unreachable",
      error: "Could not verify cloud sign-in. Check your internet connection, then try again.",
    },
    {
      status: "sign_in_required",
      error: "Google Cloud still requires sign-in. Finish the browser flow, then check again.",
    },
  ])("keeps the banner when login verification returns $status", async ({ status, error }) => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    fake.stub("cloud.login", { status, command: "gcloud auth login", detail: "raw verification detail" });
    const { user } = await mountBanner(fake);

    await user.click(await screen.findByRole("button", { name: "gcloud login" }));

    const banner = screen.getByRole("alert");
    await waitFor(() => expect(banner).toHaveTextContent(error));
    expect(banner).not.toHaveTextContent("raw verification detail");
    expect(screen.getByRole("button", { name: "gcloud login" })).toBeEnabled();
  });

  it("refreshes sign-in status after repeated reconnects during login", async () => {
    vi.useFakeTimers();
    const fake = new FakeDaemon();
    let checks = 0;
    fake.stub("cloud.check_sign_in", () => {
      checks += 1;
      if (checks === 1) return { status: "sign_in_required", command: "gcloud auth login" };
      if (checks === 2) return { status: "unreachable" };
      if (checks === 3) return { status: "signed_in" };
      return { status: "sign_in_required", command: "gcloud auth login" };
    });
    const { services } = await mountBanner(fake);
    const initialGeneration = services.connection.getSnapshot().generation;

    fake.delayNext("cloud.login", 100);
    fireEvent.click(screen.getByRole("button", { name: "gcloud login" }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(fake.callsTo("cloud.login")).toHaveLength(1);

    const initialMain = fake.channels.find((channel) => !channel.closed && channel.subscriptionId !== null);
    expect(initialMain).toBeDefined();
    act(() => initialMain?.finish(new DaemonError("disconnected", "main connection restarted")));
    await act(() => vi.advanceTimersByTimeAsync(5));
    const firstReconnectGeneration = services.connection.getSnapshot().generation;
    expect(firstReconnectGeneration).toBeGreaterThan(initialGeneration);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);
    expect(screen.getByTestId("cloud-sign-in-banner")).toHaveTextContent("Cloud sign-in required");

    fake.delayNext("cloud.check_sign_in", 100);
    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(3);
    expect(screen.getByRole("button", { name: "Check again" })).toHaveAttribute("aria-busy", "true");

    const firstReconnectMain = fake.channels.find((channel) => !channel.closed && channel.subscriptionId !== null);
    expect(firstReconnectMain).toBeDefined();
    act(() => firstReconnectMain?.finish(new DaemonError("disconnected", "main connection restarted again")));
    await act(() => vi.advanceTimersByTimeAsync(5));
    expect(services.connection.getSnapshot().generation).toBeGreaterThan(firstReconnectGeneration);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(3);

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(4);
    expect(screen.getByTestId("cloud-sign-in-banner")).toHaveTextContent("Cloud sign-in required");
    expect(fake.callsTo("cloud.login")).toHaveLength(1);
  });

  it("rechecks status after credential repair without launching gcloud", async () => {
    const fake = new FakeDaemon();
    let checks = 0;
    fake.stub("cloud.check_sign_in", () =>
      ++checks === 1 ? { status: "sign_in_required", command: "gcloud auth login" } : { status: "signed_in" },
    );
    fake.failNext("cloud.login", { code: -32602, message: "raw gcloud error" });
    const { user } = await mountBanner(fake);

    await user.click(await screen.findByRole("button", { name: "gcloud login" }));

    const banner = screen.getByTestId("cloud-sign-in-banner");
    expect(await screen.findByTestId("cloud-sign-in-error")).toHaveTextContent(
      "Could not complete Google Cloud sign-in. Try again or use the terminal command above.",
    );
    expect(banner).not.toHaveTextContent("raw gcloud error");

    fake.delayNext("cloud.check_sign_in", 100);
    await user.click(screen.getByRole("button", { name: "Check again" }));
    const loginButton = screen.getByRole("button", { name: "gcloud login" });
    const checkButton = screen.getByRole("button", { name: "Check again" });
    expect(loginButton).toHaveAttribute("aria-busy", "true");
    expect(loginButton).toHaveAttribute("aria-disabled", "true");
    expect(checkButton).toHaveAttribute("aria-busy", "true");
    expect(checkButton).toHaveAttribute("aria-disabled", "true");
    await waitFor(() => expect(screen.queryByRole("alert")).not.toBeInTheDocument());
    expect(fake.callsTo("cloud.login")).toHaveLength(1);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);
  });

  it("ignores an older background check after a newer manual check succeeds", async () => {
    vi.useFakeTimers();
    const fake = new FakeDaemon();
    let checks = 0;
    fake.stub("cloud.check_sign_in", () =>
      ++checks === 1
        ? { status: "sign_in_required", command: "gcloud auth login" }
        : { status: "signed_in" },
    );
    await mountBanner(fake);
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(1);
    expect(screen.getByRole("alert")).toBeInTheDocument();

    fake.delayNext("cloud.check_sign_in", 100);
    await act(() => vi.advanceTimersByTimeAsync(5 * 60 * 1000));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);

    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(3);
  });

  it("rechecks sign-in on the latest generation after repeated manual reconnects", async () => {
    vi.useFakeTimers();
    const fake = new FakeDaemon();
    let checks = 0;
    fake.stub("cloud.check_sign_in", () => {
      checks += 1;
      if (checks === 1) return { status: "sign_in_required", command: "gcloud auth login" };
      if (checks === 2 || checks === 3) return { status: "signed_in" };
      return { status: "sign_in_required", command: "gcloud auth login" };
    });
    const { services } = await mountBanner(fake);
    await act(() => vi.advanceTimersByTimeAsync(0));
    const initialGeneration = services.connection.getSnapshot().generation;

    fake.delayNext("cloud.check_sign_in", 100, 2);
    fireEvent.click(screen.getByRole("button", { name: "Check again" }));
    await act(() => vi.advanceTimersByTimeAsync(0));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);

    const initialMain = fake.channels.find((channel) => !channel.closed && channel.subscriptionId !== null);
    expect(initialMain).toBeDefined();
    act(() => initialMain?.finish(new DaemonError("disconnected", "main connection restarted")));
    await act(() => vi.advanceTimersByTimeAsync(5));
    const firstReconnectGeneration = services.connection.getSnapshot().generation;
    expect(firstReconnectGeneration).toBeGreaterThan(initialGeneration);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);
    expect(screen.getByTestId("cloud-sign-in-banner")).toHaveTextContent("Cloud sign-in required");

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(3);

    const firstReconnectMain = fake.channels.find((channel) => !channel.closed && channel.subscriptionId !== null);
    expect(firstReconnectMain).toBeDefined();
    act(() => firstReconnectMain?.finish(new DaemonError("disconnected", "main connection restarted again")));
    await act(() => vi.advanceTimersByTimeAsync(5));
    expect(services.connection.getSnapshot().generation).toBeGreaterThan(firstReconnectGeneration);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(3);

    await act(() => vi.advanceTimersByTimeAsync(100));
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(4);
    expect(screen.getByTestId("cloud-sign-in-banner")).toHaveTextContent("Cloud sign-in required");
  });

  it("shows retry guidance when a manual check reports unreachable", async () => {
    const fake = new FakeDaemon();
    let checks = 0;
    fake.stub("cloud.check_sign_in", () =>
      ++checks === 1
        ? { status: "sign_in_required" }
        : { status: "unreachable", detail: "private connectivity detail" },
    );
    const { user } = await mountBanner(fake);

    await user.click(await screen.findByRole("button", { name: "Check again" }));

    const banner = screen.getByRole("alert");
    expect(await screen.findByTestId("cloud-sign-in-error")).toHaveTextContent(
      "Could not verify cloud sign-in. Check your internet connection, then try again.",
    );
    expect(banner).not.toHaveTextContent("private connectivity detail");
    expect(screen.getByRole("button", { name: "Check again" })).toBeInTheDocument();
  });

  it.each([
    {
      code: -32602,
      message: "cloud_login_unavailable",
      guidance: "Install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path.",
    },
    {
      code: -32011,
      message: "conflict",
      guidance: "A Google Cloud sign-in or status check is already running. Finish the browser flow or wait for the check to finish, then check again.",
    },
  ])("shows safe recovery guidance for $message", async ({ code, message, guidance }) => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    fake.failNext("cloud.login", { code, message: `private: ${message}` });
    const { user } = await mountBanner(fake);

    await user.click(await screen.findByRole("button", { name: "gcloud login" }));

    const banner = screen.getByTestId("cloud-sign-in-banner");
    expect(await screen.findByTestId("cloud-sign-in-error")).toHaveTextContent(guidance);
    expect(banner).not.toHaveTextContent(`private: ${message}`);
    expect(screen.getByRole("button", { name: "Check again" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "gcloud login" })).not.toBeInTheDocument();
  });

  it("offers Check again separately from gcloud login", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const { user } = await mountBanner(fake);

    await user.click(await screen.findByRole("button", { name: "Check again" }));

    expect(fake.callsTo("cloud.login")).toHaveLength(0);
    expect(fake.callsTo("cloud.check_sign_in")).toHaveLength(2);
    expect(screen.getByRole("button", { name: "gcloud login" })).toBeInTheDocument();
  });

  it("shows fixed SDK recovery guidance and a manual status check when no login command applies", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", {
      status: "sign_in_required",
      detail: "cloud_login_unavailable: gcloud was not found",
    });
    await mountBanner(fake);

    const banner = await screen.findByTestId("cloud-sign-in-banner");
    expect(banner).toHaveTextContent("Install the Google Cloud SDK or set AGENT_ORCH_GCLOUD to its path, then restart the app.");
    expect(banner).not.toHaveTextContent("cloud_login_unavailable");
    expect(screen.getByRole("button", { name: "Check again" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Check sign-in" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "gcloud login" })).not.toBeInTheDocument();
  });

  it.each([
    "Application Default Credentials could not be used; sign in once with gcloud auth application-default login, or point GOOGLE_APPLICATION_CREDENTIALS at an authorized_user file",
    "the token endpoint did not issue an access token",
  ])("explains how to renew an explicit ADC credential file for %s", async (detail) => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", detail });
    await mountBanner(fake);

    const banner = await screen.findByTestId("cloud-sign-in-banner");
    expect(banner).toHaveTextContent(
      "Renew the file named by GOOGLE_APPLICATION_CREDENTIALS or point it at an authorized_user credential file, then select Check again.",
    );
    expect(banner).not.toHaveTextContent(detail);
    expect(screen.getByRole("button", { name: "Check again" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "gcloud login" })).not.toBeInTheDocument();
  });

  it("shows fixed busy guidance when a manual check conflicts", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    const { user } = await mountBanner(fake);
    await screen.findByRole("button", { name: "Check again" });
    fake.failNext("cloud.check_sign_in", { code: -32011, message: "private conflict detail" });

    await user.click(screen.getByRole("button", { name: "Check again" }));

    const banner = screen.getByTestId("cloud-sign-in-banner");
    expect(await screen.findByTestId("cloud-sign-in-error")).toHaveTextContent(
      "A Google Cloud sign-in or status check is already running. Finish the browser flow or wait for the check to finish, then check again.",
    );
    expect(banner).not.toHaveTextContent("private conflict detail");
    expect(banner).not.toHaveTextContent("internet connection");
  });

  it("leaves terminal guidance but no login action for a non-approver session", async () => {
    const fake = new FakeDaemon();
    fake.approver = false;
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "gcloud auth login" });
    await mountBanner(fake);

    expect(screen.getByRole("alert")).toHaveTextContent("gcloud auth login");
    expect(screen.queryByRole("button", { name: "gcloud login" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Check again" })).not.toBeInTheDocument();
  });

  it("does not offer or display an unrecognized login command", async () => {
    const fake = new FakeDaemon();
    fake.stub("cloud.check_sign_in", { status: "sign_in_required", command: "an unexpected command" });
    await mountBanner(fake);

    expect(screen.getByRole("alert")).not.toHaveTextContent("an unexpected command");
    expect(screen.queryByRole("button", { name: "gcloud login" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check again" })).toBeInTheDocument();
  });
});
